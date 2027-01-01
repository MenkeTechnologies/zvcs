//! `git diff-index` — compare a tree object against the working tree or the index.
//!
//! Backed entirely by the vendored gitoxide (`src/ported`). The pair list is produced by
//! a direct port of git's `oneway_diff` (`diff-lib.c`): the tree is flattened, the index
//! is grouped by path, and every path in the union of the two is resolved into at most
//! one raw record. Against the working tree the destination side comes from `lstat` via
//! git's `ce_match_stat_basic`/`match_stat_data` rules, which is why a merely *touched*
//! file — same bytes, new inode or ctime — is reported as `M` with the null object id,
//! exactly as stock git reports it. How much of the stat data counts is
//! `core.trustCTime`/`core.checkStat`: `minimal` drops ctime, owner and inode from the
//! comparison, leaving only mtime and size, so a file whose content and mtime survived a
//! copy reads as unmodified.
//!
//! Supported invocations (stdout is byte-identical to stock `git diff-index`):
//!
//!   * `git diff-index <tree-ish>`      — the default raw format:
//!     `:<srcmode> <dstmode> <srcsha> <dstsha> <status>\t<path>`.
//!   * `--cached`                       — compare `<tree-ish>` against the index only.
//!   * `--merge-base`                   — diff against `merge-base(HEAD, <commit>)`.
//!   * `-m`                             — treat files missing from the worktree as up
//!     to date instead of reporting them deleted.
//!   * `--raw`, `--name-only`, `--name-status` — output selection.
//!   * `-z`                             — NUL field/record terminators, paths unquoted.
//!   * `--abbrev[=<n>]`, `--no-abbrev`, `--full-index` — abbreviated / full object ids.
//!   * `--exit-code`, `--quiet`         — exit 1 when differences exist (`--quiet` is silent).
//!     Both are `OPT_BOOL`s, so `--no-exit-code` and `--no-quiet` lower them again;
//!     `--quiet`'s share of the exit status comes from `diff_setup_done()` reading
//!     `flags.quick`, so lowering the quiet flag takes that with it. `--no-no-patch`
//!     is `OPT_SET_INT`'s unset value — an empty `output_format`, which
//!     `cmd_diff_index()` defaults back to the raw listing.
//!   * `-s` / `--no-patch`              — suppress output, exit 0 unless `--exit-code`.
//!   * `-R`                             — swap the two sides of every pair. Applied at
//!     queue time, as `diff_queue_change()` does (diff.c:7667), so rename detection
//!     sees the already-reversed pairs.
//!   * `-M`/`-C`/`-B`/`-l<n>`, `--find-renames[=<n>]`, `--find-copies[=<n>]`,
//!     `--find-copies-harder`, `--break-rewrites[=<n>]`, `--no-renames`,
//!     `--rename-empty`/`--no-rename-empty` — the real `diffcore-rename.c` /
//!     `diffcore-break.c` passes, run through the shared port in
//!     [`super::diffcore_rename`] (the one `diff-pairs` and `diff` use). Detected
//!     renames and copies reach every format: `R<score>`/`C<score>` with both names in
//!     the raw and `--name-status` listings, `pprint_rename`'s `dir/{old => new}` in
//!     `--stat`/`--numstat`, ` rename …(97%)` / ` copy …(100%)` in `--summary`, and
//!     `similarity index`/`rename from`/`rename to` in the patch.
//!     `--find-copies-harder` also queues the *unchanged* paths as `diff_same()` pairs
//!     (`oneway_diff()`, diff-lib.c:431) so an untouched file can be a copy source.
//!   * `--expand-tabs[=<n>]`, `--no-expand-tabs` — accepted and inert: they set only
//!     `revs->expand_tabs_in_log`, which `pretty.c` reads when indenting a commit
//!     message. The value is still validated, and a bad one is git's fatal.
//!   * `--compact-summary` / `--no-compact-summary`.
//!   * `--diff-merges=<mode>`, `--no-diff-merges`, `--dd`, `--remerge-diff` — the
//!     merge-diff knob. Every mode but `off`/`none` fills an *empty* output format
//!     with the patch (`diff_merges_setup_revs()`, diff-merges.c:188).
//!   * `-c`, `--cc`, `--diff-merges=combined`/`=dense-combined`, `--combined-all-paths`
//!     — without `--cached`, `show_modified()` (diff-lib.c:408-424) turns a path whose
//!     tree, index and worktree sides disagree into a two-parent `combine_diff_path`
//!     (parent 0 the index entry, parent 1 the tree entry, result the worktree file),
//!     printed during the walk ahead of the queue: a `::` record under `--raw`, the
//!     `diff --combined`/`diff --cc` section under `-p`. The rest stay ordinary pairs.
//!     Under `--cached` the mode only turns the patch format on.
//!   * `--diff-filter=<letters>`        — include upper-case, exclude lower-case statuses.
//!   * `--line-prefix=<s>`              — prefix every emitted record.
//!   * `--relative[=<path>]`, `--no-relative` — limit to a path prefix (the cwd by default) and strip it.
//!   * `-w`, `-b`, `--ignore-all-space`, `--ignore-space-change`,
//!     `--ignore-space-at-eol`, `--ignore-cr-at-eol`, `-I<s>`/`--ignore-matching-lines=<s>`
//!     — content comparison: pairs whose contents match once the requested folding is
//!     applied are dropped, and the surviving worktree side is hashed so the real object
//!     id shows up in the raw record instead of the null id, as git does.
//!   * `-S<s>`, `-G<s>`, `--pickaxe-all`, `--pickaxe-regex` — the pickaxe filters. `-S`
//!     is a literal kwset search; `-G`, `-I` and `-S --pickaxe-regex` are compiled with
//!     `regex::bytes` (Unicode off, byte semantics) to mirror git's `regcomp`.
//!   * `--dirstat[=<params>]` / `-X[<params>]`, `--dirstat-by-file[=<params>]`,
//!     `--cumulative` — the per-directory damage listing. Damage is scored by git's
//!     `diffcore_count_changes()` (shared with `diff-files`), by file, or by changed
//!     line count, and rendered through the same `gather_dirstat()` walk. Like git,
//!     `--dirstat` on its own replaces the raw listing, while `--raw --dirstat`
//!     prints both, and `--name-only`, `--name-status` and `-s` suppress it entirely.
//!   * `-p`/`-u`/`--patch`, `-U<n>`/`--unified=<n>`, `--patch-with-raw`,
//!     `--patch-with-stat` — the unified patch body (`builtin_diff()`), with git's
//!     `diff --git`/`index`/mode-change/`--- +++`/`@@` framing and the `\ No newline at
//!     end of file` marker. Context defaults to 3 and follows `-U<n>`.
//!   * `--stat[=<w>[,<n>[,<c>]]]`, `--stat-width=`, `--stat-name-width=`,
//!     `--stat-graph-width=`, `--stat-count=`, `--compact-summary`, `--numstat`,
//!     `--shortstat`, `--summary` — the diffstat, numeric stat, short stat and the
//!     create/delete/mode-change summary, all byte-identical to git.
//!   * `[--] <path>...`                 — pathspec limiting, resolved relative to the cwd
//!     while output paths stay repository-root relative, as git does. Positionals are
//!     resolved the way `setup_revisions` does: the first that names an object is the
//!     tree-ish, a second object is an extra revision (diff-index takes exactly one, so
//!     two or more exit 129 with the usage text), and once a positional is accepted as a
//!     path every later one must exist on disk. Without a `--` separator a mistyped
//!     revision that is neither object nor path exits 128 with the `ambiguous argument`
//!     text rather than silently matching nothing.
//!
//! Status letters produced: `A`, `D`, `T` (the `S_IFMT` bits of the two modes differ,
//! e.g. file ↔ symlink), `M`, and `U` for unmerged paths under `--cached`.
//!
//! `--color[=<when>]`/`--no-color` and `--ws-error-highlight=<kind>` are honoured for
//! real: the patch and stat are painted from the `color.diff.*` slots with git's
//! `ws.c` whitespace-error markup.
//!
//! Options that only steer patch/stat *shaping* (`--color-moved[=]`,
//! `--word-diff` bare, `-B`, `-l<n>`, `-a`/`--text`,
//! …) are accepted and ignored for the raw, `--name-only` and `--name-status`
//! listings — stock git's bytes there are identical with and without them. The full
//! list is `render_only_option`. Because this module does not *port* those shapers, a
//! run that also asks for a content format (a patch or a stat) is declined rather than
//! rendering bytes that would diverge from git; the prefix family
//! (`--src-prefix=`/`--dst-prefix=`/`--no-prefix`/`--default-prefix`), `--full-index` and
//! `-D`/`--irreversible-delete` are the shapers this module does honour, so they compose
//! with the patch instead.
//!
//! `provable_noop_option` splits out the entries that set a flag to the value
//! `cmd_diff_index()` already starts from — `--default-prefix`,
//! `--ita-visible-in-index`, `--no-diff-merges`, `--no-ext-diff`,
//! `--no-notes`, `--rename-empty`. They cannot change any
//! format, so they are not recorded and a content format runs normally alongside
//! them. Two of them are inert only because plumbing runs `git_diff_basic_config()`
//! and never `git_diff_ui_config()`, which is what leaves `allow_external` and the
//! prefix config at their off/default state.
//!
//! `--textconv`/`--no-textconv` are parsed for real onto [`Opts::allow_textconv`]:
//! with the flag on, each side's `diff.<driver>.textconv` program runs and its stdout
//! is what the patch body is diffed from, while the stat family, `--check` and the
//! pickaxe keep reading the raw blobs — the split between `builtin_diff()` and
//! `builtin_diffstat()`. `--ext-diff` hands each patch pair to the program
//! [`super::diff_pairs::external_for_path`] picks.
//!
//! `--ignore-blank-lines` (`XDF_IGNORE_BLANK_LINES`) and `--no-renames` are honoured
//! rather than ignored. The first marks a change group whose every pre- and
//! post-image record is blank, which drops the file from the patch and the stat
//! family while leaving the raw listing alone (it is not one of
//! `XDF_WHITESPACE_FLAGS`, so `diff_from_contents` stays clear); `-I<re>` ORs its own
//! verdict on top, never overriding it. The second clears the rename detection an
//! earlier `-M`/`-C` turned on, which is the only way it is ever on here.
//!
//! A handful of options carry a value git validates during its single left-to-right
//! parse, so this module validates it too and reproduces git's exact code and message at
//! the option's argv position (a bad revision earlier in argv still wins first):
//!
//!   * `--submodule=<v>` — only `short|log|diff`; else exit 129
//!     `error: failed to parse --submodule option parameter: '<v>'`.
//!   * `--color=<when>` — only `always|auto|never` (case-insensitive); else exit 129
//!     ``error: option `color' expects "always", "auto", or "never"``.
//!   * `--word-diff=<mode>` — only `plain|color|porcelain|none`; else exit 129
//!     `error: bad --word-diff argument: <mode>`.
//!   * `--ignore-submodules=<v>` — only `none|untracked|dirty|all`; else exit 128
//!     `fatal: bad --ignore-submodules argument: <v>`.
//!     The value, or `all` for the bare flag, decides how a worktree gitlink is
//!     judged (`match_stat_with_submodule()`, diff-lib.c:88-107) and whether a
//!     gitlink pair is queued at all (`is_submodule_ignored()`, diff.c:7552).
//!   * `--diff-algorithm[=]<v>` (both the `=<v>` and separated `--diff-algorithm <v>`
//!     forms, matched case-insensitively) and the `--minimal`/`--patience`/`--histogram`
//!     `OPT_BIT` aliases — all four of `parse_algorithm_value()`'s names select a real
//!     algorithm here, through the same ported xdiff `diff` and `diff-files` run; a
//!     missing value is exit 129 ``error: option `diff-algorithm' requires a value``; an
//!     unknown value is exit 129 `error: option diff-algorithm accepts "myers",
//!     "minimal", "patience" and "histogram"`. See the note on `patience`/`histogram`
//!     fidelity below.
//!
//!     `diff.algorithm` is deliberately *not* read: it belongs to
//!     `git_diff_ui_config()`, which `cmd_diff_index()` never calls — it runs
//!     `git_diff_basic_config()` and leaves `xdl_opts` at its 0 initialiser. Measured
//!     against stock 2.55.0: `git -c diff.algorithm=histogram diff-index -p HEAD` is
//!     byte-identical to `git diff-index -p HEAD`, while `--histogram` is not.
//!   * `--skip-to=<path>` / `--rotate-to=<path>` — git reorders the queued pairs so
//!     output starts at `<path>` (skip drops the earlier pairs, rotate wraps them to the
//!     end); a `<path>` naming no queued pair is exit 128
//!     `fatal: No such path '<path>' in the diff`, but only for a non-empty diff.
//!
//! Patch and stat rendering is produced for real: `-p`/`-u`/`--patch`,
//! `-U<n>`/`--unified=<n>`, `--patch-with-raw`, `--patch-with-stat`, `--stat[=<w>]`,
//! `--stat-*-width=`, `--stat-count=`, `--numstat`, `--shortstat`, `--summary` and
//! `--compact-summary` all render git's exact bytes, through the same `builtin_diff()`,
//! `compute_diffstat()`/`show_stats()` and `diff_summary()` ports `diff-files` uses.
//! Every content format participates in git's content pruning: a pair whose two sides
//! turn out identical (a stat-dirty-but-unchanged file) is dropped and the survivors are
//! given the destination id the patch machinery hashed, exactly as git does.
//!
//! ### Honest limitations (bailed on with a precise message, never faked)
//!
//! * `--check` (whitespace-error report) and `--binary` (the base85 `GIT binary patch`
//!   payload) are not produced. Both are content-driven in git, so when no pair survives
//!   the content comparison the correct output is nothing at all and that is what is
//!   emitted; a run that would have produced real bytes is refused, not approximated.
//! * `patience` and `histogram` render, and no divergence from stock is currently
//!   known — the measurement below is a corpus, not a proof of every input.
//!   All four algorithm names drive the vendored xdiff port in
//!   `src/ported/gix-imara-diff` — `patience.rs` is `xdiff/xpatience.c` and
//!   `histogram.rs` is `xdiff/xhistogram.c` — and every content format here
//!   (`-p`, `--stat`, `--shortstat`, `--numstat`, `--dirstat=lines`) reaches it,
//!   as git does through `xpp.flags = o->xdl_opts`. Measured against stock 2.55.0
//!   over the 59 most recent consecutive commit pairs of this repository, one
//!   `diff-tree -p --diff-algorithm=<a>` per pair:
//!
//!   | algorithm | divergent pairs |
//!   |---|---|
//!   | `myers` | 0 / 59 |
//!   | `minimal` | 0 / 59 |
//!   | `patience` | 0 / 59 |
//!   | `histogram` | 0 / 59 |
//!
//!   `myers` and `minimal` also reproduce stock on a fixture built to separate
//!   them (a 1200-line pair on which stock's `minimal` output differs from its
//!   `myers` output), so the older claim in this file that gitoxide "has no
//!   patience variant at all" and that `minimal` diverges was wrong on both
//!   counts and has been removed.
//!
//!   Reaching 0 on all four took four fixes, all in the shared engine rather than
//!   in this module's plumbing — so `diff`, `diff-files` and `format-patch` carry
//!   them identically, and all have rendered all four algorithms since before
//!   v0.15.0:
//!
//!   1. `xdl_trim_ends()` is skipped for patience and histogram. It lives inside
//!      `xdl_optimize_ctxs()` (`xprepare.c:414-423`), which `xdl_prepare_env()`
//!      does not call for those two (`xprepare.c:460-462`), so they see the whole
//!      file. Trimming changes which lines are unique in both files, and therefore
//!      which anchors patience is allowed to pick and what histogram counts.
//!   2. `xdiffi.c:940-958`: after group shifting, histogram alone re-diffs a
//!      merged group through `xdl_fall_back_diff()` to recover matches the LCS
//!      never saw. Histogram now runs the full port of `xdl_change_compact()` that
//!      contains it, `Diff::compact_with`, rather than the slide-only
//!      `postprocess::postprocess_with`, which has no such step.
//!   3. Histogram's own Myers fall-back (`xhistogram.c:229-239`) re-enters
//!      `xdl_do_diff()`, so the region is trimmed and its records cleaned by the
//!      sub-diff's own `xdl_prepare_env()`; calling `myers::diff` bare skipped both.
//!   4. `try_lcs()` skips the occurrences a measured region already covers with
//!      `while (np <= ae)` (`xhistogram.c:207-217`) — a bound on the *before* side,
//!      not the after side.
//!
//!   Nothing is faked: the algorithm the user asked for is the one that runs.
//! * `-G`/`-I`/`-S --pickaxe-regex` compile with the `regex` crate, not the platform's
//!   POSIX engine, so a pattern the two engines disagree about (rare metacharacter edge
//!   cases) can match differently, and an *invalid* pattern's fatal carries a different
//!   message tail: `-I` reproduces git's `error: invalid regex given to -I: '<pat>'`
//!   (exit 129) byte for byte, but `-G`/`-S` keep git's `fatal: invalid regex: ` prefix
//!   and exit 128, and the tail is macOS `regerror()`'s wording for the unbalanced
//!   bracket/parenthesis/brace and trailing-backslash errors
//!   ([`super::diff_pickaxe::compile_regex`]) and the `regex` crate's message otherwise.
//! * With a bare `--abbrev` and no `core.abbrev` set, the length comes from gitoxide's
//!   unique-prefix computation for the first real id (falling back to 7); git derives it
//!   from the packed object count, so the two can differ on large packed repositories.
//! * Magic (`:(...)`) and glob (`* ? [`) pathspecs are matched through gitoxide's pathspec
//!   engine (git's own algorithm); purely literal paths and directory prefixes stay on the
//!   simpler in-module matcher. A malformed magic pathspec is the one degraded path: it
//!   exits with the generic error text rather than git's specific `fatal`.
//! * An unimplemented option is held until after the tree-ish has been resolved, so a
//!   missing tree-ish still exits 129 with git's usage text and an unresolvable one still
//!   exits 128 with git's `ambiguous argument` text, as stock git does.

use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gix::bstr::{BString, ByteSlice};
use gix::diff::blob::{Algorithm, Diff, InternedInput};
use gix::hash::ObjectId;
use gix::prelude::ObjectIdExt;

use super::diff::{normalize_line, Whitespace};
use super::diff_color;
use super::diff_pickaxe;
use super::filespec::Flush;
use super::diffcore_rename;
use super::diffstat::{self, StatWidths};
use super::diff_files::{
    count_changes_sides, quote_one, quote_two, quoted_name, quoted_name_bytes, render_dirstat,
    DirStat,
};

/// The file-type bits of a mode, as in `<sys/stat.h>`.
const S_IFMT: u32 = 0o170000;

/// How the change list should be rendered.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    /// `:<srcmode> <dstmode> <srcsha> <dstsha> <status>\t<path>` (git's default).
    Raw,
    /// `<path>`
    NameOnly,
    /// `<status>\t<path>`
    NameStatus,
    /// `--check`: `<path>:<line>: <problem>.` and the offending added line.
    Check,
    /// Nothing at all (`-s`, `--no-patch`, `--quiet`).
    Silent,
}

/// `DIFF_FORMAT_NAME` — `--name-only`.
const M_NAME: u8 = 1;
/// `DIFF_FORMAT_NAME_STATUS` — `--name-status`.
const M_NAME_STATUS: u8 = 2;
/// `DIFF_FORMAT_CHECKDIFF` — `--check`.
const M_CHECK: u8 = 4;
/// `DIFF_FORMAT_NO_OUTPUT` — `-s`/`--no-patch`.
const M_NO_OUTPUT: u8 = 8;

/// `diff_setup_done()`'s message when more than one of `check_mask`'s bits survives
/// (diff.c:5259). Verbatim, because the four names are hardcoded there in this order.
const CHECK_MASK_CONFLICT: &str =
    "fatal: options '--name-only', '--name-status', '--check', and '-s' cannot be used together";

/// Parsed command-line options for a single `diff-index` invocation.
struct Opts {
    cached: bool,                  // --cached: compare against the index, ignore the worktree
    match_missing: bool,           // -m: files missing from the worktree count as up to date
    /// `--ita-invisible-in-index`: `do_oneway_diff()` (diff-lib.c) nulls out an
    /// `add -N` index entry before comparing, so the path is either the tree's own
    /// deletion or nothing at all. Off by default — the plumbing commands do not
    /// raise the flag the way `cmd_diff()` does.
    ita_invisible: bool,
    /// `--textconv` / `--no-textconv` (`o->flags.allow_textconv`). Off by default:
    /// `cmd_diff_index()` calls `git_diff_basic_config()`, which never raises it the
    /// way `cmd_diff()`'s `git_diff_ui_config()` does, so a `diff.<driver>.textconv`
    /// only reaches the patch when the flag is given.
    allow_textconv: bool,
    /// `--ext-diff` (`o->flags.allow_external`).
    allow_external: bool,
    /// `--submodule[=<format>]` (`o->submodule_format`).
    submodule_format: super::diff::SubmoduleFormat,
    format: Format,
    nul: bool,                     // -z: NUL field/record terminators, no path quoting
    abbrev: Option<Option<usize>>, // --abbrev[=N]: None=full, Some(None)=auto, Some(Some(n))=N
    exit_code: bool,               // --exit-code/--quiet: exit 1 when anything differs
    /// `--quiet`'s `flags.quick`, which lets `oneway_diff()` stop the walk at the first
    /// path that queued a change (`diff_can_quit_early()`, diff-lib.c:550-553).
    quick: bool,
    reverse: bool,                 // -R: swap the two sides
    line_prefix: Vec<u8>,          // --line-prefix=<s>
    /// `diffopt.prefix` once `diff_setup_done()` has run (diff.c:5270-5275): `Some` only
    /// while `flags.relative_name` is on and the prefix is non-empty. It is the raw
    /// bytes, compared with `strncmp()` and stripped by [`strip_relative`], so
    /// `--relative=sub` narrows to `sub2/` too, exactly as git does.
    relative: Option<BString>,
    /// `flags.relative_name`: `--relative[=<path>]` on, `--no-relative` off.
    relative_name: bool,
    /// The last `--relative=<path>` argument (`diff_opt_relative()`, diff.c:5884-5893),
    /// which replaces the cwd prefix `repo_init_revisions()` seeded.
    relative_arg: Option<BString>,
    filter: super::diff_filter::Filter, // --diff-filter, every occurrence or-ed in
    ws: Whitespace,
    ignore_lines: Option<diff_pickaxe::Needle>, // -I<s> / --ignore-matching-lines=<s>
    /// `--ignore-blank-lines`: `XDF_IGNORE_BLANK_LINES`, which
    /// `xdl_mark_ignorable_lines()` uses to mark a change group whose every pre-
    /// and post-image record is blank. Not one of `XDF_WHITESPACE_FLAGS`, so it
    /// leaves `diff_from_contents` clear and the raw and name listings keep every
    /// pair; only the content formats lose the all-blank ones.
    ignore_blank_lines: bool,
    pickaxe: Option<diff_pickaxe::Kind>,
    pickaxe_all: bool,
    /// `-M`/`-C`/`-B`/`-l`/`--rename-empty`, handed verbatim to the shared
    /// `diffcore-rename.c`/`diffcore-break.c` port.
    rename: diffcore_rename::Options,
    /// `-p`/`-u`/`--patch`: render the unified patch body.
    patch: bool,
    /// `--ignore-submodules[=<when>]` (`diff_opt_ignore_submodules()`, diff.c:5773-5787):
    /// the bare form is `all`, and either spelling raises
    /// `override_submodule_config`, so `submodule.<name>.ignore` is never consulted.
    ignore_submodules: Option<gix::submodule::config::Ignore>,
    /// `-U<n>`/`--unified=<n>`: unified-diff context, git's default of 3.
    ctx: u32,
    /// `--inter-hunk-context=<n>`: `xecfg.interhunkctxlen`, the extra gap two change
    /// groups may leave between them and still land in one hunk.
    inter_hunk_ctx: usize,
    /// `-W`: a patch hunk grows to the whole enclosing function.
    func_context: bool,
    /// `--check`: `DIFF_FORMAT_CHECKDIFF`, the whitespace-error and conflict-marker
    /// report. Like the name formats it clears every other output format, and a hit
    /// sets bit 1 of `diff_result_code()`.
    check: bool,
    /// `--binary`: `o->flags.binary`. It changes nothing for a text pair; for a binary
    /// one it replaces `Binary files … differ` with a `GIT binary patch` block and
    /// widens the `index` line to full object ids (`fill_metainfo()`, diff.c:4920).
    binary: bool,
    /// `XDF_INDENT_HEURISTIC`: where a hunk that can slide freely finally lands.
    /// `git_diff_heuristic_config()` runs from `git_diff_basic_config()`, so
    /// `diff.indentHeuristic` reaches plumbing too, and `--[no-]indent-heuristic`
    /// overrides it.
    indent_heuristic: bool,
    /// `--diff-algorithm=<v>` and its `--minimal`/`--patience`/`--histogram` aliases:
    /// the xdiff algorithm the content pass runs.
    ///
    /// `None` is Myers, not "whatever the repository configured". `diff.algorithm` is
    /// read by `git_diff_ui_config()`, which `cmd_diff_index()` never calls — it runs
    /// `git_diff_basic_config()` and leaves diff.c's `xdl_opts` at its 0 initialiser.
    /// Measured against stock 2.55.0: `git -c diff.algorithm=histogram diff-index -p`
    /// is byte-identical to `git diff-index -p`, while `--histogram` is not.
    algorithm: Option<Algorithm>,
    /// `--numstat`: the `<added>\t<deleted>\t<path>` machine listing.
    numstat: bool,
    /// `--stat[=…]`/`--compact-summary`: the human diffstat.
    diffstat: bool,
    /// `--shortstat`: only the ` N files changed, …` summary line.
    shortstat: bool,
    /// `--summary`: the create/delete/mode-change extended listing.
    summary: bool,
    /// `--stat` geometry (`--stat=<w>,<n>,<c>`, `--stat-*-width=`, `--compact-summary`).
    stat: StatWidths,
    /// `--compact-summary`: annotate names with `(gone)`, `(new)`, `(mode +x)`, …
    compact_summary: bool,
    /// `--full-index`: emit the full object name on the patch `index` line.
    full_index: bool,
    /// `--src-prefix=`/`--no-prefix`; `-R` swaps the two. git's defaults are `a/`/`b/`.
    src_prefix: String,
    /// `--dst-prefix=`/`--no-prefix`.
    dst_prefix: String,
    /// `-D`/`--irreversible-delete`: a deletion shows its header and nothing else.
    irreversible_delete: bool,
    /// `-a`/`--text` (`o->flags.text`): `builtin_diff()` renders a binary pair as text.
    text: bool,
    /// `--dirstat`/`-X`/`--dirstat-by-file`/`--cumulative`, once any of them is seen.
    dirstat: Option<DirStat>,
    /// Every parameter list those flags carried, in the order they were given.
    /// The repository is not open while the options are scanned, so `diff.dirstat`
    /// — which `repo_diff_setup()` applies *before* parse-options (diff.c:5138,
    /// 5150) — is folded in once discovery succeeds and these are replayed on top.
    dirstat_params: Vec<String>,
    /// Whether the pair listing itself is printed. git defaults `output_format` to
    /// `DIFF_FORMAT_RAW` only when nothing else was asked for, so a bare `--dirstat`
    /// prints directories alone while `--raw --dirstat` prints both.
    emit_pairs: bool,
    /// `--color[=<when>]` / `--no-color`; `None` defers to `color.diff` /
    /// `diff.color` / `color.ui` and the terminal test.
    color_when: Option<diff_color::ColorWhen>,
    /// `--ws-error-highlight=<kind>`, seeded from `diff.wsErrorHighlight`.
    ws_error_highlight: u32,
    /// `--color-moved*` / `--word-diff*` / `--color-words`, resolved against
    /// `diff.colorMoved` / `diff.colorMovedWS` / `diff.wordRegex` at render time.
    move_word: diff_color::MoveWordOpts,
    /// `--skip-to=<path>` / `--rotate-to=<path>`: `(is_skip, path)`, last one wins.
    /// git reorders the queued pairs at flush time so output starts at `<path>`; skip
    /// drops everything before it, rotate wraps the earlier pairs to the end. A `<path>`
    /// that names no queued pair is fatal (`No such path '<path>' in the diff`, exit 128),
    /// but only when the queue is non-empty — an all-clean diff never validates it.
    skip_or_rotate: Option<(bool, BString)>,
}

/// One file-level change, already reduced to the columns git's raw format prints.
/// A mode of `0` means the side does not exist.
#[derive(Clone)]
struct Delta {
    src_mode: u32,
    dst_mode: u32,
    src_id: ObjectId,
    dst_id: ObjectId,
    /// An unmerged (conflicted) index entry, reported as `U` under `--cached`.
    unmerged: bool,
    /// Repository-root relative path. For a rename or copy this is `p->two->path`,
    /// the destination; the source lives in [`Delta::rename`].
    path: BString,
    /// Set by `diffcore_rename()` when this destination was matched to a source at a
    /// different path: git's `p->one->path`.
    rename: Option<RenameSrc>,
    /// git's `p->score`, in `MAX_SCORE` units. Non-zero for a rename/copy *and* for a
    /// pair `diffcore_break()` split, which is why `diff_flush_raw()` (diff.c:6481)
    /// keys the `%03d` suffix off the score rather than off the status letter.
    /// [`diffcore_rename::similarity_index`] turns it into the printed percentage.
    score: u32,
    /// `p->one->dirty_submodule` and `p->two->dirty_submodule`: whether
    /// `is_submodule_modified()` found the worktree gitlink on that side dirty, which
    /// `diff_populate_gitlink()` (diff.c:4449-4459) shows as `-dirty`. Only the
    /// worktree side is ever set; `-R` moves it with the rest of the pair.
    dirty: [bool; 2],
    /// `[one, two]`: the side's id was filled in by `hash_filespec()`
    /// (diffcore-rename.c:264-274), which writes `oid` but leaves `oid_valid` clear,
    /// so `--raw` prints that id while `diff_fill_oid_info()` still fills the side
    /// afresh — for a gitlink, with the commit its submodule has checked out.
    hashed: [bool; 2],
    /// `[one, two]`: `diffcore_rename()` settled the side's `is_binary` from its content, so
    /// `core.bigFileThreshold` is not asked about it ([`diffcore_rename::FileSpec::judged`]).
    judged: [bool; 2],
}

/// The `p->one` side of a pair `diffcore_rename()` matched across paths.
#[derive(Clone)]
struct RenameSrc {
    /// git's `p->one->path`.
    path: BString,
    /// `C` rather than `R`: the source survived at its own path as well.
    copy: bool,
}

impl Delta {
    /// git's `diff_resolve_rename_copy` letter: absent source is an addition, absent
    /// destination a deletion, differing `S_IFMT` bits a type change, otherwise a
    /// modification. Unmerged pairs short-circuit to `U`, and a pair
    /// `diffcore_rename()` matched across paths is `R`/`C` before any of that.
    fn status(&self) -> u8 {
        if self.unmerged {
            b'U'
        } else if let Some(r) = &self.rename {
            if r.copy {
                b'C'
            } else {
                b'R'
            }
        } else if self.src_mode == 0 {
            b'A'
        } else if self.dst_mode == 0 {
            b'D'
        } else if (self.src_mode & S_IFMT) != (self.dst_mode & S_IFMT) {
            b'T'
        } else {
            b'M'
        }
    }

    /// The path the *source* side of this pair carries — `p->one->path`, which is
    /// `p->two->path` for everything but a rename or copy.
    fn src_path(&self) -> &BString {
        match &self.rename {
            Some(r) => &r.path,
            None => &self.path,
        }
    }

    /// `DIFF_FILE_VALID()` on both sides and differing `S_IFMT` bits: the pair
    /// `run_diff()` splits (diff.c:5031-5033). An unmerged pair returned before.
    fn is_type_change(&self) -> bool {
        !self.unmerged
            && self.old_valid()
            && self.new_valid()
            && (self.src_mode & S_IFMT) != (self.dst_mode & S_IFMT)
    }

    /// The two halves `run_diff()` hands `run_diff_cmd()`: `one` against an empty
    /// filespec, then an empty filespec against `two` (diff.c:5038-5048). `p`
    /// itself, its rename source and score included, stays the same for both.
    fn split_type_change(&self, null: ObjectId) -> [Delta; 2] {
        let half = |src: bool| Delta {
            src_mode: if src { self.src_mode } else { 0 },
            dst_mode: if src { 0 } else { self.dst_mode },
            src_id: if src { self.src_id } else { null },
            dst_id: if src { null } else { self.dst_id },
            unmerged: false,
            path: self.path.clone(),
            rename: self.rename.as_ref().map(|r| RenameSrc {
                path: r.path.clone(),
                copy: r.copy,
            }),
            score: self.score,
            dirty: [src && self.dirty[0], !src && self.dirty[1]],
            hashed: [src && self.hashed[0], !src && self.hashed[1]],
            judged: self.judged,
        };
        [half(true), half(false)]
    }

    fn old_valid(&self) -> bool {
        self.src_mode != 0
    }

    fn new_valid(&self) -> bool {
        self.dst_mode != 0
    }
}

/// What the index knows about one path, with the stages collapsed the way git's
/// `oneway_diff` sees them: the first stage stands for an unmerged path, and the stat data of
/// an unmerged entry is all zeroes, which is what makes it always compare dirty.
struct IdxInfo {
    mode: u32,
    id: ObjectId,
    stat: gix::index::entry::Stat,
    intent_to_add: bool,
    unmerged: bool,
    /// The per-entry half of `do_oneway_diff()`'s `cached` (diff-lib.c:462-463):
    ///
    /// ```c
    /// /* if the entry is not checked out, don't examine work tree */
    /// cached = o->index_only ||
    ///         (idx && ((idx->ce_flags & CE_VALID) || ce_skip_worktree(idx)));
    /// ```
    ///
    /// An `--assume-unchanged` entry and a sparse-checkout entry both have no file
    /// on disk to compare against, so the comparison stops at the index — which is
    /// why `git diff-index HEAD` is silent in a cone checkout instead of reporting
    /// every excluded path as deleted.
    cached_entry: bool,
    /// `ce_uptodate(ce)`: the entry was verified against its file by this process, so
    /// `get_stat_data()` takes it as it is without `lstat()`ing the file (diff-lib.c:324).
    /// Only an in-memory index ([`diff_index_in_memory`]) carries it; a read never sets it.
    uptodate: bool,
}


/// Stock `git diff-index`'s usage text, reproduced byte for byte (including the
/// trailing blank line) because it is written to stderr on every usage error.
const USAGE: &str = r"usage: git diff-index [-m] [--cached] [--merge-base] [<common-diff-options>] <tree-ish> [<path>...]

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

/// Options that steer only patch, stat or colour rendering — never the raw,
/// `--name-only` or `--name-status` listings this module emits.
///
/// Each entry was checked against stock `git diff-index` by diffing the raw output with
/// and without the option, both in a repository whose only differences are stat-dirty
/// (so every pair has a null destination id) and in one with real additions, deletions
/// and modifications. All of them leave those bytes and the exit status untouched.
/// Deliberately absent: `-U<n>`, `--unified=<n>`, `--binary`, `--check` and the stat
/// family, which look like rendering knobs but replace the raw listing. The dirstat
/// family also replaces it and is handled for real, in `apply_dirstat`.
/// Options that set a flag to the value `cmd_diff_index()` already starts from, so
/// they cannot change any output in any format and need not be recorded at all.
///
/// Two of them are only inert because `cmd_diff_index()` calls
/// `git_diff_basic_config()` and never `git_diff_ui_config()`: `allow_external` and
/// the whole prefix family (`diff.noprefix`, `diff.srcPrefix`/`dstPrefix`,
/// `diff.mnemonicPrefix`) therefore start off/default, and turning them off again is
/// a no-op. The rest describe machinery this command has no path to at all.
/// `--no-textconv` left this list when `--textconv` was ported: both now have their
/// own arm in the parse loop and write [`Opts::allow_textconv`].
///
/// Measured against stock git 2.55.0: for each entry, `git diff-index <fmt> <opt>
/// HEAD` is byte-identical to `git diff-index <fmt> HEAD` on stdout, stderr and exit
/// code for every `<fmt>` in `-p`, `--numstat`, `--stat`, `--shortstat`,
/// `--summary`, `--raw`, `--name-status`, with and without `-M`, `-M -C` and
/// `--cached`, on a fixture that carries a binary change, a complete rewrite, an
/// exact and an empty-file rename pair, a submodule gitlink bump, an `add -N` entry
/// and *configured* `diff.<driver>.command` and `diff.<driver>.textconv` drivers —
/// so `--ext-diff` and `--textconv` really had something to switch on.
///
/// Deliberately absent, because the same sweep showed each one *does* change output:
/// `--ita-invisible-in-index` (drops the `add -N` record under `--cached`), which
/// now has its own arm in the parse loop and its own field on [`Opts`]. The
/// rename family — `-M`, `-C`, `-B`, `-l<n>`, `--rename-empty`/`--no-rename-empty` —
/// left this list when `diffcore_rename` was wired in; each now has its own arm.
/// `--diff-merges=<anything but off>` likewise has its own arm, because every mode but
/// `off`/`none` fills an empty output format with the patch.
fn provable_noop_option(a: &str) -> bool {
    matches!(
        a,
        "--default-prefix"
            | "--diff-merges=off"
            | "--ita-visible-in-index"
            | "--no-diff-merges"
            | "--no-ext-diff"
            | "--no-notes"
            // `--expand-tabs[=<n>]`/`--no-expand-tabs` (revision.c:2575-2583) set only
            // `revs->expand_tabs_in_log`, which nothing but `pretty.c`'s commit-message
            // indenter reads (pretty.c:2235, 2281). This command never formats a commit
            // message, so every spelling is inert — measured against stock 2.55.0 for
            // `-p`, `--stat`, `--numstat`, `--summary` and `--raw`, cached and not.
            | "--expand-tabs"
            | "--no-expand-tabs"
            // `--no-follow` clears a flag this command starts with clear.
            | "--no-follow"
    )
}

fn render_only_option(a: &str) -> bool {
    if provable_noop_option(a) {
        return true;
    }
    const EXACT: &[&str] = &[
        "-D",
        "--default-prefix",
        "--full-index",
        "--irreversible-delete",
        "--no-diff-merges",
        "--no-ext-diff",
        // `revision.c`'s `--no-notes` turns off a display that is off by default
        // here, so it cannot change any output this command produces.
        "--no-notes",
        "--no-prefix",
    ];
    // NB: the value-validated options `--color=`, `--word-diff=`, `--ignore-submodules=`,
    // `--submodule=`, `--diff-algorithm=`, `--diff-merges=`, `--skip-to=` and
    // `--rotate-to=` are handled by dedicated arms in the parse loop (they can fail), so
    // they deliberately do *not* appear here.
    const WITH_VALUE: &[&str] = &[
        "--dst-prefix=",
        "--output-indicator-context=",
        "--output-indicator-new=",
        "--output-indicator-old=",
        "--src-prefix=",
    ];
    if EXACT.contains(&a) || WITH_VALUE.iter().any(|p| a.starts_with(*p)) {
        return true;
    }
    false
}

/// `--stat=<width>[,<name-width>[,<count>]]` (`diff_opt_stat()`), parsed leniently:
/// each comma-separated field that is a valid integer updates its slot, anything else
/// is left at its prior (`-1`/`0`) value. git validates these during its option scan;
/// a malformed width there is exit 129, which this module does not reproduce.
fn parse_stat_spec(v: &str, stat: &mut StatWidths) {
    let mut it = v.split(',');
    if let Some(w) = it.next() {
        if let Ok(n) = w.parse() {
            stat.width = n;
        }
    }
    if let Some(n) = it.next() {
        if let Ok(v) = n.parse() {
            stat.name_width = v;
        }
    }
    if let Some(c) = it.next() {
        if let Ok(v) = c.parse() {
            stat.count = v;
        }
    }
}

/// The exact bytes `diff_opt_diff_algorithm()` writes for an unknown `--diff-algorithm`
/// value (`diff.c`, `error()` → exit 129), newline included — the shared text plus the
/// terminator, so the one copy lives in [`super::diff_optval`].
fn diff_algorithm_err() -> Vec<u8> {
    format!("{}\n", super::diff_optval::DIFF_ALGORITHM_ERR).into_bytes()
}

/// The context count of `-U<n>`/`--unified=<n>`: git reads it with `strtol`, so leading
/// digits win and garbage yields the default of 3.
fn parse_context(s: &str) -> u32 {
    let digits: String = s.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(3)
}

/// git parses `--abbrev=<n>` with `strtoul(arg, NULL, 10)`, which never fails: it skips
/// leading whitespace and an optional sign, reads the leading decimal digits, yields `0`
/// when there are none, and wraps a negative value to a huge number. `abbrev_len` then
/// clamps the result into git's `[4, hash-length]` range, so garbage abbreviates to 4 and
/// a negative one prints the full id, exactly as stock git does.
fn git_abbrev(s: &str) -> usize {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let mut negative = false;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        negative = b[i] == b'-';
        i += 1;
    }
    let start = i;
    let mut val: usize = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        val = val.saturating_mul(10).saturating_add(usize::from(b[i] - b'0'));
        i += 1;
    }
    if i == start {
        0
    } else if negative {
        usize::MAX
    } else {
        val
    }
}

/// Short options whose value may be written as a separate argument (`-S fn` as well as
/// `-Sfn`).
fn short_option_takes_value(a: &str) -> bool {
    matches!(a, "-S" | "-G" | "-I" | "-O" | "-U" | "-l")
}

/// Set `slot` to `cand` when `cand` sits earlier in argv than whatever is already held,
/// so a deferred option-value error fires at the position git's single left-to-right
/// parse would hit it first. Options parsed in the main loop arrive in argv order, but
/// `-I`'s regex is compiled after the loop and can still be the earliest error.
fn set_earliest(slot: &mut Option<(usize, u8, Vec<u8>)>, cand: (usize, u8, Vec<u8>)) {
    if slot.as_ref().is_none_or(|(i, _, _)| cand.0 < *i) {
        *slot = Some(cand);
    }
}

thread_local! {
    /// The index [`diff_index_in_memory`] hands the run in place of the one on disk.
    static IN_MEMORY: std::cell::RefCell<Option<std::rc::Rc<gix::index::File>>> =
        const { std::cell::RefCell::new(None) };
}

/// The index a run compares against: the caller's in-memory one when it handed one over,
/// else the index on disk — an empty one when there is no file, as `do_read_index()` reads
/// it with `must_exist == 0` (read-cache.c:2232).
enum RunIndex {
    Disk(gix::worktree::Index),
    InMemory(std::rc::Rc<gix::index::File>),
}

impl std::ops::Deref for RunIndex {
    type Target = gix::index::File;
    fn deref(&self) -> &gix::index::File {
        match self {
            RunIndex::Disk(index) => index,
            RunIndex::InMemory(index) => index,
        }
    }
}

fn run_index(repo: &gix::Repository) -> Result<RunIndex> {
    match IN_MEMORY.with(|slot| slot.borrow().clone()) {
        Some(index) => Ok(RunIndex::InMemory(index)),
        None => Ok(RunIndex::Disk(repo.index_or_empty()?)),
    }
}

/// `run_diff_index()` on `index`, the caller's `the_repository->index`, rather than on the
/// index read back from disk.
///
/// `show_local_changes()` (builtin/checkout.c:721-734) diffs the index `unpack_trees()` just
/// built and `write_locked_index()` wrote, without reading it again: the entries
/// `refresh_index()` and `check_updates()` marked `CE_UPTODATE` are not `lstat()`ed by
/// `get_stat_data()` (diff-lib.c:324), and a present file outside the sparse patterns keeps
/// the bit the sparse loops left it, where a read would have cleared it
/// (`clear_skip_worktree_from_present_files()`, repository.c:467).
pub(crate) fn diff_index_in_memory(args: &[String], index: gix::index::File) -> Result<ExitCode> {
    IN_MEMORY.with(|slot| *slot.borrow_mut() = Some(std::rc::Rc::new(index)));
    let result = diff_index(args);
    IN_MEMORY.with(|slot| slot.borrow_mut().take());
    result
}

pub fn diff_index(args: &[String]) -> Result<ExitCode> {
    // Dispatch passes the subcommand at index 0; tolerate its absence so the entry
    // point behaves the same either way.
    let args = match args.first() {
        Some(first) if first == "diff-index" => &args[1..],
        _ => args,
    };

    // `show_usage_if_asked(argc, argv, diff_cache_usage)` is the first statement
    // of `cmd_diff_index()` (builtin/diff-index.c:29): stdout, exit 0, and only
    // for a lone `-h`. Every later refusal is `usage()`, which is stderr.
    if let Some(code) = super::show_usage_if_asked(args, USAGE) {
        return Ok(code);
    }

    let mut opts = plumbing_opts();
    // Whether a `--ws-error-highlight` flag was seen, so the config default does
    // not overwrite it (git reads the config first and the flag last).
    let mut wseh_explicit = false;
    let mut ih_explicit = false;
    let mut quiet = false;
    /// `o->flags.exit_with_status` as `--exit-code`/`--no-exit-code` left it, before
    /// `diff_setup_done()`'s `flags.quick` block ors its own in.
    let mut exit_code_given = false;
    let mut merge_base = false;
    // `--raw` given explicitly, which is what makes git print the pair listing
    // alongside `--dirstat` instead of only the directories.
    let mut raw_explicit = false;
    // `diff_setup_done()`'s `check_mask` (diff.c:5245): the four output-format bits that
    // may not be combined. They are collected rather than overwritten because git dies
    // when more than one survives — `--name-only`/`--name-status`/`--check` are
    // `OPT_BIT_F`, which only ever sets its bit, while `-s` is `OPT_SET_INT`, which
    // replaces the whole word (hence the reset in that arm).
    let mut check_mask: u8 = 0;
    // `-S`/`-G` share one slot (the last one wins, as in git); `-I` composes with them.
    let mut pickaxe_arg: Option<(u8, Vec<u8>)> = None;
    // `(argv index, pattern)`: the index lets a `-I` that fails to compile fire at exactly
    // its argv position, as git's inline `regcomp` does.
    let mut ignore_arg: Option<(usize, Vec<u8>)> = None;
    let mut pickaxe_regex = false;
    // `-i` / `--regexp-ignore-case`: a revision option, not a diff one — `setup_revisions()`
    // sets `DIFF_PICKAXE_IGNORE_CASE` from it (revision.c:2690-2692).
    let mut pickaxe_icase = false;
    // Positionals given before a `--` separator, paired with their argv index. git's
    // `setup_revisions` resolves each against the object database; the first that
    // resolves is the tree-ish and the rest are extra revisions or pathspecs (see the
    // scan below). The index is kept so a deferred `--submodule=` parse error can fire
    // at exactly its argv position relative to these, as git's single left-to-right
    // pass does.
    let mut positionals: Vec<(usize, String)> = Vec::new();
    let mut paths: Vec<BString> = Vec::new();
    let mut after_dashdash = false;
    // `setup_revisions()`'s `seen_dashdash`, which it establishes in a scan of the
    // whole argument vector *before* it resolves anything:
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
    // So it is not positional: a separator anywhere puts every earlier operand
    // under `REVARG_CANNOT_BE_FILENAME`, which is why `git diff-index nosuch..HEAD --`
    // is `fatal: bad revision …` while the same operand alone may still become a
    // pathspec. It is also the flag [`crate::objname::is_parent_directory_pathspec`]
    // takes, since a bare `..` is the parent directory only while it could be a
    // filename at all.
    let seen_dashdash = args.iter().any(|a| a == "--");
    // The first option git understands but this module does not. Held back rather than
    // raised immediately: git parses the whole command line before it looks at the
    // tree-ish, so a missing or unresolvable revision still has to win, exactly as it
    // does in stock git, and only a run that would otherwise have produced output is
    // refused.
    let mut unsupported: Option<String> = None;
    // The first `--check`/`--binary` rendering asked for, which this module still
    // declines; the patch and stat families are parsed into `opts` and rendered.
    let mut bad_format: Option<String> = None;
    // An accepted-and-ignored option that would reshape the *content* rendering (patch
    // prefixes, diff algorithm, word-diff, forced colour). Harmless for the raw and name
    // listings — the only reason it can be ignored there — but it would make the ported
    // patch/stat bytes diverge from git, so a run that also asks for a content format is
    // refused rather than emitting the wrong bytes. git honours these; this module does
    // not port them, so honesty wins over coverage.
    let mut content_altering: Option<String> = None;
    let mut anchors: Vec<String> = Vec::new();
    // Each `--find-object=<id>` with the argv index it stood at. git resolves the name
    // inside `diff_opt_find_object()`, i.e. during the option scan — but the repository
    // is not open yet at this point in this function, so the pair is kept and resolved
    // as soon as it is, with the index putting the resulting `error()` back at the
    // flag's own position relative to the positionals.
    let mut find_object_args: Vec<(usize, String)> = Vec::new();
    // A `-G`/`-S --pickaxe-regex` pattern that failed to compile. git compiles these in
    // `diffcore_pickaxe`, after the tree-ish is resolved, and dies with
    // `fatal: invalid regex: <msg>` (exit 128); the message tail is whatever
    // [`diff_pickaxe::compile_regex`] reproduces of the platform `regerror()` text.
    let mut bad_regex: Option<Vec<u8>> = None;
    // The first option whose *value* git rejects during its single left-to-right parse,
    // as `(argv index, exit code, exact stderr bytes)`. git validates such values inline
    // with `handle_revision_arg`, so a bad revision appearing *earlier* in argv dies first
    // (exit 128, `ambiguous argument`) while the same bad option appearing earlier wins.
    // Held with its argv index — rather than returned the moment the flag is seen — so the
    // positional scan can fire whichever error git's single pass would hit first. Covers
    // `--submodule=` (129), `--color=` (129), `--word-diff=` (129) and
    // `--ignore-submodules=` (128); `get_or_insert` keeps the earliest since the scan runs
    // left to right.
    let mut deferred: Option<(usize, u8, Vec<u8>)> = None;
    // `revs->combine_merges`, carrying the spelling that set it so the refusal below
    // can name it. `revs->combined_all_paths` rides along for its own fatal.
    let mut combine_merges: Option<String> = None;
    let mut combined_all_paths = false;
    let mut combined_all_paths_error = false;
    /// `revs->merges_need_diff` / `revs->merges_imply_patch`, which
    /// `diff_merges_setup_revs()` turns into `DIFF_FORMAT_PATCH` only when nothing
    /// else has set an output format.
    let mut merges_need_diff = false;

    // git `die()`s on a bad dirstat parameter the moment `parse_dirstat_opt()` parses
    // it (diff.c:5433-5438), inside the same left-to-right `diff_opt_parse()` pass that
    // rejects a bad option value with 129 (e.g. `--color-moved=` in
    // `diff_opt_color_moved()`, diff.c:5585-5603). So the die is deferred with its argv
    // index like those: an earlier bad value or revision still wins, a later one loses.
    macro_rules! dirstat {
        ($at:expr, $params:expr) => {
            if let Some(msg) = apply_dirstat(&mut opts, $params) {
                deferred.get_or_insert(($at, 128, msg));
            }
        };
    }

    // `handle_revision_opt()`'s count-and-age state; only the three fields
    // `builtin/diff-index.c:68-70` tests are read.
    let mut counts = crate::revopt::Counts::default();
    let mut i = 0;
    while i < args.len() {
        let cur = i;
        let a = args[i].as_str();
        i += 1;
        if after_dashdash {
            paths.push(a.into());
            continue;
        }
        // The value checks `diff_opt_parse`'s callbacks run as each option is seen.
        // Deferred like every other one so a bad revision earlier in argv still wins.
        if let Some(line) = super::diff_optval::reject(a) {
            deferred.get_or_insert((cur, 129, format!("{line}\n").into_bytes()));
            continue;
        }
        // `--ws-error-highlight <kind>`, `--color-moved-ws <modes>` and
        // `--word-diff-regex <re>` spell their value as the next argument when it is
        // not glued on with `=`; parse-options consumes it and then runs the very
        // same callback the `=` form uses, so both spellings share one arm.
        if a == "--ws-error-highlight" || diff_color::needs_separate_value(a) {
            let Some(v) = args.get(i).map(String::as_str) else {
                deferred.get_or_insert((
                    cur,
                    129,
                    format!("error: {}\n", diff_color::missing_value(a)).into_bytes(),
                ));
                break;
            };
            i += 1;
            if a == "--ws-error-highlight" {
                match diff_color::parse_ws_error_highlight(v) {
                    Ok(val) => {
                        opts.ws_error_highlight = val;
                        wseh_explicit = true;
                    }
                    Err(accepted) => {
                        deferred.get_or_insert((
                            cur,
                            129,
                            format!(
                                "error: unknown value after ws-error-highlight={}\n",
                                &v[..accepted]
                            )
                            .into_bytes(),
                        ));
                    }
                }
            } else if let Some(Err(msg)) = opts
                .move_word
                .parse_flag(&format!("{a}={v}"), &mut opts.color_when)
            {
                deferred.get_or_insert((cur, 129, format!("{msg}\n").into_bytes()));
            }
            continue;
        }
        // `--color-moved[=<mode>]`, `--color-moved-ws=<modes>`, `--word-diff[=<mode>]`,
        // `--word-diff-regex=<re>` and `--color-words[=<re>]`. A bad argument is a
        // parse-options 129, deferred with its argv index like the other value checks
        // so an earlier bad revision still wins with git's 128.
        if let Some(res) = opts.move_word.parse_flag(a, &mut opts.color_when) {
            if let Err(msg) = res {
                deferred.get_or_insert((cur, 129, format!("{msg}\n").into_bytes()));
            }
            continue;
        }
        match a {
            "--" => after_dashdash = true,
            "--cached" => opts.cached = true,
            // `set_none()` (diff-merges.c:31): clears every merge-diff bit, including
            // an earlier `-c`/`--cc`. On its own it changes nothing, because this
            // command starts with all of them clear.
            "--no-diff-merges" => {
                combine_merges = None;
                merges_need_diff = false;
            }
            "--merge-base" => merge_base = true,
            "-m" => opts.match_missing = true,
            // `revs->diffopt.flags.ita_invisible_in_index`. Not render-only: it
            // decides whether the `add -N` record is in the queue at all.
            "--ita-invisible-in-index" => opts.ita_invisible = true,
            "--ita-visible-in-index" => opts.ita_invisible = false,
            // `diff_opt_textconv()` (diff.c:5338-5348), whose `unset` arm clears the
            // flag and whose set arm raises it. Only the patch reads it:
            // `builtin_diffstat()`, `builtin_checkdiff()` and `diffcore_pickaxe()`
            // fill their buffers with `fill_mmfile()`, never `fill_textconv()`.
            "--ext-diff" => opts.allow_external = true,
            "--no-ext-diff" => opts.allow_external = false,
            "--submodule" => opts.submodule_format = super::diff::SubmoduleFormat::Log,
            "--textconv" => opts.allow_textconv = true,
            "--no-textconv" => opts.allow_textconv = false,
            "--raw" => {
                opts.format = Format::Raw;
                raw_explicit = true;
            }
            "--name-only" => check_mask |= M_NAME,
            "--name-status" => check_mask |= M_NAME_STATUS,
            // `OPT_SET_INT('s', "no-patch", &options->output_format, DIFF_FORMAT_NO_OUTPUT)`
            // (diff.c:6046) assigns rather than or-s, so every format asked for earlier —
            // including the three that share `check_mask` — is discarded here.
            // `OPT_SET_INT` has no `PARSE_OPT_NONEG`, so `--no-no-patch` assigns the
            // option's *unset* value — a zero `output_format`, which
            // `cmd_diff_index()` then defaults back to the raw listing.
            "--no-no-patch" => {
                check_mask = 0;
                opts.check = false;
                opts.patch = false;
                opts.numstat = false;
                opts.diffstat = false;
                opts.shortstat = false;
                opts.summary = false;
                opts.dirstat = None;
                raw_explicit = false;
            }
            "-s" | "--no-patch" => {
                check_mask = M_NO_OUTPUT;
                opts.check = false;
                opts.patch = false;
                opts.numstat = false;
                opts.diffstat = false;
                opts.shortstat = false;
                opts.summary = false;
                opts.dirstat = None;
                raw_explicit = false;
            }
            "-z" => opts.nul = true,
            "--abbrev" => opts.abbrev = Some(None),
            "--no-abbrev" => opts.abbrev = None,
            "-a" | "--text" => opts.text = true,
            "--no-text" => opts.text = false,
            "--check" => {
                opts.check = true;
                check_mask |= M_CHECK;
            }
            // `diff_opt_binary()` (diff.c:5730) runs `enable_patch_output()`, so `--binary`
            // turns the patch format on by itself — `git diff-index --binary <tree>` prints
            // a patch where a bare `git diff-index` prints the raw listing.
            "--binary" => {
                opts.binary = true;
                opts.patch = true;
            }
            // `diff_merges_parse_opts()` (diff-merges.c:119) followed by
            // `diff_merges_setup_revs()` (diff-merges.c:188): every mode but `off`/`none`
            // sets `merges_need_diff`, which fills an empty `output_format` with
            // `DIFF_FORMAT_PATCH`. This command never walks a merge, so that is the whole
            // of the effect — measured against stock 2.55.0, where
            // `diff-index --diff-merges=<m|on|1|first-parent|separate|r|remerge> <tree>`,
            // `--remerge-diff` and `--dd` are each byte-identical to `diff-index -p`.
            // The two combined modes are not: they render `diff --combined` for the paths
            // `show_modified()` combines.
            "--remerge-diff" | "--dd" => {
                combine_merges = None;
                merges_need_diff = true;
            }
            // `-c`/`--cc` are `set_combined()`/`set_dense_combined()` plus
            // `merges_imply_patch` (diff-merges.c:128-133).
            "-c" | "--cc" => {
                combine_merges = Some(a.to_owned());
                merges_need_diff = true;
            }
            "--combined-all-paths" => combined_all_paths = true,
            s if s.starts_with("--diff-merges=") => {
                match &s["--diff-merges=".len()..] {
                    // `set_none()` clears `merges_need_diff` as well, so a later
                    // `--diff-merges=off` undoes an earlier mode's patch format.
                    "off" | "none" => {
                        combine_merges = None;
                        merges_need_diff = false;
                    }
                    "1" | "first-parent" | "separate" | "m" | "on" | "r" | "remerge" => {
                        combine_merges = None;
                        merges_need_diff = true;
                    }
                    "c" | "combined" | "cc" | "dense-combined" => {
                        combine_merges = Some(s.to_owned());
                        merges_need_diff = true;
                    }
                    // `set_diff_merges()`'s `die()` (diff-merges.c:92), which runs inside
                    // the single left-to-right parse like every other option-value error.
                    v => {
                        set_earliest(
                            &mut deferred,
                            (
                                cur,
                                128,
                                format!("fatal: invalid value for '--diff-merges': '{v}'\n")
                                    .into_bytes(),
                            ),
                        );
                    }
                }
            }
            "--no-binary" => opts.binary = false,
            "--exit-code" => exit_code_given = true,
            // `OPT_BOOL(0, "exit-code", &options->flags.exit_with_status)` (diff.c:6256)
            // and `OPT_BOOL(0, "quiet", &options->flags.quick)` (diff.c:6258): both take
            // a `--no-` form, and `--quiet`'s contribution to the exit status comes from
            // `diff_setup_done()` reading `quick`, not from the flag itself.
            "--no-exit-code" => exit_code_given = false,
            "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            "--no-full-index" => opts.full_index = false,
            "-R" => opts.reverse = true,
            "-w" | "--ignore-all-space" => opts.ws = opts.ws.with(Whitespace::IgnoreAll),
            "-b" | "--ignore-space-change" => opts.ws = opts.ws.with(Whitespace::IgnoreChange),
            "--ignore-space-at-eol" => opts.ws = opts.ws.with(Whitespace::IgnoreAtEol),
            "--ignore-cr-at-eol" => opts.ws = opts.ws.with(Whitespace::IgnoreCrAtEol),
            "--ignore-blank-lines" => opts.ignore_blank_lines = true,
            // `diff_opt_no_renames()`: cancels an earlier `-M`/`-C`, which is the
            // only way rename detection is ever on for this plumbing command.
            "--no-renames" => opts.rename.detect_rename = 0,
            "--pickaxe-all" => opts.pickaxe_all = true,
            "--pickaxe-regex" => pickaxe_regex = true,
            "-i" | "--regexp-ignore-case" => pickaxe_icase = true,
            // The grep dialect flags beside it (revision.c:2686-2696) only choose
            // `grep_filter.pattern_type_option`, which a diff never reads.
            "-E" | "--extended-regexp" | "-F" | "--fixed-strings" | "-P" | "--perl-regexp" | "--basic-regexp" => {}
            // `diff_opt_dirstat()`: `--cumulative` and `--dirstat-by-file` are spelled
            // as parameter lists, and every spelling also turns the format on.
            "--dirstat" | "-X" => dirstat!(cur, ""),
            "--cumulative" => dirstat!(cur, "cumulative"),
            "--dirstat-by-file" => {
                dirstat!(cur, "files");
                dirstat!(cur, "");
            }
            "--relative" => opts.relative_name = true,
            "--no-relative" => opts.relative_name = false,
            // `diff_opt_*`: the patch and stat output formats. `--patch-with-raw` also
            // keeps the raw listing, `--patch-with-stat` also prepends the diffstat.
            "-p" | "-u" | "--patch" => opts.patch = true,
            "--patch-with-raw" => {
                opts.patch = true;
                raw_explicit = true;
            }
            "--patch-with-stat" => {
                opts.patch = true;
                opts.diffstat = true;
            }
            "--stat" => opts.diffstat = true,
            "--numstat" => opts.numstat = true,
            "--shortstat" => opts.shortstat = true,
            "--summary" => opts.summary = true,
            "--compact-summary" => {
                opts.diffstat = true;
                opts.compact_summary = true;
            }
            // `diff_opt_compact_summary()`'s `unset` branch (diff.c:5663): it clears
            // `stat_with_summary` and nothing else, so on its own it is inert.
            "--no-compact-summary" => opts.compact_summary = false,
            "-U" | "--unified" => {
                let Some(value) = args.get(i) else {
                    eprint!("{}", USAGE);
                    return Ok(ExitCode::from(129));
                };
                i += 1;
                opts.patch = true;
                opts.ctx = parse_context(value);
            }
            s if s.starts_with("--unified=") => {
                opts.patch = true;
                opts.ctx = parse_context(&s["--unified=".len()..]);
            }
            // `--inter-hunk-context=<n>` is `OPT_UNSIGNED` (diff.c:6144) over
            // `xecfg.interhunkctxlen`. A value that is not a magnitude is parse-options'
            // 129, deferred with its argv index so a bad revision earlier in argv still
            // wins with git's 128.
            s if s.starts_with("--inter-hunk-context=") => {
                match super::diff_files::parse_magnitude(&s["--inter-hunk-context=".len()..]) {
                    Some(n) => opts.inter_hunk_ctx = n as usize,
                    None => {
                        deferred.get_or_insert((
                            cur,
                            129,
                            b"error: option `inter-hunk-context' expects a non-negative \
                              integer value with an optional k/m/g suffix\n"
                                .to_vec(),
                        ));
                    }
                }
            }
            // `--diff-algorithm <value>`: the separated form. git's `OPT_CALLBACK_F`
            // consumes the next argument unconditionally (even one that looks like a
            // revision) and feeds it to `parse_algorithm_value()`; a truly missing value
            // is parse-options' `error: option `diff-algorithm' requires a value`
            // (exit 129). The value is validated exactly as the `--diff-algorithm=` arm
            // below does.
            "--diff-algorithm" => {
                let Some(value) = args.get(i) else {
                    std::io::stderr()
                        .lock()
                        .write_all(b"error: option `diff-algorithm' requires a value\n")?;
                    return Ok(ExitCode::from(129));
                };
                i += 1;
                match super::diff_optval::parse_algorithm_value(value) {
                    Some(alg) => opts.algorithm = Some(alg),
                    // Deferred with its argv index so a bad revision earlier in argv still
                    // wins with git's 128, as git's single left-to-right parse does.
                    None => {
                        deferred.get_or_insert((cur, 129, diff_algorithm_err()));
                    }
                }
            }
            s if s.len() > 2 && s.starts_with("-U") => {
                opts.patch = true;
                opts.ctx = parse_context(&s[2..]);
            }
            s if s.starts_with("--stat=") => {
                parse_stat_spec(&s["--stat=".len()..], &mut opts.stat);
                opts.diffstat = true;
            }
            s if s.starts_with("--stat-width=") => {
                if let Ok(n) = s["--stat-width=".len()..].parse() {
                    opts.stat.width = n;
                }
                opts.diffstat = true;
            }
            s if s.starts_with("--stat-name-width=") => {
                if let Ok(n) = s["--stat-name-width=".len()..].parse() {
                    opts.stat.name_width = n;
                }
                opts.diffstat = true;
            }
            s if s.starts_with("--stat-graph-width=") => {
                if let Ok(n) = s["--stat-graph-width=".len()..].parse() {
                    opts.stat.graph_width = n;
                }
                opts.diffstat = true;
            }
            s if s.starts_with("--stat-count=") => {
                if let Ok(n) = s["--stat-count=".len()..].parse() {
                    opts.stat.count = n;
                }
                opts.diffstat = true;
            }
            // Patch-shaping options this module *does* honour, so they never trip the
            // content-altering refusal below.
            "--full-index" => opts.full_index = true,
            "-D" | "--irreversible-delete" => opts.irreversible_delete = true,
            // `XDF_INDENT_HEURISTIC`: where a hunk that can slide freely finally lands.
            "--indent-heuristic" => {
                opts.indent_heuristic = true;
                ih_explicit = true;
            }
            "--no-indent-heuristic" => {
                opts.indent_heuristic = false;
                ih_explicit = true;
            }
            "--no-prefix" => {
                opts.src_prefix = String::new();
                opts.dst_prefix = String::new();
            }
            "--default-prefix" => {
                opts.src_prefix = "a/".to_owned();
                opts.dst_prefix = "b/".to_owned();
            }
            s if s.starts_with("--src-prefix=") => {
                opts.src_prefix = s["--src-prefix=".len()..].to_owned();
            }
            s if s.starts_with("--dst-prefix=") => {
                opts.dst_prefix = s["--dst-prefix=".len()..].to_owned();
            }
            // `--find-object <id>`, the separated form: `OPT_CALLBACK_F` without
            // `PARSE_OPT_OPTARG`, so parse-options takes the next argument even when it
            // looks like a revision, and a truly missing value is
            // `error: option `find-object' requires a value` (exit 129).
            "--find-object" => {
                let Some(value) = args.get(i) else {
                    std::io::stderr()
                        .lock()
                        .write_all(b"error: option `find-object' requires a value\n")?;
                    return Ok(ExitCode::from(129));
                };
                i += 1;
                find_object_args.push((cur, value.clone()));
            }
            s if s.starts_with("--find-object=") => {
                find_object_args.push((cur, s["--find-object=".len()..].to_owned()));
            }
            // The three `OPT_BIT` aliases for the same `xdl_opts` field
            // `--diff-algorithm=` writes, so the last algorithm flag on the line wins.
            "--minimal" => opts.algorithm = Some(Algorithm::MyersMinimal),
            "--histogram" => opts.algorithm = Some(Algorithm::Histogram),
            "--patience" => {
                opts.algorithm = Some(Algorithm::Patience);
                // `diff_opt_patience()` frees every anchor named before it (diff.c:5845-5853).
                anchors.clear();
            }
            // `diff_opt_anchored()` (diff.c:5544-5556).
            s if s == "--anchored" || s.starts_with("--anchored=") => {
                let value = match s.strip_prefix("--anchored=") {
                    Some(v) => v.to_owned(),
                    None => {
                        let Some(v) = args.get(i) else {
                            eprintln!("error: option `anchored' requires a value");
                            return Ok(ExitCode::from(129));
                        };
                        i += 1;
                        v.clone()
                    }
                };
                opts.algorithm = Some(Algorithm::Patience);
                anchors.push(value);
            }
            // `XDL_EMIT_FUNCCONTEXT` (diff.c:4039-4040).
            "-W" | "--function-context" => opts.func_context = true,
            "--no-function-context" => opts.func_context = false,
            s if s.starts_with("--diff-algorithm=") => {
                // `diff_opt_diff_algorithm()`. All four names render for real here, through
                // the same ported xdiff the other two diff verbs use; an unknown value is
                // `error: option diff-algorithm accepts …` (exit 129), deferred with its
                // argv index so a bad revision earlier in argv still wins first.
                match super::diff_optval::parse_algorithm_value(&s["--diff-algorithm=".len()..]) {
                    Some(alg) => opts.algorithm = Some(alg),
                    None => {
                        deferred.get_or_insert((cur, 129, diff_algorithm_err()));
                    }
                }
            }
            // Rename/copy/break detection, parsed exactly as `diff.c`'s
            // `diff_opt_find_renames`/`diff_opt_find_copies`/`diff_opt_break_rewrites`
            // do and handed to the shared `diffcore_rename` port. A second `-C`
            // (`o->flags.find_copies_harder`) and `--find-copies-harder` are the same
            // knob.
            "-M" | "--find-renames" => {
                opts.rename.rename_score = 0;
                opts.rename.detect_rename = diffcore_rename::DETECT_RENAME;
            }
            "-C" | "--find-copies" => {
                opts.rename.rename_score = 0;
                if opts.rename.detect_rename == diffcore_rename::DETECT_COPY {
                    opts.rename.find_copies_harder = true;
                } else {
                    opts.rename.detect_rename = diffcore_rename::DETECT_COPY;
                }
            }
            "--find-copies-harder" => opts.rename.find_copies_harder = true,
            "--no-find-copies-harder" => opts.rename.find_copies_harder = false,
            "--rename-empty" => opts.rename.rename_empty = true,
            "--no-rename-empty" => opts.rename.rename_empty = false,
            "-B" | "--break-rewrites" => opts.rename.break_opt = 0,
            "-l" => {
                let Some(value) = args.get(i) else {
                    eprintln!("error: {}", diff_color::missing_value(a));
                    return Ok(ExitCode::from(129));
                };
                i += 1;
                match value.parse::<i64>() {
                    Ok(n) => opts.rename.rename_limit = n,
                    Err(_) => {
                        set_earliest(
                            &mut deferred,
                            (cur, 129, b"error: option `l' expects a numerical value\n".to_vec()),
                        );
                    }
                }
            }
            "-S" | "-G" | "-I" => {
                // parse-options' own message for a short option declared with a
                // required argument and given none — not this command's usage block,
                // which it prints for an operand-count problem instead.
                let Some(value) = args.get(i) else {
                    eprintln!("error: {}", diff_color::missing_value(a));
                    return Ok(ExitCode::from(129));
                };
                i += 1;
                if a == "-I" {
                    ignore_arg = Some((cur, value.as_bytes().to_vec()));
                } else {
                    let kind = a.as_bytes()[1];
                    if value.is_empty() {
                        set_earliest(
                            &mut deferred,
                            (cur, 129, format!("{}\n", super::diff_optval::pickaxe_empty(kind)).into_bytes()),
                        );
                    }
                    pickaxe_arg = Some((kind, value.as_bytes().to_vec()));
                }
            }
            s if s.starts_with("--dirstat=") => dirstat!(cur, &s["--dirstat=".len()..]),
            s if s.starts_with("--dirstat-by-file=") => {
                dirstat!(cur, "files");
                dirstat!(cur, &s["--dirstat-by-file=".len()..]);
            }
            // `-X` takes its parameters attached only; a following argument is a
            // positional, which is why `-X 10 HEAD` makes git complain about `10`.
            s if s.len() > 2 && s.starts_with("-X") => dirstat!(cur, &s[2..]),
            s if s.starts_with("--find-renames=") || (s.starts_with("-M") && s.len() > 2) => {
                let raw = s.strip_prefix("--find-renames=").unwrap_or(&s[2..]);
                let (score, rest) = diffcore_rename::parse_rename_score(raw);
                if !rest.is_empty() {
                    set_earliest(
                        &mut deferred,
                        (cur, 129, b"error: invalid argument to find-renames\n".to_vec()),
                    );
                }
                opts.rename.rename_score = score;
                opts.rename.detect_rename = diffcore_rename::DETECT_RENAME;
            }
            s if s.starts_with("--find-copies=") || (s.starts_with("-C") && s.len() > 2) => {
                let raw = s.strip_prefix("--find-copies=").unwrap_or(&s[2..]);
                let (score, rest) = diffcore_rename::parse_rename_score(raw);
                if !rest.is_empty() {
                    set_earliest(
                        &mut deferred,
                        (cur, 129, b"error: invalid argument to find-copies\n".to_vec()),
                    );
                }
                opts.rename.rename_score = score;
                if opts.rename.detect_rename == diffcore_rename::DETECT_COPY {
                    opts.rename.find_copies_harder = true;
                } else {
                    opts.rename.detect_rename = diffcore_rename::DETECT_COPY;
                }
            }
            s if s.starts_with("--break-rewrites=") || (s.starts_with("-B") && s.len() > 2) => {
                let raw = s.strip_prefix("--break-rewrites=").unwrap_or(&s[2..]);
                match diffcore_rename::parse_break_opt(raw) {
                    Ok(v) => opts.rename.break_opt = v,
                    Err(()) => {
                        set_earliest(
                            &mut deferred,
                            (cur, 129, b"error: break-rewrites expects <n>/<m> form\n".to_vec()),
                        );
                    }
                }
            }
            s if s.len() > 2 && s.starts_with("-l") => match s[2..].parse::<i64>() {
                Ok(n) => opts.rename.rename_limit = n,
                Err(_) => {
                    set_earliest(
                        &mut deferred,
                        (cur, 129, b"error: option `l' expects a numerical value\n".to_vec()),
                    );
                }
            },
            s if s.starts_with("--relative=") => {
                opts.relative_name = true;
                opts.relative_arg = Some(BString::from(&s["--relative=".len()..]));
            }
            // `--expand-tabs=<n>` is validated by `strtol_i` at option-parse time
            // (revision.c:2579-2583) and dies before any revision is resolved; the
            // value itself is inert here, see `provable_noop_option`.
            s if s.starts_with("--expand-tabs=") => {
                let v = &s["--expand-tabs=".len()..];
                if super::diff_tree::parse_nonneg_int(v).is_none() {
                    set_earliest(
                        &mut deferred,
                        (
                            cur,
                            128,
                            format!("fatal: '{v}': not a non-negative integer\n").into_bytes(),
                        ),
                    );
                }
            }
            s if s.starts_with("--line-prefix=") => {
                opts.line_prefix = s.as_bytes()["--line-prefix=".len()..].to_vec();
            }
            s if s.starts_with("--ignore-matching-lines=") => {
                ignore_arg = Some((cur, s.as_bytes()["--ignore-matching-lines=".len()..].to_vec()));
            }
            s if s.starts_with("--diff-filter=") => {
                // `diff_opt_diff_filter()` rejects an unknown letter inline during the
                // single left-to-right parse: `error: unknown change class '<c>' in
                // <arg>` (exit 129). Deferred with its argv index so a bad revision or
                // option-value error earlier in argv still wins first, as it does in git.
                let val = &s["--diff-filter=".len()..];
                if let Err(bad) = opts.filter.accumulate(val) {
                    set_earliest(
                        &mut deferred,
                        (
                            cur,
                            129,
                            format!("error: unknown change class '{bad}' in {s}\n").into_bytes(),
                        ),
                    );
                }
            }
            s if s.starts_with("--abbrev=") => {
                // git parses this with `strtoul`, which never fails; `abbrev_len`
                // clamps the result into `[4, hash-length]` afterwards.
                opts.abbrev = Some(Some(git_abbrev(&s["--abbrev=".len()..])));
            }
            s if s.starts_with("--submodule=") => {
                // `parse_submodule_params()`: only these three spellings are valid, and
                // git rejects anything else (exit 129). The error is deferred with its
                // argv index rather than raised now, so a bad revision earlier in argv
                // still wins with git's 128, matching git's single left-to-right parse.
                let val = &s["--submodule=".len()..];
                if let Some(format) = super::diff::parse_submodule_params(val) {
                    opts.submodule_format = format;
                } else {
                    deferred.get_or_insert((
                        cur,
                        129,
                        format!("error: failed to parse --submodule option parameter: '{val}'\n").into_bytes(),
                    ));
                }
            }
            // `OPT_COLOR_FLAG` → `git_config_colorbool`: `--color=<when>` accepts only
            // `always`, `auto` or `never` (case-insensitively); anything else, empty
            // included, is exit 129, deferred with its argv index so a bad revision
            // earlier in argv still wins with git's 128.
            "--color" => opts.color_when = Some(diff_color::ColorWhen::Always),
            "--no-color" => opts.color_when = Some(diff_color::ColorWhen::Never),
            s if s.starts_with("--color=") => {
                match diff_color::parse_color_when(&s["--color=".len()..]) {
                    Some(w) => opts.color_when = Some(w),
                    None => {
                        deferred.get_or_insert((
                            cur,
                            129,
                            b"error: option `color' expects \"always\", \"auto\", or \"never\"\n".to_vec(),
                        ));
                    }
                }
            }
            // `--ws-error-highlight=<kind>` / `--ws-error-highlight <kind>`: which
            // sides get whitespace-error markup.
            s if s.starts_with("--ws-error-highlight=") => {
                let val = &s["--ws-error-highlight=".len()..];
                match diff_color::parse_ws_error_highlight(val) {
                    Ok(v) => {
                        opts.ws_error_highlight = v;
                        wseh_explicit = true;
                    }
                    Err(accepted) => {
                        deferred.get_or_insert((
                            cur,
                            129,
                            format!("error: unknown value after ws-error-highlight={}\n", &val[..accepted])
                                .into_bytes(),
                        ));
                    }
                }
            }
            "--ignore-submodules" => opts.ignore_submodules = Some(gix::submodule::config::Ignore::All),
            s if s.starts_with("--ignore-submodules=") => {
                // `parse_ignore_submodules_arg`: `--ignore-submodules=<value>` accepts only
                // `none`, `untracked`, `dirty` or `all` (case-sensitively); anything else,
                // empty included, is `fatal: bad --ignore-submodules argument: <value>`
                // (exit 128). Bare `--ignore-submodules` is accepted above.
                let val = &s["--ignore-submodules=".len()..];
                if !matches!(val, "none" | "untracked" | "dirty" | "all") {
                    deferred.get_or_insert((
                        cur,
                        128,
                        format!("fatal: bad --ignore-submodules argument: {val}\n").into_bytes(),
                    ));
                } else {
                    opts.ignore_submodules = gix::submodule::config::Ignore::try_from(val.as_bytes().as_bstr()).ok();
                }
            }
            s if s.starts_with("--skip-to=") => {
                opts.skip_or_rotate = Some((true, s["--skip-to=".len()..].into()));
            }
            s if s.starts_with("--rotate-to=") => {
                opts.skip_or_rotate = Some((false, s["--rotate-to=".len()..].into()));
            }
            s if s.len() > 2 && s.starts_with("-I") => {
                ignore_arg = Some((cur, s.as_bytes()[2..].to_vec()));
            }
            s if s.len() > 2 && (s.starts_with("-S") || s.starts_with("-G")) => {
                pickaxe_arg = Some((s.as_bytes()[1], s.as_bytes()[2..].to_vec()));
            }
            // `handle_revision_opt()`'s count-and-age arm, which
            // `setup_revisions()` reaches for every word this table does not
            // claim (builtin/diff-index.c:46). `diff-index` parses them and then
            // refuses the run — see the `pending != 1` gate below, which is
            // git's `rev.max_count != -1 || rev.min_age != -1 || rev.max_age != -1`
            // (builtin/diff-index.c:68-70). `--skip`, `--no-walk` and
            // `--first-parent` are not in that test, so they are accepted and inert.
            s if s.starts_with('-') && crate::revopt::parse(args, cur).is_some() => {
                match counts.parse(args, cur) {
                    Some(Ok(hit)) => {
                        i = cur + hit.consumed;
                    }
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
            s => {
                if render_only_option(s) {
                    // Ignored for the raw/name listings (their bytes are identical with
                    // and without it); recorded so a content format refuses rather than
                    // rendering the wrong bytes — unless the option cannot change any
                    // format, in which case there is nothing to refuse.
                    if !provable_noop_option(s) {
                        content_altering.get_or_insert_with(|| s.to_owned());
                    }
                } else if s.starts_with('-') && s.len() > 1 {
                    if short_option_takes_value(s) {
                        i += 1;
                    }
                    unsupported.get_or_insert_with(|| s.to_owned());
                } else {
                    positionals.push((cur, s.to_owned()));
                }
            }
        }
    }
    // Every option that carries `DIFF_FORMAT_NO_OUTPUT` in its `OPT_BITOP` clear mask
    // (diff.c:6043-6091) — and `enable_patch_output()` behind `-U` and `--binary` —
    // cancels an earlier `-s`. Because that `-s` arm already reset each of these, one of
    // them still being set here is exactly "a positive format was asked for afterwards".
    if opts.patch
        || opts.numstat
        || opts.diffstat
        || opts.shortstat
        || opts.summary
        || opts.dirstat.is_some()
        || raw_explicit
    {
        check_mask &= !M_NO_OUTPUT;
    }
    // `diff_merges_setup_revs()` (diff-merges.c:188): the merge-diff knob fills an
    // *empty* `output_format` with the patch, which is why `--diff-merges=combined
    // --raw` prints the raw listing and `--diff-merges=combined --diff-merges=off`
    // prints it too. `cmd_diff_index()`'s own raw default (builtin/diff-index.c:58)
    // runs after this, so "empty" here means no format flag at all.
    if merges_need_diff
        && !opts.patch
        && !opts.numstat
        && !opts.diffstat
        && !opts.shortstat
        && !opts.summary
        && opts.dirstat.is_none()
        && !raw_explicit
        && check_mask == 0
    {
        opts.patch = true;
    }
    // `diff_merges_setup_revs()` (diff-merges.c:184): `--combined-all-paths` without a
    // combined mode is fatal.
    if combined_all_paths && combine_merges.is_none() {
        combined_all_paths_error = true;
    }
    // `show_modified()` (diff-lib.c:408) takes the combined path only when the
    // worktree is being read: `revs->combine_merges && !cached`. Under `--cached` a
    // combined mode therefore does nothing but turn the patch format on, which the
    // arms above already did. Without it, a pair whose three sides disagree becomes
    // a two-parent `diff --combined`/`diff --cc` — parent 0 the index entry, parent 1
    // the tree entry, result the worktree file — printed while the walk runs. The
    // value is `rev->dense_combined_merges`.
    let walk_combine: Option<bool> = combine_merges
        .as_deref()
        .filter(|_| !opts.cached)
        .map(|flag| matches!(flag, "--cc" | "--diff-merges=cc" | "--diff-merges=dense-combined"));
    // `diff_setup_done()` (diff.c:5288): `--find-copies-harder` turns copy detection on
    // by itself, so a lone `--find-copies-harder` still runs the rename pass.
    if opts.rename.find_copies_harder {
        opts.rename.detect_rename = diffcore_rename::DETECT_COPY;
    }
    opts.exit_code = exit_code_given;
    if quiet {
        opts.exit_code = true;
        opts.quick = true;
        check_mask = M_NO_OUTPUT;
        // `diff_setup_done()` (diff.c:5348-5353): `flags.quick` reports only the exit
        // status, so git drops rename detection rather than paying for it. This runs
        // after the `find_copies_harder` promotion above, and undoes it.
        opts.rename.detect_rename = 0;
        opts.rename.find_copies_harder = false;
    }
    // `diff_setup_done()` (diff.c:5259): these four output formats are mutually
    // exclusive, and it dies rather than picking one. The `die()` itself runs after
    // `setup_revisions()` has resolved every operand, so it is only recorded here.
    let check_mask_conflict = check_mask.count_ones() > 1;
    opts.format = match check_mask {
        M_NAME => Format::NameOnly,
        M_NAME_STATUS => Format::NameStatus,
        M_CHECK => Format::Check,
        M_NO_OUTPUT => Format::Silent,
        _ => Format::Raw,
    };
    // `DIFF_FORMAT_CHECKDIFF` displaces the raw listing the same way the name formats do.
    if opts.format == Format::Check {
        opts.emit_pairs = false;
    } else {
        opts.check = false;
    }
    // `diff_setup_done()`: `--name-only`, `--name-status`, `--check` and `-s` clear every
    // other output format, so `--dirstat`/`--stat`/`-p` next to one of them are dropped.
    if matches!(
        opts.format,
        Format::NameOnly | Format::NameStatus | Format::Check | Format::Silent
    ) {
        opts.dirstat = None;
        opts.patch = false;
        opts.numstat = false;
        opts.diffstat = false;
        opts.shortstat = false;
        opts.summary = false;
    }
    // `diff_setup_done()` defaults `output_format` to the raw listing only when nothing
    // else was requested. Any positive non-raw format (patch, a stat family, a summary
    // or a dirstat) suppresses it unless `--raw`/`--patch-with-raw` asked for it back —
    // which is why a bare `--dirstat` or `-p` prints no raw records.
    if opts.format == Format::Raw {
        let any_other = opts.patch
            || opts.numstat
            || opts.diffstat
            || opts.shortstat
            || opts.summary
            || opts.dirstat.is_some();
        opts.emit_pairs = raw_explicit || !any_other;
    }
    // `-s`/`--quiet` mean "no output at all", which is exactly what an unrenderable
    // `--check`/`--binary` would have produced here anyway.
    if opts.format == Format::Silent {
        bad_format = None;
    }
    super::diff_pairs::set_anchor_texts(anchors);
    // A content format alongside an accepted-but-unported content-shaping option would
    // render bytes that diverge from git; decline the run rather than emit them. The raw
    // and name listings are unaffected, so those keep ignoring the option.
    let content_format = opts.patch || opts.numstat || opts.diffstat || opts.shortstat || opts.summary;
    if content_format && bad_format.is_none() {
        if let Some(opt) = content_altering.take() {
            bad_format = Some(opt);
        }
    }
    if let Some((kind, pat)) = pickaxe_arg {
        // `-S` is a literal kwset search unless `--pickaxe-regex` promotes it; `-G` is
        // always a regex. A regex that fails to compile is git's
        // `fatal: invalid regex: …` (exit 128), deferred to after the tree-ish just as
        // git compiles it inside `diffcore_pickaxe`.
        match diff_pickaxe::compile_needle(pat, kind == b'G' || pickaxe_regex, pickaxe_icase) {
            Ok(needle) if kind == b'S' => opts.pickaxe = Some(diff_pickaxe::Kind::Occurrences(needle)),
            Ok(needle) => opts.pickaxe = Some(diff_pickaxe::Kind::Grep(needle)),
            Err(msg) => {
                bad_regex.get_or_insert_with(|| format!("fatal: invalid regex: {msg}\n").into_bytes());
            }
        }
    }
    if let Some((idx, pat)) = ignore_arg {
        // `-I` is always a regex (`diff_opt_ignore_regex`), compiled inline; a bad one is
        // `error: invalid regex given to -I: '<pat>'` (exit 129) at its argv position.
        match diff_pickaxe::compile_regex(&pat) {
            Ok(re) => opts.ignore_lines = Some(diff_pickaxe::Needle::Regex(re)),
            Err(_) => {
                let mut msg = b"error: invalid regex given to -I: '".to_vec();
                msg.extend_from_slice(&pat);
                msg.extend_from_slice(b"'\n");
                set_earliest(&mut deferred, (idx, 129, msg));
            }
        }
    }

    let repo = crate::setup::discover()?;
    super::diff_files::init_quote_path(&repo);
    // `diff_setup_done()` (diff.c:5270-5275): `diffopt.prefix` is the cwd prefix
    // `repo_init_revisions()` seeded (with its trailing slash) unless `--relative=<path>`
    // replaced it, and is dropped altogether without `flags.relative_name`.
    if opts.relative_name {
        let prefix = match opts.relative_arg.take() {
            Some(arg) => arg,
            None => repo_prefix(&repo)?,
        };
        opts.relative = (!prefix.is_empty()).then_some(prefix);
    }
    if !wseh_explicit {
        if let Ok(v) = diff_color::ws_error_highlight_default(&repo) {
            opts.ws_error_highlight = v;
        }
    }
    if !ih_explicit {
        opts.indent_heuristic = super::diff_pairs::indent_heuristic_default(&repo);
    }
    // `diff.dirstat` lives in `git_diff_basic_config()` (diff.c:521), which the
    // plumbing runs too, and `repo_diff_setup()` seeds `diff_options` from it before
    // a single flag is read. Rebuild the block in that order: git's defaults, the
    // config, then each `--dirstat=<params>` in the order it appeared.
    if opts.dirstat.is_some() {
        let mut ds = DirStat::default();
        super::diff_files::config_dirstat(&repo, &mut ds);
        for params in &opts.dirstat_params {
            let _ = super::diff_files::parse_dirstat_params(params, &mut ds);
        }
        opts.dirstat = Some(ds);
    }

    // `diff_opt_find_object()` — the shared port in [`crate::objname::find_object`],
    // which is `repo_get_oid()` and so keeps the full-length-hex rule: an id the
    // repository does not have is a valid needle that simply matches nothing, and
    // stock exits 0 with empty output rather than erroring. A name that resolves to
    // nothing at all is the callback's `error()`, filed at the flag's own argv index
    // so a positional standing earlier still dies first.
    if !find_object_args.is_empty() {
        let mut ids = Vec::with_capacity(find_object_args.len());
        for (idx, arg) in &find_object_args {
            match crate::objname::find_object(&repo, arg) {
                Ok(id) => ids.push(id),
                Err(e) => {
                    let (code, bytes) = e.rendered();
                    set_earliest(&mut deferred, (*idx, code, bytes));
                }
            }
        }
        // `DIFF_PICKAXE_KIND_OBJFIND` outranks `-S`/`-G` in `pickaxe_match()`, which
        // tests `o->objfind` before it looks at the needle at all.
        opts.pickaxe = Some(diff_pickaxe::Kind::ObjFind(ids));
    }

    // git's `setup_revisions`: each positional before `--` is tried as a revision.
    // The first that resolves is the tree-ish; a further one that also resolves is
    // an extra revision. Once a positional fails to resolve and is accepted as a
    // path, `pathspec_mode` latches on and every later positional must be a path on
    // disk (`no such path`), while a non-revision that is not a path is the classic
    // `ambiguous argument`. diff-index then insists on exactly one revision — zero
    // or two or more print its usage — mirroring `builtin/diff-index.c`.
    let mut spec: Option<String> = None;
    let mut resolved: Option<ObjectId> = None;
    let mut pending = 0usize;
    let mut pathspec_mode = false;
    for (idx, arg) in &positionals {
        // git parses left to right: an option-value error sitting *before* this positional
        // would already have died at its argv position, so fire that deferred error now
        // rather than resolving a positional git never reached.
        if let Some((err_idx, code, msg)) = &deferred {
            if err_idx < idx {
                std::io::stderr().lock().write_all(msg)?;
                return Ok(ExitCode::from(*code));
            }
        }
        if pathspec_mode {
            if std::fs::symlink_metadata(arg).is_err() {
                eprintln!("fatal: {arg}: no such path in the working tree.");
                return Ok(ExitCode::from(128));
            }
            paths.push(arg.as_str().into());
            continue;
        }
        // `handle_revision_arg_1()` tries `handle_dotdot()` before the single-name
        // path, so a range operand is decided first — by the shared port of
        // `handle_dotdot_1()` in [`crate::objname`], the same one `diff`, `diff-files`
        // and `log` call. Both endpoints go through `get_oid_basic()`, so both can
        // earn its ambiguity warning, and either can raise `dotdot_missing()`'s
        // `fatal: Invalid revision range …`.
        if !crate::objname::is_parent_directory_pathspec(arg, seen_dashdash) {
            crate::objname::warn_dotdot_endpoints(&repo, arg);
            if let Some(fatal) = crate::objname::dotdot_fatal(&repo, arg) {
                eprint!("{fatal}");
                return Ok(ExitCode::from(128));
            }
            // `handle_dotdot_1()` ends in two `add_pending_object_with_path()` calls —
            // one per endpoint — and a symmetric range pends its merge bases on top.
            // So a range git accepts always leaves `revs->pending.nr > 1`, which is
            // `cmd_diff_index()`'s usage error however well the endpoints resolved.
            if matches!(crate::objname::dotdot(&repo, arg), crate::objname::Dotdot::Ok { .. }) {
                pending += 2;
                continue;
            }
        }
        // `if (*arg == '^') { local_flags = UNINTERESTING | BOTTOM; arg++; }` — the
        // mark is a flag, stripped before the name resolves, and invisible to this
        // command: `cmd_diff_index()` reads `revs->pending` and `run_diff_index()`
        // takes the tree from it regardless of the flag bits, so `^HEAD` diffs the
        // same tree `HEAD` does.
        let (bare, uninteresting) = crate::objname::uninteresting_mark(arg);
        if let Some(id) = crate::objname::resolve(&repo, bare) {
            // `get_reference()`'s `die("bad object %s", name)`: a full-length hex
            // resolves without the object database being asked (see
            // [`crate::objname`]), so the name is good and the object is missing —
            // which `setup_revisions()` reports before the operand count is looked at.
            // The name it prints is the one *after* the mark, which is where the
            // pointer stands by then.
            if repo.find_object(id).is_err() {
                eprintln!("fatal: bad object {bare}");
                return Ok(ExitCode::from(128));
            }
            pending += 1;
            if spec.is_none() {
                spec = Some(bare.to_owned());
                resolved = Some(id);
            }
        } else if uninteresting || seen_dashdash {
            // `if (seen_dashdash || *arg == '^') die(_("bad revision '%s'"), arg);` —
            // neither shape reaches the pathspec fallback, and both are named with the
            // operand as written (mark included) because `setup_revisions()` still
            // holds the original `argv[i]`. `seen_dashdash` was decided by the
            // whole-vector scan above, so it applies to operands standing *before* the
            // separator too.
            eprint!(
                "{}",
                super::log::bad_revision_message_in_gated(&repo, arg, seen_dashdash)
            );
            return Ok(ExitCode::from(128));
        } else if std::fs::symlink_metadata(arg).is_err() {
            eprintln!(
                "fatal: ambiguous argument '{arg}': unknown revision or path not in the working tree.\n\
                 Use '--' to separate paths from revisions, like this:\n\
                 'git <command> [<revision>...] -- [<file>...]'"
            );
            return Ok(ExitCode::from(128));
        } else {
            pathspec_mode = true;
            paths.push(arg.as_str().into());
            // `for (j = i; j < argc; j++) verify_filename(revs->prefix, argv[j], j == i);`:
            // from the first path on, every remaining word is a path and is never parsed as
            // an option, so a dash-word is `option '<w>' must come before non-option
            // arguments` (setup.c) ahead of anything those words would have set.
            for rest in &args[idx + 1..] {
                if let Some(message) = crate::setup::verify_filename(rest, false) {
                    eprintln!("fatal: {message}");
                    return Ok(ExitCode::from(128));
                }
            }
            paths.extend(args[idx + 1..].iter().map(|rest| BString::from(rest.as_str())));
            break;
        }
    }
    // An option-value error after every positional (or with no positional that failed
    // first) is git's next parse error, ahead of the "exactly one revision" usage check.
    if let Some((_, code, msg)) = &deferred {
        std::io::stderr().lock().write_all(msg)?;
        return Ok(ExitCode::from(*code));
    }
    // `parse_pathspec()`, which `setup_revisions()` runs on the collected list
    // before it returns — so it lands ahead of `diff_setup_done()`'s pickaxe
    // `die()`s and ahead of `cmd_diff_index()`'s operand-count usage error, and
    // behind the bad-revision die and any rejected option value (all measured
    // against stock 2.55.0). The rule itself is [`crate::pathspec`]'s, the same
    // port `diff` calls; without it a `..` element reached gitoxide's status
    // iterator and produced its `Could not obtain the repository prefix` at
    // exit 1 instead of git's `fatal: ..: '..' is outside repository at '<wt>'`.
    if let Some(msg) = crate::pathspec::parse_pathspec_fatal(&repo, &paths) {
        eprintln!("fatal: {msg}");
        return Ok(ExitCode::from(128));
    }
    // `diff_setup_done()`'s first `HAS_MULTI_BITS` (diff.c:5259), which stands ahead of
    // the pickaxe one below and behind the bad-revision die — measured against 2.55.0,
    // where `diff-index -s --name-only nosuchrev` reports the bad revision and
    // `diff-index -s --name-only --bogus HEAD~1` reports this conflict.
    if check_mask_conflict {
        eprintln!("{CHECK_MASK_CONFLICT}");
        return Ok(ExitCode::from(128));
    }
    // `diff_setup_done()`'s pickaxe check: a `die()` after the revisions are
    // resolved, and — measured against 2.55.0 — ahead of the operand-count usage
    // error, so a `diff-index -Gx -Sx` with no tree-ish reports the conflict.
    if super::diff_optval::pickaxe_conflict(args) {
        eprintln!("{}", super::diff_optval::PICKAXE_CONFLICT);
        return Ok(ExitCode::from(128));
    }
    // The next `HAS_MULTI_BITS` in the same `diff_setup_done()` run.
    if opts.pickaxe_all && !find_object_args.is_empty() {
        eprintln!("{}", super::diff_optval::PICKAXE_ALL_OBJFIND_CONFLICT);
        return Ok(ExitCode::from(128));
    }
    // ```c
    // if (rev.pending.nr != 1 ||
    //     rev.max_count != -1 || rev.min_age != -1 || rev.max_age != -1)
    //         usage(diff_cache_usage);
    // ```
    //
    // (builtin/diff-index.c:68-70.) A count or an age that survived parsing is
    // as fatal to this command as a second tree-ish, and reports the same block.
    if pending != 1
        || counts.max_count.is_some()
        || counts.min_age.is_some()
        || counts.max_age.is_some()
    {
        eprint!("{}", USAGE);
        return Ok(ExitCode::from(129));
    }
    let spec = spec.expect("pending == 1 guarantees a resolved tree-ish");
    let resolved = resolved.expect("pending == 1 guarantees a resolved tree-ish");

    let base = if merge_base {
        let head = match repo.head_id() {
            Ok(id) => id.detach(),
            Err(_) => {
                eprintln!("fatal: no merge base found");
                return Ok(ExitCode::from(128));
            }
        };
        match repo.merge_base(head, resolved) {
            Ok(id) => id.detach(),
            Err(_) => {
                if !object_is_commit(&repo, &resolved) {
                    eprintln!("error: object {resolved} is a tree, not a commit");
                }
                eprintln!("fatal: no merge base found");
                return Ok(ExitCode::from(128));
            }
        }
    } else {
        resolved
    };

    // `run_diff_index()`'s only failure, through `diff_cache()` (`diff-lib.c`):
    //
    // ```c
    // tree = repo_parse_tree_indirect(the_repository, tree_oid);
    // if (!tree)
    //         return error("bad tree object %s",
    //                      tree_name ? tree_name : oid_to_hex(tree_oid));
    // ```
    //
    // ```c
    // if (diff_cache(revs, &oid, name, cached))
    //         exit(128);
    // ```
    //
    // `error()`, so the line carries `error:` and not `fatal:`, and the status is
    // `exit(128)` from the caller rather than `die()`'s. The operand is not
    // re-diagnosed as a revision: it resolved perfectly well, it just does not
    // peel to a tree, which is what `git diff-index <blob-id>` runs into.
    //
    // `tree_name` is `run_diff_index()`'s `name`, and the two branches above pick
    // it: with `--merge-base` it is `oid_to_hex_r(merge_base_hex, &oid)`, the
    // computed base in hex; otherwise `ent->name`, the pending operand — already
    // past any `^`, since `handle_revision_arg_1()` advances the pointer before
    // the object is pended.
    let tree_id = match repo
        .find_object(base)
        .map_err(anyhow::Error::from)
        .and_then(|o| Ok(o.peel_to_tree()?.id))
    {
        Ok(id) => id,
        Err(_) => {
            let name = if merge_base { base.to_string() } else { spec.clone() };
            eprintln!("error: bad tree object {name}");
            return Ok(ExitCode::from(128));
        }
    };

    if let Some(flag) = unsupported {
        bail!("unsupported flag {flag:?}");
    }
    if let Some(msg) = &bad_regex {
        std::io::stderr().lock().write_all(msg)?;
        return Ok(ExitCode::from(128));
    }
    // `diff_merges_setup_revs()` (diff-merges.c:184) runs at the tail of
    // `setup_revisions()`, so every operand has already been resolved when it dies.
    if combined_all_paths_error {
        eprintln!("fatal: --combined-all-paths makes no sense without -c or --cc");
        return Ok(ExitCode::from(128));
    }

    // git resolves the tree-ish before it notices there is no worktree, so a bare repo
    // reaches this `fatal` (exit 128) rather than the earlier usage error.
    if !opts.cached && repo.workdir().is_none() {
        return Err(crate::fatal::need_work_tree());
    }

    // `diff_cache()` hands the tree to `unpack_trees()` with `preserve_ignored`
    // at 0 (diff-lib.c:572-588), so `setup_standard_excludes()` dies on an
    // unusable `core.excludesFile` before a pair is queued, `--cached` or not
    // (unpack-trees.c:1922-1926).
    if let Some(code) = super::merge::unpack_trees_excludes_die(&repo) {
        return Ok(code);
    }

    // Magic (`:(…)`) and glob (`* ? [`) pathspecs go through gitoxide's pathspec engine,
    // git's own algorithm, which applies the cwd prefix, `:(top)`, `:(icase)`, `:(glob)`
    // and `:(exclude)` exactly as git does. Purely literal paths and directory prefixes
    // stay on the proven fast path below so their well-exercised behaviour is untouched.
    let needs_gix = paths
        .iter()
        .any(|p| p.first() == Some(&b':') || p.iter().any(|&b| matches!(b, b'*' | b'?' | b'[')));

    // `o->flags.check_failed`, set by the `--check` walk below.
    let mut check_failed = false;
    // `oneway_diff()` tests the `--relative` prefix and `ce_path_match()` before
    // `do_oneway_diff()` looks at a path (diff-lib.c:540-547), so a path either one
    // turns away is never stat'ed, never hands a gitlink to `is_submodule_modified()`
    // and never stops a `--quiet` walk.
    let ps_index = match needs_gix && !paths.is_empty() {
        true => Some(run_index(&repo)?),
        false => None,
    };
    let mut ps = match &ps_index {
        Some(index) => Some(repo.pathspec(
            false,
            &paths,
            false,
            index,
            gix::worktree::stack::state::attributes::Source::IdMapping,
        )?),
        None => None,
    };
    // Pathspecs are cwd-relative in git while output paths are root-relative, so
    // lift every pattern into repository-root space before matching.
    let lifted: Vec<BString> = match paths.is_empty() || needs_gix {
        true => Vec::new(),
        false => {
            let prefix = repo_prefix(&repo)?;
            // `prefix_path_gently()` joins each element to the prefix and normalises the
            // result (setup.c:117-147), so `.`, `./c` and `../a` from `sub/` are `sub`,
            // `sub/c` and `a`; `parse_pathspec_fatal()` above has already died on one
            // that climbs out of the work tree.
            paths
                .iter()
                .map(|p| {
                    let mut full = prefix.clone();
                    full.extend_from_slice(p);
                    crate::pathspec::normalize_path(full.as_bstr()).unwrap_or(full)
                })
                .collect()
        }
    };
    let relative = opts.relative.clone();
    let mut selected = |path: &BString| {
        let in_pathspec = match &mut ps {
            _ if paths.is_empty() => true,
            Some(ps) => ps.is_included(path.as_bstr(), Some(false)),
            // An element that normalises to the empty string (`.` at the top, `..` from
            // one level down) is the whole tree, as an empty `match` is in
            // `match_pathspec_item()` (dir.c:441-442).
            None => lifted.iter().any(|p| p.is_empty() || path_matches(path, p)),
        };
        in_pathspec && relative.as_ref().is_none_or(|rel| path.starts_with(rel))
    };
    let (mut deltas, racy_paths) = collect(&repo, &tree_id, &opts, &mut selected)?;
    // A racily clean entry inside the pathspec was read back by `ce_modified_check_fs()` while
    // the queue was built, and the first attribute lookup of that read is
    // `compute_default_attr_source()`'s `die(_("bad --attr-source or GIT_ATTR_SOURCE"))`;
    // past it `index_fd()` asks for `core.bigFileThreshold` unless a required filter driver
    // streams the path (object-file.c:952-957).
    let mut refusal = (!racy_paths.is_empty()).then(|| super::read_tree::HashRefusal::new(&repo)).flatten();
    for path in &racy_paths {
        let refused = refusal.as_ref().and_then(|r| r.attr_source()).map(str::to_owned).or_else(|| {
            crate::unpack_sparse::convert_attrs(
                &repo,
                path.as_bstr(),
                crate::unpack_sparse::Istate::Current,
                crate::unpack_sparse::Direction::Checkin,
            );
            refusal.as_mut().and_then(|r| r.at(&repo, path.as_bstr()))
        });
        if let Some(message) = refused {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
    }
    // The `strncmp(path, prefix, prefix_length)` tests in `diff_queue_addremove()`,
    // `diff_queue_change()`, `diff_unmerge()` and (2.56) `oneway_diff()` (diff.c:7609-7610,
    // :7654-7655, :7727-7728; diff-lib.c:541-544): a plain byte prefix, not a
    // directory match, and unmerged entries outside it are dropped like the rest.
    if let Some(rel) = &opts.relative {
        deltas.retain(|d| d.path.starts_with(rel));
    }
    // git emits index order, which is a plain byte-wise sort of the paths.
    deltas.sort_by(|a, b| a.path.cmp(&b.path));

    // git's `diffcore_std`: content comparison first (which also fills in the object id
    // it had to compute), then the pickaxe, then `--diff-filter`. Every content-reading
    // output format (patch, the stat family, `--summary`) participates: git runs each
    // pair through the patch machinery, drops the ones whose content turns out identical
    // (the stat-dirty-but-unchanged files), and hands the survivors the destination id it
    // hashed on the way, exactly as the whitespace family and pickaxe do.
    let content_output = (opts.patch
        || opts.numstat
        || opts.diffstat
        || opts.shortstat
        || opts.summary
        // `builtin_checkdiff()` reads both sides too.
        || opts.format == Format::Check)
        && opts.format != Format::Silent;
    // `--summary` and a `--dirstat` that does not count lines look at no content, so
    // `found_changes` stays clear (diff.c:7199-7240).
    let only_sums = opts.format == Format::Raw
        && !opts.emit_pairs
        && !(opts.patch || opts.numstat || opts.diffstat || opts.shortstat)
        && !opts.dirstat.as_ref().is_some_and(|ds| ds.by_line);
    let content_driven = opts.ws != Whitespace::Keep
        || opts.ignore_lines.is_some()
        || opts.pickaxe.is_some()
        || content_output
        || bad_format.is_some();
    // `show_modified()`'s combined arm (diff-lib.c:408-424): inside the tree walk —
    // after the pathspec and the `--relative` prefix test, ahead of `-R`, diffcore and
    // every format — a path the tree and the index both hold, whose file
    // `get_stat_data()` could read, and whose `get_stat_data()` id or index id differs
    // from the tree's, is taken out of the queue and printed on the spot. A deletion,
    // an addition and a pair whose ids all agree (a mode or dirty-submodule change)
    // stay `diff_change()` pairs.
    let mut walk_combined: Vec<super::diff::CombinedPath> = Vec::new();
    if walk_combine.is_some() {
        let index = run_index(&repo)?;
        let mut kept: Vec<Delta> = Vec::with_capacity(deltas.len());
        for d in deltas.drain(..) {
            let candidate = d.src_mode != 0 && d.dst_mode != 0 && d.src_id != d.dst_id;
            let cp = match candidate {
                true => super::diff::diff_index_combined_path(
                    &repo,
                    &index,
                    &d.path,
                    (d.src_mode, d.src_id),
                    (d.dst_mode, d.dst_id),
                    d.unmerged,
                )?,
                false => None,
            };
            match cp {
                Some(cp) => walk_combined.push(cp),
                None => kept.push(d),
            }
        }
        deltas = kept;
    }

    // `diff_queue_change()` (diff.c:7667) swaps the two sides as it queues the pair, so
    // `-R` happens before every `diffcore_std()` pass — rename detection included. That
    // is why `diff-index -R -C` finds no copy where `diff-index -C` does: reversed, the
    // copy's destination is a deletion and `diffcore_rename()` only matches destinations.
    if opts.reverse {
        for d in &mut deltas {
            if d.unmerged {
                // `diff_unmerge` builds its pair outside `diff_change`, which is where
                // git applies `-R`, so unmerged records are never swapped.
                continue;
            }
            std::mem::swap(&mut d.src_mode, &mut d.dst_mode);
            std::mem::swap(&mut d.src_id, &mut d.dst_id);
            d.dirty.swap(0, 1);
        }
    }

    // `diffcore_std()` (diff.c:7509-7518): break, rename, merge-broken, then the
    // pickaxe. `diffcore_skip_stat_unmatch` is not in this command's pipeline at all
    // (`skip_stat_unmatch` is `diff.autoRefreshIndex`, a `git_diff_ui_config` key that
    // `cmd_diff_index()` never reads), so the content drop below is not that pass —
    // it stands in for `diff_flush()`'s quiet patch run (diff.c:7210), which happens
    // *after* diffcore and therefore after rename detection.
    if opts.rename.detect_rename != 0 || opts.rename.break_opt != -1 {
        apply_rename_detection(&repo, &mut deltas, &opts)?;
    }
    let ext_drivers = opts
        .allow_external
        .then(|| super::cat_file::Textconv::new(&repo).map(std::cell::RefCell::new))
        .transpose()?;
    // `diff-index` loads `git_diff_basic_config()`, so only the environment names a program.
    let ext = match &ext_drivers {
        Some(drivers) => {
            let ctx = super::diff::ext_context(drivers, super::diff_pairs::external_diff_env().map_err(crate::fatal::die)?);
            ctx.index_read.set(true);
            Some(ctx)
        }
        None => None,
    };
    let ext_naming = super::diff_pairs::IndexNaming {
        base_abbrev: crate::abbrev::configured_abbrev(&repo, repo.object_hash().len_in_hex()),
        full_index: opts.full_index,
        abbrev_explicit: opts.abbrev.flatten(),
    };
    // The pairs only their program calls unchanged: the raw, name and check formats skip them, the
    // others show them.
    let mut unlisted = std::collections::HashSet::new();
    if content_driven || diff_from_contents(&opts) {
        let total = deltas.len();
        // `diff_flush_patch_quietly()` runs for a listing or no output at all
        // (diff.c:7180-7192, :7243-7252); a patch asks the program once, as it prints.
        let probes = (!content_output && !only_sums) || raw_explicit || opts.format == Format::Check;
        let silent = opts.format == Format::Silent;
        let mut external = |d: &Delta| -> Result<Option<bool>> {
            let Some(ctx) = ext.as_ref().filter(|_| !d.unmerged) else { return Ok(None) };
            let pgm = super::diff_pairs::external_for_path(&repo, ctx.drivers, d.src_path().as_bstr(), ctx.env.as_ref())
                .map_err(crate::fatal::die)?;
            let Some(pgm) = pgm else { return Ok(None) };
            if !probes {
                return Ok(Some(true));
            }
            let workdir = repo.workdir();
            let pair = ext_pair(
                d,
                fill_oid_info(&repo, workdir, d.src_mode, d.src_id, d.src_path())?,
                fill_oid_info(&repo, workdir, d.dst_mode, d.dst_id, &d.path)?,
                &opts,
            );
            super::diff_pairs::run_external_diff(&pgm, &repo, ctx, &pair, &ext_naming, total, false)
                .map(|run| Some(run.found_changes))
                .map_err(crate::fatal::die)
        };
        unlisted = apply_content_filter(&repo, &mut deltas, &opts, silent, &mut external)?;
    }
    apply_pickaxe(&repo, &mut deltas, &opts)?;
    // `diffcore_apply_filter()` (diff.c:7283-7321): `match_filter()` reads `p->score`,
    // so a modification `-B` scored answers to `B` rather than to `M`, and `*` keeps
    // or drops the whole queue.
    if opts.filter.given() {
        let classes: Vec<(u8, Option<u32>)> =
            deltas.iter().map(|d| (d.status(), Some(d.score).filter(|&s| s != 0))).collect();
        let mut keep = super::diff_filter::apply(opts.filter, &classes).into_iter();
        deltas.retain(|_| keep.next().unwrap_or(false));
    }

    // git's `diff_flush()` reorders the queued pairs for `--skip-to`/`--rotate-to` before
    // any output format runs: it scans the queue for the first pair whose path matches and
    // `die()`s with exit 128 when none does — but only for a non-empty queue, so an
    // all-clean diff accepts any target. The comparison is against the repository-root
    // path, exactly as it is against `p->two->path`, so the target is used verbatim (never
    // cwd-prefixed). skip drops the pairs before the match; rotate wraps them to the end.
    if let Some((is_skip, target)) = &opts.skip_or_rotate {
        if !deltas.is_empty() {
            match deltas.iter().position(|d| d.path == *target) {
                Some(k) => {
                    if *is_skip {
                        deltas.drain(..k);
                    } else {
                        deltas.rotate_left(k);
                    }
                }
                None => {
                    let mut msg = b"fatal: No such path '".to_vec();
                    msg.extend_from_slice(target.as_slice());
                    msg.extend_from_slice(b"' in the diff\n");
                    std::io::stderr().lock().write_all(&msg)?;
                    return Ok(ExitCode::from(128));
                }
            }
        }
    }

    // Pairs whose external program, asked through its exit status, found no change.
    let mut unchanged = match opts.patch {
        // The patch asks each program again and counts what it says then.
        true => 0,
        false if opts.numstat || opts.diffstat || opts.shortstat => 0,
        false => deltas.iter().filter(|d| unlisted.contains(&d.path)).count(),
    };
    if let Some(flag) = &bad_format {
        // `--check`/`--binary` are still declined rather than approximated. Both are
        // content-driven in git, so an all-clean pair list renders as nothing; only a run
        // that would produce real bytes is refused.
        if !deltas.is_empty() {
            anyhow::bail!("unsupported output format {flag:?}");
        }
    } else if opts.format != Format::Silent {
        // Per-pair blob analysis for the content formats. The stat family and the patch
        // need the two sides' bytes and, for the patch, the rendered hunks; every other
        // format reads only the recorded modes and ids.
        let workdir = repo.workdir().map(Path::to_path_buf);
        let lookups = crate::unpack_sparse::HeldLookups::new(&repo);
        // `--color[=<when>]` / `--no-color` and, with no switch given, the
        // terminal test alone: `git diff-index` loads `git_diff_basic_config`
        // (`builtin/diff-index.c:31`, `/* no "diff" UI options */`), so
        // `color.diff` and `color.ui` cannot turn color on here. The
        // `color.diff.<slot>` palette that same callback does read still applies.
        let colors = diff_color::DiffColors::resolve(
            &repo,
            diff_color::resolve_color_plumbing(opts.color_when),
        );
        let ws_rule = diff_color::whitespace_rule_cfg(&repo);
        let extra = match opts.move_word.resolve(&repo) {
            Ok(e) => e,
            Err(msg) => {
                eprintln!("{msg}");
                return Ok(ExitCode::from(128));
            }
        };
        // `--check` walks the same hunk stream the patch does, so it needs the analysis
        // (and with it the rendered hunks) exactly as `-p` does.
        let want_hunks = opts.patch || opts.format == Format::Check;
        let counts = opts.numstat || opts.diffstat || opts.shortstat;
        let by_line = opts.dirstat.as_ref().is_some_and(|ds| ds.by_line);
        let need_analyses = want_hunks || counts;
        // `run_diff()`, `run_diffstat()` and `run_checkdiff()` start every pair with
        // `diff_fill_oid_info()` (diff.c:5028-5029, :5084-5085, :5109-5110), so the first
        // pair whose worktree file cannot be hashed ends the command there: `--check`
        // and the patch keep what they printed for the pairs ahead of it, the stat
        // family dies before it prints a count.
        let unhashable = match need_analyses || by_line {
            true => {
                let open = workdir
                    .as_deref()
                    .and_then(|root| deltas.iter().enumerate().find_map(|(i, d)| unhashable_side(root, i, d)));
                let flush = match () {
                    () if opts.format == Format::Check => Flush::Check,
                    () if counts || by_line => Flush::Stat,
                    () => Flush::Patch { rewrite: false, text: opts.text, loads: opts.binary, irreversible_delete: opts.irreversible_delete },
                };
                super::diff::Unhashable::or_threshold(open, &repo, deltas.iter().map(|d| threshold_pair(d, &opts, flush)))?
            }
            false => None,
        };
        // `core.bigFileThreshold`, unless the flush loads both sides before
        // `diff_filespec_is_binary()` and so judges the content (diff.c:4283-4293, :4892-4906).
        let limit = match opts.format == Format::Check || opts.binary && !(counts || by_line) {
            true => u64::MAX,
            false => super::cat_file::Textconv::new(&repo)?.big_file_threshold().unwrap_or(u64::MAX),
        };
        let analyzed = unhashable.as_ref().map_or(deltas.len(), |u| u.index);
        let mut halted = unhashable.is_some() && (counts || by_line);
        // `run_diff()`'s split of a type change (diff.c:5031-5049): the patch shows
        // the pair as a deletion of `one` followed by a creation of `two`, each
        // analysed on its own, while every other format keeps the whole pair.
        let mut halves: Vec<Option<[(Delta, IdxAnalysis); 2]>> = Vec::new();
        let analyses: Vec<IdxAnalysis> = if need_analyses {
            // `diff_filespec_load_driver()`: the `diff` attribute — `-diff` is
            // `driver_false`, `diff` is `driver_true`, a value names a driver whose
            // `diff.<name>.binary` decides — resolved once for the whole batch because
            // the attribute stack is what makes the lookup expensive.
            let mut tc = super::cat_file::Textconv::new(&repo).ok();
            let mut attr_binary = |path: &BString| tc.as_mut()?.binary_attr(path.as_ref()).ok().flatten();
            let driver_binary: Vec<[Option<bool>; 2]> = deltas
                .iter()
                .map(|d| {
                    let one = attr_binary(d.src_path());
                    [one, if d.rename.is_some() { attr_binary(&d.path) } else { one }]
                })
                .collect();
            // `userdiff_find_by_path()` for both filespecs of every pair: the funcname
            // pattern `xdiff_set_find_func()` installs, and — under `--textconv` — the
            // per-side `diff.<name>.textconv` programs `builtin_diff()` runs.
            let mut lookup = crate::userdiff::Lookup::new(&repo)?;
            let drivers = resolve_drivers(&mut lookup, &deltas)?;
            let mut analyses: Vec<IdxAnalysis> = Vec::with_capacity(deltas.len());
            for ((d, db), drv) in deltas[..analyzed].iter().zip(&driver_binary).zip(&drivers) {
                analyses.push(analyze_index_delta(
                    &repo,
                    workdir.as_deref(),
                    d,
                    &opts,
                    *db,
                    limit,
                    drv.funcname(),
                    opts.allow_textconv.then(|| drv.textconv()).unwrap_or((None, None)),
                    &mut lookup,
                )?);
                if opts.patch && d.is_type_change() {
                    let [one, two] = d.split_type_change(ObjectId::null(repo.object_hash()));
                    let mut half = |h: Delta| -> Result<(Delta, IdxAnalysis)> {
                        let an = analyze_index_delta(
                            &repo,
                            workdir.as_deref(),
                            &h,
                            &opts,
                            *db,
                            limit,
                            drv.funcname(),
                            opts.allow_textconv.then(|| drv.textconv()).unwrap_or((None, None)),
                            &mut lookup,
                        )?;
                        Ok((h, an))
                    };
                    halves.push(Some([half(one)?, half(two)?]));
                } else {
                    halves.push(None);
                }
            }
            analyses
        } else {
            Vec::new()
        };

        // git's `diff_flush()` order: the raw/name listing, then the stat family, the
        // dirstat and the summary, then a lone separator line and the patch. The raw
        // block carries its own `--line-prefix`; everything below is prefixed in one pass.
        let mut out: Vec<u8> = Vec::new();
        let mut rest: Vec<u8> = Vec::new();
        // The span of `rest` the painter wrote, already carrying `--line-prefix`.
        let mut painted: Vec<(usize, usize)> = Vec::new();
        let mut separator = false;
        // `whitespace_rule()`'s one `static struct attr_check` (ws.c:84-90), which `--check`
        // and the patch share, built by its first lookup; and the `die()` a lookup ended in.
        let mut ws_rules: Option<super::diff::WsRules<'_>> = None;
        let mut ws_died: Option<String> = None;

        // `show_combined_diff()` (combine-diff.c:1284-1296) printed each combined path
        // during the walk, so all of them come ahead of what `diff_flush()` makes of
        // the queue, and none of them sets the separator the patch below waits for.
        if let Some(dense) = walk_combine.filter(|_| !walk_combined.is_empty()) {
            let hexsz = repo.object_hash().len_in_hex();
            let (head, died) = super::diff::diff_index_combined_output(
                &repo,
                &mut walk_combined,
                (
                    opts.format == Format::Raw && opts.emit_pairs,
                    opts.format == Format::NameOnly,
                    opts.format == Format::NameStatus,
                    opts.patch,
                ),
                abbrev_len(&repo, &deltas, &opts, hexsz).unwrap_or(hexsz),
                opts.nul,
                opts.full_index,
                combined_all_paths,
                opts.ctx,
                dense,
                (opts.src_prefix.as_bytes(), opts.dst_prefix.as_bytes()),
                &opts.line_prefix,
                &colors,
                opts.allow_textconv,
                super::diff::CombinedXdl {
                    ws: opts.ws,
                    algorithm: opts.algorithm.unwrap_or(Algorithm::Myers),
                    indent_heuristic: opts.indent_heuristic,
                    blank_lines: opts.ignore_blank_lines,
                },
            )?;
            // `convert_to_git()` died inside the walk: the sections ahead of that
            // path are out, and the queue is never flushed.
            if let Some(die) = died {
                crate::cstdio::write_bytes_io(&head)?;
                return Err(die);
            }
            out.extend_from_slice(&head);
        }

        if opts.emit_pairs {
            let (hidden, listed): (Vec<Delta>, Vec<Delta>) = match unlisted.is_empty() {
                true => (Vec::new(), Vec::new()),
                false => deltas.iter().cloned().partition(|d| unlisted.contains(&d.path)),
            };
            out.extend_from_slice(&render(&repo, if hidden.is_empty() { &deltas } else { &listed }, &opts)?);
            if !deltas.is_empty() {
                separator = true;
            }
        }

        if !deltas.is_empty() {
            // `builtin_checkdiff()`, in `diff_flush()`'s raw/name/checkdiff block —
            // the same walk `diff-files --check` does, over this command's pair list.
            if opts.format == Format::Check {
                // `builtin_checkdiff()` asks both attributes per pair (diff.c:4276-4277).
                let check_rules = ws_rules.get_or_insert_with(|| super::diff::WsRules::new(&repo));
                // `run_checkdiff()` reports the `strip_prefix()`ed name and looks the
                // attributes up by the full one (diff.c:5102-5107).
                let names: Vec<BString> =
                    deltas.iter().map(|d| display_path(&d.path, &opts)).collect();
                // A lookup that dies is `whitespace_rule()`'s `die()` (ws.c:107-109): the
                // pairs ahead of it are checked and printed, and nothing after it is.
                let mut pairs: Vec<super::diff_files::CheckPair<'_>> = Vec::with_capacity(deltas.len());
                for ((d, an), name) in deltas.iter().zip(&analyses).zip(&names) {
                    if unlisted.contains(&d.path) {
                        continue;
                    }
                    // `run_checkdiff()` returns before either lookup for an unmerged pair.
                    let (ws_rule, marker_size) = match d.unmerged {
                        true => (0, super::diff_files::DEFAULT_CONFLICT_MARKER_SIZE),
                        false => match check_rules.rule(d.path.as_bstr()) {
                            Ok(rule) => (rule, check_rules.marker_size(d.path.as_bstr())),
                            Err(msg) => {
                                ws_died = Some(msg);
                                break;
                            }
                        },
                    };
                    pairs.push(super::diff_files::CheckPair {
                        checkable: !d.unmerged && d.new_valid() && !an.binary,
                        path: name,
                        old_data: &an.old_data,
                        new_data: &an.new_data,
                        ws_rule,
                        marker_size,
                        new_is_link: d.new_valid() && d.dst_mode & S_IFMT == 0o120000,
                    });
                }
                check_failed =
                    super::diff_files::render_check(&mut rest, &pairs, &colors);
                halted |= ws_died.is_some();
            }
            if !halted && (opts.numstat || opts.diffstat || opts.shortstat) {
                let stats = compute_diffstat(&deltas, &analyses, &opts);
                if opts.numstat {
                    render_numstat(&mut rest, &stats, &opts);
                }
                if opts.diffstat {
                    diffstat::show_stats(&mut rest, &stat_rows(&stats), &opts.stat, &colors);
                }
                if opts.shortstat {
                    diffstat::show_shortstats(&mut rest, &stat_rows(&stats));
                }
                separator = true;
            }
            if let (Some(ds), false) = (&opts.dirstat, halted) {
                let files = dirstat_damage(&repo, &deltas, &opts, ds)?;
                render_dirstat(&mut rest, files, ds);
            }
            if !halted && opts.summary && !summary_is_empty(&deltas) {
                for d in &deltas {
                    render_summary(&mut rest, d);
                }
                separator = true;
            }
        }

        if !halted && opts.patch && !deltas.is_empty() {
            if separator {
                rest.push(b'\n');
            }
            // The whole patch is assembled uncolored, then re-emitted in one pass
            // through git's `fn_out_consume()` chain with each pair's whitespace
            // state — `diff_flush_patch_all_file_pairs()`'s ordering, which is what
            // lets `--color-moved` and `--word-diff` see every pair at once.
            // The painter prefixes what it writes, placing it itself inside the
            // word diff's records; see [`diff_color::PaintOptions::line_prefix`].
            let paint_opts = diff_color::PaintOptions {
                ws_error_highlight: opts.ws_error_highlight,
                line_prefix: opts.line_prefix.clone(),
                ..Default::default()
            };
            let mut plain: Vec<u8> = Vec::new();
            let mut files: Vec<diff_color::FilePaint> = Vec::new();
            // `fill_metainfo()`'s abbreviation length (diff.c:4915):
            //     int abbrev = o->abbrev ? o->abbrev : DEFAULT_ABBREV;
            //     if (o->flags.full_index) abbrev = hexsz;
            // so `--full-index` wins outright, an explicit `--abbrev=<n>` (already
            // clamped to `[MINIMUM_ABBREV, hexsz]` by the parser) is used verbatim, and
            // every other spelling — no flag, a bare `--abbrev`, `--no-abbrev` — leaves
            // `o->abbrev` at 0 and falls back to `DEFAULT_ABBREV`, which `core.abbrev`
            // sets. `--no-abbrev` widens only the raw listing, never this line.
            let hexsz = repo.object_hash().len_in_hex();
            // `--binary`'s payload is deflated at git's `zlib_compression_level`; read it
            // once rather than per file.
            let zlib_level = super::binary_patch::loose_compression_level(&repo);
            let patch_abbrev = match (opts.full_index, opts.abbrev) {
                (true, _) => hexsz,
                (false, Some(Some(n))) => n.clamp(crate::abbrev::MINIMUM_ABBREV, hexsz),
                (false, _) => crate::abbrev::configured_abbrev(&repo, hexsz),
            };
            let mut words = crate::userdiff::Lookup::new(&repo)?;
            let mut word_res = std::collections::HashMap::new();
            for (i, (d, an)) in deltas.iter().zip(&analyses).enumerate() {
                let whole = [(d, an)];
                // A program from the environment takes the pair whole (diff.c:5031).
                let whole_pair = ext.as_ref().is_some_and(|ctx| ctx.env.is_some());
                let split: Vec<(&Delta, &IdxAnalysis)> = match halves.get(i) {
                    Some(Some(h)) if !whole_pair => h.iter().map(|(d, an)| (d, an)).collect(),
                    _ => whole.to_vec(),
                };
                let mut found = false;
                for (d, an) in split {
                    let pgm = match &ext {
                        Some(ctx) => super::diff_pairs::external_for_path(&repo, ctx.drivers, d.src_path().as_bstr(), ctx.env.as_ref())
                            .map_err(crate::fatal::die)?,
                        None => None,
                    };
                    if let (Some(ctx), Some(pgm)) = (&ext, pgm) {
                        let at = rest.len();
                        rest.extend_from_slice(&diff_color::colorize_patch_ex(
                            &plain,
                            &colors,
                            &paint_opts,
                            &files,
                            diff_color::FilePaint::new(ws_rule),
                            &extra,
                        ));
                        plain.clear();
                        files.clear();
                        let run = match d.unmerged {
                            true => {
                                let name = display_path(&d.path, &opts);
                                super::diff_pairs::run_external_unmerged(&pgm, &repo, ctx, &name, deltas.len())
                            }
                            false => super::diff_pairs::run_external_diff(
                                &pgm,
                                &repo,
                                ctx,
                                &ext_pair(d, an.src_id, an.dst_id, &opts),
                                &ext_naming,
                                deltas.len(),
                                true,
                            )
                            .map_err(crate::fatal::die)?,
                        };
                        rest.extend_from_slice(&run.stdout);
                        painted.push((at, rest.len()));
                        found |= run.found_changes;
                        if let Some(msg) = run.died {
                            ws_died = Some(msg);
                            break;
                        }
                        continue;
                    }
                    found = true;
                    // `builtin_diff()`'s submodule branches (diff.c:3870-3886).
                    if opts.submodule_format != super::diff::SubmoduleFormat::Short
                        && !d.unmerged
                        && (d.src_mode == 0 || d.src_mode & S_IFMT == 0o160000)
                        && (d.dst_mode == 0 || d.dst_mode & S_IFMT == 0o160000)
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
                        plain.clear();
                        files.clear();
                        // The section below paints its own lines but not the line prefix.
                        painted.push((at, rest.len()));
                        let dirty = match d.dirty[1] {
                            true => super::diff_pairs::DIRTY_SUBMODULE_MODIFIED,
                            false => 0,
                        };
                        let path = display_path(&d.path, &opts);
                        if opts.submodule_format == super::diff::SubmoduleFormat::Log {
                            super::diff_pairs::show_submodule_diff_summary(
                                &mut rest,
                                &repo,
                                &path,
                                &an.src_id,
                                &an.dst_id,
                                dirty,
                                patch_abbrev,
                                &colors,
                            );
                        } else {
                            super::diff::submodule_inline_section(
                                &mut rest,
                                &repo,
                                &path,
                                &an.src_id,
                                &an.dst_id,
                                dirty,
                                patch_abbrev,
                                &colors,
                                opts.src_prefix.as_bytes(),
                                opts.dst_prefix.as_bytes(),
                                repo.object_hash(),
                            );
                        }
                        continue;
                    }
                    let before = plain.len();
                    render_patch(&mut plain, d, an, &opts, patch_abbrev, zlib_level);
                    // `builtin_diff()` asks `whitespace_rule(o->repo->index, name_b)` for a
                    // pair it takes into its text arm (diff.c:4009-4013); an unmerged
                    // path, a deletion under `-D` and a binary pair never get there.
                    let text_arm = !d.unmerged
                        && !(opts.irreversible_delete && !d.new_valid())
                        && (!an.binary || opts.text);
                    let rule = match text_arm {
                        true => super::diff::pair_ws_rule(
                            ws_rules.get_or_insert_with(|| super::diff::WsRules::new(&repo)),
                            d.path.as_bstr(),
                            d.new_valid() && d.dst_mode & S_IFMT == 0o120000,
                        ),
                        false => Ok(ws_rule),
                    };
                    // `init_diff_words_data()` follows it there (diff.c:4053-4054).
                    let want_words = text_arm && extra.wants_driver_word_regex();
                    let found = rule.and_then(|rule| {
                        let one = words.for_path(d.src_path().as_bstr())?;
                        let two = words.for_path(d.path.as_bstr())?;
                        super::diff::driver_word_regex(&mut word_res, one.as_deref(), two.as_deref(), want_words)
                            .map(|re| (rule, re))
                    });
                    let (file_ws_rule, word_regex) = match found {
                        Ok(found) => found,
                        Err(msg) => {
                            // The `die()` leaves the pairs before this one out, and of this
                            // one only the header `must_show_header` emitted ahead of the
                            // lookup (diff.c:3999-4004).
                            let must_show_header = !d.old_valid()
                                || !d.new_valid()
                                || d.src_mode != d.dst_mode
                                || d.rename.is_some()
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
                unchanged += usize::from(!found);
                if ws_died.is_some() {
                    break;
                }
            }
            // Under `--color-moved` the patch is held in `o->emitted_symbols` until the
            // last pair (diff.c:7088-7120), so a `die()` on the way leaves none of it.
            if ws_died.is_some()
                && colors.enabled()
                && extra.color_moved.is_some_and(|m| m != diff_color::ColorMoved::No)
            {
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

        // `diff_line_prefix()` precedes every rendered line of the stat/dirstat/summary
        // block (the raw block already emitted its own prefix in `render`, and the
        // painter its own in the patch).
        if !opts.line_prefix.is_empty() {
            rest = super::diff::apply_line_prefix_except(
                rest,
                &opts.line_prefix,
                &painted,
            );
        }
        out.extend_from_slice(&rest);
        lookups.replace(|held| {
            use super::filespec::{FlushPair, Pass};
            let dirstat = opts.dirstat.as_ref().is_some_and(|ds| !ds.by_line && !ds.by_file);
            let passes: Vec<Pass> = [
                (opts.format == Format::Check, Pass::Check),
                (counts || by_line, Pass::Stat),
                (dirstat, Pass::Dirstat),
                (opts.patch, Pass::Patch),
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
            super::filespec::flush_lookups(&repo, true, &pairs, &passes, &held)
        });
        // Through git's stdout buffer, not straight at fd 1: `show_local_changes()`
        // reaches this from inside `checkout`/`switch`, where stock's block sits in
        // the stdio buffer while `Switched to branch …` goes out on stderr. Run as
        // `git diff-index` nothing arms the buffer and this is an unbuffered write
        // as before, `EPIPE` and all.
        crate::cstdio::write_bytes_io(&out)?;
        if let Some(msg) = ws_died {
            return Err(crate::fatal::die(msg));
        }
        if let Some(u) = unhashable {
            return Err(u.die());
        }
    }

    // `diff_result_code()`: bit 0 is `--exit-code` with something to report, bit 1 is
    // `--check` having found a whitespace error or a conflict marker.
    let mut code = 0u8;
    if opts.exit_code && deltas.len() > unchanged && !(only_sums && diff_from_contents(&opts)) {
        code |= 1;
    }
    if check_failed {
        code |= 2;
    }
    Ok(ExitCode::from(code))
}

/// `parse_dirstat_opt()`: fold one parameter list into the accumulated `--dirstat`
/// state, turning the format on. Returns the `die()` text `parse_dirstat_params()`
/// builds when a parameter is bad (exit 128).
fn apply_dirstat(opts: &mut Opts, params: &str) -> Option<Vec<u8>> {
    opts.dirstat_params.push(params.to_owned());
    let ds = opts.dirstat.get_or_insert_with(DirStat::default);
    let errors = super::diff_files::parse_dirstat_params(params, ds);
    if errors.is_empty() {
        return None;
    }
    Some(format!("fatal: Failed to parse --dirstat/-X option parameter:\n{errors}\n").into_bytes())
}

/// `show_dirstat()` and `show_dirstat_by_line()`: the damage each path contributes.
fn dirstat_damage(
    repo: &gix::Repository,
    deltas: &[Delta],
    opts: &Opts,
    ds: &DirStat,
) -> Result<Vec<(BString, u64)>> {
    let workdir = repo.workdir().map(Path::to_path_buf);
    let mut out = Vec::with_capacity(deltas.len());
    let mut conv = super::cat_file::Textconv::new(repo)?;
    for d in deltas {
        if ds.by_line {
            // The by-line variant charges the diffstat's added plus deleted lines, and
            // an unmerged pair never gets counts of its own.
            let damage = if d.unmerged {
                0
            } else {
                let one = side_content(repo, workdir.as_deref(), d, true)?.unwrap_or_default();
                let two = side_content(repo, workdir.as_deref(), d, false)?.unwrap_or_default();
                let settled = |mode: u32, i: usize| mode == 0 || mode & S_IFMT == 0o160000 || d.judged[i];
                if conv.filespec_is_binary(d.src_path().as_bstr(), &one, settled(d.src_mode, 0))?
                    || conv.filespec_is_binary(d.path.as_bstr(), &two, settled(d.dst_mode, 1))?
                {
                    // Binary files count bytes, which git normalises at 64 per "line".
                    ((one.len() + two.len()) as u64).div_ceil(64)
                } else {
                    let (added, deleted) = line_counts(&one, &two, opts);
                    added + deleted
                }
            };
            out.push((d.path.clone(), damage));
            continue;
        }
        // Two recorded, equal ids settle it: the content cannot have changed.
        if !d.src_id.is_null() && !d.dst_id.is_null() && d.src_id == d.dst_id {
            out.push((d.path.clone(), 0));
            continue;
        }
        if ds.by_file {
            out.push((d.path.clone(), 1));
            continue;
        }
        // `side_content` already answers `None` for a side with no mode, which is
        // exactly git's `DIFF_FILE_VALID` test.
        let one = side_content(repo, workdir.as_deref(), d, true)?;
        let two = side_content(repo, workdir.as_deref(), d, false)?;
        // Removed material is the original minus what survived, added is the new
        // material; both are damage done to the preimage.
        let damage = match (&one, &two) {
            (Some(one), Some(two)) => {
                let (copied, added) =
                    count_changes_sides(one, !buffer_is_binary(one), two, !buffer_is_binary(two));
                (one.len() as u64).saturating_sub(copied) + added
            }
            (Some(one), None) => one.len() as u64,
            (None, Some(two)) => two.len() as u64,
            // Neither side exists — nothing to charge, and no entry at all.
            (None, None) => continue,
        };
        // A zero score with a changed id still counts as one unit of damage.
        out.push((d.path.clone(), if damage == 0 { 1 } else { damage }));
    }
    Ok(out)
}

/// git's `buffer_is_binary()`: a NUL byte within the first 8000 bytes.
fn buffer_is_binary(buf: &[u8]) -> bool {
    buf[..buf.len().min(8000)].contains(&0)
}

/// The added and removed line counts a diffstat would report for the two sides.
///
/// `--dirstat=lines` reaches this through `show_dirstat_by_line()`, whose
/// `struct diffstat_t` was filled by `compute_diffstat()` → `diff_flush_stat()` →
/// `builtin_diffstat()` — and that is one of the two sites that pass
/// `xpp.flags = o->xdl_opts` (diff.c:4243), so the selected algorithm reaches the
/// by-line damage counts too.
fn line_counts(one: &[u8], two: &[u8], opts: &Opts) -> (u64, u64) {
    let before = diff_pickaxe::split_lines(one);
    let after = diff_pickaxe::split_lines(two);
    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
    input.update_before(before.iter().map(|l| normalize_line(l, opts.ws)));
    input.update_after(after.iter().map(|l| normalize_line(l, opts.ws)));
    if opts.ctx == 0 && !opts.func_context {
        input.trim_common_tail(one, two);
    }
    let diff = Diff::compute(opts.algorithm.unwrap_or(Algorithm::Myers), &input);
    (u64::from(diff.count_additions()), u64::from(diff.count_removals()))
}

fn object_is_commit(repo: &gix::Repository, id: &ObjectId) -> bool {
    repo.find_object(*id).map(|o| o.kind == gix::objs::Kind::Commit).unwrap_or(false)
}

/// Diff `tree_id` against the index, then (unless `--cached`) fold in how the worktree
/// deviates from that index, exactly as git's `oneway_diff` does.
/// `cmd_diff_index()`'s option state before a single argument is parsed: the
/// `repo_init_revisions()` + `git_diff_basic_config()` defaults.
fn plumbing_opts() -> Opts {
    Opts {
        cached: false,
        match_missing: false,
        ita_invisible: false,
        allow_textconv: false,
        allow_external: false,
        submodule_format: super::diff::SubmoduleFormat::Short,
        format: Format::Raw,
        nul: false,
        abbrev: None,
        exit_code: false,
        quick: false,
        reverse: false,
        line_prefix: Vec::new(),
        relative: None,
        relative_name: false,
        relative_arg: None,
        filter: super::diff_filter::Filter::default(),
        ws: Whitespace::Keep,
        ignore_lines: None,
        ignore_blank_lines: false,
        pickaxe: None,
        pickaxe_all: false,
        rename: diffcore_rename::Options::default(),
        patch: false,
        ignore_submodules: None,
        ctx: 3,
        inter_hunk_ctx: 0,
        func_context: false,
        check: false,
        binary: false,
        indent_heuristic: true,
        algorithm: None,
        numstat: false,
        diffstat: false,
        shortstat: false,
        summary: false,
        stat: StatWidths::plumbing(),
        compact_summary: false,
        full_index: false,
        src_prefix: "a/".to_owned(),
        dst_prefix: "b/".to_owned(),
        irreversible_delete: false,
        text: false,
        dirstat: None,
        dirstat_params: Vec::new(),
        emit_pairs: true,
        color_when: None,
        // git's `ws_error_highlight_default`; `diff.wsErrorHighlight` replaces it
        // once the repository is discovered, unless a flag already set it.
        ws_error_highlight: diff_color::WSEH_NEW,
        move_word: diff_color::MoveWordOpts::default(),
        skip_or_rotate: None,
    }
}

/// The paths `git diff-index --cached --name-only <tree> --` prints, in the order it
/// prints them: every pair `run_diff_index()` queues with no pathspec, no rename
/// detection and no filter, so the name listing is exactly the queue.
///
/// This is the pre-flight `git-merge-resolve.sh:11-14` and `git-merge-octopus.sh:44-47`
/// run, and it goes through the same [`collect`] the command does — which is what
/// gives it `do_oneway_diff()`'s `diff_unmerge()` record for a conflicted path
/// (diff-lib.c:467-473) and the `add -N` entry a `--cached` plumbing diff still
/// sees (diff-lib.c:452-459, `ita_invisible_in_index` off).
pub(crate) fn cached_name_only(repo: &gix::Repository, tree_id: &ObjectId) -> Result<Vec<BString>> {
    let opts = Opts {
        cached: true,
        ..plumbing_opts()
    };
    Ok(collect(repo, tree_id, &opts, &mut |_| true)?.0.into_iter().map(|d| d.path).collect())
}

/// The deltas, plus the paths whose racy stat data made `ie_match_stat()` read the file back
/// (`ce_modified_check_fs()`), which is where an attribute lookup can die.
fn collect(
    repo: &gix::Repository,
    tree_id: &ObjectId,
    opts: &Opts,
    selected: &mut dyn FnMut(&BString) -> bool,
) -> Result<(Vec<Delta>, Vec<BString>)> {
    let null = ObjectId::null(repo.object_hash());
    let mut tree: BTreeMap<BString, (u32, ObjectId)> = BTreeMap::new();
    flatten_tree(repo, tree_id, &BString::default(), &mut tree)?;

    let index = run_index(repo)?;
    let index_state: &gix::index::State = &index;

    let mut idx: BTreeMap<BString, IdxInfo> = BTreeMap::new();
    for e in index_state.entries() {
        let path = BString::from(e.path(index_state).to_vec());
        let stage = e.stage_raw();
        match idx.get_mut(&path) {
            Some(slot) => {
                // The first stage is the entry `unpack_index_entry()` and
                // `unpack_callback()` hand to `oneway_diff()`; the rest are only
                // marked used (unpack-trees.c:703-721, :1537-1561).
                slot.unmerged = true;
            }
            None => {
                idx.insert(
                    path,
                    IdxInfo {
                        mode: e.mode.bits(),
                        id: e.id,
                        stat: e.stat,
                        intent_to_add: e.flags.contains(gix::index::entry::Flags::INTENT_TO_ADD),
                        unmerged: stage != 0,
                        cached_entry: e.flags.intersects(
                            gix::index::entry::Flags::ASSUME_VALID
                                | gix::index::entry::Flags::SKIP_WORKTREE,
                        ),
                        uptodate: e.flags.contains(gix::index::entry::Flags::UPTODATE),
                    },
                );
            }
        }
    }

    let workdir: Option<PathBuf> = repo.workdir().map(Path::to_path_buf);
    if !opts.cached && workdir.is_none() {
        return Err(crate::fatal::need_work_tree());
    }
    let index_timestamp = index_state.timestamp().unix_seconds();
    // `core.trustCTime` / `core.checkStat`, which decide how much of the stat data
    // `match_stat_data` is allowed to look at.
    let stat_opts = repo.stat_options()?;

    let all: BTreeSet<&BString> = tree.keys().chain(idx.keys()).collect();
    let mut racy_paths: Vec<BString> = Vec::new();
    let mut gitlink_ignore = GitlinkIgnore::new(repo, opts);
    // `diff_can_quit_early()` (diff.c:7539-7544): `--quiet` without `--diff-filter`.
    // `diff_queue_addremove()` and `diff_queue_change()` raise `has_changes` for a
    // pair they queue unless `diff_from_contents` defers it to the content pass
    // (diff.c:7623-7625, 7664-7676); `diff_unmerge()` never does (diff.c:7722-7736).
    let quit_early = opts.quick
        && !opts.filter.given()
        && !diff_from_contents(opts);
    let mut deltas: Vec<Delta> = Vec::new();
    for path in all {
        if quit_early
            && deltas
                .last()
                .is_some_and(|d: &Delta| !d.unmerged && !gitlink_ignore.drops(d))
        {
            break;
        }
        if !selected(path) {
            continue;
        }
        let src = tree.get(path).copied();
        let Some(info) = idx.get(path) else {
            // In the tree but gone from the index: a plain deletion.
            let (mode, id) = src.expect("path came from one of the two maps");
            deltas.push(Delta {
                src_mode: mode,
                src_id: id,
                dst_mode: 0,
                dst_id: null,
                unmerged: false,
                path: path.clone(),
                rename: None,
                score: 0,
                dirty: [false, false],
                hashed: [false, false],
                judged: [false, false],
            });
            continue;
        };

        // "i-t-a entries do not actually exist in the index (if we're looking at
        // its content)" (`do_oneway_diff()`, diff-lib.c): the nulling is gated on
        // `o->index_only`, so it applies under `--cached` and nowhere else — a
        // worktree comparison still reports the file that is really there. With the
        // entry nulled out, a path the tree also carries is a deletion and one it
        // does not is not a change at all.
        if opts.cached && opts.ita_invisible && info.intent_to_add {
            if let Some((mode, id)) = src {
                deltas.push(Delta {
                    src_mode: mode,
                    src_id: id,
                    dst_mode: 0,
                    dst_id: null,
                    unmerged: false,
                    path: path.clone(),
                    rename: None,
                    score: 0,
                    dirty: [false, false],
                    hashed: [false, false],
                    judged: [false, false],
                });
            }
            continue;
        }

        if info.unmerged && (opts.cached || info.cached_entry) {
            // git's `diff_unmerge`: one record with the tree side and an empty
            // destination, whatever the stages hold.
            let (mode, id) = src.unwrap_or((0, null));
            deltas.push(Delta {
                src_mode: mode,
                src_id: id,
                dst_mode: 0,
                dst_id: null,
                unmerged: true,
                path: path.clone(),
                rename: None,
                score: 0,
                dirty: [false, false],
                hashed: [false, false],
                judged: [false, false],
            });
            continue;
        }

        // git's `get_stat_data`.
        let mut dst_mode = info.mode;
        let mut dst_id = info.id;
        let mut dirty_submodule = false;
        // `if (!cached && !ce_uptodate(ce))` (diff-lib.c:324).
        if !opts.cached && !info.cached_entry && !info.uptodate {
            let workdir = workdir.as_deref().expect("checked above");
            let full = worktree_path(workdir, path);
            match std::fs::symlink_metadata(&full) {
                Ok(md)
                    if md.is_dir()
                        && (info.mode & S_IFMT) != 0o160000
                        && super::worktree_filespec::gitlink_head(workdir, path.as_bstr()).is_some() =>
                {
                    // `check_removed()` keeps a directory that is a repository whose
                    // `HEAD` resolves (diff-lib.c:58-63), and `ie_match_stat()` finds
                    // the file's type changed, so `ce_mode_from_stat()` names the
                    // directory a gitlink with a null id (diff-lib.c:338-342).
                    dst_mode = 0o160000;
                    dst_id = null;
                }
                Ok(md) if md.is_dir() && (info.mode & S_IFMT) != 0o160000 => {
                    // A tracked file replaced by a directory counts as removed.
                    if !opts.match_missing {
                        if src.is_none() {
                            continue;
                        }
                        dst_mode = 0;
                        dst_id = null;
                    }
                }
                Ok(md) if md.is_dir() && (info.mode & S_IFMT) == 0o160000 => {
                    // `match_stat_with_submodule()` (diff-lib.c:88-107): `ie_match_stat()`
                    // on a gitlink is `ce_compare_gitlink()` (read-cache.c:268-284), the
                    // submodule `HEAD` against the recorded id, and unless the pair is
                    // ignored or only its dirtiness is, `is_submodule_modified()` asks the
                    // submodule itself — when the gitlink did not move, or always under
                    // `DIFF_FORMAT_PATCH`, which raises `flags.dirty_submodules`
                    // (diff.c:5314-5315). Neither looks at `.gitmodules`.
                    use gix::submodule::config::Ignore;
                    let ignore = gitlink_ignore.get(path);
                    if ignore != Ignore::All {
                        let status =
                            gix::submodule::status::gitlink_status(repo, path.as_bstr(), info.id, ignore, false)?;
                        let changed = status.checked_out_head_id.is_some_and(|head| head != info.id);
                        if changed {
                            dst_mode = 0o160000;
                            dst_id = null;
                        }
                        if ignore != Ignore::Dirty && (!changed || opts.patch) {
                            dirty_submodule = status.changes.as_ref().is_some_and(|c| !c.is_empty());
                        }
                    }
                }
                Ok(md) if (info.mode & S_IFMT) == 0o160000 => {
                    // A gitlink over anything but a directory: `ce_match_stat_basic()`
                    // reports `TYPE_CHANGED` (read-cache.c:331-334), which only an
                    // ignored submodule cancels (diff-lib.c:98-99).
                    if gitlink_ignore.get(path) != gix::submodule::config::Ignore::All {
                        dst_mode = mode_from_stat(&md);
                        dst_id = null;
                    }
                }
                Ok(md) => {
                    if (info.mode & S_IFMT) != 0o160000
                        && (info.intent_to_add
                            || entry_is_dirty(repo, info, &md, index_timestamp, stat_opts, &full, &mut racy_paths, path))
                    {
                        dst_mode = mode_from_stat(&md);
                        dst_id = null;
                    }
                }
                Err(_) => {
                    if !opts.match_missing {
                        if src.is_none() {
                            // git's `show_new_file` prints nothing for a staged
                            // addition whose worktree file is gone.
                            continue;
                        }
                        dst_mode = 0;
                        dst_id = null;
                    }
                }
            }
        }

        let (src_mode, src_id) = src.unwrap_or((0, null));
        if src_mode == dst_mode && src_id == dst_id && !dirty_submodule {
            // `oneway_diff()` (diff-lib.c:431): `--find-copies-harder` queues the
            // *unchanged* paths too, as `diff_same()` pairs, so `diffcore_rename()`
            // can use them as copy sources. Its own queue rebuild drops whichever of
            // them stayed unmodified, so nothing extra is ever printed.
            if !opts.rename.find_copies_harder || src_mode == 0 {
                continue;
            }
        }
        deltas.push(Delta {
            src_mode,
            src_id,
            dst_mode,
            dst_id,
            unmerged: false,
            path: path.clone(),
            rename: None,
            score: 0,
            dirty: [false, dirty_submodule],
            hashed: [false, false],
            judged: [false, false],
        });
    }

    deltas.retain(|d| !gitlink_ignore.drops(d));
    Ok((deltas, racy_paths))
}

/// The submodule flag word `match_stat_with_submodule()` (diff-lib.c:93-104) and
/// `is_submodule_ignored()` (diff.c:7552-7566) see for one gitlink.
///
/// `cmd_diff_index()` reads only `git_diff_basic_config()` (builtin/diff-index.c:31),
/// and `diff.ignoreSubmodules` belongs to `git_diff_ui_config()` (diff.c:447-451), so
/// with no `--ignore-submodules` no `handle_ignore_submodules_arg()` call happens and
/// `repo_diff_setup()` raises `ignore_untracked_in_submodules` (diff.c:5148-5149).
/// Unless the command line set
/// `override_submodule_config`, `set_diffopt_flags_from_submodule_config()`
/// (submodule.c:180-200) then replaces the whole word with the submodule's own
/// `submodule.<name>.ignore`, from the configuration first and `.gitmodules`
/// second. A gitlink `.gitmodules` does not name keeps the diff-level word.
pub(super) struct GitlinkIgnore<'a> {
    repo: &'a gix::Repository,
    command_line: Option<gix::submodule::config::Ignore>,
    /// `.gitmodules`' `ignore` per submodule path, read at the first gitlink, as
    /// `repo_read_gitmodules()` is.
    per_path: Option<BTreeMap<BString, gix::submodule::config::Ignore>>,
}

impl<'a> GitlinkIgnore<'a> {
    /// The word no `--ignore-submodules` overrides: what `describe --dirty`'s in-process
    /// `run_diff_index()` sees, since `cmd_describe()` reads only `git_default_config`
    /// (builtin/describe.c:650) and passes no such option (builtin/describe.c:56-59).
    pub(super) fn from_submodule_config(repo: &'a gix::Repository) -> Self {
        GitlinkIgnore {
            repo,
            command_line: None,
            per_path: None,
        }
    }

    fn new(repo: &'a gix::Repository, opts: &Opts) -> Self {
        GitlinkIgnore {
            repo,
            command_line: opts.ignore_submodules,
            per_path: None,
        }
    }

    pub(super) fn get(&mut self, path: &BString) -> gix::submodule::config::Ignore {
        if let Some(ignore) = self.command_line {
            return ignore;
        }
        let repo = self.repo;
        let per_path = self.per_path.get_or_insert_with(|| {
            let mut map = BTreeMap::new();
            let Ok(Some(subs)) = repo.submodules() else {
                return map;
            };
            let snap = repo.config_snapshot();
            for sub in subs {
                let Ok(sub_path) = sub.path() else { continue };
                let key = format!("submodule.{}.ignore", sub.name());
                let ignore = match snap.string(key.as_str()) {
                    Some(v) => gix::submodule::config::Ignore::try_from(v.as_ref()).ok(),
                    None => sub.ignore().ok().flatten(),
                };
                if let Some(ignore) = ignore {
                    map.insert(sub_path, ignore);
                }
            }
            map
        });
        per_path
            .get(path)
            .copied()
            .unwrap_or(gix::submodule::config::Ignore::Untracked)
    }

    /// `is_submodule_ignored()` as `diff_queue_addremove()` (diff.c:7590) and
    /// `diff_queue_change()` (diff.c:7643-7645) apply it: a pair whose surviving
    /// side, or both of whose sides, are gitlinks is not queued under `all`.
    fn drops(&mut self, d: &Delta) -> bool {
        let gitlink = |mode: u32| (mode & S_IFMT) == 0o160000;
        let queued_as_gitlink = match (d.src_mode, d.dst_mode) {
            (0, 0) => false,
            (0, dst) => gitlink(dst),
            (src, 0) => gitlink(src),
            (src, dst) => gitlink(src) && gitlink(dst),
        };
        !d.unmerged && queued_as_gitlink && self.get(&d.path) == gix::submodule::config::Ignore::All
    }
}

/// The pair's side `diff_fill_oid_info()` (diff.c:4969-4985) would hash and cannot:
/// a regular file with no valid id — `get_stat_data()`'s worktree side, wherever `-R`
/// put it — that will not open. `one` is filled first, and `run_diff()` returns for an
/// unmerged pair before either (diff.c:5022-5026).
fn unhashable_side(workdir: &Path, i: usize, d: &Delta) -> Option<super::diff::Unhashable> {
    if d.unmerged {
        return None;
    }
    let worktree = |mode: u32, id: &ObjectId, hashed: bool| mode & S_IFMT == 0o100000 && (id.is_null() || hashed);
    let one = worktree(d.src_mode, &d.src_id, d.hashed[0])
        .then(|| super::diff::unhashable_worktree_file(workdir, i, d.src_path()))
        .flatten();
    one.or_else(|| {
        worktree(d.dst_mode, &d.dst_id, d.hashed[1])
            .then(|| super::diff::unhashable_worktree_file(workdir, i, &d.path))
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
            rewrite: d.score != 0 && d.src_path() == &d.path,
            text,
            loads: loads && d.src_id != d.dst_id,
            irreversible_delete,
        },
        other => other,
    };
    Some((side(d.src_path(), d.src_mode, &d.src_id, 0), side(&d.path, d.dst_mode, &d.dst_id, 1), flush))
}

/// Flatten `tree_id` into `out`, keyed by repository-root relative path.
fn flatten_tree(
    repo: &gix::Repository,
    tree_id: &ObjectId,
    prefix: &BString,
    out: &mut BTreeMap<BString, (u32, ObjectId)>,
) -> Result<()> {
    let tree = repo.find_object(*tree_id)?.into_tree();
    let decoded = tree.decode()?;
    let entries: Vec<(BString, u32, ObjectId)> = decoded
        .entries
        .iter()
        .map(|e| {
            let mut path = prefix.clone();
            path.extend_from_slice(e.filename);
            (path, u32::from(e.mode.value()), e.oid.to_owned())
        })
        .collect();
    for (path, mode, id) in entries {
        if (mode & S_IFMT) == 0o040000 {
            let mut sub = path;
            sub.push(b'/');
            flatten_tree(repo, &id, &sub, out)?;
        } else {
            out.insert(path, (mode, id));
        }
    }
    Ok(())
}

/// git's `ie_match_stat` reduced to what `diff-index` needs: the entry is dirty when
/// its recorded type/permissions or any of its stat fields disagree with `lstat`.
fn entry_is_dirty(
    repo: &gix::Repository,
    info: &IdxInfo,
    md: &std::fs::Metadata,
    index_timestamp: i64,
    stat_opts: gix::index::entry::stat::Options,
    full: &Path,
    racy_paths: &mut Vec<BString>,
    path: &BString,
) -> bool {
    if mode_changed(info.mode, md) || stat_data_changed(&info.stat, md, stat_opts) {
        return true;
    }
    // git's racy-timestamp rule: an entry whose mtime is at or after the index's own
    // timestamp cannot be trusted on stat alone, so the content has to decide. An index
    // with no timestamp of its own (never written) is never racy, as in `is_racy_stat`.
    if index_timestamp == 0 || i64::from(info.stat.mtime.secs) < index_timestamp {
        return false;
    }
    // Only a regular file is hashed through `index_fd()` and so consults attributes; a symlink
    // is compared by its target.
    if (info.mode & S_IFMT) == 0o100000 {
        racy_paths.push(path.clone());
    }
    // `ie_match_stat()`: `changed |= ce_modified_check_fs(istate, ce, st)`, which switches on the
    // filesystem type — a symlink is compared against its own target bytes, not against what the
    // link resolves to. Reading through the link here called every racy-looking symlink modified.
    crate::index_racy::modified_check_fs(repo.object_hash(), full, md, &info.id)
}

/// git's `ce_match_stat_basic` type and permission comparison.
fn mode_changed(entry_mode: u32, md: &std::fs::Metadata) -> bool {
    match entry_mode & S_IFMT {
        0o100000 => {
            if !md.is_file() {
                return true;
            }
            // Only the owner's execute bit is considered a mode change.
            (entry_mode ^ fs_mode(md)) & 0o100 != 0
        }
        0o120000 => !md.is_symlink(),
        0o160000 => !md.is_dir(),
        _ => true,
    }
}

/// git's `ce_mode_from_stat`/`create_ce_mode` with `trust_executable_bit` on.
fn mode_from_stat(md: &std::fs::Metadata) -> u32 {
    if md.is_symlink() {
        0o120000
    } else if md.is_dir() {
        0o160000
    } else if fs_mode(md) & 0o100 != 0 {
        0o100755
    } else {
        0o100644
    }
}

/// The absolute path of the worktree file for a repository-root relative `path`.
fn worktree_path(workdir: &Path, path: &BString) -> PathBuf {
    workdir.join(&*gix::path::from_bstr(path))
}

#[cfg(unix)]
fn fs_mode(md: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    md.mode()
}

#[cfg(not(unix))]
fn fs_mode(_md: &std::fs::Metadata) -> u32 {
    0
}

/// git's `match_stat_data`: mtime and size always count, while ctime is gated on
/// `core.trustCTime` *and* `core.checkStat`, and owner and inode on `core.checkStat`
/// alone (`core.checkStat=minimal` drops all three). Nanoseconds and `st_dev` stay off,
/// as in a stock build. Every comparison truncates to 32 bits because that is the width
/// the index stores.
#[cfg(unix)]
fn stat_data_changed(
    sd: &gix::index::entry::Stat,
    md: &std::fs::Metadata,
    opts: gix::index::entry::stat::Options,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    if sd.mtime.secs != md.mtime() as u32 || sd.size != md.size() as u32 {
        return true;
    }
    if opts.trust_ctime && opts.check_stat && sd.ctime.secs != md.ctime() as u32 {
        return true;
    }
    opts.check_stat
        && (sd.uid != md.uid() || sd.gid != md.gid() || sd.ino != md.ino() as u32)
}

#[cfg(not(unix))]
fn stat_data_changed(
    sd: &gix::index::entry::Stat,
    md: &std::fs::Metadata,
    _opts: gix::index::entry::stat::Options,
) -> bool {
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    sd.mtime.secs != mtime || sd.size != md.len() as u32
}

/// git's `diff_from_contents` (`diff_setup_done()`, diff.c:5282): the whitespace family
/// and `-I` make emptiness a question only the content can answer, so `diff_flush()`
/// generates each patch quietly before the raw/name block runs — which incidentally
/// fills in the object id of any side that had none.
fn diff_from_contents(opts: &Opts) -> bool {
    opts.ws != Whitespace::Keep || opts.ignore_lines.is_some() || (opts.allow_external && opts.exit_code)
}

/// Drop every pair whose two sides carry the same content once the requested folding is
/// applied, and give the surviving worktree side the object id git had to compute in
/// order to decide that.
fn apply_content_filter(
    repo: &gix::Repository,
    deltas: &mut Vec<Delta>,
    opts: &Opts,
    // `-s`, which stops asking at the first pair that reports a change (diff.c:7243-7253).
    silent: bool,
    // Whether the pair's external program found changes, `None` for a pair that has none.
    external: &mut dyn FnMut(&Delta) -> Result<Option<bool>>,
) -> Result<std::collections::HashSet<BString>> {
    let mut unlisted = std::collections::HashSet::new();
    let null = ObjectId::null(repo.object_hash());
    let workdir = repo.workdir().map(Path::to_path_buf);
    let mut keep = Vec::with_capacity(deltas.len());
    for d in deltas.drain(..) {
        if d.unmerged || silent && diff_from_contents(opts) && keep.len() > unlisted.len() {
            keep.push(d);
            continue;
        }
        // `diff_unmodified_pair()` (diff.c:6528) is false the moment the two sides
        // carry different names, so a rename or copy survives this drop however
        // identical its bytes are — `diff_flush_patch_quietly()` still writes its
        // `similarity index`/`rename from` header. A `-B`-broken pair (`score != 0`)
        // is likewise always interesting.
        let same = match external(&d)? {
            Some(found) => {
                if !found {
                    unlisted.insert(d.path.clone());
                }
                false
            }
            None => d.rename.is_none()
            && d.score == 0
            && d.src_mode != 0
            && d.dst_mode != 0
            && d.src_mode == d.dst_mode
            && sides_match(repo, workdir.as_deref(), &d, opts)?,
        };
        if same {
            continue;
        }
        let mut d = d;
        // Only the `diff_from_contents` path writes the computed id back where the raw
        // listing can see it. `diff_flush()` (diff.c:7210) runs a quiet patch pass —
        // and with it `diff_fill_oid_info()` — ahead of the raw/name block *only* when
        // that flag is set, which `diff_setup_done()` (diff.c:5282) ties to the
        // whitespace family and `-I`:
        //     if ((options->xdl_opts & XDF_WHITESPACE_FLAGS) || options->ignore_regex_nr)
        //             options->flags.diff_from_contents = 1;
        // Everywhere else the worktree side still reads `oid_valid == 0` when the raw
        // block prints, so it shows the null id and only the patch's `index` line —
        // which fills lazily, see [`analyze_index_delta`] — carries the real hash.
        if diff_from_contents(opts) && !d.unmerged {
            if d.src_id == null && d.src_mode != 0 {
                d.src_id = fill_oid_info(repo, workdir.as_deref(), d.src_mode, null, d.src_path())?;
                d.hashed[0] = true;
            }
            if d.dst_id == null && d.dst_mode != 0 {
                d.dst_id = fill_oid_info(repo, workdir.as_deref(), d.dst_mode, null, &d.path)?;
                d.hashed[1] = true;
            }
        }
        keep.push(d);
    }
    *deltas = keep;
    Ok(unlisted)
}

/// The `diffcore_std()` break / rename / merge-broken slice (diff.c:7509-7515), run
/// over this command's pair list through the shared `diffcore-rename.c` port.
///
/// Every source side of a `diff-index` pair names a blob in the object database. A
/// destination side does too under `--cached`, but against the working tree it is
/// git's `oid_valid == 0` filespec, which `diff_populate_filespec()` (diff.c:4062)
/// answers by reading the file — so [`IdxContent`] reads it too, and
/// `hash_filespec()` inside the port then gives it the object id the raw listing
/// prints. That id-filling is the whole reason `-M`/`-C` used to change this
/// listing at all.
fn apply_rename_detection(
    repo: &gix::Repository,
    deltas: &mut Vec<Delta>,
    opts: &Opts,
) -> Result<()> {
    let workdir = repo.workdir().map(Path::to_path_buf);
    let mut q = diffcore_rename::Queue::default();
    // The pairs an unmerged index entry produces never reach `diffcore_rename()`:
    // `diff_unmerge()` queues them with both sides invalid, and every rename table
    // skips them. Keeping them out of the queue entirely preserves their position,
    // which is what git's own skip does.
    let mut unmerged: Vec<(usize, Delta)> = Vec::new();
    for (i, d) in deltas.drain(..).enumerate() {
        if d.unmerged {
            unmerged.push((i, d));
            continue;
        }
        let mut one = diffcore_rename::FileSpec::new(
            d.src_path().clone(),
            d.src_mode,
            d.src_id,
            d.src_id != ObjectId::null(repo.object_hash()),
        );
        one.dirty_submodule = u8::from(d.dirty[0]);
        let mut two = diffcore_rename::FileSpec::new(
            d.path.clone(),
            d.dst_mode,
            d.dst_id,
            d.dst_id != ObjectId::null(repo.object_hash()),
        );
        two.dirty_submodule = u8::from(d.dirty[1]);
        let one = q.add_spec(one);
        let two = q.add_spec(two);
        q.add_pair(one, two);
    }

    let mut ropts = opts.rename;
    ropts.hash_kind = repo.object_hash();
    let mut content = IdxContent {
        repo,
        workdir: workdir.as_deref(),
    };
    // `diff_warn_rename_limit()` (diff.c:7028): `-l<n>`/`diff.renameLimit` cutting the
    // matrix short is reported on stderr, naming the config key the caller could raise.
    // The port marks a hashed spec `oid_valid`; git does not (see [`Delta::hashed`]).
    let valid_before: Vec<bool> = q.specs.iter().map(|s| s.oid_valid).collect();
    diffcore_rename::run(&mut q, &ropts, &mut content).emit("diff.renameLimit");
    diffcore_rename::resolve_rename_copy(&mut q);

    let mut rebuilt: Vec<Delta> = Vec::with_capacity(q.pairs.len() + unmerged.len());
    for p in &q.pairs {
        let one = &q.specs[p.one];
        let two = &q.specs[p.two];
        let hashed = |i: usize| !valid_before[i] && q.specs[i].oid_valid;
        let renamed = matches!(p.status, b'R' | b'C');
        rebuilt.push(Delta {
            src_mode: one.mode,
            dst_mode: two.mode,
            src_id: one.oid,
            dst_id: two.oid,
            unmerged: false,
            path: two.path.clone(),
            rename: renamed.then(|| RenameSrc {
                path: one.path.clone(),
                copy: p.status == b'C',
            }),
            score: p.score,
            dirty: [one.dirty_submodule != 0, two.dirty_submodule != 0],
            hashed: [hashed(p.one), hashed(p.two)],
            judged: [one.judged, two.judged],
        });
    }
    // `diff_unmerge()`'s pairs kept their queue slots throughout, so splice them back
    // where they were.
    for (i, d) in unmerged {
        rebuilt.insert(i.min(rebuilt.len()), d);
    }
    *deltas = rebuilt;
    Ok(())
}

/// `diff_populate_filespec()` for a `diff-index` pair: an id-carrying side is an odb
/// lookup, a worktree side is a read off disk (a symlink yields its target, which is
/// what git hashes for a `120000` entry).
struct IdxContent<'a> {
    repo: &'a gix::Repository,
    workdir: Option<&'a Path>,
}

impl diffcore_rename::Content for IdxContent<'_> {
    fn size(&mut self, spec: &diffcore_rename::FileSpec) -> Option<u64> {
        if let Some(line) = gitlink_image(spec) {
            return Some(line.len() as u64);
        }
        if spec.oid_valid {
            // `check_size_only = 1`: the odb header answers without inflating the blob.
            let header = self.repo.find_header(spec.oid).ok()?;
            return (header.kind() == gix::object::Kind::Blob).then(|| header.size());
        }
        self.data(spec).map(|d| d.len() as u64)
    }

    fn data(&mut self, spec: &diffcore_rename::FileSpec) -> Option<Vec<u8>> {
        if let Some(line) = gitlink_image(spec) {
            return Some(line);
        }
        if spec.oid_valid {
            if let Ok(obj) = self.repo.find_object(spec.oid) {
                return Some(obj.detach().data);
            }
        }
        read_worktree(self.workdir?, &spec.path)
    }
}

/// `diff_populate_gitlink()` (diff.c:4449-4469), which `diff_populate_filespec()` takes
/// for a gitlink before it looks at `oid_valid` (diff.c:4502-4503): the spec's own id —
/// null for a worktree side `get_stat_data()` found moved — plus `-dirty` for local
/// damage, so `hash_filespec()` names `Subproject commit <oid>`, never a blob.
fn gitlink_image(spec: &diffcore_rename::FileSpec) -> Option<Vec<u8>> {
    (spec.mode & S_IFMT == 0o160000).then(|| {
        let dirty = if spec.dirty_submodule != 0 { "-dirty" } else { "" };
        format!("Subproject commit {}{dirty}\n", spec.oid.to_hex()).into_bytes()
    })
}

/// The pickaxe (`-S` counts occurrences, `-G` greps the changed lines).
fn apply_pickaxe(repo: &gix::Repository, deltas: &mut Vec<Delta>, opts: &Opts) -> Result<()> {
    let Some(pickaxe) = &opts.pickaxe else {
        return Ok(());
    };
    // `pickaxe_match()` answers the objfind kind from the *recorded* ids and returns
    // before it would fill either filespec, so no content is read for `--find-object`.
    if let diff_pickaxe::Kind::ObjFind(ids) = pickaxe {
        deltas.retain(|d| {
            diff_pickaxe::objfind_hit(
                ids,
                d.old_valid().then_some(d.src_id),
                d.new_valid().then_some(d.dst_id),
            )
        });
        return Ok(());
    }
    let workdir = repo.workdir().map(Path::to_path_buf);
    let mut hits = Vec::with_capacity(deltas.len());
    for d in deltas.iter() {
        let one = side_content(repo, workdir.as_deref(), d, true)?;
        let two = side_content(repo, workdir.as_deref(), d, false)?;
        hits.push(pickaxe.content_hit(one.as_deref(), two.as_deref()));
    }
    if opts.pickaxe_all && hits.iter().any(|h| *h) {
        return Ok(());
    }
    let mut it = hits.into_iter();
    deltas.retain(|_| it.next().unwrap_or(false));
    Ok(())
}

/// The bytes of one side of a pair, or `None` when that side does not exist.
fn side_content(
    repo: &gix::Repository,
    workdir: Option<&Path>,
    d: &Delta,
    source: bool,
) -> Result<Option<Vec<u8>>> {
    let null = ObjectId::null(repo.object_hash());
    let (mode, id, path) = match source {
        true => (d.src_mode, d.src_id, d.src_path()),
        false => (d.dst_mode, d.dst_id, &d.path),
    };
    if mode == 0 {
        return Ok(None);
    }
    if (mode & S_IFMT) == 0o160000 {
        let dirty = d.dirty[usize::from(!source)];
        return Ok(Some(gitlink_text(repo, workdir, id, path, dirty)));
    }
    // A hashed side names bytes only the worktree has.
    if id != null && !d.hashed[usize::from(!source)] {
        return Ok(Some(repo.find_object(id)?.data.clone()));
    }
    let Some(workdir) = workdir else {
        return Ok(None);
    };
    Ok(read_worktree(workdir, path))
}

/// `true` when the two sides of `d` hold the same content under the requested folding.
fn sides_match(repo: &gix::Repository, workdir: Option<&Path>, d: &Delta, opts: &Opts) -> Result<bool> {
    let null = ObjectId::null(repo.object_hash());
    // Identical recorded ids settle it without reading anything, unless a gitlink
    // side is dirty: `diff_unmodified_pair()` (diff.c:6484-6511) also requires both
    // `dirty_submodule`s clear, as `-dirty` makes the `Subproject commit` texts differ.
    if d.src_id != null && d.dst_id != null {
        if d.src_id == d.dst_id && d.dirty == [false, false] {
            return Ok(true);
        }
        if opts.ws == Whitespace::Keep && opts.ignore_lines.is_none() {
            return Ok(false);
        }
    }
    let (Some(one), Some(two)) = (
        side_content(repo, workdir, d, true)?,
        side_content(repo, workdir, d, false)?,
    ) else {
        return Ok(false);
    };
    Ok(contents_match(&one, &two, opts))
}

/// The pair as `run_external_diff()` takes it, `old_id` and `new_id` being
/// `diff_fill_oid_info()`'s answers.
fn ext_pair(d: &Delta, old_id: ObjectId, new_id: ObjectId, opts: &Opts) -> super::diff_pairs::ExtPair {
    let worktree = |id: &ObjectId, i: usize| id.is_null() || d.hashed[i];
    super::diff_pairs::ExtPair {
        old_path: d.src_path().clone(),
        new_path: d.path.clone(),
        old_id,
        new_id,
        old_mode: d.src_mode,
        new_mode: d.dst_mode,
        old_oid_valid: !worktree(&d.src_id, 0),
        new_oid_valid: !worktree(&d.dst_id, 1),
        kind: d.status(),
        score: diffcore_rename::similarity_index(d.score),
        dirty: d.dirty,
        shown: Some([display_path(d.src_path(), opts), display_path(&d.path, opts)]),
    }
}

/// The hash the worktree file at `path` would get as a blob.
fn hash_worktree(repo: &gix::Repository, workdir: Option<&Path>, path: &BString) -> Result<Option<ObjectId>> {
    let Some(workdir) = workdir else {
        return Ok(None);
    };
    let Some(data) = read_worktree(workdir, path) else {
        return Ok(None);
    };
    Ok(Some(gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, &data)?))
}

/// The bytes git would hash for the worktree entry at `path`: file contents, or the
/// target of a symlink.
fn read_worktree(workdir: &Path, path: &BString) -> Option<Vec<u8>> {
    let full = worktree_path(workdir, path);
    let md = std::fs::symlink_metadata(&full).ok()?;
    if md.is_symlink() {
        let target = std::fs::read_link(&full).ok()?;
        Some(gix::path::into_bstr(target).into_owned().into())
    } else {
        std::fs::read(&full).ok()
    }
}

/// `true` when the two blobs carry the same content once `opts`' whitespace folding and
/// `-I` line filtering are applied.
fn contents_match(one: &[u8], two: &[u8], opts: &Opts) -> bool {
    if opts.ws == Whitespace::Keep && opts.ignore_lines.is_none() {
        return one == two;
    }
    let before: Vec<Vec<u8>> = diff_pickaxe::split_lines(one).into_iter().map(|l| normalize_line(l, opts.ws)).collect();
    let after: Vec<Vec<u8>> = diff_pickaxe::split_lines(two).into_iter().map(|l| normalize_line(l, opts.ws)).collect();
    if before == after {
        return true;
    }
    let Some(pattern) = &opts.ignore_lines else {
        return false;
    };
    // `-I` drops a hunk whose every changed line matches, so the two sides count as
    // equal exactly when no changed line falls outside the pattern.
    let raw_before = diff_pickaxe::split_lines(one);
    let raw_after = diff_pickaxe::split_lines(two);
    let mut all_match = true;
    diff_pickaxe::for_each_changed_line(&raw_before, &raw_after, |line| {
        if !pattern.is_match(line) {
            all_match = false;
        }
    });
    all_match
}

/// The repository-relative directory the command was invoked from, with a trailing
/// slash, or empty when it was run at the root.
fn repo_prefix(repo: &gix::Repository) -> Result<BString> {
    let Some(prefix) = repo.prefix()? else {
        return Ok(BString::default());
    };
    if prefix.as_os_str().is_empty() {
        return Ok(BString::default());
    }
    let mut out: BString = gix::path::into_bstr(prefix).into_owned();
    out.push(b'/');
    Ok(out)
}

/// `true` if `path` equals `pat` or lives under the directory `pat`.
fn path_matches(path: &BString, pat: &BString) -> bool {
    let pat: &[u8] = {
        let raw = pat.as_slice();
        match raw.strip_suffix(b"/") {
            Some(trimmed) => trimmed,
            None => raw,
        }
    };
    let path = path.as_slice();
    path == pat || (path.len() > pat.len() && path.starts_with(pat) && path[pat.len()] == b'/')
}

/// Render the whole listing into the exact bytes git would write.
fn render(repo: &gix::Repository, deltas: &[Delta], opts: &Opts) -> Result<Vec<u8>> {
    let hexsz = repo.object_hash().len_in_hex();
    let len = abbrev_len(repo, deltas, opts, hexsz);

    // Field separator (between status and path) and record terminator.
    let (sep, term): (u8, u8) = if opts.nul { (0, 0) } else { (b'\t', b'\n') };
    let mut out = Vec::new();
    // `diff_flush_raw()` (diff.c:6469) and the `DIFF_FORMAT_NAME` arm of
    // `flush_one_pair()` (diff.c:6742), which differ only in the columns before the
    // status letter and in whether a rename prints both of its names.
    let emit_name = |out: &mut Vec<u8>, path: &BString, term: u8| {
        let name = strip_relative(path, opts);
        if opts.nul {
            out.extend_from_slice(name);
        } else {
            out.extend_from_slice(&quoted_name_bytes(name));
        }
        out.push(term);
    };
    for d in deltas {
        out.extend_from_slice(&opts.line_prefix);
        if opts.format == Format::NameOnly {
            // `name_a = p->two->path`, with no status column in front of it.
            emit_name(&mut out, &d.path, term);
            continue;
        }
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
        debug_assert!(matches!(opts.format, Format::Raw | Format::NameStatus));
        out.push(d.status());
        // `if (p->score)`: the three-digit similarity follows the status letter for a
        // rename, a copy and a `-B`-broken pair alike.
        if d.score != 0 {
            out.extend_from_slice(
                format!("{:03}", diffcore_rename::similarity_index(d.score)).as_bytes(),
            );
        }
        out.push(sep);
        // A rename or copy names both sides, source first, with the field separator
        // between them.
        if let Some(r) = &d.rename {
            emit_name(&mut out, &r.path, sep);
        }
        emit_name(&mut out, &d.path, term);
    }
    Ok(out)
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
/// id in the listing, falling back to git's minimum default of 7 when there is none.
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
                    .flat_map(|d| [&d.src_id, &d.dst_id])
                    .find(|id| !id.is_null())
                    .map(|id| id.attach(repo).shorten_or_id().hex_len())
            })
            .unwrap_or(7),
    };
    Some(n.clamp(4, hexsz))
}

// ---------------------------------------------------------------------------
// content formats (-p / --stat / --numstat / --shortstat / --summary)
//
// A direct port of git's `builtin_diff()`, `compute_diffstat()`/`show_stats()` and
// `diff_summary()`, mirroring the byte-for-byte renderers `diff-files` already uses.
// The pair list is diff-index's (a tree against the index or worktree), and the two
// sides' bytes come from the object database or the worktree via [`content_of`].
// ---------------------------------------------------------------------------

/// Per-delta blob analysis: line counts, the binary flag and, when a patch is asked
/// for, the rendered hunks. The two buffers are in the delta's own orientation, so
/// `-R` (which already swapped the delta's sides) is reflected here too.
struct IdxAnalysis {
    added: u32,
    deleted: u32,
    binary: bool,
    /// `None` when the two sides compare equal (a pure mode/type change) or a patch
    /// was not requested.
    hunks: Option<Vec<u8>>,
    old_data: Vec<u8>,
    new_data: Vec<u8>,
    /// `false` when the internal line diff ran and every change group turned out
    /// ignorable, so `xdi_diff_outf()` emitted nothing at all — header included,
    /// because `builtin_diff()` hands a plain modification's header to
    /// `ecbdata.header` and only `fn_out_consume()` flushes it.
    changed: bool,
    /// The ids the patch `index` line shows, i.e. the pair after `diff_fill_oid_info()`
    /// (diff.c:4990) has run over it. They differ from `Delta::src_id`/`dst_id` for a
    /// worktree side, whose `oid_valid` is 0: the raw listing prints that side's null id
    /// while the patch prints the hash git computes on the spot from the file.
    src_id: ObjectId,
    dst_id: ObjectId,
}

/// The bytes of one side of a pair, or `None` when that side does not exist. Unlike
/// [`side_content`], a recorded id that is not in the object database (the destination
/// id the content filter computed from the worktree, which is never written to the odb)
/// falls back to reading the worktree file, so the analysis always sees real bytes.
fn content_of(
    repo: &gix::Repository,
    workdir: Option<&Path>,
    mode: u32,
    id: ObjectId,
    path: &BString,
    dirty: bool,
) -> Result<Option<Vec<u8>>> {
    let null = ObjectId::null(repo.object_hash());
    if mode == 0 {
        return Ok(None);
    }
    if (mode & S_IFMT) == 0o160000 {
        return Ok(Some(gitlink_text(repo, workdir, id, path, dirty)));
    }
    if id != null {
        if let Ok(obj) = repo.find_object(id) {
            return Ok(Some(obj.data.clone()));
        }
        // The id was hashed from the worktree, so read that instead of failing.
    }
    Ok(workdir.and_then(|wd| read_worktree(wd, path)))
}

/// `userdiff_find_by_path()` + `xdiff_set_find_func()` for every queued pair, in
/// `builtin_diff()`'s order:
///
/// ```text
/// pe = diff_funcname_pattern(o, one);
/// if (!pe)
///         pe = diff_funcname_pattern(o, two);
/// ```
///
/// (diff.c:3622-3624). `diff_funcname_pattern()` (diff.c:3393) loads the filespec's
/// driver and answers NULL unless it carries a pattern, which is why a driver that
/// only configures `textconv` still lets the *other* side's driver supply the heading.
///
/// The lookup runs on the repository-relative names, before `--relative` shortens
/// anything — `run_diff()` captures `attr_path` off `p->one->path` ahead of
/// `strip_prefix()` (diff.c:5036-5038).
///
/// A pattern that will not compile is git's
/// `die(_("Invalid regexp to look for hunk header: %s"))`.
fn resolve_drivers(
    lookup: &mut crate::userdiff::Lookup<'_>,
    deltas: &[Delta],
) -> Result<Vec<PairDrivers>> {
    let mut out = Vec::with_capacity(deltas.len());
    for d in deltas {
        let one = lookup.for_path(d.src_path().as_ref()).map_err(crate::fatal::die)?;
        let two = if d.src_path() == &d.path {
            one.clone()
        } else {
            lookup.for_path(d.path.as_ref()).map_err(crate::fatal::die)?
        };
        out.push(PairDrivers { one, two });
    }
    Ok(out)
}

/// `userdiff_find_by_path()` for one pair's two filespecs — git's `one->driver` and
/// `two->driver`. `diff-index` pairs name the same path on both sides unless
/// `diffcore_rename()` matched a rename or copy across paths.
#[derive(Default, Clone)]
struct PairDrivers {
    one: Option<std::sync::Arc<crate::userdiff::Driver>>,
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

    /// `textconv_one` / `textconv_two` in `builtin_diff()` (diff.c:3487-3489), each
    /// from its own side's driver.
    fn textconv(&self) -> (Option<&str>, Option<&str>) {
        (
            self.one.as_ref().and_then(|d| d.settings.textconv.as_deref()),
            self.two.as_ref().and_then(|d| d.settings.textconv.as_deref()),
        )
    }
}

/// `builtin_diff()`'s internal-diff branch: intern the two sides (folded for the
/// whitespace family), count the added/removed lines the way `diffstat` does — dropping
/// change groups every line of which matches `-I` — and render the unified hunks when a
/// patch is wanted. Binary sides short-circuit to a byte-count analysis.
fn analyze_index_delta(
    repo: &gix::Repository,
    workdir: Option<&Path>,
    d: &Delta,
    opts: &Opts,
    // `one->driver->binary` and `two->driver->binary`: [`super::cat_file::diff_attr_binary`]'s
    // answer — `Some` for `-diff`, `diff`, or a named driver that configures
    // `diff.<name>.binary`.
    driver_binary: [Option<bool>; 2],
    // `core.bigFileThreshold`: the size over which an unjudged side is binary (diff.c:4551-4556,
    // :4605-4609).
    limit: u64,
    // `xecfg.find_func`: the compiled `funcname`/`xfuncname` pattern of the driver
    // [`resolve_drivers`] picked for this pair, or `None` for xdiff's `def_ff`.
    funcname: Option<&crate::userdiff::FuncName>,
    // `textconv_one` / `textconv_two` (diff.c:3487-3489), already gated on
    // `o->flags.allow_textconv` by the caller.
    textconv: (Option<&str>, Option<&str>),
    // The driver lookup, which owns the worktree filter pipeline `prep_temp_blob()`
    // feeds a converter through.
    lookup: &mut crate::userdiff::Lookup<'_>,
) -> Result<IdxAnalysis> {
    if d.unmerged {
        return Ok(IdxAnalysis {
            added: 0,
            deleted: 0,
            binary: false,
            hunks: None,
            old_data: Vec::new(),
            new_data: Vec::new(),
            changed: true,
            src_id: d.src_id,
            dst_id: d.dst_id,
        });
    }

    // `diff_fill_oid_info()`: a side that exists but carries no valid id is the worktree
    // side, and git hashes the file right here so the `index` line can name it. Both
    // sides are tested because `-R` has already swapped them by now.
    // A side `hash_filespec()` named is still `!oid_valid` there.
    let null = ObjectId::null(repo.object_hash());
    let (one_id, two_id) = (
        if d.hashed[0] { null } else { d.src_id },
        if d.hashed[1] { null } else { d.dst_id },
    );
    let src_id = fill_oid_info(repo, workdir, d.src_mode, one_id, d.src_path())?;
    let dst_id = fill_oid_info(repo, workdir, d.dst_mode, two_id, &d.path)?;

    let old_data = content_of(repo, workdir, d.src_mode, one_id, d.src_path(), d.dirty[0])?.unwrap_or_default();
    let new_data = content_of(repo, workdir, d.dst_mode, two_id, &d.path, d.dirty[1])?.unwrap_or_default();

    // `diff_filespec_is_binary()` per side (diff.c:3712): the path's `diff` attribute is
    // consulted first — when it is `-diff`/`diff` or its driver sets `diff.<name>.binary`,
    // `one->driver->binary != -1` and the verdict is taken from it verbatim; only an
    // unset (`-1`) driver setting falls through to the NUL sniff. A side that does not
    // exist is never binary, which is why `builtin_diff()` can render an addition of a
    // text file next to a deleted binary one.
    let side_binary = |mode: u32, data: &[u8], i: usize| {
        let large = || !d.judged[i] && mode & S_IFMT != 0o160000 && data.len() as u64 > limit;
        mode != 0 && driver_binary[i].unwrap_or_else(|| large() || buffer_is_binary(data))
    };
    let one_binary = side_binary(d.src_mode, &old_data, 0);
    let two_binary = side_binary(d.dst_mode, &new_data, 1);
    let binary = one_binary || two_binary;

    // `fill_textconv()` for each side (diff.c:3619-3620), and `builtin_diff()`'s binary
    // test around it:
    //
    // ```c
    // } else if (!o->flags.text &&
    //            ( (!textconv_one && diff_filespec_is_binary(o->repo, one)) ||
    //              (!textconv_two && diff_filespec_is_binary(o->repo, two)) )) {
    // ```
    //
    // (diff.c:3557-3560) — a *converted* side never vetoes, so a `diff.<name>.textconv`
    // turns a binary blob into a real patch. `get_textconv()` (diff.c:3377) answers NULL
    // for an invalid filespec, so an addition's pre-image and a deletion's post-image are
    // left alone and `fill_textconv()` hands back the empty string for them.
    //
    // This substitutes the *patch body only*. `builtin_diffstat()` resolves the drivers
    // too but then fills its buffers with `fill_mmfile()`, so `--stat`/`--numstat`/
    // `--shortstat` keep counting the raw blobs and a raw-binary path still reports
    // `Bin <a> -> <b> bytes` while its patch shows hunks. `builtin_checkdiff()` and
    // `diffcore_pickaxe()` never call `fill_textconv()` either.
    let converted = match textconv {
        (None, None) => None,
        (tc_one, tc_two) => {
            let one = match (tc_one, d.src_mode != 0) {
                (Some(pgm), true) => {
                    Some(run_textconv(lookup, pgm, d.src_path().as_ref(), &old_data)?)
                }
                _ => None,
            };
            let two = match (tc_two, d.dst_mode != 0) {
                (Some(pgm), true) => Some(run_textconv(lookup, pgm, d.path.as_ref(), &new_data)?),
                _ => None,
            };
            match (&one, &two) {
                (None, None) => None,
                _ if (one.is_none() && one_binary) || (two.is_none() && two_binary) => None,
                _ => Some((
                    one.unwrap_or_else(|| old_data.clone()),
                    two.unwrap_or_else(|| new_data.clone()),
                )),
            }
        }
    };

    if binary {
        // The counts stay at zero — `builtin_diffstat()` prints `Bin` for this pair —
        // but the patch body is the converter's output when one ran.
        let hunks = match (&converted, opts.patch || opts.format == Format::Check) {
            (Some((o, n)), true) => {
                let (add, del, buf) = index_hunks(o, n, opts, funcname);
                (add != 0 || del != 0).then_some(buf)
            }
            (None, true) if opts.text => {
                let (add, del, buf) = index_hunks(&old_data, &new_data, opts, funcname);
                (add != 0 || del != 0).then_some(buf)
            }
            _ => None,
        };
        return Ok(IdxAnalysis {
            added: 0,
            deleted: 0,
            binary: true,
            hunks,
            old_data,
            new_data,
            changed: true,
            src_id,
            dst_id,
        });
    }

    let (added, deleted, buf) = index_hunks(&old_data, &new_data, opts, funcname);
    // `builtin_diff()` diffs the converted images; every other consumer of this
    // analysis keeps the raw ones, so only the rendered body is replaced.
    let buf = match &converted {
        Some((o, n)) => index_hunks(o, n, opts, funcname).2,
        None => buf,
    };
    // `--check` walks the hunk stream too, so it is rendered for that format as well.
    let hunks = ((opts.patch || opts.format == Format::Check) && (added != 0 || deleted != 0))
        .then_some(buf);
    Ok(IdxAnalysis {
        added,
        deleted,
        binary: false,
        hunks,
        old_data,
        new_data,
        changed: added != 0 || deleted != 0,
        src_id,
        dst_id,
    })
}

/// `run_textconv()` (diff.c:7030): materialise the blob the way `prep_temp_blob()`
/// does — its worktree form, under its own basename in a private directory — run the
/// program over it through the shell, and take its stdout.
///
/// `if (!*outbuf) die(_("unable to read files to diff"))` (diff.c:7052-7056): a program
/// that could not be started, or that exited non-zero, is fatal.
///
/// Not reproduced here: `diff.<driver>.cachetextconv`. `fill_textconv()` consults and
/// fills a `refs/notes/textconv/<driver>` cache for an oid-valid filespec
/// (diff.c:7086-7108); `git diff` runs that cache through
/// [`super::notes::Cache`], but this command re-runs the converter every time. The
/// patch is the same and the notes ref is left unwritten.
fn run_textconv(
    lookup: &mut crate::userdiff::Lookup<'_>,
    program: &str,
    path: &gix::bstr::BStr,
    raw: &[u8],
) -> Result<Vec<u8>> {
    match lookup.run_program(program, path, raw)? {
        Some(text) => Ok(text),
        None => Err(crate::fatal::die("unable to read files to diff")),
    }
}

/// `xdl_diff()` over two in-core images with this command's `xpparam_t`/`xdemitconf_t`:
/// the whitespace folding, `--ignore-blank-lines`/`-I<re>`, the algorithm, the indent
/// heuristic, `-U<n>`, `--inter-hunk-context=<n>` and the funcname pattern.
///
/// Returns `xdl_emit_diff()`'s `(added, removed, body)`. It is called twice for a pair
/// whose driver configures `textconv` — once on the raw images for the counts, once on
/// the converted ones for the body — which is exactly the split between
/// `builtin_diffstat()` and `builtin_diff()`.
fn index_hunks(
    old_data: &[u8],
    new_data: &[u8],
    opts: &Opts,
    funcname: Option<&crate::userdiff::FuncName>,
) -> (u32, u32, Vec<u8>) {
    let before = diff_pickaxe::split_lines(old_data);
    let after = diff_pickaxe::split_lines(&new_data);
    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
    input.update_before(before.iter().map(|l| normalize_line(l, opts.ws)));
    input.update_after(after.iter().map(|l| normalize_line(l, opts.ws)));
    // `xdi_diff()` (xdiff-interface.c:141-142) trims a diff without context.
    if opts.ctx == 0 && !opts.func_context {
        input.trim_common_tail(old_data, new_data);
    }

    // `xdl_change_compact()` scores `xdf->recs[i]->ptr`, the *original* record, so the
    // indents come from `before`/`after` rather than the whitespace-folded interner.
    let diff = super::diff_pairs::compute_compacted(
        opts.algorithm.unwrap_or(Algorithm::Myers),
        &input,
        &before,
        &after,
        opts.indent_heuristic,
    );
    // `xdl_mark_ignorable_lines()` (`--ignore-blank-lines`) and
    // `xdl_mark_ignorable_regex()` (`-I<re>`): a change group whose every removed and
    // added line is ignorable is marked so, which keeps it out of the counts and stops
    // `xdl_get_hunk()` from opening a hunk for it. `xdl_diff()` runs the blank-line
    // pass first and the regex pass second, and the regex pass opens with
    // `if (xch->ignore) continue;` under the comment "Do not override
    // --ignore-blank-lines" — so the two predicates are an OR, not a precedence.
    let changes: Vec<super::diff_pairs::Change> = diff
        .hunks()
        .map(|h| {
            let all = |pred: &dyn Fn(&[u8]) -> bool| {
                h.before.clone().all(|i| pred(before[i as usize]))
                    && h.after.clone().all(|i| pred(after[i as usize]))
            };
            let ignore = (opts.ignore_blank_lines && all(&|l| is_blank_record(l, opts.ws)))
                || opts.ignore_lines.as_ref().is_some_and(|pat| all(&|l| pat.is_match(l)));
            super::diff_pairs::Change {
                i1: h.before.start as usize,
                chg1: h.before.len(),
                i2: h.after.start as usize,
                chg2: h.after.len(),
                ignore,
            }
        })
        .collect();

    // The shared `xdl_emit_diff` port, so `--inter-hunk-context=<n>` merges hunks
    // here exactly as it does for `git diff` and `diff-pairs`. Its `add`/`del` are the
    // counts too: git's `diffstat_consume()` counts the lines `xdl_emit_diff()`
    // printed, and an ignorable group is still printed when a neighbouring live group
    // opened a hunk over it.
    let (added, deleted, buf) = super::diff_pairs::emit_unified(
        &before,
        &after,
        &changes,
        &super::diff_pairs::EmitGeometry {
            ctx: opts.ctx as usize,
            inter_hunk_ctx: opts.inter_hunk_ctx,
            func_context: opts.func_context,
            // `xdiff_set_find_func(&xecfg, pe->pattern, pe->cflags)` (diff.c:3629-3630):
            // the pair's driver pattern when it has one, and xdiff's `def_ff` when it
            // does not.
            funcname,
        },
    );
    (added, deleted, buf)
}

/// `xdl_blankline()` (`xdiff/xutils.c`): with no whitespace flag in force a record is
/// blank only when it is the bare terminator; with one, when every byte is space.
fn is_blank_record(line: &[u8], ws: Whitespace) -> bool {
    if ws == Whitespace::Keep {
        return line.len() <= 1;
    }
    line.iter().all(|b| super::remote_fd::is_git_space(*b))
}

/// `diff_fill_oid_info()` (diff.c:4990) for one side of a pair.
///
/// A side that git records with `oid_valid == 0` — the worktree half of a
/// `diff-index`/`diff-files` pair — reaches the patch machinery with a null id, and git
/// hashes the file on the spot so the `index` line can name it. A side with no mode does
/// not exist and keeps the null id, which is what `/dev/null` halves print.
fn fill_oid_info(
    repo: &gix::Repository,
    workdir: Option<&Path>,
    mode: u32,
    id: ObjectId,
    path: &BString,
) -> Result<ObjectId> {
    let null = ObjectId::null(repo.object_hash());
    if id != null || mode == 0 {
        return Ok(id);
    }
    if (mode & S_IFMT) == 0o160000 {
        // `index_path()` on a directory is `repo_resolve_gitlink_ref(path, "HEAD")`
        // (object-file.c), the submodule's checked-out commit.
        return Ok(gitlink_head(workdir, path).unwrap_or(null));
    }
    Ok(hash_worktree(repo, workdir, path)?.unwrap_or(null))
}

/// The submodule `HEAD` at the worktree gitlink `path`, as
/// `repo_resolve_gitlink_ref(path, "HEAD")` reads it.
fn gitlink_head(workdir: Option<&Path>, path: &BString) -> Option<ObjectId> {
    let repo = gix::open(worktree_path(workdir?, path)).ok()?;
    repo.head_id().ok().map(gix::Id::detach)
}

/// `diff_populate_gitlink()` (diff.c:4449-4459): a gitlink's text is
/// `Subproject commit <id>`, `-dirty` glued on when `is_submodule_modified()`
/// found its worktree dirty. A worktree side with no valid id names the commit
/// `diff_fill_oid_info()` resolves for it.
fn gitlink_text(repo: &gix::Repository, workdir: Option<&Path>, id: ObjectId, path: &BString, dirty: bool) -> Vec<u8> {
    let null = ObjectId::null(repo.object_hash());
    let id = if id == null { gitlink_head(workdir, path).unwrap_or(null) } else { id };
    format!("Subproject commit {id}{}\n", if dirty { "-dirty" } else { "" }).into_bytes()
}

/// `strip_prefix()` (diff.c:4988-5001): drop `prefix_length` bytes, then one `/` if
/// that is what follows. Every pair reaching output already starts with the prefix.
fn strip_relative<'a>(path: &'a BString, opts: &Opts) -> &'a [u8] {
    let Some(prefix) = &opts.relative else {
        return path.as_slice();
    };
    let rest = &path.as_slice()[prefix.len().min(path.len())..];
    rest.strip_prefix(b"/").unwrap_or(rest)
}

/// The path as rendered by the formats that call `strip_prefix()` — `run_diff()`,
/// `run_diffstat()` for a merged pair, `diff_flush_raw()` and `flush_one_pair()`.
/// `diff_summary()`, `show_dirstat()` and an unmerged pair's diffstat row print the
/// full path instead.
fn display_path(path: &BString, opts: &Opts) -> BString {
    BString::from(strip_relative(path, opts))
}

// ---------------------------------------------------------------------------
// diffstat (--numstat / --stat / --shortstat)
// ---------------------------------------------------------------------------

/// One `struct diffstat_file`.
struct StatFile {
    path: BString,
    /// git's `from_name`: `Some` exactly when `run_diffstat()` (diff.c:5100) found the
    /// two sides under different names, which is also its `is_renamed` flag.
    from_name: Option<BString>,
    /// The name as printed, quoted and possibly annotated by `--compact-summary`.
    print_name: Vec<u8>,
    added: u32,
    deleted: u32,
    binary: bool,
    is_unmerged: bool,
}

/// `compute_diffstat()`, including `builtin_diffstat()`'s rule that a plain `M` entry
/// with no added, no deleted and an unchanged mode is dropped outright.
fn compute_diffstat(deltas: &[Delta], analyses: &[IdxAnalysis], opts: &Opts) -> Vec<StatFile> {
    let mut out = Vec::new();
    for (d, an) in deltas.iter().zip(analyses) {
        if d.unmerged {
            // `run_diffstat()` hands an unmerged pair to `builtin_diffstat()` before
            // `strip_prefix()` runs (diff.c:5071-5075), so its row keeps the full path
            // under `--relative`, and `get_compact_summary()` finds no status or mode
            // change on its two empty filespecs.
            out.push(StatFile {
                path: d.path.clone(),
                from_name: None,
                print_name: quoted_name(&d.path),
                added: 0,
                deleted: 0,
                binary: false,
                is_unmerged: true,
            });
            continue;
        }
        // A gitlink queued only for its `-dirty` worktree keeps one id on both sides:
        // `builtin_diffstat()`'s `may_differ` (diff.c:4189-4190) is then false, so it
        // counts nothing and the row stands at `0`.
        let gitlink = |mode: u32| (mode & S_IFMT) == 0o160000;
        let dirty_only =
            gitlink(d.src_mode) && gitlink(d.dst_mode) && !d.src_id.is_null() && d.src_id == d.dst_id;
        let (added, deleted) = if dirty_only {
            (0, 0)
        } else if an.binary {
            // Binary counts are byte sizes, not lines.
            (an.new_data.len() as u32, an.old_data.len() as u32)
        } else {
            (an.added, an.deleted)
        };
        if !dirty_only && d.status() == b'M' && added == 0 && deleted == 0 && d.src_mode == d.dst_mode && !an.binary {
            continue;
        }
        out.push(StatFile {
            path: display_path(&d.path, opts),
            from_name: (d.rename.is_some()).then(|| display_path(d.src_path(), opts)),
            print_name: stat_print_name(d, opts),
            added,
            deleted,
            binary: an.binary,
            is_unmerged: false,
        });
    }
    out
}

/// `fill_print_name()` plus `get_compact_summary()`.
fn stat_print_name(d: &Delta, opts: &Opts) -> Vec<u8> {
    let path = display_path(&d.path, opts);
    // `fill_print_name()`: a renamed entry prints the `pprint_rename`d pair instead of
    // the quoted destination.
    let mut name = match &d.rename {
        Some(_) => super::diff_pairs::pprint_rename(&display_path(d.src_path(), opts), &path),
        None => quoted_name(&path),
    };
    if !opts.compact_summary {
        return name;
    }
    let status = d.status();
    let comment: Option<&str> = if status == b'A' {
        Some(match d.dst_mode {
            0o120000 => "new +l",
            0o100755 => "new +x",
            _ => "new",
        })
    } else if status == b'D' {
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
            // `show_numstat()` (diff.c:3270): under `-z` a rename is three NUL-terminated
            // fields — an empty one, the source, then the destination — and the names are
            // written raw rather than `pprint_rename`d.
            if let Some(from) = &f.from_name {
                out.push(0);
                out.extend_from_slice(from.as_ref());
                out.push(0);
            }
            out.extend_from_slice(f.path.as_ref());
            out.push(0);
        } else {
            match &f.from_name {
                Some(_) => out.extend_from_slice(&f.print_name),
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
// --summary
// ---------------------------------------------------------------------------

/// `is_summary_empty()`.
fn summary_is_empty(deltas: &[Delta]) -> bool {
    for d in deltas {
        match d.status() {
            b'A' | b'D' | b'C' | b'R' => return false,
            _ => {
                // A `-B`-broken pair carries a score and prints a ` rewrite ` line.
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
    let path = &d.path;
    match d.status() {
        b'D' => summary_mode_name(out, "delete", d.src_mode, path),
        b'A' => summary_mode_name(out, "create", d.dst_mode, path),
        // `show_rename_copy()` (diff.c:6787): the `pprint_rename`d name pair, the
        // similarity percentage, then a mode change *without* a name of its own.
        st @ (b'R' | b'C') => {
            let src = d.src_path();
            out.extend_from_slice(if st == b'C' { b" copy " } else { b" rename " });
            out.extend_from_slice(&super::diff_pairs::pprint_rename(src, path));
            out.extend_from_slice(
                format!(" ({}%)\n", diffcore_rename::similarity_index(d.score)).as_bytes(),
            );
            show_mode_change(out, d, false, path);
        }
        _ => {
            // A pair `diffcore_break()` split announces itself as a rewrite, and then
            // `show_mode_change(opt, p, !p->score)` suppresses the name.
            if d.score != 0 {
                out.extend_from_slice(b" rewrite ");
                out.extend_from_slice(&quoted_name(path));
                out.extend_from_slice(
                    format!(" ({}%)\n", diffcore_rename::similarity_index(d.score)).as_bytes(),
                );
            }
            show_mode_change(out, d, d.score == 0, path);
        }
    }
}

/// `show_mode_change()` (diff.c:6769).
fn show_mode_change(out: &mut Vec<u8>, d: &Delta, show_name: bool, path: &BString) {
    if d.src_mode == 0 || d.dst_mode == 0 || d.src_mode == d.dst_mode {
        return;
    }
    out.extend_from_slice(
        format!(" mode change {} => {}", mode_str(d.src_mode), mode_str(d.dst_mode)).as_bytes(),
    );
    if show_name {
        out.push(b' ');
        out.extend_from_slice(&quoted_name(path));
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

fn mode_str(mode: u32) -> String {
    format!("{mode:06o}")
}

// ---------------------------------------------------------------------------
// patch output
// ---------------------------------------------------------------------------

/// Render one delta as a `git diff` file section into `out` (`builtin_diff()`).
///
/// `hlen` is the `index` line hex width `fill_metainfo()` uses:
/// `o->flags.full_index ? the_hash_algo->hexsz : DEFAULT_ABBREV`, and `DEFAULT_ABBREV`
/// is what `core.abbrev` sets -- not a hardcoded 7.
fn render_patch(
    out: &mut Vec<u8>,
    d: &Delta,
    an: &IdxAnalysis,
    opts: &Opts,
    hlen: usize,
    zlib_level: i32,
) {
    if d.unmerged {
        out.extend_from_slice(b"* Unmerged path ");
        out.extend_from_slice(display_path(&d.path, opts).as_ref());
        out.push(b'\n');
        return;
    }

    let path = display_path(&d.path, opts);
    // `name`/`other` in `run_diff()`: the source's own path, which differs from the
    // destination's only for a rename or copy.
    let src_path = display_path(d.src_path(), opts);
    // `-R` swaps the two prefixes, leaving the paths themselves alone.
    let (pa, pb): (&str, &str) = if opts.reverse {
        (&opts.dst_prefix, &opts.src_prefix)
    } else {
        (&opts.src_prefix, &opts.dst_prefix)
    };

    // `fill_metainfo()` widens the `index` line to full object names under `--binary`,
    // but only for a pair that really is binary; text pairs in the same run keep the
    // abbreviation the caller computed.
    let hlen = if opts.binary && an.binary {
        an.src_id.kind().len_in_hex()
    } else {
        hlen
    };

    // `an.src_id`/`an.dst_id`, not the delta's: the patch runs after
    // `diff_fill_oid_info()`, so a worktree side names the hash git computed from the
    // file rather than the null id the raw listing printed for it.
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

    // `builtin_diff()` only emits the header once it has something to attach to it. A
    // stat-dirty file whose bytes and mode are unchanged produces nothing.
    let must_show = !d.old_valid()
        || !d.new_valid()
        || d.src_mode != d.dst_mode
        || an.binary
        || an.hunks.is_some()
        // `fill_metainfo()`'s `*must_show_header`: a rename, a copy and a `-B`-broken
        // pair all carry a header of their own, so the section shows even when the two
        // sides turn out identical (an exact `R100` has no hunks at all).
        || d.rename.is_some()
        || d.score != 0
        || (an.changed && content_differs);
    if !must_show {
        return;
    }

    out.extend_from_slice(b"diff --git ");
    out.extend_from_slice(&quote_two(pa, &src_path, pb, &path));
    out.push(b'\n');

    // `fill_metainfo()` (diff.c:4875): the rename/copy/rewrite block precedes the
    // create/delete/mode lines.
    match d.status() {
        st @ (b'R' | b'C') => {
            let verb = if st == b'C' { "copy" } else { "rename" };
            out.extend_from_slice(
                format!(
                    "similarity index {}%\n{verb} from ",
                    diffcore_rename::similarity_index(d.score)
                )
                .as_bytes(),
            );
            out.extend_from_slice(&quoted_name(&src_path));
            out.extend_from_slice(format!("\n{verb} to ").as_bytes());
            out.extend_from_slice(&quoted_name(&path));
            out.push(b'\n');
        }
        b'M' if d.score != 0 => {
            out.extend_from_slice(
                format!(
                    "dissimilarity index {}%\n",
                    diffcore_rename::similarity_index(d.score)
                )
                .as_bytes(),
            );
        }
        _ => {}
    }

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

    // The `index <old>..<new>[ <mode>]` line only appears when content differs.
    if content_differs {
        out.extend_from_slice(b"index ");
        out.extend_from_slice(old_hash.as_bytes());
        out.extend_from_slice(b"..");
        out.extend_from_slice(new_hash.as_bytes());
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
        quote_one(pa, &src_path)
    } else {
        b"/dev/null".to_vec()
    };
    let new_label = if d.new_valid() {
        quote_one(pb, &path)
    } else {
        b"/dev/null".to_vec()
    };

    // A pair whose driver converted both sides is not binary as far as
    // `builtin_diff()` is concerned (diff.c:3557-3560), even though
    // `diff_filespec_is_binary()` still says so — which is why the stat family keeps
    // calling it `Bin` while the patch shows hunks. [`analyze_index_delta`] records
    // that by handing back a hunk body beside `binary: true`.
    if an.binary && an.hunks.is_none() {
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
        emit_file_line(out, b"--- ", &old_label);
        emit_file_line(out, b"+++ ", &new_label);
        // The hunk buffer already carries git's canonical `+`/`-`/` ` markers.
        out.extend_from_slice(hunks);
    }
}

/// `DIFF_SYMBOL_FILEPAIR_{MINUS,PLUS}`: a name containing a space gets a trailing tab so
/// the header stays unambiguously parseable.
fn emit_file_line(out: &mut Vec<u8>, lead: &[u8], label: &[u8]) {
    out.extend_from_slice(lead);
    out.extend_from_slice(label);
    if label.contains(&b' ') {
        out.push(b'\t');
    }
    out.push(b'\n');
}

