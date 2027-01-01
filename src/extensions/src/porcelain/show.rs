use anyhow::{bail, Context, Result};
use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use gix::bstr::{BStr, ByteSlice};
use gix::diff::blob::unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader};
use gix::diff::blob::{diff_with_slider_heuristics, Algorithm, InternedInput, UnifiedDiff};
use gix::hash::ObjectId;
use gix::object::tree::diff::ChangeDetached;
use gix::objs::tree::EntryKind;
use gix::objs::{Kind, TreeRefIter};
use gix::prelude::ObjectIdExt;
use gix::revision::plumbing::Spec as RevSpec;

use super::filespec::{content_of, fill_mmfile_again, is_binary, populate};
use super::diff_color;
use super::diffstat::{self, StatWidths};
use super::line_log;
use super::log::{parse_date_mode, DateMode, DecorateStyle, Decorations, Mailmap, Pretty};

/// git's `MINIMUM_ABBREV`: the shortest id `--abbrev=<n>` may ask for, and the width
/// the all-zero side of an `index`/raw line is padded to when nothing longer is set.
const MINIMUM_ABBREV: usize = 4;

/// git's `DEFAULT_ABBREV`, the length a valueless `--abbrev` selects.
const DEFAULT_ABBREV: usize = 7;

/// `git show` — show one or more objects (commit, tree, blob, or annotated tag).
///
/// Implemented invocation forms:
///   * `git show [<commit>]`  → a commit header in the selected pretty format,
///     followed by the selected diff output. A non-merge diffs against its first
///     parent (a root commit against the empty tree); a merge takes whichever
///     shape `--diff-merges` selected, defaulting to the dense combined diff.
///   * `git show <blob>`      → the raw blob bytes.
///   * `git show <tree>`      → `tree <name-as-given>` then the top-level entry
///     names, directories suffixed with `/`.
///   * `git show <tag>`       → the annotated-tag header, then the object it points to.
///
/// Pretty formats: every format `git log` renders, rendered by `git log`'s own
/// code. `cmd_show` runs the same `cmd_log_init` and prints each record through
/// the same `show_log()`/`pretty_print_commit()` pair, so the format is parsed by
/// [`super::log::get_commit_format`] and the header is written by
/// [`super::log::EntryRenderer`] — `medium`, `short`, `full`, `fuller`, `raw`,
/// `oneline`, `reference`, the mail formats `email`/`mboxrd`, and
/// `--format=`/`--pretty=` through the same placeholder expander, which prints a
/// placeholder `format_commit_one()` does not know as typed, in both commands.
///
/// The record separator follows from that parse: `get_commit_format` also answers
/// `show_log()`'s `use_terminator`, so `oneline`, `reference` and `tformat:`/
/// `--format=` end each record with the terminator byte while every other format
/// puts it *between* records (log-tree.c:776-793, 915-919). Under `-z` that byte
/// is a NUL in both places.
///
/// Header decoration and identity flags, shared with `git log` and rendered by
/// its code so the two commands emit identical bytes:
///   * `--decorate[=short|full|auto|no]` / `--no-decorate`, defaulting to
///     `log.decorate` and then to `auto`, with `--decorate-refs=<pattern>`,
///     `--decorate-refs-exclude=<pattern>`, `--clear-decorations`,
///     `log.excludeDecoration` and `log.initialDecorationSet` filtering which
///     refs may decorate
///   * `--use-mailmap`/`--mailmap` (and their `--no-` forms), defaulting to
///     `log.mailmap` (true), which resolves the `Author:` line through `.mailmap`
///   * `--source` / `--no-source`, annotating the header with the argument the
///     commit was reached from — the endpoint token for a range, with git's
///     parent-inheritance across a walk
///
/// `-L<start>,<end>:<file>` (and its `+<n>`/`-<n>`/`/<regex>/`/`:<funcname>`
/// spellings, repeatable) selects git's line-level history — the same machinery
/// `git log -L` uses, since `cmd_show` shares `cmd_log_init_finish`. Given a range
/// argument it becomes a walk and behaves exactly like `git log -L`; given a single
/// commit it keeps git's `no_walk` shape, where the pending commit's parents are
/// never parsed and the tracked ranges therefore print as a brand-new file (a merge
/// prints its header alone). See [`super::line_log`].
///
/// Diff output formats: `-p`/`--patch`, `--stat`, `--shortstat`, `--numstat`, `--raw`,
/// `--summary`, `--name-only`, `--name-status`, `-s`/`--no-patch`, `-q`/`--quiet`, and
/// the two combining `OPT_BITOP` spellings `--patch-with-stat` / `--patch-with-raw`,
/// which are exactly `-p --stat` and `-p --raw`.
/// Their interaction is git's, reproduced in [`Formats`]; `-q`/`--quiet` suppresses the
/// default patch but yields to any explicit format flag regardless of position (git
/// applies its NO_OUTPUT bit before the other diff flags parse). `--abbrev[=<n>]` and
/// `--no-abbrev` set the width of the ids the raw columns and the patch `index` line
/// carry, applied as a `core.abbrev` override — `--no-abbrev` is git's zero, so the raw
/// columns widen to the whole hash while the `index` line keeps the configured default.
///
/// The commit message is reprinted under a four-space indent with its tabs expanded
/// against the message's own left edge — git's `expand_tabs_in_log`, 8 by default —
/// so whatever the author lined up in columns survives the indent.
/// `--expand-tabs[=<n>]` and `--no-expand-tabs` change or disable that.
///
/// The patch uses git's default settings: Myers diff with the indent (slider)
/// heuristic, three lines of context, `@@`-hunk function-context, binary-file
/// detection, and the `\ No newline at end of file` marker.
///
/// Color is `diffopt.use_color`: `--color[=<when>]`, `--no-color`, and the two
/// spellings that set it to `GIT_COLOR_ALWAYS` in `diff_opt_word_diff()`
/// (`--color-words[=<re>]`, `--word-diff=color`) share the one slot, last wins, and
/// `color.diff`/`color.ui` decide when none of them is given. `log_tree_commit()`
/// hands the header the same `o->use_color`, so it paints the whole record: the
/// `commit <id>` line, the decorations, the patch body, the diffstat graph, a
/// merge's combined sections, and the `tag`/`tree` header lines alike.
///
/// `--word-diff=plain` and `=porcelain`, which need no colour, are rendered.
///
/// A merge commit's diff is `log_tree_diff()`'s (log-tree.c:1131-1173), selected by
/// `--diff-merges=<mode>` and its shorthands `-m`, `-c`, `--cc`, `--dd` and
/// `--no-diff-merges`, and defaulted by `show_setup_revisions_tweak()`
/// (builtin/log.c:651-659) to `dense-combined` — or to `first-parent` under
/// `--first-parent`, which also upgrades an explicit `separate` to `first-parent`.
/// `off`/`none` prints the header alone; `separate` repeats the whole record once
/// per parent with `show_log()`'s ` (from <oid>)` insert; `combined` and
/// `dense-combined` print one `diff --combined` / `diff --cc` section set, with the
/// count formats measured against the first parent and printed ahead of the
/// combined raw block (`diff_tree_combined()`, combine-diff.c:1600-1610).
/// `--remerge-diff` / `--diff-merges=remerge` re-runs the merge with merge-ort and
/// diffs its result tree against the tree the merge really recorded
/// (`do_remerge_diff()`, log-tree.c:1027-1090), so the patch is what the committer
/// changed on top of a mechanical merge. The re-run writes objects, and they go to
/// a scratch object directory that is discarded afterwards — see
/// [`crate::tmp_objdir`] and [`remerge_side`]. An octopus merge is skipped with
/// git's own warning (log-tree.c:1135-1141). `--combined-all-paths` is applied:
/// `show_raw_diff()`'s per-parent path columns and `show_combined_header()`'s
/// per-parent `--- a/<path>` lines are both emitted. With rename detection on (the
/// porcelain default), `find_paths_generic()` diffs each parent on its own, so a
/// parent that renamed or copied the file (`filename_changed()`) is named by its own
/// path and every other column is the result path.
///
/// `--check` is `DIFF_FORMAT_CHECKDIFF`, which `diff_setup_done()` lets clear every
/// other output format: the record becomes its header and the whitespace report,
/// and `diff_result_code()`'s `02` bit lands in the exit status. `--exit-code` is
/// the `01` bit, and it makes `log_tree_diff()`'s `all_need_diff` true on its own,
/// so the change queue is built even under `-s`. Neither is set by a merge under a
/// combined mode, which is what `diff_tree_combined()` leaves alone.
///
/// `--line-prefix=<s>` is `diff_line_prefix()`, written in front of every emitted
/// line including the header — except a merge's combined `--name-only`/
/// `--name-status` records, which `show_raw_diff()` leaves unprefixed
/// (combine-diff.c:1244). It is refused beside `-z`: git prefixes each
/// NUL-terminated *record* rather than each NUL, which a whole-buffer pass cannot
/// reproduce for the three-field rename form.
///
/// `-S`/`-G` filtering takes `--pickaxe-all` (keep the whole queue once anything
/// matched) and `--pickaxe-regex` (promote `-S`'s literal to a regular expression).
/// It reaches a merge's combined sections too: `find_paths_generic()` runs
/// `diffcore_std()` against each parent and intersects what survives, so a path is
/// kept only where it hit against every parent.
/// `--no-rename-empty` turns off `record_if_better()`'s empty-blob pairing, so an
/// empty file that moved reports as a deletion plus an addition.
///
/// The diff formats `git diff` renders are shared: `--dirstat[=<params>]`,
/// `--dirstat-by-file`, `--cumulative`, `--compact-summary`, `--relative[=<path>]`
/// (narrowing every format, shortening only the writers `strip_prefix()` reaches),
/// `--diff-filter=<letters>` (which also clears `always_show_header`, so a commit
/// the filter empties prints nothing), `--output-indicator-{new,old,context}` and
/// `--ws-error-highlight=<kind>`.
///
/// Deviations, surfaced rather than faked:
///   * `--stat` is the shared [`super::diffstat`] port of `show_stats()`: the name
///     column is measured in display columns and the total width comes from
///     `term_columns()` (`$COLUMNS`, else 80 — there is no `TIOCGWINSZ` probe), with
///     `--stat-width`/`--stat=<w>`, `--stat-name-width`, `--stat-graph-width`,
///     `--stat-count` and the `diff.statNameWidth`/`diff.statGraphWidth` config all
///     honored.
///
/// Revision arguments accept the full walk grammar: plain names are shown directly
/// (deduplicated per commit, in argument order), while anything that excludes drives a
/// revision walk instead — `cmd_show` starts with `rev.no_walk = 1` and
/// `add_pending_object_with_path()` clears it as soon as a pending object carries
/// `UNINTERESTING`. That covers `^a`, the left side of a range (`a..b`), the merge
/// bases of a symmetric difference (`a...b`), the parents `a^!` and `a^-<n>` select,
/// and `--not`,
/// which flips the sense of every revision after it (and is undone by a second
/// `--not`). Under a walk the pending objects are peeled through their tag chain and
/// anything that is not a commit — a tree, a blob — contributes nothing, while `a^@`
/// stays a no-walk record of the parents themselves. All three marks are decoded by
/// [`crate::objname::parents_only`] *before* the revision parser sees the operand,
/// because they are `handle_revision_arg_1()`'s own grammar (revision.c:2178-2207)
/// rather than the parser's — `get_oid_1()` has no case for any of them. The walk itself is `git log`'s
/// (see [`super::log::walk`]), because `cmd_show` hands its pending list to
/// `cmd_log_walk`: a commit-date-ordered frontier whose ties break by the order tips
/// and parents entered it, reordered by `--topo-order`/`--date-order` and reversed by
/// `--reverse`. Pathspecs after `--` limit each commit's diff by plain path prefix
/// (pathspec magic is not interpreted).
///
/// The ref-selecting pseudo-options are accepted too — `--all`, `--branches`,
/// `--tags`, `--remotes` (each optionally `=<glob>`), `--glob=<glob>` and the
/// `--exclude=<glob>` patterns the next of them consumes — pending their refs at the
/// argument position they were written at, and counting as `rev_input_given` so the
/// implicit `HEAD` is not added on top. `--no-walk[=(sorted|unsorted)]` and
/// `--do-walk` set and clear `no_walk` positionally against the revision arguments
/// that clear it; `unsorted_input` never reaches `cmd_show`'s own pending loop, so
/// `sorted` and `unsorted` are indistinguishable here. `handle_one_ref()` pends the
/// object each ref *names*, with no peeling (revision.c:1625-1637), so a ref on an
/// annotated tag reaches `cmd_show`'s `case OBJ_TAG:` and prints its `tag <name>`
/// block; only the walk, which peels in `prepare_revision_walk()`, sees through it.
/// `-g`/`--walk-reflogs` hands each commit named after it to the reflog walk
/// instead of the pending list, so it prints only once a count or an exclusion
/// has cleared `no_walk`, and then each entry carries its reflog selector
/// ([`super::log::reflog_walk`]); a ref-selecting option after `-g` is not
/// ported. Every flag not listed above is rejected explicitly.
pub fn show(args: &[String]) -> Result<ExitCode> {
    let mut specs: Vec<&str> = Vec::new();
    // `--stdin`: further revisions, one per line, read after the command line is
    // scanned. The JetBrains client uses it to ask about a batch of commits.
    let mut read_stdin = false;
    // Owns the lines so `specs` can borrow them alongside the argument slices.
    let stdin_text: String;
    let mut pathspecs: Vec<Vec<u8>> = Vec::new();
    // `--full-diff` (`revs->full_diff`, revision.c:2654-2656): the pathspec still
    // limits the walk, but `setup_revisions()` no longer copies it into
    // `revs->diffopt.pathspec` (revision.c:3165-3167), so each record's diff
    // covers the whole tree.
    let mut full_diff = false;
    let mut formats = Formats::default();
    // `-z` (`diffopt.line_termination = 0`): NUL-terminated records with raw paths.
    let mut z = false;
    let mut pretty = Pretty::Medium;
    // `get_commit_format`'s second half: whether the format terminates each
    // record (`oneline`, `reference`, `tformat:`/`--format=`) or separates them
    // (every built-in header format and `format:`). `show_log()` reads it as
    // `rev->use_terminator` (log-tree.c:776, 915).
    let mut terminator = false;
    // `rev->pretty_given`, which is what decides whether notes show by default.
    let mut pretty_given = false;
    // `--[no-]encode-email-headers`; `None` leaves `format.encodeEmailHeaders`
    // (and its `default_encode_email_headers = 1`) in charge.
    let mut encode_email_headers: Option<bool> = None;
    let mut notes_opt = super::notes::DisplayOpt::default();
    let mut show_notes_by_default = false;
    let mut after_dashdash = false;
    // `setup_revisions()`'s `seen_end_of_options` (revision.c:3049, :3100-3103):
    // once `--end-of-options` is read every later word but `--` is a revision,
    // however it is spelled, so `git show --end-of-options -x` shows a branch `-x`.
    let mut seen_end_of_options = false;
    // `setup_revisions()`'s `seen_dashdash`, which it establishes in a scan of
    // the whole argument vector *before* it resolves anything — so it is in
    // force for the arguments in front of the separator as well, unlike
    // `after_dashdash` above.
    let seen_dashdash = args.iter().any(|a| a == "--");
    // `--not` (`setup_revisions`' `flags ^= UNINTERESTING | BOTTOM`): a toggle that
    // reverses the sense of every revision after it, so `--not A` excludes `A` and a
    // second `--not` restores the positive reading. Recorded per revision in
    // `spec_negated`, since the toggle's state at the time a token is read is what
    // decides that token's side.
    let mut negate_revs = false;
    let mut spec_negated: Vec<bool> = Vec::new();
    // Display config shared with `git log`, overridable on the command line. The
    // config defaults are resolved after the repo is discovered; these hold the
    // CLI overrides in the meantime (`None` = fall back to config).
    let mut cli_abbrev: Option<bool> = None;
    // `--abbrev[=<n>]` (`revs->abbrev`), clamped and applied after the repo is open;
    // `--no-abbrev` is git's zero, which prints whole ids everywhere but the `index`
    // line.
    let mut abbrev_len: Option<usize> = None;
    let mut abbrev_raw: Option<String> = None;
    let mut no_abbrev = false;
    let mut cli_date: Option<DateMode> = None;
    let mut force_root = false;
    let mut first_parent = false;
    // `--diff-merges=<mode>` and its shorthands `-m`/`-c`/`--cc`/`--dd`/
    // `--no-diff-merges` (diff-merges.c:119-151). `None` is git's
    // `revs->explicit_diff_merges == 0`, which is what lets
    // `show_setup_revisions_tweak()` pick a default; any spelling sets it, and
    // the last one wins.
    let mut diff_merges: Option<super::log::DiffMerges> = None;
    // `set_remerge_diff()`. The mode is recorded separately from
    // [`super::log::DiffMerges`] because `revs->remerge_diff` is a separate field
    // in git too: `set_remerge_diff()` raises it *and* leaves the separate-merges
    // mode set (diff-merges.c:65), and `log_tree_diff()` tests it ahead of both
    // `combine_merges` and `separate_merges` (log-tree.c:1134).
    let mut remerge = false;
    // `--combined-all-paths` (`revs->combined_all_paths`). Only the arity rule
    // `diff_merges_setup_revs()` enforces (diff-merges.c:184-185) is reproduced;
    // the flag itself is refused below, because the shared combined patch engine
    // prints one `--- a/<path>` rather than one per parent.
    let mut combined_all_paths = false;
    // `-q`/`--quiet`: git pre-sets DIFF_FORMAT_NO_OUTPUT before `setup_revisions`
    // parses the other diff-format flags, so it is position-independent (an explicit
    // `-p`/`--stat`/… overrides it) rather than order-sensitive like `-s`. Tracked
    // as its own flag (last `--quiet`/`--no-quiet` wins) and folded into `no_output`
    // after parsing.
    let mut quiet = false;
    // Pickaxe search (`-S<string>` / `-G<regex>`), which limits the shown diff to
    // the file pairs whose change text matches — git-fuzzy's in-commit search uses
    // `-G <query>`. `pending_pickaxe` holds the kind while the separate value form
    // (`-G` then the query in the next argv token) waits for that value.
    let mut pickaxe_s: Option<String> = None;
    let mut pickaxe_g: Option<String> = None;
    let mut pending_pickaxe: Option<char> = None;
    // `-O<file>` (`OPT_FILENAME('O', …, &options->orderfile)`), over the
    // `diff.orderFile` default; `pending_order` is the separate value form.
    let mut order_cli: Option<String> = None;
    // Whether a `-O` assigned the slot: `-O ''` stores NULL over the configured
    // file, while a missing `:(optional)<file>` leaves it (parse-options.c:223-233).
    let mut order_assigned = false;
    let mut pending_order = false;
    // `-l <n>`, the separated spelling of `OPT_INTEGER('l', NULL,
    // &options->rename_limit, …)` (diff.c:6167): parse-options takes the next argv
    // entry when nothing is glued on.
    let mut pending_rename_limit = false;
    // `--find-object=<object-id>` (`diff_opt_find_object()`, diff.c:5501-5521), each
    // occurrence one more id in `opt->objfind`; resolved once the repository is
    // open. `pending_find_object` is the separated spelling.
    let mut find_object_specs: Vec<String> = Vec::new();
    let mut pending_find_object = false;
    // `--pickaxe-all` (`o->pickaxe_opts & DIFF_PICKAXE_ALL`) and `--pickaxe-regex`
    // (`DIFF_PICKAXE_REGEX`), the two knobs `diffcore_pickaxe()` reads beside the
    // needle itself: the first keeps the whole queue when any pair matched, the
    // second promotes `-S`'s literal to a regular expression.
    let mut pickaxe_all = false;
    let mut pickaxe_regex = false;
    // `-i` / `--regexp-ignore-case`: `DIFF_PICKAXE_IGNORE_CASE`, which `setup_revisions()`
    // sets alongside the grep filter's own ignore-case (revision.c:2690-2692).
    let mut pickaxe_icase = false;
    // `--line-prefix=<s>` (`diff_line_prefix()`): the string `emit_line_0()` writes
    // in front of every emitted line, header included.
    let mut line_prefix: Vec<u8> = Vec::new();
    // `--exit-code` (`o->flags.exit_with_status`): `diff_result_code()` sets the
    // `01` bit of the exit status when the run found changes. It also makes
    // `log_tree_diff()`'s `all_need_diff` true on its own, so the diff is computed
    // even with no output format asking for one.
    let mut exit_code = false;
    // `--stat` width geometry; seeded from config after repo discovery, then any
    // explicit `--stat*` flag below wins (git precedence).
    let mut stat_widths = StatWidths::default();
    // The patch-shaping options, handed to the shared renderer.
    let mut patch_opts = super::diff::PatchOpts::default();
    // `--ignore-submodules`, which overrides the configuration outright.
    let mut submodules: Option<super::diff::SubmoduleIgnore> = None;
    let mut anchors: Vec<String> = Vec::new();
    let mut pending_anchor = false;
    // Which prefix slots the command line wrote. `diff_setup()` installs the
    // configured prefixes before any option is parsed, so a slot an option wrote
    // keeps the option's value and the rest take the configuration's, which can
    // only be read once the repository is open.
    let mut src_prefix_given = false;
    let mut dst_prefix_given = false;
    // `--dirstat[=<params>]` / `--dirstat-by-file[=<params>]` / `--cumulative`
    // (`diff_opt_dirstat()`, diff.c), all of which also turn the format on.
    let mut dirstat = super::diff_files::DirStat::default();
    // `--compact-summary` (`diff_opt_compact_summary()`, diff.c), which also turns
    // `--stat` on; `--no-compact-summary` clears only the annotation.
    let mut compact_summary = false;
    // `--relative[=<path>]` / `--no-relative` (`diff_opt_relative()`): the prefix the
    // reported set is narrowed to, and which `strip_prefix()` then removes from the
    // patch, raw, name and stat writers — but not from `--summary` or `--dirstat`.
    let mut relative: Option<Option<String>> = None;
    let mut no_relative_given = false;
    // `--color-moved*` / `--word-diff*` / `--color-words`, resolved against
    // `diff.colorMoved` / `diff.colorMovedWS` / `diff.wordRegex` after discovery.
    let mut move_word = diff_color::MoveWordOpts::default();
    // `diffopt.use_color` as the command line leaves it: `--color[=<when>]` and
    // `--no-color` write it, and so do the two color spellings of that family
    // (`GIT_COLOR_ALWAYS`) — one slot, so the last of them wins. `None` leaves
    // `color.diff`/`color.ui` in charge.
    let mut color: Option<diff_color::ColorWhen> = None;
    // Set while a separated `--color-moved-ws` / `--word-diff-regex` waits for its
    // value, and likewise for `--output-indicator-*` and `--ws-error-highlight`.
    let mut pending_move_word: Option<String> = None;
    let mut pending_indicator: Option<&'static str> = None;
    let mut pending_ws_error_highlight = false;
    // `--ws-error-highlight=<kind>`; `None` leaves `diff.wsErrorHighlight` to decide.
    let mut ws_error_highlight: Option<u32> = None;
    // `--decorate[=<style>]` / `--no-decorate`, shared with `git log`. `None` means
    // no flag was given, so `log.decorate` (and then git's `auto` default) decides.
    let mut cli_decorate: Option<DecorateStyle> = None;
    // `--decorate-refs=<pattern>` / `--decorate-refs-exclude=<pattern>` (both
    // repeatable) and `--clear-decorations`, which empties them again and drops
    // git's default known-namespace include list.
    let mut decorate_refs: Vec<String> = Vec::new();
    let mut decorate_refs_exclude: Vec<String> = Vec::new();
    let mut default_decoration_filter = true;
    // Set while a `--decorate-refs`/`--decorate-refs-exclude` given in the
    // separate-value form waits for its pattern in the next argv token.
    let mut pending_decorate_refs: Option<bool> = None;
    // Set while a separated `-I` / `--ignore-matching-lines` waits for its pattern.
    let mut pending_ignore_regex = false;
    // `--show-signature` / `--no-show-signature` (`rev_info.show_signature`).
    let mut show_signature = false;
    // `--source`: annotate each shown commit with the argument it was reached
    // from (`\t<source>` after the hash), as `git log --source` does.
    let mut source_mode = false;
    // `--use-mailmap`/`--mailmap`: `None` until a flag is seen, then `log.mailmap`
    // supplies the default.
    let mut cli_mailmap: Option<bool> = None;
    // `-L<range>:<file>`, repeatable: line-level history (see `line_log`). Shared
    // with `git log` — `cmd_show` runs the same `cmd_log_init_finish`.
    let mut line_ranges: Vec<String> = Vec::new();
    let mut pending_line_range = false;
    // `cmd_show` starts with `rev.no_walk = 1` and hands the pending list to
    // `cmd_log_walk` only when something cleared it — an UNINTERESTING object
    // (`^<rev>`, a range, `<rev>^!`) or an explicit `--do-walk`. A later
    // `--no-walk` sets it again, so the flag is positional on both sides.
    // `unsorted_input` never reaches `cmd_show`'s own loop, which is why
    // `--no-walk=sorted` and `--no-walk=unsorted` are indistinguishable here.
    let mut no_walk = true;
    // How many revision arguments stood ahead of the last `--no-walk`.
    let mut no_walk_from = 0;
    // `revs->ignore_missing` (revision.c:2714).
    let mut ignore_missing = false;
    // The first option this port does not parse itself. `cmd_show()` hands a walk to
    // `cmd_log_walk()` (builtin/log.c:696-701), so once a range has cleared `no_walk`
    // the whole command line goes to `git log`'s parser under `Flavor::Show`, which
    // knows it; while `no_walk` stands it is still refused.
    let mut unparsed: Option<&str> = None;
    // `revs->max_count`: -1 (unlimited) in git; `None` here.
    let mut max_count: Option<usize> = None;
    // `-n <n>`: the count lives in the next argv slot.
    // `handle_revision_opt()`'s count-and-age state; see [`crate::revopt`].
    let mut counts = crate::revopt::Counts::default();
    // Set when the word just read spent the following argv slot on its value.
    let mut consumed_next = false;
    // `--all`, `--branches`/`--tags`/`--remotes`, `--glob` and the `--exclude`
    // patterns they consume, slotted at the argument index they were written at
    // so their tips land where `setup_revisions()` pends them.
    let mut ref_selections: Vec<super::log::RefSelection> = Vec::new();
    let mut ref_excludes: Vec<String> = Vec::new();
    // Set while a detached `--glob <pattern>` (`Some(true)`) or
    // `--exclude <pattern>` (`Some(false)`) waits for its value.
    let mut pending_ref_value: Option<bool> = None;
    // The options `setup_revisions()` is handed, each with the number of operands
    // read before it — what the filename fallback below refuses when one stands
    // after the first path. See `log`'s copy of the same record.
    let mut setup_opts: Vec<(usize, &str)> = Vec::new();
    // `--reverse`: reverses `cmd_log_walk`'s output. Inert while `no_walk` holds,
    // because `cmd_show` prints its pending list without consulting it.
    let mut reverse = false;
    // `--graph` / `--no-graph` (revision.c:2653-2658): the last one wins.
    let mut graph = false;
    // `-g`/`--walk-reflogs` (`init_reflog_walk()`): the revision slot it stood at,
    // and how many ref-set options had been read by then. A commit operand read
    // after it is handed to `add_reflog_for_walk()` instead of the pending list
    // (revision.c:305-318), so `cmd_show`'s pending loop never sees it; only a
    // cleared `no_walk` sends the reflog to `cmd_log_walk()`.
    let mut reflog_from: Option<(usize, usize)> = None;
    // `--log-size` (`revs->show_log_size`, revision.c:2668-2669).
    let mut log_size = false;
    // `--topo-order` / `--date-order`, applied to the walk a cleared `no_walk`
    // hands to `cmd_log_walk`.
    let mut order = super::log::Order::Default;
    // `--expand-tabs[=<n>]` / `--no-expand-tabs`; `None` keeps the indented
    // formats on git's `expand_tabs_in_log_default` of 8.
    let mut expand_tabs: Option<usize> = None;
    // `git_log_output_encoding` (environment.c:51), set by `--encoding=<enc>`.
    let mut log_encoding: Option<String> = None;

    // `parse_short_opt()`'s character loop (parse-options.c:426-461) over the
    // *diff* table, the one `setup_revisions()` reaches through
    // `diff_opt_parse()` — this is what makes `git show -sp` the same as
    // `-s -p`. A character the diff table does not claim ends the clump and
    // rides on in the synthetic `-<rest>` token (parse-options.c:1095-1096),
    // which is what `handle_revision_opt()`'s whole-word `strcmp()`s see.
    //
    // `builtin_log_options`' own `-q` and `-L` are deliberately *not* in this
    // table, and the rewrite only touches a word the diff table owns from end
    // to end — see [`crate::parseopt::expand_short_owned_words`] for why the
    // two passes cannot be merged into one.
    let expanded =
        crate::parseopt::expand_short_owned_words(args, super::diff::DIFF_SHORT_OPTS);
    let args = &expanded[..];

    // `cmd_show()` runs `git_log_config()` before it parses an option
    // (builtin/log.c:674, :693), and `log.diffMerges` moves the setter `-m` and
    // `--diff-merges=on|m` run.
    let merges_default = super::log::diff_merges_config_gently();
    for (idx, a) in args.iter().enumerate() {
        if std::mem::take(&mut consumed_next) {
            continue;
        }
        let s = a.as_str();
        // parse_options_step()'s `internal_help`. `git show` is `builtin/log.c`,
        // so the block it prints is `git log`'s — on stdout at exit 0.
        if !after_dashdash && !seen_end_of_options && s == "-h" {
            return Ok(super::show_usage(super::log::USAGE));
        }
        // `--help-all` is the same block with the hidden `--i-still-use-this`
        // left in (`USAGE_FULL`), and `git show` shares that too.
        if !after_dashdash && !seen_end_of_options && s == "--help-all" {
            return Ok(super::show_usage(super::log::USAGE_ALL));
        }
        // Everything after `--` is a pathspec, even tokens that look like flags:
        // `git show -- --stat` limits by the path `--stat`, it does not enable stat.
        if after_dashdash {
            pathspecs.push(a.as_bytes().to_vec());
            continue;
        }
        let value_slot = pending_pickaxe.is_some()
            || pending_order
            || pending_rename_limit
            || pending_find_object
            || pending_line_range
            || pending_ignore_regex
            || pending_anchor
            || pending_move_word.is_some()
            || pending_indicator.is_some()
            || pending_ws_error_highlight
            || pending_decorate_refs.is_some()
            || pending_ref_value.is_some();
        // `if (!seen_end_of_options && *arg == '-')` (revision.c:3077): past
        // `--end-of-options` a word goes straight to handle_revision_arg().
        if !value_slot && seen_end_of_options && s != "--" {
            if crate::objname::is_parent_directory_pathspec(s, seen_dashdash) {
                pathspecs.push(s.as_bytes().to_vec());
                continue;
            }
            if super::log::argument_surely_excludes(s, negate_revs) {
                no_walk = false;
            }
            specs.push(s);
            spec_negated.push(negate_revs);
            continue;
        }
        if !value_slot && s == "--end-of-options" {
            seen_end_of_options = true;
            continue;
        }
        if !value_slot && s.starts_with('-') && s != "--" && !super::log::log_parse_options_word(s) {
            setup_opts.push((specs.len(), s));
        }
        // A short option that spends the *next* argv slot on its value, with no
        // slot left to spend: `get_arg()` (parse-options.c:59-60) — or, for `-n`,
        // `handle_revision_opt()`'s own `argc <= 1` check (revision.c) — refuses it
        // ahead of the option's own arm, so `git show -S` is a usage error and not
        // a search for the empty string.
        //
        // `--` in the value slot is not a value: `setup_revisions()` cuts the
        // option region at the separator (`argv[i] = NULL; argc = i;`,
        // `revision.c`) before it parses anything, which is why `git show -S --`
        // is the same refusal. `-L` is exempt because it is `builtin_log_options`'
        // own entry, read in stage 1 where the separator is still an ordinary
        // slot — and the table below declines it for exactly that reason.
        //
        // The two tables that decide which refusal and which status live in
        // [`super::blame::trailing_option_missing_value`]: `-S`, `-G`, `-I`, `-O`
        // and `-l` are parse-options' ``switch `<c>' requires a value`` at 129,
        // `-n` is `revision.c`'s `error: -n requires an argument` at 128.
        let value_slot_empty = idx + 1 == args.len() || args[idx + 1] == "--";
        if value_slot_empty && s.starts_with('-') && !s.starts_with("--") {
            if let Some(code) = super::blame::trailing_option_missing_value(s)? {
                return Ok(code);
            }
        }
        if let Some(kind) = pending_pickaxe.take() {
            match kind {
                'S' => pickaxe_s = Some(a.clone()),
                _ => pickaxe_g = Some(a.clone()),
            }
            continue;
        }
        if std::mem::take(&mut pending_order) {
            order_assigned |= crate::parseopt::opt_filename(&mut order_cli, a, crate::parseopt::discovered_prefix)?;
            continue;
        }
        if std::mem::take(&mut pending_find_object) {
            find_object_specs.push(a.clone());
            continue;
        }
        if std::mem::take(&mut pending_rename_limit) {
            match super::diff::parse_rename_limit(a) {
                Ok(n) => patch_opts.rename_limit = n,
                Err(code) => return Ok(code),
            }
            continue;
        }
        // The value checks `diff_opt_parse`'s callbacks run as each option is seen.
        // `cmd_show` runs the same `cmd_log_init_finish` as `git log`, so a diff
        // option's value is validated here whether or not this command renders it.
        if let Some(line) = super::diff_optval::reject(s) {
            eprintln!("{line}");
            return Ok(ExitCode::from(129));
        }
        // `handle_revision_opt()`'s count-and-age arm (revision.c:2341-2399),
        // shared with every other walking verb. Each spelling takes its value
        // attached or in the next argv slot (`parse_long_opt()`,
        // diff.c:5380-5399); `consumed_next` is how this loop, which has no
        // index of its own, skips that slot. See [`crate::revopt`].
        match counts.parse(args, idx) {
            Some(Ok(hit)) => {
                max_count = counts.max_count;
                if counts.no_walk_cleared {
                    no_walk = false;
                }
                consumed_next = hit.consumed == 2;
                continue;
            }
            // `-n` alone is `error()`, not `die()`; `trailing_option_missing_value`
            // above already answered the end-of-argv case, so this is the `--`
            // value slot.
            Some(Err(message)) if message.starts_with('-') => {
                eprintln!("error: {message}");
                return Ok(ExitCode::from(128));
            }
            Some(Err(message)) => crate::git_fatal!("{message}"),
            None => {}
        }
        if std::mem::take(&mut pending_anchor) {
            patch_opts.algorithm = Some(gix::diff::blob::Algorithm::Patience);
            anchors.push(a.clone());
            continue;
        }
        if std::mem::take(&mut pending_line_range) {
            line_ranges.push(a.clone());
            continue;
        }
        if std::mem::take(&mut pending_ignore_regex) {
            match super::diff_pickaxe::compile_regex(a.as_bytes()) {
                Ok(re) => patch_opts.ignore_lines.push(super::diff_pickaxe::Needle::Regex(re)),
                Err(_) => {
                    eprintln!("error: invalid regex given to -I: '{a}'");
                    return Ok(ExitCode::from(129));
                }
            }
            continue;
        }
        if let Some(flag) = pending_move_word.take() {
            if let Some(Err(msg)) = move_word.parse_flag(&format!("{flag}={a}"), &mut color)
            {
                eprintln!("{msg}");
                return Ok(ExitCode::from(129));
            }
            continue;
        }
        if let Some(name) = pending_indicator.take() {
            if let Err(msg) = set_indicator(&mut patch_opts, name, a) {
                eprintln!("{msg}");
                return Ok(ExitCode::from(129));
            }
            continue;
        }
        if std::mem::take(&mut pending_ws_error_highlight) {
            match diff_color::parse_ws_error_highlight(a) {
                Ok(v) => ws_error_highlight = Some(v),
                Err(accepted) => {
                    eprintln!("error: unknown value after ws-error-highlight={}", &a[..accepted]);
                    return Ok(ExitCode::from(129));
                }
            }
            continue;
        }
        if let Some(include) = pending_decorate_refs.take() {
            if include {
                decorate_refs.push(a.clone());
            } else {
                decorate_refs_exclude.push(a.clone());
            }
            continue;
        }
        if let Some(is_glob) = pending_ref_value.take() {
            if is_glob {
                if negate_revs {
                    no_walk = false;
                }
                ref_selections.push(super::log::RefSelection::new(
                    specs.len(),
                    super::log::RefSelector::Glob,
                    Some(s),
                    std::mem::take(&mut ref_excludes),
                    negate_revs,
                ));
            } else {
                ref_excludes.push(a.clone());
            }
            continue;
        }
        match s {
            "-S" => pending_pickaxe = Some('S'),
            "-G" => pending_pickaxe = Some('G'),
            "-O" => pending_order = true,
            // `-l<n>`: `options->rename_limit` (diff.c:6167), which `diff_setup_done()`
            // only replaces with `diff.renameLimit` while it is negative
            // (diff.c:5317-5318).
            "-l" => pending_rename_limit = true,
            s if s.len() > 2 && s.starts_with("-l") => match super::diff::parse_rename_limit(&s[2..]) {
                Ok(n) => patch_opts.rename_limit = n,
                Err(code) => return Ok(code),
            },
            s if s.starts_with("-O") => {
                order_assigned |= crate::parseopt::opt_filename(&mut order_cli, &s[2..], crate::parseopt::discovered_prefix)?;
            }
            "-L" => pending_line_range = true,
            "--" => after_dashdash = true,
            "-p" | "-u" | "--patch" => formats.patch = true,
            // `-s` resets the diff output format rather than adding to it, which is
            // why `-s --name-only` and `--name-only -s` behave differently.
            "-s" | "--no-patch" => formats = Formats::only_no_output(),
            // `-q`/`--quiet` (position-independent, unlike `-s`): folded into
            // `no_output` after parsing so an explicit `-p`/`--stat` still wins.
            "-q" | "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            // `--check`: `DIFF_FORMAT_CHECKDIFF` (diff.c). Declared
            // `PARSE_OPT_NONEG`, so there is no `--no-check`.
            "--check" => formats.check = true,
            // `--exit-code` is an `OPT_BOOL` (diff.c:6256), so its negation exists
            // and the last spelling on the line wins.
            "--exit-code" => exit_code = true,
            "--no-exit-code" => exit_code = false,
            "--name-only" => formats.name_only = true,
            "--name-status" => formats.name_status = true,
            "-z" => z = true,
            "--stdin" => read_stdin = true,
            "--not" => negate_revs = !negate_revs,
            "--ignore-missing" => ignore_missing = true,
            "--numstat" => formats.numstat = true,
            "--shortstat" => formats.shortstat = true,
            "--summary" => formats.summary = true,
            "--raw" => formats.raw = true,
            // `diff_opt_parse`'s two combining spellings: each `OPT_BITOP` sets
            // its own format bit *and* `DIFF_FORMAT_PATCH`, so they are exactly
            // `-p --raw` and `-p --stat`.
            "--patch-with-raw" => {
                formats.patch = true;
                formats.raw = true;
            }
            "--patch-with-stat" => {
                formats.patch = true;
                formats.stat = true;
            }
            "--stat" => formats.stat = true,
            "--oneline" => {
                pretty = Pretty::Oneline;
                terminator = true;
                pretty_given = true;
                // git`s `--oneline` is `--pretty=oneline --abbrev-commit`.
                cli_abbrev = Some(true);
            }
            // `--notes[=<ref>]`/`--show-notes[=<ref>]`/`--no-notes`, as `git log`
            // takes them: a later flag overrides an earlier one.
            "--notes" | "--show-notes" => {
                notes_opt.enable_default();
                notes_opt.given = true;
            }
            // The deprecated `--show-notes=<ref>` keeps the default tree beside the
            // ref it names; `--notes=<ref>` replaces it. `--standard-notes` puts it
            // back and `--no-standard-notes` takes it away without counting as a
            // `--notes` of its own.
            "--standard-notes" => {
                notes_opt.standard();
                notes_opt.given = true;
            }
            "--no-standard-notes" => notes_opt.no_standard(),
            // `revs->show_notes_by_default` (revision.c:2599-2600), read at the
            // end of `setup_revisions()` below.
            "--show-notes-by-default" => show_notes_by_default = true,
            a if a.starts_with("--show-notes=") => {
                notes_opt.enable_ref_show(&a["--show-notes=".len()..]);
                notes_opt.given = true;
            }
            "--no-notes" | "--no-show-notes" => {
                notes_opt.disable();
                notes_opt.given = true;
            }
            // `log.abbrevCommit`/`log.date`/`log.showRoot` overrides, mirroring
            // `git log`. There is no `--no-root`; `--root` only forces it on.
            // `--encoding=<enc>`: `git_log_output_encoding`, the charset
            // `repo_logmsg_reencode()` re-codes each commit into before `show_log()`
            // reads it. `none` is git's empty string (builtin/log.c:180-185), which
            // means "print the stored bytes". Same slot `git log` fills, and the same
            // re-coder below, so the two commands cannot drift.
            s if s.starts_with("--encoding=") => {
                let v = &s["--encoding=".len()..];
                log_encoding =
                    Some(if v == "none" { String::new() } else { v.to_string() });
            }
            "--abbrev-commit" => cli_abbrev = Some(true),
            "--no-abbrev-commit" => cli_abbrev = Some(false),
            "--root" => force_root = true,
            // `--first-parent`: follow only the first parent in a walk, and show a
            // merge as a plain diff against its first parent instead of the dense
            // combined (`--cc`) diff. A no-op for a single non-merge commit.
            "--first-parent" => first_parent = true,
            "--pickaxe-all" => pickaxe_all = true,
            "--find-object" => pending_find_object = true,
            s if s.starts_with("--find-object=") => find_object_specs.push(s["--find-object=".len()..].to_string()),
            "--pickaxe-regex" => pickaxe_regex = true,
            "-i" | "--regexp-ignore-case" => pickaxe_icase = true,
            // The grep dialect flags beside it (revision.c:2686-2696) only choose
            // `grep_filter.pattern_type_option`, which a diff never reads.
            "-E" | "--extended-regexp" | "-F" | "--fixed-strings" | "-P" | "--perl-regexp" | "--basic-regexp" => {}
            // `diff_merges_parse_opts()` (diff-merges.c:119-151): each spelling
            // selects one of `func_by_opt()`'s modes and raises
            // `revs->explicit_diff_merges`, so the last one on the line wins and
            // the `cmd_show` tweak below stops supplying a default.
            //
            // `-m` runs `set_to_default()` — `set_separate` unless
            // `log.diffMerges` moved it — and then clears `merges_need_diff`. That
            // clearing cannot matter here: `cmd_show` sets `rev.diff = 1`
            // unconditionally (builtin/log.c:686), so `log_tree_diff()`'s
            // `all_need_diff` is already true and the merge is diffed either way.
            "-m" => {
                let (mode, re) = merges_default.mode();
                diff_merges = Some(mode);
                remerge = re;
                combined_all_paths = false;
            }
            "-c" => {
                diff_merges = Some(super::log::DiffMerges::Combined);
                remerge = false;
                combined_all_paths = false;
            }
            "--cc" => {
                diff_merges = Some(super::log::DiffMerges::DenseCombined);
                remerge = false;
                combined_all_paths = false;
            }
            "--dd" => {
                diff_merges = Some(super::log::DiffMerges::FirstParent);
                remerge = false;
                combined_all_paths = false;
            }
            "--no-diff-merges" => {
                diff_merges = Some(super::log::DiffMerges::Off);
                remerge = false;
                combined_all_paths = false;
            }
            "--remerge-diff" => {
                diff_merges = Some(super::log::DiffMerges::Separate);
                remerge = true;
                combined_all_paths = false;
            }
            // `diff_tree_combined()` prints one `--- a/<path>` per parent under
            // `--combined-all-paths` (combine-diff.c), which the shared combined
            // patch engine does not carry; refused rather than dropped silently.
            // git's own arity rule comes first, so the message a bare one gets is
            // still git's.
            "--combined-all-paths" => combined_all_paths = true,
            // `sort_in_topological_order()` runs inside `prepare_revision_walk`,
            // which `cmd_show` only reaches once something cleared `no_walk` —
            // so these reorder a `git show <range>` and are inert otherwise.
            "--topo-order" => order = super::log::Order::Topo,
            "--date-order" => order = super::log::Order::Date,
            "--no-first-parent" => first_parent = false,
            // Ref decorations on the `commit <id>` / oneline header, exactly as
            // `git log` renders them (same filter, same ordering, same colors).
            "--decorate" => cli_decorate = Some(DecorateStyle::Short),
            "--no-decorate" => cli_decorate = Some(DecorateStyle::Off),
            "--decorate-refs" => pending_decorate_refs = Some(true),
            "--decorate-refs-exclude" => pending_decorate_refs = Some(false),
            // git's `clear_decorations_callback`: forget every pattern given so
            // far and stop applying the default namespace filter.
            "--clear-decorations" => {
                decorate_refs.clear();
                decorate_refs_exclude.clear();
                default_decoration_filter = false;
            }
            "--source" => source_mode = true,
            "--no-source" => source_mode = false,
            "--use-mailmap" | "--mailmap" => cli_mailmap = Some(true),
            "--no-use-mailmap" | "--no-mailmap" => cli_mailmap = Some(false),
            // `revs->encode_email_headers` (revision.c:2526-2529): the last
            // spelling on the line wins over `format.encodeEmailHeaders`.
            "--encode-email-headers" => encode_email_headers = Some(true),
            "--no-encode-email-headers" => encode_email_headers = Some(false),
            // `OPT_COLOR_FLAG` through `diff_opt_parse()`: bare `--color` is `always`,
            // and the value is `git_config_colorbool()`'s, compared case-insensitively.
            "--color" => color = Some(diff_color::ColorWhen::Always),
            "--no-color" => color = Some(diff_color::ColorWhen::Never),
            s if s.starts_with("--color=") => match diff_color::parse_color_when(&s["--color=".len()..]) {
                Some(when) => color = Some(when),
                None => {
                    eprintln!("error: option `color' expects \"always\", \"auto\", or \"never\"");
                    return Ok(ExitCode::from(129));
                }
            },
            _ => {
                if let Some(v) = s.strip_prefix("--date=") {
                    match parse_date_mode(v) {
                        Some(m) => cli_date = Some(m),
                        None => return Ok(fatal(&format!("unknown date format {v}\n"))),
                    }
                } else if let Some(spec) = s
                    .strip_prefix("--format=")
                    .or_else(|| s.strip_prefix("--pretty="))
                {
                    // git validates each `--pretty`/`--format` occurrence eagerly,
                    // before resolving any revision, and rejects an invalid one
                    // wherever it appears with exit 128. `cmd_show` runs the same
                    // `cmd_log_init` as `cmd_log`, so the parser is `git log`'s
                    // `get_commit_format` — every format name and placeholder the
                    // one renders, the other renders identically.
                    match super::log::get_commit_format(None, spec)? {
                        Some((p, t)) => {
                            pretty = p;
                            terminator = t;
                            pretty_given = true;
                        }
                        None => return Ok(fatal(&format!("invalid --pretty format: {spec}\n"))),
                    }
                } else if let Some(v) = s.strip_prefix("--notes=") {
                    notes_opt.enable_ref(v);
                    notes_opt.given = true;
                } else if let Some(v) = s.strip_prefix("--show-notes=") {
                    notes_opt.enable_ref_show(v);
                    notes_opt.given = true;
                } else if let Some(v) = s.strip_prefix("--decorate=") {
                    // git's `decorate_callback` dies on a value its
                    // `parse_decoration_style` rejects, unlike `log.decorate`.
                    match super::log::parse_decoration_style(v) {
                        Some(st) => cli_decorate = Some(st),
                        None => return Ok(fatal(&format!("invalid --decorate option: {v}\n"))),
                    }
                } else if let Some(v) = s.strip_prefix("--decorate-refs=") {
                    decorate_refs.push(v.to_string());
                } else if let Some(v) = s.strip_prefix("--decorate-refs-exclude=") {
                    decorate_refs_exclude.push(v.to_string());
                } else if let Some(v) = s.strip_prefix("-S") {
                    pickaxe_s = Some(v.to_string());
                } else if let Some(v) = s.strip_prefix("-G") {
                    pickaxe_g = Some(v.to_string());
                } else if let Some(v) = s.strip_prefix("-L") {
                    line_ranges.push(v.to_string());
                } else if let Some(v) = s.strip_prefix("--stat=") {
                    // `--stat[=<width>[,<name-width>[,<count>]]]`: an aliased form that
                    // sets the total width (and optionally the name column / line cap),
                    // and, like every `--stat*` flag, requests the diffstat.
                    formats.stat = true;
                    diffstat::parse_stat_geometry(&mut stat_widths, v);
                } else if let Some(v) = s.strip_prefix("--stat-width=") {
                    formats.stat = true;
                    stat_widths.width = parse_stat_i64(v);
                } else if let Some(v) = s.strip_prefix("--stat-name-width=") {
                    formats.stat = true;
                    stat_widths.name_width = parse_stat_i64(v);
                } else if let Some(v) = s.strip_prefix("--stat-graph-width=") {
                    formats.stat = true;
                    stat_widths.graph_width = parse_stat_i64(v);
                } else if let Some(v) = s.strip_prefix("--stat-count=") {
                    formats.stat = true;
                    stat_widths.count = parse_stat_i64(v);
                // Rename detection: on by default for a porcelain, and these are the
                // knobs `diff_opt_parse()` gives to turn it off or retune it.
                // The patch-shaping options `diff_opt_parse()` takes.
                } else if s == "-w" || s == "--ignore-all-space" {
                    patch_opts.ws = patch_opts.ws.with(super::diff::Whitespace::IgnoreAll);
                } else if s == "-b" || s == "--ignore-space-change" {
                    patch_opts.ws = patch_opts.ws.with(super::diff::Whitespace::IgnoreChange);
                } else if s == "--ignore-space-at-eol" {
                    patch_opts.ws = patch_opts.ws.with(super::diff::Whitespace::IgnoreAtEol);
                } else if s == "--ignore-cr-at-eol" {
                    patch_opts.ws = patch_opts.ws.with(super::diff::Whitespace::IgnoreCrAtEol);
                } else if s == "--textconv" {
                    // `cmd_log_init_defaults()` raises `flags.allow_textconv`, so this
                    // only restores the default; `--no-textconv` is what matters.
                    patch_opts.allow_textconv = true;
                } else if s == "--no-textconv" {
                    patch_opts.allow_textconv = false;
                } else if s == "--ext-diff" {
                    // `cmd_log_init_defaults()` leaves `flags.allow_external` down, so
                    // `show` reaches an external driver only through this flag.
                    patch_opts.allow_external = true;
                } else if s == "--no-ext-diff" {
                    patch_opts.allow_external = false;
                } else if s == "--full-index" {
                    patch_opts.full_index = true;
                } else if s == "-a" || s == "--text" {
                    patch_opts.text = true;
                // Diff-algorithm selection. `cmd_show()` runs `setup_revisions()`, which
                // hands every unrecognised token to `diff_opt_parse()` (revision.c:2721),
                // so `show` takes the same four spellings `git diff` does.
                } else if s == "--minimal" {
                    patch_opts.algorithm = Some(gix::diff::blob::Algorithm::MyersMinimal);
                } else if s == "--patience" {
                    patch_opts.algorithm = Some(gix::diff::blob::Algorithm::Patience);
                    // `diff_opt_patience()` frees every anchor named before it (diff.c:5845-5853).
                    anchors.clear();
                // `diff_opt_anchored()` (diff.c:5544-5556).
                } else if s == "--anchored" {
                    pending_anchor = true;
                } else if let Some(v) = s.strip_prefix("--anchored=") {
                    patch_opts.algorithm = Some(gix::diff::blob::Algorithm::Patience);
                    anchors.push(v.to_string());
                } else if s == "--histogram" {
                    patch_opts.algorithm = Some(gix::diff::blob::Algorithm::Histogram);
                } else if let Some(v) = s.strip_prefix("--diff-algorithm=") {
                    match super::diff_optval::parse_algorithm_value(v) {
                        Some(alg) => patch_opts.algorithm = Some(alg),
                        None => crate::git_fatal!(
                            "option diff-algorithm accepts \"myers\", \"minimal\", \"patience\" and \"histogram\""
                        ),
                    }
                } else if s == "--indent-heuristic" {
                    patch_opts.indent_heuristic = true;
                } else if s == "--no-indent-heuristic" {
                    patch_opts.indent_heuristic = false;
                } else if s == "--ignore-blank-lines" {
                    patch_opts.blank_lines = true;
                // `-I<re>` / `--ignore-matching-lines=<re>` (`diff_opt_ignore_regex()`,
                // diff.c:5859): `regcomp`ed with `REG_EXTENDED | REG_NEWLINE` and pushed
                // onto `options->ignore_regex`, so repeats accumulate.
                } else if s == "-I" || s == "--ignore-matching-lines" {
                    pending_ignore_regex = true;
                } else if let Some(v) = s
                    .strip_prefix("--ignore-matching-lines=")
                    .or_else(|| if s.len() > 2 { s.strip_prefix("-I") } else { None })
                {
                    match super::diff_pickaxe::compile_regex(v.as_bytes()) {
                        Ok(re) => {
                            patch_opts.ignore_lines.push(super::diff_pickaxe::Needle::Regex(re));
                        }
                        Err(_) => {
                            eprintln!("error: invalid regex given to -I: '{v}'");
                            return Ok(ExitCode::from(129));
                        }
                    }
                } else if let Some(v) = s.strip_prefix("--inter-hunk-context=") {
                    match v.parse::<usize>() {
                        Ok(n) => patch_opts.inter_hunk_ctx = n,
                        Err(_) => crate::git_fatal!("invalid argument to --inter-hunk-context: {v}"),
                    }
                } else if s == "--binary" {
                    patch_opts.binary = true;
                    // `diff_opt_binary()` ends in `enable_patch_output()` (diff.c:5564).
                    formats.patch = true;
                // `--submodule[=<format>]`: a bare flag is `DIFF_SUBMODULE_LOG`
                // (diff.c:6269), an unknown value a usage error (129).
                } else if s == "--ignore-submodules" || s.starts_with("--ignore-submodules=") {
                    let submodules = submodules.get_or_insert_with(Default::default);
                    if let Err(message) = submodules.set_option(s.strip_prefix("--ignore-submodules=")) {
                        eprintln!("fatal: {message}");
                        return Ok(ExitCode::from(128));
                    }
                } else if s == "--submodule" {
                    patch_opts.submodule_format = super::diff::SubmoduleFormat::Log;
                } else if let Some(v) = s.strip_prefix("--submodule=") {
                    match super::diff::parse_submodule_params(v) {
                        Some(f) => patch_opts.submodule_format = f,
                        None => {
                            eprintln!("fatal: bad --submodule argument: {v}");
                            return Ok(ExitCode::from(129));
                        }
                    }
                } else if s == "-R" {
                    patch_opts.reverse = true;
                } else if s == "-D" || s == "--irreversible-delete" {
                    patch_opts.irreversible_delete = true;
                } else if s == "-W" || s == "--function-context" {
                    patch_opts.func_context = true;
                } else if s == "--no-function-context" {
                    patch_opts.func_context = false;
                } else if s == "--no-prefix" {
                    patch_opts.src_prefix.clear();
                    patch_opts.dst_prefix.clear();
                    (src_prefix_given, dst_prefix_given) = (true, true);
                } else if s == "--default-prefix" {
                    patch_opts.src_prefix = b"a/".to_vec();
                    patch_opts.dst_prefix = b"b/".to_vec();
                    (src_prefix_given, dst_prefix_given) = (true, true);
                } else if let Some(v) = s.strip_prefix("--src-prefix=") {
                    patch_opts.src_prefix = v.as_bytes().to_vec();
                    src_prefix_given = true;
                } else if let Some(v) = s.strip_prefix("--dst-prefix=") {
                    patch_opts.dst_prefix = v.as_bytes().to_vec();
                    dst_prefix_given = true;
                } else if let Some(v) = s
                    .strip_prefix("-U")
                    .filter(|v| !v.is_empty())
                    .or_else(|| s.strip_prefix("--unified="))
                {
                    match v.parse::<u32>() {
                        Ok(n) => patch_opts.ctx = n,
                        Err(_) => crate::git_fatal!("invalid argument to -U: {v}"),
                    }
                    // `diff_opt_unified()` ends in `enable_patch_output()` (diff.c:5961),
                    // so `-U<n>` asks for a patch even after `--quiet`.
                    formats.patch = true;
                } else if s == "--no-renames" {
                    patch_opts.renames = Some(0);
                // `diff_opt_find_copies()`: a second `-C` is `--find-copies-harder`.
                } else if s == "-C" || s == "--find-copies" {
                    patch_opts.rename_score = 0;
                    if patch_opts.renames == Some(super::diffcore_rename::DETECT_COPY) {
                        patch_opts.find_copies_harder = true;
                    } else {
                        patch_opts.renames = Some(super::diffcore_rename::DETECT_COPY);
                    }
                } else if let Some(v) = s
                    .strip_prefix("--find-copies=")
                    .or_else(|| s.strip_prefix("-C").filter(|r| !r.is_empty()))
                {
                    let (score, rest) = super::diffcore_rename::parse_rename_score(v);
                    if !rest.is_empty() {
                        crate::git_fatal!("invalid argument to -C: {v}");
                    }
                    patch_opts.rename_score = score;
                    if patch_opts.renames == Some(super::diffcore_rename::DETECT_COPY) {
                        patch_opts.find_copies_harder = true;
                    } else {
                        patch_opts.renames = Some(super::diffcore_rename::DETECT_COPY);
                    }
                // `--rename-empty` / `--no-rename-empty` (`o->flags.rename_empty`,
                // `diff_setup()`'s default 1): whether `record_if_better()` may pair
                // an empty blob, i.e. whether an empty file that moved reports as
                // `R100` or as a deletion plus an addition.
                } else if s == "--rename-empty" {
                    patch_opts.rename_empty = true;
                } else if s == "--no-rename-empty" {
                    patch_opts.rename_empty = false;
                } else if s == "--find-copies-harder" {
                    patch_opts.find_copies_harder = true;
                } else if s == "--no-find-copies-harder" {
                    patch_opts.find_copies_harder = false;
                // `diff_opt_break_rewrites()`: `-B[<n>][/<m>]`, packed as `n | (m << 16)`.
                } else if s == "-B" || s == "--break-rewrites" {
                    patch_opts.break_opt = 0;
                } else if let Some(v) = s
                    .strip_prefix("--break-rewrites=")
                    .or_else(|| s.strip_prefix("-B").filter(|r| !r.is_empty()))
                {
                    match super::diffcore_rename::parse_break_opt(v) {
                        Ok(n) => patch_opts.break_opt = n,
                        Err(()) => crate::git_fatal!("invalid argument to -B: {v}"),
                    }
                } else if s == "--renames" || s == "-M" || s == "--find-renames" {
                    patch_opts.renames = Some(super::diffcore_rename::DETECT_RENAME);
                } else if let Some(v) = s
                    .strip_prefix("-M")
                    .or_else(|| s.strip_prefix("--find-renames="))
                {
                    patch_opts.renames = Some(super::diffcore_rename::DETECT_RENAME);
                    let (score, rest) = super::diffcore_rename::parse_rename_score(v);
                    if !rest.is_empty() {
                        crate::git_fatal!("invalid argument to -M: {v}");
                    }
                    patch_opts.rename_score = score;
                // `--abbrev[=<n>]` / `--no-abbrev`: the width of every abbreviated id
                // in the run — `%h`, the oneline id, the `--raw` columns and the patch
                // `index` line. Applied as a `core.abbrev` override once the repo is
                // open, so one setting reaches all of them.
                } else if s == "--abbrev" {
                    abbrev_len = Some(DEFAULT_ABBREV);
                    abbrev_raw = None;
                    no_abbrev = false;
                } else if s == "--no-abbrev" {
                    no_abbrev = true;
                    abbrev_len = None;
                    abbrev_raw = None;
                } else if let Some(v) = s.strip_prefix("--abbrev=") {
                    // The clamp needs the hash width, so the raw request is kept
                    // here and read once the repo is open.
                    abbrev_raw = Some(v.to_string());
                    abbrev_len = None;
                    no_abbrev = false;
                // `--no-walk[=(sorted|unsorted)]` / `--do-walk`. `cmd_show` never
                // reads `unsorted_input`, so the two values only have to be
                // validated, not acted on.
                // `revs->expand_tabs_in_log`: how wide a tab is when the message
                // is reprinted under a four-space indent. A bare `--expand-tabs`
                // is `expand_tabs_in_log_default` (8), `--no-expand-tabs` is zero.
                } else if s == "--expand-tabs" {
                    expand_tabs = Some(8);
                } else if s == "--no-expand-tabs" {
                    expand_tabs = Some(0);
                } else if let Some(v) = s.strip_prefix("--expand-tabs=") {
                    match v.parse::<usize>() {
                        Ok(n) => expand_tabs = Some(n),
                        Err(_) => {
                            eprintln!("fatal: '{v}': not a non-negative integer");
                            return Ok(ExitCode::from(128));
                        }
                    }
                } else if s == "--no-walk" {
                    no_walk = true;
                    no_walk_from = specs.len();
                } else if let Some(v) = s.strip_prefix("--no-walk=") {
                    if v != "sorted" && v != "unsorted" {
                        eprintln!("error: invalid argument to --no-walk");
                        eprintln!("fatal: unrecognized argument: {s}");
                        return Ok(ExitCode::from(128));
                    }
                    no_walk = true;
                    no_walk_from = specs.len();
                } else if s == "--do-walk" {
                    no_walk = false;
                } else if s == "--log-size" {
                    log_size = true;
                } else if s == "-g" || s == "--walk-reflogs" {
                    reflog_from.get_or_insert((specs.len(), ref_selections.len()));
                // `--reverse` reverses what `cmd_log_walk` emits; `cmd_show`'s own
                // pending loop never consults it, so it does nothing while
                // `no_walk` stands.
                } else if s == "--reverse" {
                    // `revs->reverse ^= 1` (revision.c): a toggle, so an even
                    // number of `--reverse`s leaves the order alone.
                    reverse = !reverse;
                } else if s == "--graph" || s == "--no-graph" {
                    graph = s == "--graph";
                // The ref-selecting pseudo-options, at the slot `setup_revisions()`
                // would pend their refs at. `--glob` and `--exclude` may carry
                // their value as the next argv element (`parse_long_opt`), which
                // the pending flags above collect.
                } else if s == "--glob" {
                    pending_ref_value = Some(true);
                } else if s == "--exclude" {
                    pending_ref_value = Some(false);
                } else if let Some(v) = s.strip_prefix("--exclude=") {
                    ref_excludes.push(v.to_string());
                } else if let Some((sel, pattern)) = super::log::ref_selector(s) {
                    if negate_revs {
                        no_walk = false;
                    }
                    ref_selections.push(super::log::RefSelection::new(
                        specs.len(),
                        sel,
                        pattern,
                        std::mem::take(&mut ref_excludes),
                        negate_revs,
                    ));
                } else if s == "--show-signature" {
                    show_signature = true;
                } else if s == "--no-show-signature" {
                    show_signature = false;
                } else if let Some(v) = s.strip_prefix("--diff-filter=") {
                    if let Err(bad) = super::diff_filter::Filter::default().accumulate(v) {
                        eprintln!("error: unknown change class '{bad}' in --diff-filter={v}");
                        return Ok(ExitCode::from(129));
                    }
                    patch_opts
                        .diff_filter
                        .get_or_insert_with(Vec::new)
                        .extend_from_slice(v.as_bytes());
                } else if s == "--relative" {
                    // The repository is not open yet, so the cwd prefix is resolved
                    // after discovery; `Some(None)` records "the valueless form".
                    relative = Some(None);
                    no_relative_given = false;
                } else if s == "--no-relative" {
                    relative = None;
                    no_relative_given = true;
                } else if let Some(v) = s.strip_prefix("--relative=") {
                    // git stores the prefix with a trailing slash so a plain prefix
                    // match cannot cross a name boundary.
                    let mut p = v.to_string();
                    if !p.is_empty() && !p.ends_with('/') {
                        p.push('/');
                    }
                    relative = Some(Some(p));
                    no_relative_given = false;
                } else if let Some(v) = s.strip_prefix("--line-prefix=") {
                    line_prefix = v.as_bytes().to_vec();
                } else if let Some(v) = s.strip_prefix("--diff-merges=") {
                    match super::log::MergesSetup::by_opt(v, merges_default) {
                        Some(setup) => {
                            let (mode, re) = setup.mode();
                            diff_merges = Some(mode);
                            remerge = re;
                            combined_all_paths = false;
                        }
                        None => {
                            // `set_diff_merges()`'s `die()` (diff-merges.c:94).
                            return Ok(fatal(&format!(
                                "invalid value for '--diff-merges': '{v}'\n"
                            )));
                        }
                    }
                } else if s == "--full-diff" {
                    full_diff = true;
                } else if s == "--compact-summary" {
                    compact_summary = true;
                    formats.stat = true;
                } else if s == "--no-compact-summary" {
                    compact_summary = false;
                } else if s == "--dirstat" {
                    formats.dirstat = true;
                } else if s == "--dirstat-by-file" {
                    formats.dirstat = true;
                    dirstat.by_file = true;
                } else if s == "--cumulative" {
                    formats.dirstat = true;
                    dirstat.cumulative = true;
                } else if s.starts_with("--dirstat=") || s.starts_with("--dirstat-by-file=") {
                    let by_file = s.starts_with("--dirstat-by-file=");
                    let params = s.split_once('=').map(|(_, v)| v).unwrap_or_default();
                    let errors = super::diff_files::parse_dirstat_params(params, &mut dirstat);
                    if !errors.is_empty() {
                        // `parse_dirstat_opt()`'s `die()`, carrying the accumulated text.
                        eprint!(
                            "fatal: Failed to parse --dirstat/-X option parameter:\n{errors}\n"
                        );
                        return Ok(ExitCode::from(128));
                    }
                    if by_file {
                        dirstat.by_file = true;
                    }
                    formats.dirstat = true;
                } else if super::diff::history_noop_diff_option(s) {
                    // Accepted and inert; see the list's own documentation for why each
                    // entry cannot change a byte this command prints.
                // `--color-moved*` / `--word-diff*` / `--color-words`: the family that
                // re-emits the assembled patch instead of changing how it is built.
                // The two color spellings set `options->use_color = GIT_COLOR_ALWAYS`
                // (`diff_opt_word_diff()`), the slot `--color` writes too.
                //
                // `--color-moved-ws` and `--word-diff-regex` are declared without
                // `PARSE_OPT_OPTARG`, so a bare one takes the next argv entry.
                } else if diff_color::needs_separate_value(s) {
                    pending_move_word = Some(s.to_string());
                } else if let Some(res) = move_word.parse_flag(s, &mut color) {
                    if let Err(msg) = res {
                        eprintln!("{msg}");
                        return Ok(ExitCode::from(129));
                    }
                // `--output-indicator-new`/`-old`/`-context=<char>` (`diff_opt_char()`,
                // diff.c:5593): one byte replaces the sign a hunk line carries.
                } else if let Some(name) = super::log::indicator_name(s) {
                    match s.split_once('=') {
                        Some((_, v)) => {
                            if let Err(msg) = set_indicator(&mut patch_opts, name, v) {
                                eprintln!("{msg}");
                                return Ok(ExitCode::from(129));
                            }
                        }
                        None => pending_indicator = Some(name),
                    }
                // `--ws-error-highlight=<kind>` (`diff_opt_ws_error_highlight()`), which
                // `emit_line_ws_markup()` reads when the run is colored (diff.c:1376).
                } else if s == "--ws-error-highlight" {
                    pending_ws_error_highlight = true;
                } else if let Some(v) = s.strip_prefix("--ws-error-highlight=") {
                    match diff_color::parse_ws_error_highlight(v) {
                        Ok(v) => ws_error_highlight = Some(v),
                        Err(accepted) => {
                            eprintln!("error: unknown value after ws-error-highlight={}", &v[..accepted]);
                            return Ok(ExitCode::from(129));
                        }
                    }
                } else if s.starts_with('-') {
                    unparsed.get_or_insert(s);
                } else {
                    // `add_pending_object_with_path()` clears `revs->no_walk` the
                    // moment an UNINTERESTING object is pended, so the two are
                    // positional against each other: `git show A..B --no-walk`
                    // prints the pending objects, `git show --no-walk A..B` walks.
                    // `handle_revision_arg_1()` refuses a bare `..` before
                    // `handle_dotdot()` ever sees it, so it is prune data rather
                    // than `HEAD..HEAD`; the pathspec layer then rejects it for
                    // leaving the repository. See
                    // [`crate::objname::is_parent_directory_pathspec`].
                    if crate::objname::is_parent_directory_pathspec(s, seen_dashdash) {
                        pathspecs.push(s.as_bytes().to_vec());
                        continue;
                    }
                    if super::log::argument_surely_excludes(s, negate_revs) {
                        no_walk = false;
                    }
                    specs.push(s);
                    spec_negated.push(negate_revs);
                }
            }
        }
    }
    // `-q`/`--quiet` sets git's NO_OUTPUT bit low-priority: `git show -q` suppresses
    // the default patch, but `-q -p`/`-q --stat` still render because the explicit
    // format bit wins in `Formats::resolve`. `--name-only -q` (NO_OUTPUT + NAME with
    // no third format) is rejected there, matching git's `diff_setup_done`.
    if quiet {
        formats.no_output = true;
    }
    // `diff_merges_setup_revs()`'s only die (diff-merges.c:184-185) — checked after
    // the whole line is parsed. `--combined-all-paths -c` passes it too, but not
    // with the flag still set: every `--diff-merges` spelling runs `suppress()`
    // first (diff-merges.c:19), which clears `revs->combined_all_paths`, so only a
    // `--combined-all-paths` written *after* the last of them survives.
    if !line_prefix.is_empty() && z {
        bail!("unsupported option --line-prefix with -z");
    }
    if combined_all_paths {
        if !matches!(
            diff_merges,
            Some(super::log::DiffMerges::Combined) | Some(super::log::DiffMerges::DenseCombined)
        ) {
            return Ok(fatal("--combined-all-paths makes no sense without -c or --cc\n"));
        }
    }
    // `show_setup_revisions_tweak()` (builtin/log.c:651-659), the whole of what
    // makes `git show` differ from `git log` here:
    //
    // ```c
    // if (rev->first_parent_only)
    //         diff_merges_default_to_first_parent(rev);
    // else
    //         diff_merges_default_to_dense_combined(rev);
    // ```
    //
    // `diff_merges_default_to_dense_combined()` only fires when nothing explicit
    // was given, so a lone `git show <merge>` is `--cc`.
    // `diff_merges_default_to_first_parent()` (diff-merges.c:158-164) is the
    // two-step one: it turns `separate_merges` on when nothing explicit was given,
    // and *then* upgrades `separate` to `first-parent` — so
    // `--diff-merges=separate --first-parent` is first-parent, while
    // `--first-parent --diff-merges=combined` stays combined.
    let merges = match (diff_merges, first_parent) {
        (Some(super::log::DiffMerges::Separate), true) => super::log::DiffMerges::FirstParent,
        (Some(m), _) => m,
        (None, true) => super::log::DiffMerges::FirstParent,
        (None, false) => super::log::DiffMerges::DenseCombined,
    };
    // `-L` (`rev->line_level_traverse`), rejected against the formats and the
    // pathspec exactly as `cmd_log_init_finish` rejects them.
    let line_level = !line_ranges.is_empty();
    if line_level {
        // git's allowed set is PATCH / NO_OUTPUT / RAW / NAME / NAME_STATUS /
        // SUMMARY; `DIFF_FORMAT_CHECKDIFF` and the count formats are not in it.
        // `revs->full_diff` is in the same test (revision.c:3206-3212).
        if formats.stat || formats.check || full_diff {
            return Ok(fatal("-L does not yet support the requested diff format\n"));
        }
        if !pathspecs.is_empty() {
            return Ok(fatal("-L<range>:<file> cannot be used with pathspec\n"));
        }
    }
    if pending_anchor {
        eprintln!("error: option `anchored' requires a value");
        return Ok(ExitCode::from(129));
    }
    super::diff_pairs::set_anchor_texts(anchors);
    if pending_line_range {
        eprintln!("error: switch `L' requires a value");
        return Ok(ExitCode::from(129));
    }
    if pending_find_object {
        eprintln!("error: option `find-object' requires a value");
        return Ok(ExitCode::from(129));
    }
    // A trailing `--decorate-refs`/`--decorate-refs-exclude` with nothing after it
    // is git's parse-options "requires a value" usage error (exit 129).
    for flag in [
        pending_move_word.as_deref(),
        pending_indicator,
        pending_ws_error_highlight.then_some("--ws-error-highlight"),
    ]
    .into_iter()
    .flatten()
    {
        eprintln!("error: {}", diff_color::missing_value(flag));
        return Ok(ExitCode::from(129));
    }
    if let Some(include) = pending_decorate_refs {
        let name = if include {
            "decorate-refs"
        } else {
            "decorate-refs-exclude"
        };
        eprintln!("error: option `{name}' requires a value");
        return Ok(ExitCode::from(129));
    }
    stdin_text = if read_stdin {
        use std::io::Read as _;
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    } else {
        String::new()
    };
    // `--stdin` lines are read after the command line is scanned, so they take the
    // `--not` state the last argument left behind — git reads them through the same
    // `handle_revision_arg()` with the same `flags`. They are read inside
    // `read_revisions_from_stdin()` though, which clears
    // `warn_on_object_refname_ambiguity` for its whole loop, so the boundary
    // between argv and stdin specs is remembered for the warning below.
    let mut argv_specs = specs.len();
    for line in stdin_text.lines().filter(|l| !l.is_empty()) {
        if super::log::argument_surely_excludes(line, negate_revs) {
            no_walk = false;
        }
        specs.push(line);
        spec_negated.push(negate_revs);
    }

    let mut repo = crate::setup::discover()?;
    let hex_len = repo.object_hash().len_in_hex();
    let (src_prefix, dst_prefix) =
        super::diff::ui_config_prefixes(&repo.config_snapshot(), true);
    patch_opts.exit_with_status = exit_code;
    patch_opts.submodules =
        Some(std::sync::Arc::new(submodules.unwrap_or_else(|| super::diff::SubmoduleIgnore::from_config(&repo))));
    if !src_prefix_given {
        patch_opts.src_prefix = src_prefix;
    }
    if !dst_prefix_given {
        patch_opts.dst_prefix = dst_prefix;
    }
    // `builtin_diff()` hands a pair's two names their prefixes the other way
    // round under `-R`, so the pre-image is written `b/` and the post-image `a/`.
    if patch_opts.reverse {
        std::mem::swap(&mut patch_opts.src_prefix, &mut patch_opts.dst_prefix);
    }

    // `setup_revisions()`'s filename fallback (revision.c:3078-3092):
    //
    // ```c
    // if (handle_revision_arg(arg, revs, flags, revarg_opt)) {
    //         int j;
    //         if (seen_dashdash || *arg == '^')
    //                 die(_("bad revision '%s'"), arg);
    //         for (j = i; j < argc; j++)
    //                 verify_filename(revs->prefix, argv[j], j == i);
    //         strvec_pushv(&prune_data, argv + i);
    //         break;
    // }
    // ```
    //
    // The first command-line operand that names no revision but does name a path
    // turns itself and every operand after it into pathspecs, so `git show <file>`
    // limits `HEAD`'s diff to that file. It has to be decided before `revs->def`
    // below: when the path was the only operand, nothing was pended and `HEAD`
    // is. Only an operand with no revision shape at all is taken here; one that
    // looks like a range or a parent mark still reaches the resolver, which owns
    // every diagnostic for those.
    if !seen_dashdash {
        if let Some(k) = specs[..argv_specs].iter().position(|s| {
            !s.starts_with('^') && is_unresolvable_path(&repo, s)
        }) {
            for at in k + 1..=argv_specs {
                for (_, opt) in setup_opts.iter().filter(|(before, _)| *before == at) {
                    if let Some(msg) = crate::setup::verify_filename(opt, false) {
                        eprintln!("fatal: {msg}");
                        return Ok(ExitCode::from(128));
                    }
                }
                let Some(tail) = specs[..argv_specs].get(at) else { break };
                if super::log::spec_is_path(&repo, tail) {
                    continue;
                }
                if let Some(msg) = crate::setup::verify_filename(tail, false) {
                    eprintln!("fatal: {msg}");
                    return Ok(ExitCode::from(128));
                }
            }
            pathspecs.extend(specs.drain(k..argv_specs).map(|s| s.as_bytes().to_vec()));
            spec_negated.drain(k..argv_specs);
            argv_specs = k;
        }
    }
    // `cmd_log_init_finish()` tests `rev->prune_data.nr` after `setup_revisions()`
    // returns (builtin/log.c:322-323), so a path the fallback took counts as much
    // as one after `--`, which the check above already refused.
    if line_level && !pathspecs.is_empty() {
        return Ok(fatal("-L<range>:<file> cannot be used with pathspec\n"));
    }

    // `revs->def`: the fallback pending object is added with no flags at all, so a
    // trailing `--not` never turns the implicit `HEAD` into an exclusion. A ref
    // selection is `rev_input_given` too (`init_all_refs_cb`), so `git show --tags`
    // never adds `HEAD` on top of the tags it named.
    if specs.is_empty() && ref_selections.is_empty() {
        specs.push("HEAD");
        spec_negated.push(false);
    }

    // `--word-diff`/`--color-moved` layered over `diff.wordRegex` / `diff.colorMoved`.
    // The move detector only runs with color on (git allocates `o->emitted_symbols`
    // only then), which the palette resolved below decides.
    // `--relative[=<path>]`, plus the `diff.relative` config that seeds the same
    // flag (`options->flags.relative_name = diff_relative`, diff.c:5155). An explicit
    // `--no-relative` beats the config.
    patch_opts.relative = match (&relative, repo.config_snapshot().boolean("diff.relative")) {
        (Some(Some(p)), _) => Some(p.clone()),
        (Some(None), _) => Some(super::diff::cwd_prefix(&repo)),
        (None, Some(true)) if !no_relative_given => Some(super::diff::cwd_prefix(&repo)),
        _ => None,
    };

    // `diff_opt_word_diff()` sets `options->use_color = GIT_COLOR_ALWAYS` for the
    // two color spellings (`--color-words[=<re>]`, `--word-diff=color`), and
    // `log_tree_commit()` hands the header the same `o->use_color` — so one of them
    // paints the whole record, exactly as it does in `git log` — unless a later
    // `--color=<when>`/`--no-color` rewrote the slot.
    let want_color = diff_color::resolve_color(&repo, color);
    patch_opts.extra = match move_word.resolve(&repo) {
        Ok(e) => e,
        Err(msg) => {
            eprintln!("{msg}");
            return Ok(ExitCode::from(128));
        }
    };
    // The palette the re-emit pass paints with, resolved from `color.diff`/`color.ui`
    // exactly as `git log` resolves it — the empty table when this run is not
    // coloring.
    patch_opts.colors = diff_color::DiffColors::resolve(&repo, want_color);
    // `diff.wsErrorHighlight`, which `--ws-error-highlight` overrides.
    patch_opts.ws_error_highlight = match ws_error_highlight {
        Some(v) => v,
        None => diff_color::ws_error_highlight_default(&repo).unwrap_or(diff_color::WSEH_NEW),
    };

    // `revs->abbrev` reaches every abbreviation in the run, so it goes in front of
    // the same `core.abbrev` lookup gitoxide already makes. `--no-abbrev` is the one
    // exception: it prints whole ids but leaves the `index` line on the configured
    // default, which is pinned here before the override lands.
    if let Some(v) = &abbrev_raw {
        abbrev_len = Some(crate::abbrev::parse_abbrev_arg(v, hex_len));
    }
    if no_abbrev {
        patch_opts.index_abbrev = Some(crate::abbrev::configured_abbrev(&repo, hex_len));
        abbrev_len = Some(hex_len);
    }
    // `DEFAULT_ABBREV` — the global `core.abbrev` answer, which `--abbrev` does not
    // move. `do_remerge_diff()` abbreviates its conflict-marker labels with it
    // (log-tree.c:1057), so it has to be read before the override lands.
    let remerge_abbrev = crate::abbrev::configured_abbrev(&repo, hex_len);
    if let Some(n) = abbrev_len {
        let mut config = repo.config_snapshot_mut();
        config.append_config(
            Some(format!("core.abbrev={}", n.clamp(MINIMUM_ABBREV, hex_len))),
            gix::config::Source::Cli,
        )?;
        config.commit()?;
    }

    // Config supplies the defaults for the display knobs `git show` shares with
    // `git log`; the CLI flags parsed above win where present. git reads these in
    // `git_log_config` and validates `log.date` there — an invalid value is fatal
    // even when `--date` later overrides it, so it is checked unconditionally.
    // `revs->date_mode_explicit`, which the `-g` selector consults.
    let date_explicit = cli_date.is_some();
    if reflog_from.is_some_and(|(_, refs)| ref_selections.len() > refs) {
        bail!("unsupported option -g with a ref-selecting option after it");
    }
    let (abbrev_commit, date_mode, show_root, decorate, use_mailmap) = {
        let snap = repo.config_snapshot();
        let cfg_abbrev = snap.boolean("log.abbrevCommit").unwrap_or(false);
        // `log.decorate` supplies the default decoration style; git's built-in
        // default is `auto`, which is `short` on a terminal and off in a pipe. An
        // invalid config value is `Off` (git's `decoration_style = 0`), never fatal.
        let cfg_decorate: DecorateStyle = match snap.boolean("log.decorate") {
            Some(true) => DecorateStyle::Short,
            Some(false) => DecorateStyle::Off,
            None => match snap.string("log.decorate") {
                Some(v) => super::log::parse_decoration_style(&v.to_str_lossy())
                    .unwrap_or(DecorateStyle::Off),
                None if std::io::stdout().is_terminal() => DecorateStyle::Short,
                None => DecorateStyle::Off,
            },
        };
        // `log.mailmap` has defaulted to true since git 2.24.
        let cfg_mailmap = snap.boolean("log.mailmap").unwrap_or(true);
        // `log.showRoot` defaults to true: a root commit is shown as a creation
        // event (its diff against the empty tree). `--root` forces it on; there is
        // no `--no-root`, so config is the only way to suppress the root diff.
        let cfg_show_root = snap.boolean("log.showRoot").unwrap_or(true);
        let cfg_date = match snap.string("log.date") {
            Some(v) => {
                let v = v.to_str_lossy();
                match parse_date_mode(&v) {
                    Some(m) => m,
                    None => return Ok(fatal(&format!("unknown date format {v}\n"))),
                }
            }
            None => DateMode::Default,
        };
        // `diff.statNameWidth`/`diff.statGraphWidth` seed the `--stat` name/graph
        // column caps. A `--stat*` flag already wrote a concrete value (possibly `0`);
        // only a slot still at the `-1` sentinel falls back to config, so a flag always
        // wins (`git_diff_ui_config()` runs before `diff_opt_stat()`).
        if stat_widths.name_width == -1 {
            if let Some(n) = snap.integer("diff.statNameWidth") {
                if n > 0 {
                    stat_widths.name_width = n;
                }
            }
        }
        if stat_widths.graph_width == -1 {
            if let Some(n) = snap.integer("diff.statGraphWidth") {
                if n > 0 {
                    stat_widths.graph_width = n;
                }
            }
        }
        (
            cli_abbrev.unwrap_or(cfg_abbrev),
            cli_date.unwrap_or(cfg_date),
            force_root || cfg_show_root,
            cli_decorate.unwrap_or(cfg_decorate),
            cli_mailmap.unwrap_or(cfg_mailmap),
        )
    };

    // `if (w.source) rev->show_source = 1` (builtin/log.c): `git show` runs the
    // same `cmd_log_init()`, so a `%S` in the user format names the argument the
    // commit was reached from without `--source` being typed.
    let source_mode = source_mode || super::log::pretty_uses_source(&pretty);

    // The commit→refs map for `--decorate`, filtered exactly as `git log` filters
    // it; skipped entirely when no decorations will be shown so the ref scan costs
    // nothing on a plain `git show`.
    // `%d`/`%D` need the map too, whatever `--decorate` says.
    let decorations = if decorate == DecorateStyle::Off
        && !super::log::pretty_uses_decoration(&pretty)
    {
        None
    } else {
        let filter = super::log::DecorationFilter::build(
            &repo,
            &decorate_refs,
            &decorate_refs_exclude,
            default_decoration_filter,
        );
        Some(super::log::build_decorations(&repo, &filter)?)
    };
    // `--use-mailmap` / `log.mailmap`: `rev->mailmap`, read once and shared by every
    // commit. `%aN`/`%aE` read their own copy ([`Mailmap::for_pretty`]).
    let mailmap = use_mailmap.then(|| Mailmap::read(Some(&repo)));

    // git resolves every revision before rendering anything, so a bad revision
    // produces no stdout at all even when an earlier one was fine. Ranges (`a..b`),
    // symmetric differences (`a...b`), and exclusions (`^a`) turn the request into
    // a revision walk; plain object names are shown directly.
    let mut walk_tips: Vec<ObjectId> = Vec::new();
    let mut walk_hidden: Vec<ObjectId> = Vec::new();
    // A positive `A...B` pends `A` with `SYMMETRIC_LEFT` (revision.c handle_dotdot_1()),
    // which `process_parents()` passes down the walk. This port's own walk carries no
    // side, so a walk whose format prints it (`%m`, `get_revision_mark(NULL, ...)`,
    // pretty.c) goes to `git log`'s; the option spellings that read it are not parsed
    // here and go there anyway.
    let mut symmetric_left = false;
    let mut plain: Vec<(String, ObjectId)> = Vec::new();
    // The names `add_reflog_for_walk()` was handed, in argument order.
    let mut reflog_names: Vec<String> = Vec::new();
    // Commits the command line already caused to be parsed, which is as far as
    // `mark_parents_uninteresting()` reaches while `no_walk` stands.
    let mut parsed_commits: std::collections::HashSet<ObjectId> =
        std::collections::HashSet::new();
    // Parallel to `walk_tips` and used only under `--source`: the name git records
    // for each pending object, which is the endpoint token rather than the whole
    // argument (`main~2..main` names its tip `main`).
    let mut walk_tip_sources: Vec<String> = Vec::new();
    // The ref-selecting pseudo-options pend their refs at the argument index they
    // were written at, ahead of the revision that stood there.
    let mut push_ref_tips = |at: usize,
                             walk_tips: &mut Vec<ObjectId>,
                             walk_tip_sources: &mut Vec<String>,
                             walk_hidden: &mut Vec<ObjectId>,
                             plain: &mut Vec<(String, ObjectId)>,
                             no_walk: &mut bool,
                             operands: &mut super::revarg::Operands|
     -> Result<Option<super::revarg::Died>> {
        for sel in ref_selections.iter().filter(|s| s.at == at) {
            // `handle_one_ref()` (revision.c:1625-1637) pends `get_reference()`'s
            // object — the one the ref *names*, with no peeling at all — while a
            // walk peels in `prepare_revision_walk()`. `cmd_show` runs its pending
            // loop directly under `no_walk`, so an annotated tag reaches
            // `case OBJ_TAG:` (builtin/log.c:711-731) and prints its own
            // `tag <name>` block before the commit it points at. That is why
            // `direct` and `peeled` are tracked apart here.
            let mut pend = |direct: ObjectId, peeled: ObjectId, name: &str| {
                if sel.negated {
                    *no_walk = false;
                    walk_hidden.push(peeled);
                    return;
                }
                plain.push((name.to_string(), direct));
                walk_tips.push(peeled);
                walk_tip_sources.push(name.to_string());
            };
            for reference in repo.references()?.all()? {
                let Ok(reference) = reference else { continue };
                let full = reference.name().as_bstr().to_string();
                let Some(name) = sel.selects(&full) else { continue };
                let recorded = reference.target().try_id().map(ToOwned::to_owned);
                if let Some(id) = recorded {
                    match operands.one_ref(name, id, sel.negated) {
                        Err(died) => return Ok(Some(died)),
                        Ok(super::revarg::Answer::Pended(pends)) => {
                            for p in pends {
                                pend(p.id, p.commit.unwrap_or(p.id), name);
                            }
                            continue;
                        }
                        Ok(_) => {}
                    }
                }
                let direct = reference.target().id().to_owned();
                let Ok(id) = reference.into_fully_peeled_id() else { continue };
                pend(direct, id.detach(), name);
            }
            if sel.head && !sel.excluded("HEAD") {
                if let Some(id) = repo.head().ok().and_then(|mut h| h.try_peel_to_id().ok().flatten())
                {
                    pend(id.detach(), id.detach(), "HEAD");
                }
            }
        }
        Ok(None)
    };
    // The object table `setup_revisions()` reads the operands through.
    let mut operands = super::revarg::Operands::new(&repo);
    operands.ignore_missing = ignore_missing;
    operands.always = ignore_missing;
    // The excluded commits each argument added, as the range of `walk_hidden` it
    // took: `add_pending_object_with_path()` clears `revs->no_walk` for an
    // UNINTERESTING object (revision.c:303-304), which the scan above cannot tell
    // from `A...B` or `<rev>^!` alone.
    let mut hidden_by: Vec<usize> = Vec::with_capacity(specs.len());
    let mut hidden_from_refs = 0;
    for (at, (spec, negated)) in specs.iter().zip(spec_negated.iter().copied()).enumerate() {
        let before_refs = walk_hidden.len();
        if let Some(died) = push_ref_tips(
            at,
            &mut walk_tips,
            &mut walk_tip_sources,
            &mut walk_hidden,
            &mut plain,
            &mut no_walk,
            &mut operands,
        )? {
            return Ok(died.exit());
        }
        hidden_from_refs += walk_hidden.len() - before_refs;
        hidden_by.push(walk_hidden.len() - hidden_from_refs);
        // Both of `get_oid_basic()`'s warnings, once per endpoint, with the
        // short-circuit `handle_dotdot_1()`'s `||` gives a range. The ambiguity
        // half is skipped for what `--stdin` supplied.
        super::log::warn_operand(&repo, spec, at < argv_specs);
        // Under `-g` a commit names its reflog rather than being pended, below.
        if !reflog_from.is_some_and(|(g, _)| at >= g) {
            let gated = seen_dashdash || at >= argv_specs;
            let flags = super::revarg::Flags { not: negated, cant_be_filename: gated, committish: false };
            match operands.revision_arg(spec, flags) {
                Err(died) => return Ok(died.exit()),
                Ok(super::revarg::Answer::Unresolved) => return Ok(bad_revision(&repo, spec, gated)),
                Ok(super::revarg::Answer::Pended(pends)) => {
                    parsed_commits.extend(operands.parsed_commits());
                    for pend in pends {
                        plain.push((pend.name.clone(), pend.id));
                        symmetric_left |= pend.left;
                        if pend.uninteresting {
                            walk_hidden.extend(pend.commit);
                        } else {
                            walk_tips.push(pend.commit.unwrap_or(pend.id));
                            walk_tip_sources.push(pend.name);
                        }
                    }
                    continue;
                }
                Ok(_) => {}
            }
        }
        // The `~<n>`/`^<n>` chains a token navigates are how far
        // `mark_parents_uninteresting()` can reach while `no_walk` stands.
        for endpoint in spec.trim_start_matches('^').split("..") {
            let e = endpoint.trim_start_matches('.');
            parsed_commits.extend(super::log::navigation_path(
                &repo,
                if e.is_empty() { "HEAD" } else { e },
            ));
        }
        // `handle_dotdot()` is the first thing `handle_revision_arg_1()` tries,
        // so a range `handle_dotdot_1()` rejects dies here — before the token is
        // read as anything else. gitoxide's `rev_parse()` peels a `<a>...<b>` on
        // its own and so *succeeds* where git dies, which is why the question has
        // to be asked ahead of it rather than in the `Err` arm below: without
        // this, `git show <tag-of-a-tree>...HEAD` printed a commit and exited 0
        // where git prints `error: object … is a tree, not a commit` and
        // `fatal: Invalid symmetric difference expression …` at 128.
        if let Some(message) = crate::objname::dotdot_fatal(&repo, spec) {
            eprint!("{message}");
            return Ok(ExitCode::from(128));
        }

        // `handle_revision_arg_1()`'s parent-mark block (revision.c:2178-2207),
        // decoded before the revision parser rather than after it. It has to be:
        // these marks are `handle_revision_arg_1()`'s own grammar, `get_oid_1()`
        // has no case for any of them, and gitoxide's `rev_parse()` has no `^-<n>`
        // variant at all — so `git show <merge>^-` came back as the merge alone,
        // at exit 0, where stock prints the merge and the parent the mark excluded.
        let mut spec: &str = *spec;
        match crate::objname::parents_only(spec) {
            crate::objname::ParentsOnly::Absent => {}
            // `strtol_i()` refused the `<n>`: `ret = -1`, so `add_parents_only()`
            // is never reached and the operand is diagnosed as written.
            crate::objname::ParentsOnly::BadParent => {
                return Ok(bad_revision(&repo, spec, seen_dashdash))
            }
            crate::objname::ParentsOnly::Mark { base, nth, replaces } => {
                // `^@` keeps `flags`; `^!` and `^-<n>` pass
                // `flags ^ (UNINTERESTING | BOTTOM)`.
                let sense = if replaces { negated } else { !negated };
                let mut queued: Vec<(String, ObjectId, bool)> = Vec::new();
                let mut queue = |name: &str, id: ObjectId, not: bool| {
                    queued.push((name.to_string(), id, not));
                };
                match crate::objname::add_parents_only(&repo, base, sense, nth, &mut queue) {
                    // `get_reference()`'s `die(_("bad object %s"), name)`, naming
                    // the base with its leading `^` already stripped.
                    crate::objname::Parents::BadObject => {
                        let name = crate::objname::uninteresting_mark(base).0;
                        eprintln!("fatal: bad object {name}");
                        return Ok(ExitCode::from(128));
                    }
                    // `return 0` leaves `arg` alone, and an operand that still
                    // carries a mark cannot resolve — `get_oid_1()` has no case
                    // for it — so this is the bad-revision fatal.
                    crate::objname::Parents::None => {
                        return Ok(bad_revision(&repo, spec, seen_dashdash))
                    }
                    crate::objname::Parents::Queued => {
                        parsed_commits.extend(super::log::navigation_path(&repo, base));
                        // `no_walk` is *not* touched here: `add_pending_object()`
                        // clears it at the argument's own position, which the
                        // scan in the option loop already reproduced — so a later
                        // `--no-walk` puts it back, and `git show <merge>^-1
                        // --no-walk` prints the merge alone.
                        for (name, id, not) in queued {
                            plain.push((name.clone(), id));
                            if not {
                                walk_hidden.push(id);
                            } else {
                                walk_tips.push(id);
                                walk_tip_sources.push(name);
                            }
                        }
                        // `if (add_parents_only(…)) { ret = 0; goto out; }` — `^@`
                        // claimed the operand and never pends the commit itself.
                        if replaces {
                            continue;
                        }
                        // `arg = arg_minus_excl;` / `arg = arg_minus_dash;`. The
                        // base may still carry its own leading `^`, which the
                        // ordinary resolution below strips a *second* time.
                        spec = base;
                    }
                }
            }
        }
        // `get_oid_basic()` reads a `<ref>@{…}` operand through `repo_dwim_log()`
        // and `read_ref_at()` (`object-name.c:742-789`) rather than through the
        // revspec grammar, and the two do not agree: gitoxide hands back the
        // selected entry's raw *new* id, which is the null id for the record
        // written by a `git branch -m` round trip, where `read_ref_at()` answers
        // with the ref's current value. See [`crate::objname::reflog_oid`].
        // The test is on the *reduced* name: `HEAD@{<n>}^{commit}` reaches
        // `get_oid_basic()` as `HEAD@{<n>}`, and the peel then works on the object
        // the reader answered with. See [`crate::objname::reflog_spec_oid`].
        //
        // `handle_revision_arg_1()` strips the exclusion mark, and
        // `handle_dotdot()` cuts a range, before either side reaches
        // `get_oid_basic()` (revision.c:2105-2150), so `^HEAD@{1}^{blob}` and
        // `HEAD@{1}^{blob}..HEAD` are read the same way, frame fallback included.
        let reflog_side = |side: &str| {
            crate::objname::resolves_through_reflog(side)
                .then(|| crate::objname::reflog_spec_oid(&repo, side))
                .flatten()
        };
        let resolve_side = |side: &str| match reflog_side(side) {
            Some(id) => Some(id),
            None => crate::objname::resolve_quiet(&repo, side),
        };
        let reflog = match (spec.strip_prefix('^'), crate::objname::split_range(spec)) {
            (Some(bare), _) => reflog_side(bare).map(RevSpec::Exclude),
            (None, Some(range))
                if crate::objname::resolves_through_reflog(range.a)
                    || crate::objname::resolves_through_reflog(range.b) =>
            {
                match (resolve_side(range.a), resolve_side(range.b)) {
                    (Some(theirs), Some(ours)) if range.symmetric => Some(RevSpec::Merge { theirs, ours }),
                    (Some(from), Some(to)) => Some(RevSpec::Range { from, to }),
                    _ => None,
                }
            }
            (None, _) => reflog_side(spec).map(RevSpec::Include),
        };
        // `get_oid_with_context_1()`'s `:/<text>` arm walks every ref in commit-date
        // order (`object-name.c:1763-1775`), which gitoxide's grammar answers
        // differently whenever more than one commit matches — so that spelling is
        // git's to resolve, not the fallback's.
        let oneline = crate::objname::oneline_operand(spec).is_some();
        // `get_oid_basic()`'s `@{-…}` gates (see [`crate::objname::nth_prior_refused`]).
        if crate::objname::nth_prior_refused_operand(&repo, spec) {
            return Ok(bad_revision(&repo, spec, seen_dashdash));
        }
        // A plain reflog operand the reader refused has had `get_oid_basic()`'s
        // answer: gitoxide's grammar reads `@{4294967297}` as a date where the
        // C's wrapping `int nth` (`object-name.c:762-769`) reads entry 1.
        if reflog.is_none()
            && crate::objname::resolves_through_reflog(spec)
            && crate::objname::split_range(spec).is_none()
            && !spec.starts_with('^')
        {
            return Ok(bad_revision(&repo, spec, seen_dashdash));
        }
        let parsed = match reflog {
            Some(parsed) => parsed,
            _ if oneline => match crate::objname::resolve_quiet(&repo, spec) {
                Some(id) => RevSpec::Include(id),
                None => return Ok(bad_revision(&repo, spec, seen_dashdash)),
            },
            // A hex prefix in it is `get_short_oid()`'s to decide under the hint its
            // frame carries, not gitoxide's (see [`crate::objname::hinted_spec`]).
            None => match crate::objname::hinted_spec(&repo, spec, crate::objname::disambiguate_filter(&repo))
                .ok_or(())
                // `get_oid_basic()` substitutes `@{-<n>}` with
                // `interpret_nth_prior_checkout()`'s `strtol()` reading, which
                // admits `@{- 1}` and `@{-+1}`; gitoxide's grammar reads both as
                // dates on HEAD's log.
                .and_then(|spec| {
                    repo.rev_parse(BStr::new(crate::objname::canonical_spec(&repo, spec.as_ref()).as_ref()))
                        .map_err(drop)
                })
            {
                Ok(p) => p.detach(),
                // `repo_get_oid()`'s rewrites are wider than gitoxide's grammar:
                // `@@{u}` and `@{-2}@{u}` are `reinterpret()`'s recursion and
                // gitoxide refuses them outright. Asking [`crate::objname`] for
                // the name gitoxide could not parse is what keeps `git show`
                // level with `git log`.
                // `get_oid_basic()` answers a full-length hex name without
                // consulting the object database, so `resolve_quiet` says yes to
                // an id nothing is stored under — which `get_reference()` then
                // ends as `die("bad object %s")`, the message `bad_revision`
                // already builds. Taking the fallback only for an object that is
                // present leaves that path exactly where it was.
                Err(_) => match crate::objname::resolve_quiet(&repo, spec)
                    .filter(|id| repo.find_object(*id).is_ok())
                {
                    Some(id) => RevSpec::Include(id),
                    None => return Ok(bad_revision(&repo, spec, seen_dashdash)),
                },
            },
        };
        // ```c
        // if (get_oid_with_context(revs->repo, arg, get_sha1_flags, &oid, &oc))
        //         …
        // if (!cant_be_filename)
        //         verify_non_filename(the_repository, revs->prefix, arg);
        // object = get_reference(revs, arg, &oid, flags ^ local_flags);
        // ```
        // (revision.c:2223-2229.) The check runs *after* the operand resolves and
        // *before* it is pended, so a name that is both a revision and a
        // working-tree path is refused rather than guessed at — and only while no
        // `--` anywhere on the line has already settled the question
        // (`REVARG_CANNOT_BE_FILENAME`, revision.c:3036-3037).
        if let Some(code) = super::log::non_filename_fatal(
            &repo,
            super::log::non_filename_name(spec),
            seen_dashdash,
        ) {
            return Ok(code);
        }
        // `add_reflog_for_walk()` refuses an UNINTERESTING commit the moment it is
        // pended (reflog-walk.c:165-166), once the operand has resolved.
        let after_reflog_walk = reflog_from.is_some_and(|(g, _)| at >= g);
        if after_reflog_walk {
            if let Some(name) = super::log::reflog_excluded_tip(
                &repo,
                &[spec.to_string()],
                &[negated],
                seen_dashdash,
            ) {
                return Ok(fatal(&format!("cannot walk reflogs for {name}\n")));
            }
        }
        match parsed {
            // `--not <rev>` and `^<rev>` are the same thing twice: `handle_revision_arg_1`
            // flips `UNINTERESTING` once for the `^` and `setup_revisions` flips it once
            // for the `--not`, so the two together cancel back to a positive revision.
            RevSpec::Include(id) if negated => {
                plain.push(((*spec).to_string(), id));
                walk_hidden.push(id);
            }
            // `if (revs->reflog_info && obj->type == OBJ_COMMIT)`: the commit
            // walks its reflog and is not pended; a tag, tree or blob still is.
            RevSpec::Include(id)
                if after_reflog_walk && repo.find_object(id).is_ok_and(|o| o.kind == Kind::Commit) =>
            {
                reflog_names.push((*spec).to_string());
            }
            RevSpec::Include(id) => {
                plain.push(((*spec).to_string(), id));
                walk_tips.push(id);
                walk_tip_sources.push((*spec).to_string());
            }
            // `<rev>^!` is `add_parents_only()` with the flags flipped: every parent
            // is pended UNINTERESTING *first*, and only then does
            // `handle_revision_arg_1()` fall through and pend the commit itself
            // positive. That clears `no_walk` and makes the record a one-commit
            // walk. It matters as soon as a second argument names one of those
            // parents — `git show HEAD^! HEAD^@` prints the merge alone, because
            // the `^@` parents are already excluded by the `^!`.
            RevSpec::ExcludeParents(id) => {
                let parents = parents_of(&repo, id)?;
                // `add_parents_only()` is handed `arg_minus_excl` — the argument
                // with its `^!` cut off — and `get_reference()` records *that* as
                // the pending object's name, so `--source` prints `HEAD`, not
                // `HEAD^!` (revision.c:2186-2191).
                let name = parents_only_name(spec, "^!");
                if negated {
                    for p in parents {
                        plain.push((name.to_string(), p));
                        walk_tips.push(p);
                        walk_tip_sources.push(name.to_string());
                    }
                    plain.push((name.to_string(), id));
                    walk_hidden.push(id);
                } else {
                    for p in &parents {
                        plain.push((name.to_string(), *p));
                    }
                    walk_hidden.extend(parents);
                    plain.push((name.to_string(), id));
                    walk_tips.push(id);
                    walk_tip_sources.push(name.to_string());
                }
            }
            RevSpec::Exclude(id) if negated => {
                plain.push(((*spec).to_string(), id));
                walk_tips.push(id);
                walk_tip_sources.push((*spec).to_string());
            }
            RevSpec::Exclude(id) => {
                plain.push(((*spec).to_string(), id));
                walk_hidden.push(id);
            }
            RevSpec::Range { from, to } => {
                // `A..B` is `^A B`, and under `--not` each endpoint takes the other
                // side — `handle_dotdot_1` derives both from the one `flags` word,
                // and pends the excluded endpoint first.
                let (tip, hidden, right) = if negated { (from, to, false) } else { (to, from, true) };
                let name = range_endpoint(spec, "..", right);
                plain.push((range_endpoint(spec, "..", !right), hidden));
                walk_hidden.push(hidden);
                // The positive endpoint is an ordinary pending object, which is
                // what `cmd_show` prints when a later `--no-walk` restored the
                // flag the range had cleared.
                plain.push((name.clone(), tip));
                walk_tips.push(tip);
                walk_tip_sources.push(name);
            }
            RevSpec::Merge { theirs, ours } => {
                // `theirs...ours` = reachable from either but not both, which git
                // computes as `theirs ours --not $(merge-base theirs ours)`. Under
                // `--not` the endpoints take the excluded flags and the merge bases
                // the positive ones: the same three objects with their sides swapped.
                // `handle_dotdot_1()` takes the bases of the commits the endpoints
                // peel to (revision.c:2089-2108).
                let peel = |id| crate::objname::walk_pending(&repo, id).unwrap_or(id);
                let (theirs_commit, ours_commit) = (peel(theirs), peel(ours));
                let Some(bases) = operands.merge_bases(theirs_commit, ours_commit) else {
                    return Ok(bad_revision(&repo, spec, seen_dashdash || at >= argv_specs));
                };
                // `get_merge_bases()` parses what its paint reaches, and those are
                // the parent lists `mark_parents_uninteresting()` can follow. With a
                // commit-graph the paint is not modelled; the bases' whole ancestry
                // stands in for it.
                match super::log::merge_base_parsed(&repo, theirs_commit, &[ours_commit]) {
                    Some(painted) => parsed_commits.extend(painted),
                    None => parsed_commits.extend(super::log::ancestor_closure(&repo, &bases)?),
                }
                // `handle_dotdot_1()` pends the merge bases before either endpoint.
                let (left, right) =
                    (range_endpoint(spec, "...", false), range_endpoint(spec, "...", true));
                for mb in &bases {
                    plain.push(((*spec).to_string(), *mb));
                }
                if negated {
                    for mb in bases {
                        walk_tips.push(mb);
                        walk_tip_sources.push((*spec).to_string());
                    }
                    plain.push((left, theirs));
                    plain.push((right, ours));
                    walk_hidden.push(theirs);
                    walk_hidden.push(ours);
                } else {
                    walk_hidden.extend(bases);
                    symmetric_left = true;
                    plain.push((left.clone(), theirs));
                    plain.push((right.clone(), ours));
                    walk_tips.push(theirs);
                    walk_tip_sources.push(left);
                    walk_tips.push(ours);
                    walk_tip_sources.push(right);
                }
            }
            // `<rev>^@` is `add_parents_only()` with the plain flags: the parents enter
            // the pending list positive, and nothing about them is UNINTERESTING, so
            // `no_walk` survives and `git show HEAD^@` prints the parents themselves
            // rather than walking their history. `--not` is what makes them exclusions.
            RevSpec::IncludeOnlyParents(_) if after_reflog_walk => {
                bail!("unsupported option -g with {spec}");
            }
            RevSpec::IncludeOnlyParents(id) => {
                // Same rule as `^!`: the name is `arg_minus_at`, the argument with
                // its `^@` cut off (revision.c:2178-2184).
                let name = parents_only_name(spec, "^@");
                // `handle_revision_arg_1()` strips the leading `^` into `flags_exclude`
                // *before* it looks at the `^@` suffix, so `^<rev>^@` pends the parents
                // UNINTERESTING. gitoxide's `rev_parse()` folds that `^` into its
                // `Exclude…` variants but not into `IncludeOnlyParents`, which comes
                // back as though the caret were not there — so it is read from the
                // token here rather than trusted to the variant.
                let negated = negated ^ spec.starts_with('^');
                for p in parents_of(&repo, id)? {
                    if negated {
                        plain.push((name.to_string(), p));
                        walk_hidden.push(p);
                    } else {
                        plain.push((name.to_string(), p));
                        walk_tips.push(p);
                        walk_tip_sources.push(name.to_string());
                    }
                }
            }
        }
    }
    hidden_by.push(walk_hidden.len() - hidden_from_refs);
    if hidden_by.last() > hidden_by.get(no_walk_from) {
        no_walk = false;
    }
    // Ref selections written after the last revision argument.
    if let Some(died) = push_ref_tips(
        specs.len(),
        &mut walk_tips,
        &mut walk_tip_sources,
        &mut walk_hidden,
        &mut plain,
        &mut no_walk,
        &mut operands,
    )? {
        return Ok(died.exit());
    }
    // Any `^<rev>` clears `revs->no_walk` (`add_pending_object_with_path`), so `cmd_show` hands
    // the whole pending list to `cmd_log_walk` instead of printing the objects one by one. Both
    // gates that list then passes — `check_single_commit`'s `deref_tag` and `handle_commit`'s tag
    // loop — see through an annotated tag to the commit it names, on the positive and the negative
    // side alike, which is why `git show v1 ^v1` prints nothing rather than the tag's own header.
    let needs_walk = !no_walk;
    // `if (!rev.no_walk) { ret = cmd_log_walk(&rev); ... }` (builtin/log.c:696-701):
    // a walk is `git log`'s, graph and every walk option included, so a command
    // line this port's own walk does not cover goes to `git log`'s under
    // `Flavor::Show`. `--stdin` is excluded because its lines are read already.
    let prints_side = symmetric_left && matches!(&pretty, Pretty::User(f) if user_format_has_mark(f));
    if needs_walk && !read_stdin && (graph || prints_side || unparsed.is_some()) {
        return super::log::show_walk(args);
    }
    if let Some(s) = unparsed {
        bail!("unsupported option {s}");
    }
    // `if (revs->reflog_info && revs->limited) die(...)` (revision.c:3218-3219).
    // `-L` and `--graph` set `topo_order` (revision.c:3177, :2788), which is what
    // limits it (revision.c:3195-3196).
    if reflog_from.is_some() && (order != super::log::Order::Default || line_level || graph) {
        return Ok(fatal("cannot combine --walk-reflogs with history-limiting options\n"));
    }
    // `die_for_incompatible_opt3(graph, reverse, reflog_info)` (revision.c:3228-3230,
    // parse-options.c:1538-1566), then `--no-walk` against `--graph`
    // (revision.c:3235-3236), which `cmd_show`'s `rev.no_walk = 1` meets unless
    // a range cleared it.
    let together: Vec<&str> = [(graph, "--graph"), (reverse, "--reverse"), (reflog_from.is_some(), "--walk-reflogs")]
        .into_iter()
        .filter_map(|(set, name)| set.then_some(name))
        .collect();
    match together[..] {
        [a, b, c] => return Ok(fatal(&format!("options '{a}', '{b}', and '{c}' cannot be used together\n"))),
        [a, b] => return Ok(fatal(&format!("options '{a}' and '{b}' cannot be used together\n"))),
        _ => {}
    }
    if no_walk && graph {
        return Ok(fatal("options '--no-walk' and '--graph' cannot be used together\n"));
    }
    if graph {
        // `cmd_log_walk()` under `--graph` draws the graph `git log` does; this
        // walk has no graph renderer behind it.
        bail!("unsupported option --graph");
    }
    if needs_walk {
        // `prepare_revision_walk()` starts with `handle_commit()` over the pending list.
        if let Err(died) = operands.prepare() {
            return Ok(died.exit());
        }
        for id in walk_tips.iter_mut().chain(walk_hidden.iter_mut()) {
            if let Some(peeled) = repo
                .find_object(*id)
                .ok()
                .and_then(|o| o.peel_tags_to_end().ok())
            {
                *id = peeled.id;
            }
        }
    }
    // What is left after that peel and is still not a commit — a tree, a blob — is an
    // object for `--objects` to list, never a commit `handle_commit()` hands back to
    // the walk, so `git show ^HEAD HEAD^{tree}` walks from nothing and prints nothing.
    // `-L` is excluded because its own gate runs first: `check_single_commit()` dies
    // naming the non-commit rather than quietly dropping it.
    if needs_walk && !line_level {
        let mut tips = Vec::with_capacity(walk_tips.len());
        let mut sources = Vec::with_capacity(walk_tip_sources.len());
        for (tip, source) in walk_tips.drain(..).zip(walk_tip_sources.drain(..)) {
            if operands.is_commit(tip) || repo.find_object(tip).is_ok_and(|o| o.kind == Kind::Commit) {
                tips.push(tip);
                sources.push(source);
            }
        }
        walk_tips = tips;
        walk_tip_sources = sources;
    }
    // `cmd_show` hands its pending list to `cmd_log_walk`, so the traversal is
    // `git log`'s: a commit-date-ordered frontier whose ties break by the order
    // tips and parents entered it. Sharing `git log`'s walk is what keeps
    // `git show <range>` from ordering a merge's two lanes differently from
    // `git log <range>` — gitoxide's default `Sorting::BreadthFirst` did.
    let mut walk_abort = None;
    let walked = if needs_walk && reflog_from.is_some() {
        // `get_revision_1()` takes nothing but reflog entries (revision.c:4386-4388);
        // a commit excluded before `-g` hides what it reaches.
        let hidden = super::log::ancestor_closure(&repo, &walk_hidden)?;
        let mut nodes = super::log::reflog_walk(&repo, &reflog_names)?;
        nodes.retain(|n| !hidden.contains(&n.id));
        // A pathspec makes `get_commit_action()` drop the TREESAME entries.
        if !pathspecs.is_empty() {
            let mode = super::simplify::Mode { dense: true, simplify_history: true, first_parent };
            let bottoms: std::collections::HashSet<ObjectId> = walk_hidden.iter().copied().collect();
            let mut sim = super::simplify::ReflogWalk::new(&repo, mode, !walk_hidden.is_empty(), &hidden, &bottoms);
            let mut specs = super::log::PathspecMatcher::new(&repo, &pathspecs)?;
            let mut diff = super::rev_list::PathDiff {
                repo: &repo,
                specs: &mut specs,
                decorations: None,
                pathspec: true,
            };
            let mut kept = Vec::with_capacity(nodes.len());
            for node in nodes {
                sim.pop(node.id, &mut diff)?;
                if sim.shows(node.id, false) {
                    kept.push(node);
                }
            }
            nodes = kept;
        }
        nodes
    } else if needs_walk && !line_level {
        // An UNINTERESTING pending commit makes `cmd_log_walk()` limited unless a
        // topological order can use generation numbers (revision.c:431-436), and
        // `limit_list()` paints only as far as its `SLOP` lets it.
        let generation_numbers = repo.commit_graph().ok().is_some_and(|g| {
            g.num_commits() > 0 && g.commit_at(gix::commitgraph::Position(0)).generation() != 0
        });
        let topo = order != super::log::Order::Default;
        let limited = match topo {
            true => !generation_numbers,
            false => !walk_hidden.is_empty(),
        };
        let mut abort = None;
        let hidden = if walk_hidden.is_empty() {
            std::collections::HashSet::new()
        } else if limited {
            let tips: Vec<(ObjectId, bool)> = walk_tips.iter().map(|id| (*id, false)).collect();
            let paint = super::log::limit_list_paint(
                &repo,
                &super::log::LimitInput {
                    tips: &tips,
                    negatives: &walk_hidden,
                    parsed: &parsed_commits,
                    first_parent,
                    exclude_first_parent_only: false,
                    ages: &counts.ages(),
                },
            );
            abort = paint.abort;
            paint.uninteresting
        } else {
            super::log::ancestor_closure(&repo, &walk_hidden)?
        };
        let (nodes, stopped) = super::log::walk_reporting(
            &repo,
            &walk_tips,
            &walk_tip_sources,
            first_parent,
            &hidden,
            None,
            None,
            None,
        )?;
        if let Some(abort) = abort.or(stopped) {
            if limited {
                // `limit_list()` failed inside `prepare_revision_walk()`, or in
                // `try_to_simplify_commit()` ahead of it (revision.c:1034-1037).
                return Ok(match pathspecs.is_empty() {
                    true => abort.die_setup(),
                    false => abort.die_simplify(),
                });
            }
            walk_abort = Some(abort);
        }
        if order == super::log::Order::Default {
            nodes
        } else {
            super::log::topo_sort(nodes, order == super::log::Order::Date, first_parent)
        }
    } else {
        Vec::new()
    };
    // While `no_walk` stands nothing paints UNINTERESTING over the history, so a
    // pending object is dropped only when `mark_parents_uninteresting()` already
    // reached it (`get_commit_action`'s `commit_ignore`).
    let no_walk_hidden = if !needs_walk && !walk_hidden.is_empty() {
        super::log::no_walk_uninteresting(&repo, &walk_hidden, &parsed_commits)
    } else {
        std::collections::HashSet::new()
    };

    let selection = match formats.resolve() {
        Ok(sel) => sel,
        Err(FormatConflict) => {
            return Ok(fatal(
                "options '--name-only', '--name-status', '--check', and '-s' cannot be used together\n",
            ))
        }
    };

    // Compile `-G` once, in git's default (basic-regex) dialect, matching `git log`.
    // `-S`'s needle is a literal unless `--pickaxe-regex` promoted it, which is the
    // `DIFF_PICKAXE_REGEX` branch of `diffcore_pickaxe()`'s `has_changes` —
    // `pickaxe_match()` then counts regex matches where it counted substrings.
    // `diff_setup_done()` (diff.c): `DIFF_PICKAXE_REGEX` is `-S`'s modifier, and git
    // names the pairing explicitly rather than ignoring it.
    let mut objfind: Vec<ObjectId> = Vec::with_capacity(find_object_specs.len());
    for spec in &find_object_specs {
        match crate::objname::find_object(&repo, spec) {
            Ok(id) => objfind.push(id),
            Err(e) => return Ok(e.report()),
        }
    }
    // `diff_setup_done()` (diff.c:5241-5253): the pickaxe kinds exclude one another,
    // and `--pickaxe-all` has no meaning for `--find-object`.
    if usize::from(pickaxe_s.is_some()) + usize::from(pickaxe_g.is_some()) + usize::from(!objfind.is_empty()) > 1 {
        return Ok(fatal("options '-G', '-S', and '--find-object' cannot be used together\n"));
    }
    if pickaxe_regex && pickaxe_g.is_some() {
        return Ok(fatal(
            "options '-G' and '--pickaxe-regex' cannot be used together, \
             use '--pickaxe-regex' with '-S'\n",
        ));
    }
    if pickaxe_all && !objfind.is_empty() {
        return Ok(fatal(
            "options '--pickaxe-all' and '--find-object' cannot be used together, \
             use '--pickaxe-all' with '-G' and '-S'\n",
        ));
    }
    // `diffcore_pickaxe()` compiles `-G`, and `-S` under `--pickaxe-regex`, with
    // `REG_EXTENDED | REG_NEWLINE` (diffcore-pickaxe.c:242-246) — not in `--grep`'s
    // dialect — and a failure is only raised once a commit is diffed.
    let mut bad_regex: Option<String> = None;
    let s = pickaxe_s
        .as_deref()
        .map(|n| super::diff_pickaxe::compile_needle(n.as_bytes().to_vec(), pickaxe_regex, pickaxe_icase))
        .transpose()
        .unwrap_or_else(|msg| {
            bad_regex.get_or_insert(msg);
            None
        });
    let g = pickaxe_g
        .as_deref()
        .map(|p| super::diff_pickaxe::compile_regex_icase(p.as_bytes(), pickaxe_icase))
        .transpose()
        .unwrap_or_else(|msg| {
            bad_regex.get_or_insert(msg);
            None
        });
    let pickaxe = Pickaxe { s, g, objfind, all: pickaxe_all, bad_regex };

    let mut out: Vec<u8> = Vec::new();
    // git marks each commit it prints as SHOWN, so a commit named twice (or reached
    // twice by a walk) is printed once. Blobs, trees, and tags are not deduplicated.
    let mut shown: Vec<ObjectId> = Vec::new();
    // git's `rev_info.shown_one`, which drives the inter-record separator.
    let mut shown_one = false;
    // `if (!revs->show_notes_given && revs->show_notes_by_default)` at the end of
    // `setup_revisions()` (revision.c:3217-3220): the default notes tree, and it
    // counts as given, so the `cmd_log_init_finish()` test below leaves it alone.
    if !notes_opt.given && show_notes_by_default {
        notes_opt.enable_default();
        notes_opt.given = true;
    }
    if !notes_opt.given && (!pretty_given || matches!(pretty, Pretty::User(_))) {
        notes_opt.show_only();
    }
    let notes_trees = super::notes::load_display(&repo, &notes_opt)?;
    let (cfg_subject_prefix, cfg_encode_email_headers) = super::log::email_config(&repo);
    // `get_log_output_encoding()` (environment.c:189-198): `--encoding=` wins, then
    // `i18n.logOutputEncoding`, then `i18n.commitEncoding`, and UTF-8 when none of
    // them is set. Resolved exactly as `git log` resolves it, with the same precedence.
    let output_encoding = match log_encoding {
        Some(v) => v,
        None => {
            let cfg = repo.config_snapshot();
            cfg.string("i18n.logOutputEncoding")
                .or_else(|| cfg.string("i18n.commitEncoding"))
                .map(|v| v.to_string())
                .unwrap_or_else(|| "UTF-8".to_string())
        }
    };
    let renderer = super::log::EntryRenderer::with_color(&repo, want_color);
    let rename_warn = std::cell::RefCell::new(RenameWarnState::default());
    // `userdiff_find_by_path()`'s and `whitespace_rule()`'s checks, one stack apiece
    // for every commit shown (attr.c:910-918).
    let attr_checks = std::cell::RefCell::new(super::diff::AttrChecks::new(&repo));
    let diff_status = std::cell::Cell::new((false, false));
    let remerge_odb: std::cell::OnceCell<crate::tmp_objdir::TmpObjdir> = std::cell::OnceCell::new();
    let no_prefix: std::cell::RefCell<Vec<(usize, usize)>> = std::cell::RefCell::new(Vec::new());
    // `prepare_order()` (diffcore-order.c:14-60): read up front so every diff
    // can sort by it; a failure waits for the first non-empty queue.
    let mut order_failure: Option<anyhow::Error> = None;
    let order_read = match &order_cli {
        Some(path) => Some(super::diff_files::read_order_file(path)),
        None if order_assigned => None,
        None => super::status::configured_orderfile(&repo)?
            .map(|path| super::status::read_orderfile(&repo, &path)),
    };
    match order_read {
        Some(Ok(patterns)) => patch_opts.order = Some(std::sync::Arc::new(patterns)),
        Some(Err(e)) => order_failure = Some(e),
        None => {}
    }
    // `revs->diffopt.pathspec`: the command-line pathspec unless `--full-diff`
    // kept it to the walk (revision.c:3165-3167).
    let diff_pathspecs: Vec<Vec<u8>> = match full_diff {
        true => Vec::new(),
        false => pathspecs.clone(),
    };
    let disp = DisplayOpts {
        operands: std::cell::RefCell::new(operands),
        shown_dashes: std::cell::Cell::new(false),
        reflog: std::cell::RefCell::new(None),
        reflog_walk: reflog_from.is_some(),
        date_explicit,
        log_size,
        show_signature,
        notes: &notes_trees,
        notes_shown: notes_opt.show,
        abbrev_commit,
        date_mode,
        show_root,
        merges,
        remerge,
        remerge_odb: &remerge_odb,
        remerge_abbrev,
        no_prefix: &no_prefix,
        exit_code,
        status: &diff_status,
        stat: stat_widths,
        compact_summary,
        relative: patch_opts.relative.clone().unwrap_or_default(),
        dirstat,
        // The two-way patch takes `--line-prefix` from the shared painter, which
        // places it inside a word diff only where git does; see
        // [`super::diff::PatchOpts::line_prefix`].
        patch: super::diff::PatchOpts { line_prefix: line_prefix.clone(), ..patch_opts.clone() },
        order_failure: std::cell::RefCell::new(order_failure),
        decorate,
        decorations: decorations.as_ref(),
        mailmap: use_mailmap.then(|| mailmap.as_ref()).flatten(),
        terminator,
        renderer: &renderer,
        rename_warn: &rename_warn,
        attr_checks: &attr_checks,
        z,
        expand_tabs,
        email: super::log::EmailStyle {
            subject_prefix: &cfg_subject_prefix,
            encode_headers: encode_email_headers.unwrap_or(cfg_encode_email_headers),
            output_encoding: &output_encoding,
        },
        output_encoding: &output_encoding,
        combined_all_paths,
    };
    if line_level {
        // `check_single_commit`: the ranges are resolved against exactly one pending
        // commit, so several positive endpoints leave the starting blob undefined.
        if walk_tips.len() > 1 {
            return Ok(fatal(&format!(
                "More than one commit to dig from: {} and {}?\n",
                walk_tip_sources.get(1).map(String::as_str).unwrap_or_default(),
                walk_tip_sources.first().map(String::as_str).unwrap_or_default()
            )));
        }
        let Some(start) = walk_tips.first().copied() else {
            return Ok(fatal("No commit specified?\n"));
        };
        let start = match repo.find_object(start).map_err(|e| e.to_string()).and_then(|o| o.peel_to_kind(Kind::Commit).map_err(|e| e.to_string())) {
            Ok(o) => o.id,
            Err(_) => {
                let name = walk_tip_sources.first().map(String::as_str).unwrap_or_default();
                return Ok(fatal(&format!("Non commit {name}?\n")));
            }
        };
        let tracked = match line_log::parse_lines(&repo, start, &line_ranges) {
            Ok(t) => t,
            Err(e) => return Ok(fatal(&format!("{}\n", e.0))),
        };
        if needs_walk {
            // A range endpoint clears `no_walk`, so this is `cmd_log_walk` — the same
            // line-level traversal `git log -L` runs, topological order included.
            let hidden = if walk_hidden.is_empty() {
                std::collections::HashSet::new()
            } else {
                super::log::ancestor_closure(&repo, &walk_hidden)?
            };
            let nodes = super::log::walk(&repo, &[start], &[], first_parent, &hidden, None, None)?;
            let nodes = super::log::topo_sort(nodes, false, first_parent);
            let mut tracker = line_log::Tracker::new(&repo, start, tracked, first_parent);
            for node in &nodes {
                let (Some(range), _) = tracker.process(node.id, &node.parents)? else {
                    continue;
                };
                let pairs = line_log::queue_pairs(&range);
                let shown_this = show_one(&repo, &mut out, &node.id.to_string(), node.id, &pretty, selection, &diff_pathspecs, &disp, &pickaxe, &mut shown, None, &mut shown_one, Some(&pairs));
                line_patch_died(shown_this, &out, &line_prefix, &no_prefix.borrow())?;
            }
        } else {
            // `no_walk` never parses the pending commit's parents, so their tree ids
            // read back as absent and every tracked file is queued as a creation —
            // which is why `git show -L` prints the range as a brand-new file. A
            // merge takes the multi-parent path instead, whose bookkeeping clears the
            // commit's own record, so it shows a header and no diff at all.
            let commit = repo.find_object(start)?.try_into_commit()?;
            let is_merge = commit.parent_ids().count() > 1;
            let mut pairs: Vec<(line_log::Pair, Vec<line_log::Range>)> = Vec::new();
            if !is_merge {
                let mut tracker = line_log::Tracker::new(&repo, start, tracked, first_parent);
                if let (Some(range), _) = tracker.process(start, &[])? {
                    pairs = line_log::queue_pairs(&range);
                }
            }
            let spec = walk_tip_sources.first().map(String::as_str).unwrap_or("HEAD");
            let shown_this = show_one(&repo, &mut out, spec, start, &pretty, selection, &diff_pathspecs, &disp, &pickaxe, &mut shown, source_mode.then_some(spec), &mut shown_one, Some(&pairs));
            line_patch_died(shown_this, &out, &line_prefix, &no_prefix.borrow())?;
        }
    } else if needs_walk {
        // `--reverse` is applied to what the walk produced, which is where
        // `get_revision()` applies it too.
        // `--max-count`: `get_revision_internal()` stops handing commits back once the
        // counter runs out, and `--reverse` reverses what survived that limit rather
        // than limiting the reversed stream (revision.c:4683-4692).
        let mut nodes = walked;
        // `--since`/`--until`/`--max-age`/`--min-age`/`--since-as-filter`,
        // measured against `comparison_date()` (revision.c:4211-4217): the reflog
        // entry's date under `-g`, the committer date otherwise. A reflog walk
        // drops the entries the `max_age` test fails as it hands them out
        // (revision.c:4472-4476); any other walk is cut as
        // [`crate::revopt::Ages::cut_max_age`] describes, limited by a range's
        // UNINTERESTING bottom (revision.c:431-436) or by `topo_order`
        // (revision.c:3195-3196). `get_commit_action()`'s two tests follow.
        let ages = counts.ages();
        if ages.any() {
            let mut dates: std::collections::HashMap<ObjectId, i64> = std::collections::HashMap::new();
            for node in &nodes {
                if node.reflog.is_none() {
                    dates.insert(node.id, commit_date(&repo.find_commit(node.id)?));
                }
            }
            let date = |node: &super::log::Node| match &node.reflog {
                Some(entry) => entry.seconds(),
                None => dates.get(&node.id).copied().unwrap_or(0),
            };
            if reflog_from.is_some() {
                nodes.retain(|n| !ages.below_max_age(date(n)));
            } else if ages.max_age.is_some() {
                let limited = !walk_hidden.is_empty() || order != super::log::Order::Default;
                let parents_of: std::collections::HashMap<ObjectId, Vec<ObjectId>> = nodes
                    .iter()
                    .map(|n| {
                        let followed = match first_parent {
                            true => &n.parents[..n.parents.len().min(1)],
                            false => &n.parents[..],
                        };
                        (n.id, followed.to_vec())
                    })
                    .collect();
                let walked: Vec<ObjectId> = nodes.iter().map(|n| n.id).collect();
                let kept = ages.cut_max_age(
                    &walked,
                    &walk_tips,
                    limited,
                    |id| parents_of.get(id).cloned().unwrap_or_default(),
                    |id| dates.get(id).copied().unwrap_or(0),
                );
                let mut by_id: std::collections::HashMap<ObjectId, super::log::Node> =
                    nodes.into_iter().map(|n| (n.id, n)).collect();
                nodes = kept.iter().filter_map(|id| by_id.remove(id)).collect();
            }
            nodes.retain(|n| !ages.ignores(date(n)));
        }
        // `--max-count-oldest` keeps the *last* `max_count` commits of the walk,
        // still in walk order (`retrieve_oldest_commits()`, revision.c:4596-4657),
        // and `--skip` cannot accompany it (revision.c:2353-2355).
        if counts.max_count_oldest {
            if let Some(n) = max_count {
                let drop = nodes.len().saturating_sub(n);
                nodes.drain(..drop);
            }
        } else {
            nodes.drain(..counts.skip.min(nodes.len()));
            if let Some(n) = max_count {
                if nodes.len() >= n {
                    // The walk was never asked for the commit it cannot hand out.
                    walk_abort = None;
                }
                nodes.truncate(n);
            }
        }
        if reverse {
            nodes.reverse();
            // `--reverse` collects the whole walk before it prints any of it.
            if let Some(abort) = walk_abort.take() {
                return Ok(abort.die_traverse());
            }
        }
        for node in &nodes {
            let id = node.id;
            // A reflog entry is shown whatever came before it: `get_revision_1()`
            // clears `SHOWN` on each commit `next_reflog_entry()` hands out
            // (revision.c:4404-4405), and `show_log()` prints its selector.
            if node.reflog.is_some() {
                shown.clear();
            }
            *disp.reflog.borrow_mut() = node.reflog.clone();
            let shown_this = show_one(&repo, &mut out, &id.to_string(), id, &pretty, selection, &diff_pathspecs, &disp, &pickaxe, &mut shown, source_mode.then_some(node.source.as_str()), &mut shown_one, None);
            if let Err(e) = shown_this {
                if e.downcast_ref::<crate::fatal::Fatal>().is_some() {
                    write_shown(out, &line_prefix, &no_prefix.borrow());
                }
                return Err(e);
            }
        }
        if let Some(abort) = walk_abort {
            write_shown(out, &line_prefix, &no_prefix.borrow());
            return Ok(match pathspecs.is_empty() {
                true => abort.die_traverse(),
                false => abort.die_simplify(),
            });
        }
    } else {
        // `cmd_show` reuses one `rev_info` across its pending loop, and the first
        // commit it hands to `cmd_log_walk` consumes `--reverse`
        // (`revs->reverse = 0; revs->reverse_output_stage = 1`, revision.c:4683).
        // Every commit after that is popped straight off `revs->commits`
        // (revision.c:4687-4692), past the `commit_ignore` check
        // `get_revision_internal()` would have applied — which is why
        // `git show --no-walk --reverse main ^main~2` prints `main~2` as well.
        let mut reverse_stage = false;
        // `handle_commit()` sets SEEN on the object, and the flag outlives the
        // one-entry walk it was set in, so a commit pended twice — the merge base
        // of `A...B` and the endpoint that names it, say — is walked once.
        let mut seen_pending: Vec<ObjectId> = Vec::new();
        // Each one-entry walk runs `get_revision_1()`'s `REV_WALK_NO_WALK` arm,
        // which since 2.56 runs `try_to_simplify_commit()` on the commit
        // (revision.c:4478-4482), so with a pathspec `get_commit_action()` drops a
        // commit TREESAME to its parent. A topological order or `-L` makes the
        // walk limited or topological instead (`get_walk_mode()`,
        // revision.c:4423-4434), which skips the arm. What the simplification
        // records lives on the commit objects, so one state serves the whole loop.
        let no_walk_simplify = reflog_from.is_none()
            && !line_level
            && order == super::log::Order::Default
            && !pathspecs.is_empty();
        let mut no_walk_specs = match no_walk_simplify {
            true => Some(super::log::PathspecMatcher::new(&repo, &pathspecs)?),
            false => None,
        };
        let nothing: std::collections::HashSet<ObjectId> = std::collections::HashSet::new();
        let mut no_walk_sim = super::simplify::ReflogWalk::new(
            &repo,
            super::simplify::Mode { dense: true, simplify_history: true, first_parent },
            false,
            &nothing,
            &nothing,
        );
        // `revs->skip_count`, spent inside `get_revision()` — the one-entry walk
        // `cmd_show` runs per pending commit consults the same counter, so the
        // skip is spread across the pending list rather than restarting at each
        // entry. A pended tree or blob never reaches `get_revision()` and so
        // never spends one.
        let mut skip_left = counts.skip;
        for (spec, id) in &plain {
            // `cmd_log_walk()` starts with `handle_commit()` parsing it.
            let parsed = disp.operands.borrow_mut().parse_pended(*id, spec);
            if let Err(died) = parsed {
                write_shown(out, &line_prefix, &no_prefix.borrow());
                return Ok(died.exit());
            }
            let is_commit = repo.find_object(*id).is_ok_and(|o| o.kind == Kind::Commit);
            // Under `-g` the one-entry walk `cmd_show` runs for a pending commit
            // hands out reflog entries only, and there are none: it prints
            // nothing and spends no `--skip`.
            if is_commit && reflog_from.is_some() {
                continue;
            }
            if is_commit {
                if seen_pending.contains(id) {
                    continue;
                }
                seen_pending.push(*id);
                if !reverse_stage && no_walk_hidden.contains(id) {
                    reverse_stage = reverse;
                    continue;
                }
                reverse_stage = reverse;
                // `get_revision_1()`'s `max_age` test on the `REV_WALK_NO_WALK` pop
                // (revision.c:4472-4476), then `get_commit_action()`'s two.
                let ages = counts.ages();
                let seconds = commit_date(&repo.find_commit(*id)?);
                if ages.below_max_age(seconds) || ages.ignores(seconds) {
                    continue;
                }
                if let Some(specs) = no_walk_specs.as_mut() {
                    let mut diff = super::rev_list::PathDiff {
                        repo: &repo,
                        specs,
                        decorations: None,
                        pathspec: true,
                    };
                    no_walk_sim.pop(*id, &mut diff)?;
                    if !no_walk_sim.shows(*id, false) {
                        continue;
                    }
                }
                if skip_left > 0 {
                    skip_left -= 1;
                    continue;
                }
            }
            // `out` holds what git has written already, so a `die()` of the object database
            // (`use_pack()`'s, say) is raised here, after it, rather than where it happens.
            let shown_this = gix::odb::store::defer_die(|| {
                show_one(&repo, &mut out, spec, *id, &pretty, selection, &diff_pathspecs, &disp, &pickaxe, &mut shown, source_mode.then_some(spec.as_str()), &mut shown_one, None)
            });
            if let Err(e) = shown_this.unwrap_or_else(|message| Err(crate::fatal::die(message))) {
                // git writes each object as `cmd_show()` reaches it, so a `die()`
                // partway through the list — `regcomp_or_die()` on the first commit
                // diffed, say — leaves the objects before it already printed.
                write_shown(out, &line_prefix, &no_prefix.borrow());
                // `ret = error(…)` ends the loop and is `cmd_show()`'s return value.
                if e.downcast_ref::<UnreadableTagged>().is_some() {
                    return Ok(ExitCode::from(255));
                }
                return Err(e);
            }
            // `for (i = 0; i < rev.pending.nr && !ret; i++)`: each commit's own walk returns
            // `diff_result_code()`, and the first one that is not zero ends the loop
            // (builtin/log.c:704, 754).
            let (changed, failed) = diff_status.get();
            if is_commit && (failed || exit_code && changed) {
                break;
            }
        }
    }

    // Persist whatever abbreviations the header renderer computed, as `git log`
    // does at the end of its walk.
    drop(disp);
    renderer.finish();

    // `--line-prefix`: `emit_line_0()` writes `diff_line_prefix(o)` in front of
    // every emitted line, and for a history verb that includes the header
    // `show_log()` wrote — measured against stock 2.55.0, `git show
    // --line-prefix='>>'` prefixes the `commit`/`Author:`/message lines too.
    //
    // The `-z` formats are the one shape this whole-buffer pass cannot reproduce:
    // git prefixes each NUL-terminated *record*, not each NUL, so a `--numstat -z`
    // rename (`<counts>\0<from>\0<to>\0`) carries one prefix where splitting on
    // NUL would write three. That combination is refused rather than approximated.
    // Where each `cmd_log_walk_no_free()`'s report goes, as offsets into the prefixed
    // output: the prefix is written at line starts only, so prefixing the bytes before
    // a cut gives exactly the bytes the whole buffer has before it.
    let cuts: Vec<(usize, super::diffcore_rename::Warnings)> = rename_warn
        .borrow()
        .per_commit
        .iter()
        .filter(|(_, w)| w.needed_rename_limit != 0 || w.degraded_cc_to_c)
        .map(|&(at, w)| {
            let spans: Vec<(usize, usize)> =
                no_prefix.borrow().iter().filter(|(s, _)| *s < at).map(|&(s, e)| (s, e.min(at))).collect();
            (apply_line_prefix_except(out[..at].to_vec(), &line_prefix, &spans).len(), w)
        })
        .collect();
    let out = apply_line_prefix_except(out, &line_prefix, &no_prefix.borrow());
    // `diff_result_code()` (diff.c): `01` when `--exit-code` saw changes, `02` when
    // `--check` found a whitespace error. The two are or-ed, but they never both
    // fire: `DIFF_FORMAT_CHECKDIFF` is the only format under `--check`, and it
    // reports through `check_failed` alone.
    let (has_changes, check_failed) = diff_status.get();
    // `cmd_log_walk_no_free()` reports a failed check alone (builtin/log.c:443-447).
    let result_code = match check_failed {
        true => 2,
        false => u8::from(exit_code && has_changes),
    };
    // One `cmd_log_walk()` for the whole walk reports once, at the end; under
    // `no_walk` each pending commit's `diff_result_code()` reports right after it.
    let cuts = if needs_walk { Vec::new() } else { cuts };
    let mut stdout = std::io::stdout().lock();
    let mut written = 0usize;
    let mut write_through = |stdout: &mut std::io::StdoutLock<'_>| -> std::io::Result<()> {
        for &(at, w) in &cuts {
            stdout.write_all(&out[written..at])?;
            stdout.flush()?;
            written = at;
            w.emit("diff.renameLimit");
        }
        stdout.write_all(&out[written..])?;
        stdout.flush()
    };
    let rc = match write_through(&mut stdout) {
        Ok(()) => Ok(ExitCode::from(result_code)),
        // A downstream `| head` closing the pipe is not an error; git leaves by
        // way of SIGPIPE rather than returning a status of its own.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
            crate::sigpipe::exit_broken_pipe()
        }
        Err(e) => Err(e.into()),
    };
    // `diff_result_code()` reports the rename limit the run would have needed, and
    // `diff_warn_rename_limit()` opens with `fflush(stdout)` — so the warnings land
    // after everything the command printed (diff.c:7038-7040, 7546-7548).
    if needs_walk {
        // One `cmd_log_walk()` for the whole walk, so one report: whatever the last
        // commit's rename pass left in `rev.diffopt`.
        rename_warn.borrow().current.emit("diff.renameLimit");
    }
    rc
}

/// The name `add_parents_only()` pends a `<rev>^@` / `<rev>^!` argument under:
/// the argument with its mark cut off (`arg_minus_at` / `arg_minus_excl`,
/// revision.c:2178-2191) and, since `add_parents_only()` steps past a leading
/// `^` before calling `get_reference()` (revision.c:1898-1901), without that
/// either. `--source` prints this name, not the argument as written.
fn parents_only_name<'a>(spec: &'a str, mark: &str) -> &'a str {
    let base = spec.strip_suffix(mark).unwrap_or(spec);
    base.strip_prefix('^').unwrap_or(base)
}

/// The parents of the commit `id` names, for the `<rev>^@` and `<rev>^!` forms.
///
/// `add_parents_only()` peels the tag chain before it reads the parent list, so
/// `v1^@` names the parents of the commit `v1` tags rather than failing on the tag
/// object itself.
fn parents_of(repo: &gix::Repository, id: ObjectId) -> Result<Vec<ObjectId>> {
    let commit = repo.find_object(id)?.peel_tags_to_end()?.try_into_commit()?;
    Ok(commit.parent_ids().map(|p| p.detach()).collect())
}

/// Whether a user format expands `%m`, the one placeholder that prints a commit's
/// `SYMMETRIC_LEFT` side (`format_commit_one()`, pretty.c). `%%` is a literal `%`.
fn user_format_has_mark(fmt: &str) -> bool {
    let mut bytes = fmt.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            match bytes.next() {
                Some(b'm') => return true,
                Some(_) | None => {}
            }
        }
    }
    false
}

/// The name git records for one endpoint of a range argument under `--source`.
///
/// `handle_dotdot_1` passes the endpoint token — not the whole argument — to
/// `add_pending_object`, so `main~2..main` names its tip `main` and an omitted
/// endpoint (`..main`, `main..`) means `HEAD`.
fn range_endpoint(spec: &str, sep: &str, right: bool) -> String {
    let picked = match spec.split_once(sep) {
        Some((a, b)) => {
            if right {
                b
            } else {
                a
            }
        }
        None => spec,
    };
    if picked.is_empty() {
        "HEAD".to_string()
    } else {
        picked.to_string()
    }
}

/// Print `fatal: <msg>` on stderr and yield git's fatal exit code.
fn fatal(msg: &str) -> ExitCode {
    eprint!("fatal: {msg}");
    ExitCode::from(128)
}

/// Whether a command-line operand is `setup_revisions()`'s filename fallback: it
/// names a path in the working tree (or the index) and has no reading as a
/// revision. Anything with range or parent-mark syntax is left to the resolver.
fn is_unresolvable_path(repo: &gix::Repository, spec: &str) -> bool {
    super::log::spec_is_path(repo, spec)
        && !spec.contains("..")
        && matches!(crate::objname::parents_only(spec), crate::objname::ParentsOnly::Absent)
        && repo.rev_parse(BStr::new(spec)).is_err()
        && crate::objname::resolve_quiet(repo, spec).is_none()
}

/// The fatal `setup_revisions()` raises for an unresolvable revision argument,
/// shared with `git log` — `cmd_show` runs the same `cmd_log_init`. Already
/// carries its own `fatal: ` prefix, so it goes to stderr directly rather than
/// through [`fatal`].
/// `seen_dashdash` is `setup_revisions()`'s: once a `--` has been seen anywhere on
/// the line the operand can no longer be a pathspec, so
/// `if (seen_dashdash || *arg == '^') die(_("bad revision '%s'"), arg);`
/// (revision.c:3035-3036) prints the one-line form without the pathspec advice.
fn bad_revision(repo: &gix::Repository, spec: &str, seen_dashdash: bool) -> ExitCode {
    // `get_short_oid()` is the last thing `get_oid_1()` tries (object-name.c:1134),
    // so a hex prefix that names more than one object earns its own
    // `error: short object ID <p> is ambiguous` and the `hint:` list *before*
    // `setup_revisions()` gives up on the operand, once for each resolution
    // `handle_revision_arg_1()` makes of it. `cmd_show()` sets no
    // `REVARG_COMMITTISH` (builtin/log.c:661-700).
    eprint!("{}", crate::objname::revision_arg_report(repo, spec, false, seen_dashdash, false));
    // An operand `--end-of-options` let through still meets verify_filename()'s
    // first test, `if (*arg == '-') die(...)` (setup.c:285-286).
    if !seen_dashdash && spec.starts_with('-') {
        eprintln!("fatal: option '{spec}' must come before non-option arguments");
        return ExitCode::from(128);
    }
    eprint!(
        "{}",
        super::log::bad_revision_message_in_gated(repo, spec, seen_dashdash)
    );
    ExitCode::from(128)
}

// ---------------------------------------------------------------------------
// Diff output format selection
// ---------------------------------------------------------------------------

/// The diff output formats requested on the command line, before git's
/// precedence rules are applied.
#[derive(Default, Clone, Copy)]
struct Formats {
    no_output: bool,
    name_only: bool,
    name_status: bool,
    raw: bool,
    stat: bool,
    numstat: bool,
    shortstat: bool,
    summary: bool,
    /// `--dirstat`/`--dirstat-by-file`/`--cumulative`: `DIFF_FORMAT_DIRSTAT`.
    dirstat: bool,
    patch: bool,
    /// `--check`: `DIFF_FORMAT_CHECKDIFF`, one of the four mutually exclusive
    /// formats. `diff_setup_done()` lets it clear every other format bit, so a
    /// commit under it prints its whitespace report and nothing else.
    check: bool,
}

/// `--name-only` together with `-s` and nothing else: git rejects this outright.
struct FormatConflict;

/// What actually gets rendered after git's precedence rules.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    /// `-s` alone: no diff output and no separator after the message.
    Disabled,
    /// `--name-only`/`--name-status` win over every other diff format, whatever the
    /// order; `status` picks which of the two.
    Names { status: bool },
    /// `--check`: `diff_flush_checkdiff()` in place of every other format.
    Check,
    /// Any combination of the block formats, rendered in git's fixed order.
    Blocks {
        raw: bool,
        numstat: bool,
        stat: bool,
        shortstat: bool,
        dirstat: bool,
        summary: bool,
        patch: bool,
    },
}

impl Formats {
    fn only_no_output() -> Self {
        Formats {
            no_output: true,
            ..Formats::default()
        }
    }

    fn any_set(self) -> bool {
        self.check
            || self.no_output
            || self.name_only
            || self.name_status
            || self.raw
            || self.stat
            || self.numstat
            || self.shortstat
            || self.summary
            || self.dirstat
            || self.patch
    }

    /// The block formats, i.e. everything `--name-only`/`--name-status` overrides.
    fn any_block(self) -> bool {
        self.raw
            || self.stat
            || self.numstat
            || self.shortstat
            || self.summary
            || self.dirstat
            || self.patch
    }

    /// Apply git's precedence: `-s` suppresses output only when it is the sole
    /// format; `--name-only` beats raw/stat/patch; naming both `-s` and
    /// `--name-only` with no third format is an error.
    fn resolve(mut self) -> Result<Selection, FormatConflict> {
        if !self.any_set() {
            self.patch = true;
        }
        let names = self.name_only || self.name_status;
        // `diff_setup_done()` (diff.c): `HAS_MULTI_BITS(output_format & (NAME |
        // NAME_STATUS | CHECKDIFF | NO_OUTPUT))` dies. `-s` *assigns* NO_OUTPUT
        // rather than or-ing it, which is why `--check -s` is fine (the CHECKDIFF
        // bit is gone by then) while `-s --check` is the fatal.
        if usize::from(self.no_output && !self.any_block())
            + usize::from(self.name_only)
            + usize::from(self.name_status)
            + usize::from(self.check)
            > 1
        {
            return Err(FormatConflict);
        }
        if self.no_output && !names && !self.check && !self.any_block() {
            return Ok(Selection::Disabled);
        }
        // The same `diff_setup_done()` clearing: CHECKDIFF wins over every block
        // format, so `--check --stat` prints only the whitespace report.
        if self.check {
            return Ok(Selection::Check);
        }
        if names {
            return Ok(Selection::Names { status: self.name_status });
        }
        Ok(Selection::Blocks {
            raw: self.raw,
            numstat: self.numstat,
            stat: self.stat,
            shortstat: self.shortstat,
            dirstat: self.dirstat,
            summary: self.summary,
            patch: self.patch,
        })
    }
}

// ---------------------------------------------------------------------------
// Object rendering
// ---------------------------------------------------------------------------

/// The display knobs `git show` shares with `git log`, resolved once from config
/// and the command line.
/// `rev.diffopt`'s two rename-limit fields across a whole `git show` run.
///
/// `cmd_show` keeps one `rev_info` for every object it prints and sets
/// `rev.diffopt.no_free = 1`, so the fields carry over from one pending commit to
/// the next: a commit whose own rename pass never reached
/// `too_many_rename_candidates()` reports whatever the commit before it left there.
#[derive(Default)]
struct RenameWarnState {
    /// The live `rev.diffopt` fields.
    current: super::diffcore_rename::Warnings,
    /// Their value at the end of each rendered commit — one `diff_result_code()`
    /// call apiece under `no_walk` — with the length the output had then, which is
    /// where that call's `fflush(stdout)` puts the report (diff.c:7020).
    per_commit: Vec<(usize, super::diffcore_rename::Warnings)>,
}

struct DisplayOpts<'a> {
    /// The object table the operands were read through, for what a tag names.
    operands: std::cell::RefCell<super::revarg::Operands>,
    /// `opt->shown_dashes`, which `cmd_show()`'s shared `rev_info` carries from one
    /// record to the next: raised by a mail format's notes fence
    /// (`next_commentary_block()`, log-tree.c:685-693) and lowered only by
    /// `log_tree_diff_flush()` (log-tree.c:929).
    shown_dashes: std::cell::Cell<bool>,
    /// The reflog entry the record being rendered stands for under `-g`, which
    /// `show_log()` prints the selector and message of.
    reflog: std::cell::RefCell<Option<super::log::ReflogEntry>>,
    /// `revs->reflog_info` is set: a commit renders only as a reflog entry.
    reflog_walk: bool,
    /// `revs->date_mode_explicit`: `--date=` was given, which the `-g` selector reads.
    date_explicit: bool,
    /// `--log-size` (`revs->show_log_size`).
    log_size: bool,
    /// An order file `prepare_order()` could not read, raised by the first commit
    /// whose diff queue is non-empty (diffcore-order.c:24-26).
    order_failure: std::cell::RefCell<Option<anyhow::Error>>,
    /// `--show-signature` / `--no-show-signature` (`rev_info.show_signature`).
    show_signature: bool,
    /// `log.abbrevCommit` / `--abbrev-commit`: abbreviate the `commit <id>` line.
    abbrev_commit: bool,
    /// `log.date` / `--date=<mode>`: the format of the `Date:` line.
    date_mode: DateMode,
    /// `log.showRoot` / `--root`: whether a root commit's diff against the empty
    /// tree is shown (default true).
    show_root: bool,
    /// The `--diff-merges` mode a merge commit is rendered under, already resolved
    /// against `--first-parent` by `show_setup_revisions_tweak()`.
    merges: super::log::DiffMerges,
    /// `--remerge-diff` / `--diff-merges=remerge` (`revs->remerge_diff`) — see
    /// [`show_commit`], which re-runs each two-parent merge and diffs its result
    /// against the tree the merge actually recorded.
    remerge: bool,
    /// `revs->remerge_objdir`: the scratch object store the re-run merge writes
    /// into, so a conflicted remerge cannot leave blobs and trees in the
    /// repository. `do_remerge_diff()` creates it on the first merge the walk
    /// reaches and reuses it for the rest (log-tree.c:1044-1049), which is what
    /// this [`std::cell::OnceCell`] holds; it stays empty when no merge is reached,
    /// or when `--diff-merges=remerge` was never asked for.
    remerge_odb: &'a std::cell::OnceCell<crate::tmp_objdir::TmpObjdir>,
    /// `DEFAULT_ABBREV` as `do_remerge_diff()` reads it for its conflict-marker
    /// labels (log-tree.c:1057) — the configured `core.abbrev`, captured before
    /// `--abbrev=<n>` was folded into it.
    remerge_abbrev: usize,
    /// Byte ranges of the output that `--line-prefix` must not reach.
    ///
    /// `show_raw_diff()` prints `diff_line_prefix(opt)` only on its `--raw` branch
    /// (combine-diff.c:1244), so a merge's combined `--name-only`/`--name-status`
    /// records go out unprefixed while everything around them is prefixed.
    no_prefix: &'a std::cell::RefCell<Vec<(usize, usize)>>,
    /// `--exit-code` (`o->flags.exit_with_status`): whether the run reports its
    /// findings in the exit status. It also makes `log_tree_diff()`'s
    /// `all_need_diff` true on its own, so the change queue is built even under
    /// `-s`.
    exit_code: bool,
    /// `(o->flags.has_changes, o->flags.check_failed)` accumulated over every
    /// record — the two bits `diff_result_code()` reads.
    status: &'a std::cell::Cell<(bool, bool)>,
    /// The diff options the patch body is rendered with (`-U<n>`, `-w`, prefixes).
    patch: super::diff::PatchOpts,
    /// `--stat` width geometry (see [`StatWidths`]).
    stat: StatWidths,
    /// `--compact-summary`: annotate each stat row with ` (new|gone|mode ±x|…)`.
    compact_summary: bool,
    /// `--relative`'s prefix, already narrowed against; empty when the flag is off.
    /// `strip_prefix()` (diff.c:5009) removes it from the patch, raw, name and stat
    /// writers only.
    relative: String,
    /// `struct dirstat_opts` — the `--dirstat[=<params>]` / `--dirstat-by-file` /
    /// `--cumulative` parameter block, read only when the format is selected.
    dirstat: super::diff_files::DirStat,
    /// `--decorate` / `log.decorate`: the decoration style for the `commit <id>`
    /// and oneline headers. `Off` appends nothing.
    decorate: DecorateStyle,
    /// The commit→refs map behind `decorate`; `None` when decorations are off.
    decorations: Option<&'a Decorations>,
    /// `--use-mailmap` / `log.mailmap`: rewrites the `Author:`/`Commit:` lines
    /// through `.mailmap`. `None` shows the identity as the commit recorded it.
    mailmap: Option<&'a Mailmap>,
    /// `get_commit_format`'s terminator/separator answer for the selected format,
    /// which is `show_log()`'s `opt->use_terminator`.
    terminator: bool,
    /// `git log`'s header formatter, which `cmd_show` shares: it owns the
    /// abbreviation cache so a multi-commit `git show A..B` shortens each id once.
    renderer: &'a super::log::EntryRenderer<'a>,
    /// `opt->diffopt.needed_rename_limit` / `degraded_cc_to_c` as they stood when
    /// each rendered commit finished.
    ///
    /// `cmd_show` reports them through `diff_result_code()`, but where that runs
    /// depends on the shape of the request (builtin/log.c:696-701, 745-754): a walk
    /// is one `cmd_log_walk()` for the whole range, so only the final state is
    /// reported, while a no-walk request runs `cmd_log_walk_no_free()` once per
    /// pending commit and reports after each. `rev.diffopt` is *not* reset between
    /// those calls (`rev.diffopt.no_free = 1`), so a commit whose own pass never
    /// reached the candidate check still reports the previous commit's numbers.
    rename_warn: &'a std::cell::RefCell<RenameWarnState>,
    /// The attribute checks every commit's diff asks, held for the whole command as
    /// git holds each `static struct attr_check`.
    attr_checks: &'a std::cell::RefCell<super::diff::AttrChecks<'a>>,
    /// The notes trees whose `Notes[ (<ref>)]:` block follows the message.
    notes: &'a [super::notes::Tree],
    /// Whether the notes display is on at all — see `RenderCtx::notes_shown`.
    notes_shown: bool,
    /// `-z`: NUL instead of newline as the record terminator, and paths written
    /// raw rather than through `write_name_quoted()`. It reaches the header's own
    /// terminator too — `git show --name-status -z --format=%H` ends the id with a
    /// NUL — and, for a merge's combined record, the separator that follows it.
    z: bool,
    /// `revs->expand_tabs_in_log`, when `--expand-tabs[=<n>]`/`--no-expand-tabs`
    /// set one. `None` leaves the indented header formats on
    /// `expand_tabs_in_log_default`, which is 8.
    expand_tabs: Option<usize>,
    /// `show_log()`'s `ctx.rev = opt; ctx.print_email_subject = 1;`
    /// (log-tree.c:700-701) — the subject prefix and RFC2047 switch the mail
    /// formats read. `cmd_show` runs the same `cmd_log_init`, so unlike
    /// `rev-list` it has both.
    email: super::log::EmailStyle<'a>,
    /// `get_log_output_encoding()`: the charset each commit is re-coded into before
    /// `show_log()` renders it, and — for a user format — the charset the finished
    /// record is converted into on the way out (pretty.c:2026-2046).
    output_encoding: &'a str,
    /// `revs->combined_all_paths`: `show_raw_diff()` (combine-diff.c:1268-1274)
    /// prefixes each combined record with the path as every parent knew it.
    combined_all_paths: bool,
}

/// A path as a record field: quoted the way `write_name_quoted()` does it, or raw
/// under `-z`, where the NUL delimiter makes quoting unnecessary.
fn name_bytes(path: &[u8], z: bool) -> Vec<u8> {
    if z {
        path.to_vec()
    } else {
        super::diff_files::quoted_name_bytes(path)
    }
}

/// Parse an integer with git's lenient `strtoul`-ish behavior for a `--stat*=<n>`
/// value; a non-numeric value leaves the slot at its "unset" sentinel.
fn parse_stat_i64(s: &str) -> i64 {
    s.parse::<i64>().unwrap_or(-1)
}


/// Pickaxe search (`-S`/`-G`): limits the shown diff to file pairs whose change
/// text matches, as git's `diffcore-pickaxe` does. Filtering is per file, so a
/// commit that touched several files shows only the ones that match.
struct Pickaxe {
    /// `-S<string>`: a filepair hits when the needle's count differs between the
    /// two sides (a net add or remove). A literal unless `--pickaxe-regex`.
    s: Option<super::diff_pickaxe::Needle>,
    /// `-G<regex>`: a filepair hits when any added/removed line matches.
    g: Option<regex::bytes::Regex>,
    /// `--find-object` (`opt->objfind`): a filepair hits when either valid side's id
    /// is in the set (diffcore-pickaxe.c:140-145). Empty without the option.
    objfind: Vec<ObjectId>,
    /// `--pickaxe-all` (`DIFF_PICKAXE_ALL`): when any pair in the queue matched,
    /// `diffcore_pickaxe()` keeps the *whole* queue instead of only the matches —
    /// so the commit shows every file it touched. When nothing matched the queue is
    /// emptied either way.
    all: bool,
    /// A `-G` / `--pickaxe-regex -S` needle that did not compile. git compiles it in
    /// `diffcore_pickaxe()`, so `regcomp_or_die()` (diffcore-pickaxe.c:219-228) fires
    /// only when a commit is diffed — never for a blob, tree or tag shown alone.
    bad_regex: Option<String>,
}

impl Pickaxe {
    fn active(&self) -> bool {
        self.s.is_some() || self.g.is_some() || self.bad_regex.is_some() || !self.objfind.is_empty()
    }

    /// `regcomp_or_die()` at the first `diffcore_pickaxe()` call.
    fn check(&self) -> Result<()> {
        match &self.bad_regex {
            Some(msg) => Err(crate::fatal::die(format!("invalid regex: {msg}"))),
            None => Ok(()),
        }
    }
}

/// Render the object `id` (named `spec` on the command line), peeling annotated
/// tags to their target after printing the tag header.
#[allow(clippy::too_many_arguments)]
/// An `-L` record's result: a `die()` inside its patch's `diff_flush()` — a
/// `whitespace_rule()` lookup's (ws.c:107-109) — comes after git wrote the records
/// before it, this one's header and the pairs ahead of the one it died on, which `out`
/// holds and which go out before the error.
fn line_patch_died(
    shown: Result<()>,
    out: &[u8],
    line_prefix: &[u8],
    no_prefix: &[(usize, usize)],
) -> Result<()> {
    if let Err(e) = &shown {
        if e.downcast_ref::<super::diff::DiedInFlush>().is_some() {
            let done = apply_line_prefix_except(out.to_vec(), line_prefix, no_prefix);
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(&done).and_then(|()| stdout.flush());
        }
    }
    shown
}

/// The records `cmd_show()` had printed when it died.
fn write_shown(out: Vec<u8>, line_prefix: &[u8], no_prefix: &[(usize, usize)]) {
    let done = apply_line_prefix_except(out, line_prefix, no_prefix);
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&done).and_then(|()| stdout.flush());
}

/// A tag's object that `parse_object()` could not read, already reported.
#[derive(Debug)]
struct UnreadableTagged;

impl std::fmt::Display for UnreadableTagged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("could not read object")
    }
}

impl std::error::Error for UnreadableTagged {}

fn show_one(
    repo: &gix::Repository,
    out: &mut Vec<u8>,
    spec: &str,
    id: ObjectId,
    pretty: &Pretty,
    selection: Selection,
    pathspecs: &[Vec<u8>],
    disp: &DisplayOpts<'_>,
    pickaxe: &Pickaxe,
    shown: &mut Vec<ObjectId>,
    source: Option<&str>,
    shown_one: &mut bool,
    // `line_log_queue_pairs()`' output under `-L`: `Some` replaces the whole diff
    // section with the tracked file pairs, clipped to their ranges.
    line_log_pairs: Option<&[(line_log::Pair, Vec<line_log::Range>)]>,
) -> Result<()> {
    let (object, _) = gix::odb::store::capture_errors(|| repo.find_object(id).map(|obj| obj.detach()));
    let mut obj = match object {
        Ok(obj) => obj.attach(repo),
        // A commit only the commit-graph has: `show_log()` writes what it takes from
        // the id before it needs the buffer.
        Err(_) => {
            out.extend(super::log::show_log_head(repo, id, pretty, disp.abbrev_commit));
            super::log::commit_buffer(repo, id)?.detach().attach(repo)
        }
    };
    // `cmd_show()` writes a blob, a tree and a tag's own lines straight to stdout
    // (`stream_blob_to_fd()`, `fprintf()`, `show_tag_object()`'s `fwrite()`,
    // builtin/log.c:614-639, 708-743), so `--line-prefix` — which only
    // `diff_line_prefix()` and `show_log()` apply — never reaches them. Only a
    // commit's record is prefixed.
    let exempt = |start: usize, out: &Vec<u8>| disp.no_prefix.borrow_mut().push((start, out.len()));
    loop {
        let start = out.len();
        match obj.kind {
            Kind::Blob => {
                out.extend_from_slice(&obj.data);
                exempt(start, out);
                break;
            }
            Kind::Tree => {
                // `case OBJ_TREE:` in `cmd_show` — `if (rev.shown_one) putchar('\n')`
                // before the header, `rev.shown_one = 1` after the listing. Both
                // halves matter: without the first a tree run into a preceding
                // record, without the second whatever followed a tree ran into it.
                // `OBJ_BLOB` does neither, which is why a blob has no separator.
                if *shown_one {
                    out.push(b'\n');
                }
                show_tree(out, &obj, spec, &disp.patch.colors)?;
                exempt(start, out);
                *shown_one = true;
                break;
            }
            Kind::Commit => {
                // Under `-g` a pending commit goes through `cmd_log_walk()`, and
                // that walk hands out reflog entries only (revision.c:4386-4388):
                // the commit a tag names prints nothing.
                if disp.reflog_walk && disp.reflog.borrow().is_none() {
                    break;
                }
                // git prints a given commit at most once (the SHOWN flag).
                if shown.contains(&obj.id) {
                    break;
                }
                shown.push(obj.id);
                let commit = obj.try_into_commit()?;
                show_commit(repo, out, &commit, pretty, selection, pathspecs, disp, pickaxe, source, shown_one, line_log_pairs)?;
                // `cmd_show`'s `case OBJ_COMMIT:` runs one `cmd_log_walk_no_free()`
                // per pending commit, and that closes with `diff_result_code()`
                // (builtin/log.c:745-754) — so each printed commit gets its own
                // rename-limit report, off the shared `rev.diffopt`.
                let cur = disp.rename_warn.borrow().current;
                disp.rename_warn.borrow_mut().per_commit.push((out.len(), cur));
                break;
            }
            Kind::Tag => {
                let target = show_tag(out, &obj, pretty, disp, shown_one)?;
                exempt(start, out);
                // `parse_object()` on what it names (builtin/log.c:722-725).
                let parsed = disp.operands.borrow_mut().parse_object(target, false, false);
                match parsed {
                    Err(died) => return Err(crate::fatal::die(died.0)),
                    Ok(false) => {
                        eprintln!("error: could not read object {target}");
                        return Err(UnreadableTagged.into());
                    }
                    Ok(true) => obj = repo.find_object(target)?,
                }
            }
        }
    }
    Ok(())
}

/// `tree <name>` header followed by the top-level entry names. git echoes the name
/// as it was written on the command line, not the resolved object id.
///
/// The header line is painted in the `commit` color (builtin/log.c:735-738).
fn show_tree(
    out: &mut Vec<u8>,
    obj: &gix::Object<'_>,
    name: &str,
    colors: &diff_color::DiffColors,
) -> Result<()> {
    out.extend_from_slice(colors.get(diff_color::DiffSlot::Commit).as_bytes());
    out.extend_from_slice(b"tree ");
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(colors.reset().as_bytes());
    out.extend_from_slice(b"\n\n");
    for entry in TreeRefIter::from_bytes(&obj.data, obj.id.kind()) {
        let entry = entry?;
        out.extend_from_slice(entry.filename);
        if entry.mode.is_tree() {
            out.push(b'/');
        }
        out.push(b'\n');
    }
    Ok(())
}

/// Annotated-tag header. Returns the id of the object the tag points to so the
/// caller can continue rendering the target.
///
/// `show_tag_object()` sends the `tagger` line through `pp_user_info(&pp,
/// "Tagger", …)`, so the identity block is the selected pretty format's, not one
/// shape for every format (pretty.c:516-595):
///
/// ```c
/// if (pp->fmt == CMIT_FMT_ONELINE)
///         return;
/// …
/// if (cmit_fmt_is_mail(pp->fmt)) {
///         … "From: " … "\nDate: %s\n" …
/// } else {
///         strbuf_addf(sb, "%s: %.*s%.*s\n", what, …);
/// }
/// …
/// switch (pp->fmt) {
/// case CMIT_FMT_MEDIUM:
///         strbuf_addf(sb, "Date:   %s\n", show_ident_date(&ident, &pp->date_mode));
///         break;
/// …
/// ```
///
/// So `oneline` prints no identity at all; the mail formats print `From:` with an
/// RFC2822 `Date:` that `--date=` does not reach; `fuller` pads the label to the
/// `AuthorDate:` column and adds `TaggerDate:` (the `%sDate: ` arm, whose `what`
/// is `Tagger`); `medium` adds `Date:   `; and `short`, `full`, `raw`,
/// `reference` and a user format print `Tagger:` with no date line at all.
fn show_tag(
    out: &mut Vec<u8>,
    obj: &gix::Object<'_>,
    pretty: &Pretty,
    disp: &DisplayOpts<'_>,
    shown_one: &mut bool,
) -> Result<ObjectId> {
    let tag = obj.try_to_tag_ref()?;
    // `--date=relative` measures against the wall clock, as `show_date_relative()`
    // does.
    let now = super::log::now_secs();

    // `case OBJ_TAG:`'s `if (rev.shown_one) putchar('\n');` (builtin/log.c:715-716),
    // which separates a tag from whatever record came before it — the same
    // unconditional newline `case OBJ_TREE:` writes, not the pretty format's
    // terminator.
    if *shown_one {
        out.push(b'\n');
    }
    // `printf("%stag %s%s\n", <commit color>, t->tag, <reset>)` (builtin/log.c:717-719).
    let colors = &disp.patch.colors;
    out.extend_from_slice(colors.get(diff_color::DiffSlot::Commit).as_bytes());
    out.extend_from_slice(b"tag ");
    out.extend_from_slice(tag.name);
    out.extend_from_slice(colors.reset().as_bytes());
    out.push(b'\n');

    match (tag.tagger()?, pretty) {
        (_, Pretty::Oneline) | (None, _) => {}
        (Some(tagger), Pretty::Email | Pretty::MboxRd) => {
            let mut sb: Vec<u8> = Vec::new();
            super::log::write_identity_headers_for(
                &mut sb,
                &tagger,
                // `show_tagger()` builds a zeroed `pretty_print_context` of its own
                // (builtin/log.c:570-577), so `encode_email_headers` is 0 and the
                // name is never Q-encoded, whatever `format.encodeEmailHeaders` or
                // `--encode-email-headers` say; the label it would carry is
                // `get_log_output_encoding()`.
                false,
                disp.email.output_encoding,
                None,
            )?;
            out.extend_from_slice(&sb);
        }
        (Some(tagger), _) => {
            out.extend_from_slice(b"Tagger: ");
            // `pp_user_info()` pads the label out to the `TaggerDate: ` column
            // under `fuller`, the same four spaces it gives `Author:`.
            if matches!(pretty, Pretty::Fuller) {
                out.extend_from_slice(b"    ");
            }
            out.extend_from_slice(tagger.name);
            out.extend_from_slice(b" <");
            out.extend_from_slice(tagger.email);
            out.extend_from_slice(b">\n");
            // Only `CMIT_FMT_MEDIUM` and `CMIT_FMT_FULLER` reach a `Date:` arm of
            // the switch; every other non-mail format falls off its end with
            // nothing written.
            match pretty {
                Pretty::Medium => {
                    let t = tagger.time()?;
                    let date = super::log::fmt_time(t.seconds, t.offset, disp.date_mode.clone(), now);
                    writeln!(out, "Date:   {date}")?;
                }
                Pretty::Fuller => {
                    let t = tagger.time()?;
                    let date = super::log::fmt_time(t.seconds, t.offset, disp.date_mode.clone(), now);
                    writeln!(out, "TaggerDate: {date}")?;
                }
                _ => {}
            }
        }
    }

    // `show_tag_object()` stops its header scan at the blank line and then
    // `fwrite`s the rest of the object verbatim — the blank line included — so the
    // record ends exactly where the object does. `cmd_show` then sets
    // `rev.shown_one = 1` (builtin/log.c:722), which is what puts the blank line
    // between the tag and the object it points at under a separator format; a
    // terminator format (`oneline`, `tformat:`) gets none, and adding one here
    // unconditionally is what used to leave `git show --pretty=oneline <tag>` with
    // a stray blank line.
    out.push(b'\n');
    out.extend_from_slice(tag.message);
    if !tag.message.ends_with(b"\n") {
        out.push(b'\n');
    }
    *shown_one = true;

    Ok(tag.target())
}

/// `log_tree_diff()`'s merge dispatch (log-tree.c:1131-1173), which decides how
/// many records one commit produces and what each of them diffs against.
///
/// `separate` is the only mode that repeats the record: its loop runs once per
/// parent, re-entering `show_log()` each time with `log->parent` set, so a
/// two-parent merge prints two full records. Every other mode prints one.
/// `-L` short-circuits ahead of all of this (log-tree.c:1108-1112), so a
/// line-level request keeps its single record whatever the mode says.
#[allow(clippy::too_many_arguments)]
fn show_commit<'a>(
    repo: &gix::Repository,
    out: &mut Vec<u8>,
    commit: &gix::Commit<'_>,
    pretty: &Pretty,
    selection: Selection,
    pathspecs: &[Vec<u8>],
    disp: &DisplayOpts<'a>,
    pickaxe: &Pickaxe,
    source: Option<&str>,
    shown_one: &mut bool,
    line_log_pairs: Option<&[(line_log::Pair, Vec<line_log::Range>)]>,
) -> Result<()> {
    let parents: Vec<ObjectId> = commit.parent_ids().map(|p| p.detach()).collect();
    // `cmd_show` always sets `rev.diff`, so `diffcore_std()` runs on every
    // commit — `-s` included — and `diffcore_order()` reads the order file at the
    // first non-empty queue, before `show_log()` (diff.c:7519-7520). A merge's
    // queue is the one its `--diff-merges` mode builds: the paths that differ
    // from every parent under `-c`/`--cc` (`diff_tree_combined()` orders them
    // only when there are any), each parent's under `-m`, the first parent's
    // under `first-parent`, none when off.
    if disp.order_failure.borrow().is_some() && (disp.show_root || !parents.is_empty()) {
        let specs = match pathspecs.is_empty() {
            true => None,
            false => Some(super::log::PathspecMatcher::new(repo, pathspecs)?),
        };
        let mut warn = super::diffcore_rename::Warnings::default();
        let mut paths_against = |parent: Option<ObjectId>| -> Result<Vec<Vec<u8>>> {
            let queue = collect_changes(repo, commit, parent, &disp.patch, &mut warn, specs.as_ref(), false, false, disp.attr_checks)?;
            Ok(queue.into_iter().map(|f| f.path).collect())
        };
        use super::log::DiffMerges;
        let queued = match (parents.len() > 1, disp.merges) {
            (false, _) | (true, DiffMerges::FirstParent) => {
                !paths_against(parents.first().copied())?.is_empty()
            }
            (true, DiffMerges::Off) => false,
            (true, DiffMerges::Separate) => {
                let mut any = false;
                for p in &parents {
                    any |= !paths_against(Some(*p))?.is_empty();
                }
                any
            }
            (true, DiffMerges::Combined | DiffMerges::DenseCombined) => {
                let mut common: Option<Vec<Vec<u8>>> = None;
                for p in &parents {
                    let paths = paths_against(Some(*p))?;
                    common = Some(match common {
                        None => paths,
                        Some(c) => c.into_iter().filter(|x| paths.contains(x)).collect(),
                    });
                }
                common.is_some_and(|c| !c.is_empty())
            }
        };
        if queued && !disp.remerge {
            if let Some(e) = disp.order_failure.borrow_mut().take() {
                return Err(e);
            }
        }
    }
    if parents.len() > 1 && line_log_pairs.is_none() {
        // `do_remerge_diff()` (log-tree.c:1134-1142), which is tested ahead of both
        // `combine_merges` and `separate_merges` and so wins over whatever mode
        // `set_remerge_diff()` left behind.
        if disp.remerge {
            // ```c
            //     if (octopus) {
            //             show_log(opt);
            //             fprintf(opt->diffopt.file,
            //                     "diff: warning: Skipping remerge-diff "
            //                     "for octopus merges.\n");
            //             return 1;
            //     }
            // ```
            // (log-tree.c:1135-1141): the header, then the warning on the diff's own
            // output stream — so it is part of stdout, and part of the record.
            if parents.len() > 2 {
                show_commit_record(
                    repo, out, commit, pretty, selection, pathspecs, disp, pickaxe, source,
                    shown_one, line_log_pairs, None, Some(&Remerge::Octopus),
                )?;
                out.extend_from_slice(
                    b"diff: warning: Skipping remerge-diff for octopus merges.\n",
                );
                return Ok(());
            }
            // The scratch object store, created on the first merge the walk reaches
            // and kept for the rest of it (log-tree.c:1044-1049).
            let odb = match disp.remerge_odb.get() {
                Some(odb) => odb,
                None => {
                    let created = crate::tmp_objdir::TmpObjdir::create(repo, "remerge-diff")
                        .context("unable to create temporary object directory")?;
                    let _ = disp.remerge_odb.set(created);
                    disp.remerge_odb.get().expect("just set")
                }
            };
            let scratch = odb.repo();
            let side = remerge_side(scratch, parents[0], parents[1], disp.remerge_abbrev)?;
            // Everything from here on reads through the scratch store, because the
            // merge result lives only there. git gets this by replacing the
            // process's primary ODB outright; the port scopes it to the clone the
            // scratch directory owns.
            let scratch_commit = scratch.find_commit(commit.id())?;
            let r = show_commit_record(
                scratch, out, &scratch_commit, pretty, selection, pathspecs, disp, pickaxe,
                source, shown_one, line_log_pairs, None, Some(&side),
            );
            // `tmp_objdir_discard_objects(opt->remerge_objdir)` (log-tree.c:1087):
            // one commit's re-merge must not be visible to the next one. It runs
            // after the record is rendered, because rendering reads those objects,
            // and it runs even when rendering failed.
            odb.discard_objects()?;
            return r;
        }
        if disp.merges == super::log::DiffMerges::Separate {
            // `log_tree_diff()`'s `showed_log` (log-tree.c:1155-1173): the `for (;;)`
            // loop reports whether *any* of the per-parent flushes printed, and a
            // flush whose queue came out empty prints nothing (log-tree.c:931-937).
            // Written bytes are the signal, because that is what `show_log()` having
            // run leaves behind.
            let mut shown_any = false;
            for p in &parents {
                let before = out.len();
                show_commit_record(
                    repo, out, commit, pretty, selection, pathspecs, disp, pickaxe, source,
                    shown_one, line_log_pairs, Some(*p), None,
                )?;
                shown_any |= out.len() != before;
            }
            // ```c
            // shown = log_tree_diff(opt, commit, &log);
            // if (!shown && opt->loginfo && opt->always_show_header) {
            //         log.parent = NULL;
            //         show_log(opt);
            //         shown = 1;
            // }
            // ```
            //
            // (log-tree.c:1190-1195.) Every parent came out empty, so the merge gets
            // one header with no ` (from <oid>)` insert. `cmd_log_init_finish()`
            // clears `always_show_header` when a pickaxe or a `--diff-filter` is in
            // play (builtin/log.c:333-335), and then nothing is printed at all.
            if !shown_any && !pickaxe.active() && disp.patch.diff_filter.is_none() {
                return show_commit_record(
                    repo, out, commit, pretty, selection, pathspecs, disp, pickaxe, source,
                    shown_one, line_log_pairs, None, None,
                );
            }
            return Ok(());
        }
    }
    show_commit_record(
        repo, out, commit, pretty, selection, pathspecs, disp, pickaxe, source, shown_one,
        line_log_pairs, None, None,
    )
}

/// Put a remerge's conflict notices into a rendered patch, which is the two things
/// `additional_path_headers` does to `diff_flush()`:
///
/// * **A path that has a section already.** `fill_metainfo()` appends the headers
///   after the mode and rename lines and before the `index` line, and raises
///   `must_show_header` so they cannot be dropped (diff.c:4908-4911):
///
///   ```c
///     if ((more_headers = additional_headers(o, name))) {
///             add_formatted_headers(msg, more_headers,
///                                   line_prefix, set, reset);
///             *must_show_header = 1;
///     }
///   ```
///
///   `add_formatted_header()` writes one output line per line of the message, each
///   in the `meta` color (diff.c:3781-3795) — which is why the anchor below is the
///   end of the metainfo block, not the `diff --git` line itself.
/// * **A path that has none.** `create_filepairs_for_header_only_notifications()`
///   (diff.c:7050-7096) invents a pair for it so the notice is not lost, and
///   `builtin_diff()` renders that pair as its `diff --git` line and the headers
///   alone — no `index`, no hunks, because both of its filespecs are the null oid
///   with mode 0 (diff.c:3903-3912, and the `oideq` test at diff.c:4913).
///
/// The rendered patch is the anchor rather than the change queue because this
/// port's patch body comes from the shared `git diff` pipeline, which has no
/// per-path header channel of its own. The insertion point is defined by the same
/// grammar `fill_metainfo()` writes: the metainfo lines it may emit, in the order
/// it emits them, ending at the `index` line.
pub(super) fn splice_remerge_headers(
    body: Vec<u8>,
    headers: &[(Vec<u8>, Vec<String>)],
    // `include_conflict_headers` (diff.c:6610-6615, 6537-6540): the pickaxe and a
    // `--diff-filter` that does not ask for unmerged entries both switch the
    // header-only sections off, and with them the whole reason an otherwise-empty
    // queue prints anything.
    inject_missing: bool,
    colors: &super::diff_color::DiffColors,
    // `o->a_prefix`/`o->b_prefix`, already swapped under `-R`: `builtin_diff()`
    // writes the header-only pair's `diff --git` line with them (diff.c:3903-3912),
    // as it writes every section's, so `--no-prefix` and `--src-prefix` reach it.
    (src_prefix, dst_prefix): (&[u8], &[u8]),
) -> Vec<u8> {
    if headers.is_empty() {
        return body;
    }
    let meta = colors.get(super::diff_color::DiffSlot::Meta);
    let reset = colors.reset();
    let render = |out: &mut Vec<u8>, lines: &[String]| {
        for line in lines {
            for part in line.split('\n') {
                out.extend_from_slice(meta.as_bytes());
                out.extend_from_slice(part.as_bytes());
                out.extend_from_slice(reset.as_bytes());
                out.push(b'\n');
            }
        }
    };
    // The `diff --git <src-prefix><old> <dst-prefix><new>` line's paths, unquoted.
    // A path git had to C-quote is left alone: the header map is keyed by the raw
    // bytes, and a quoted header line would not match it — the notice is then
    // simply not spliced rather than attached to the wrong section.
    let mut head = b"diff --git ".to_vec();
    head.extend_from_slice(src_prefix);
    let mut sep_mark = b" ".to_vec();
    sep_mark.extend_from_slice(dst_prefix);
    let section_path = |line: &[u8]| -> Option<Vec<u8>> {
        let plain = strip_sgr(line);
        let rest = plain.strip_prefix(head.as_slice())?.to_vec();
        // A path that carries a notice is recognized by matching the key itself, so
        // a name containing the separator cannot be split in the wrong place.
        if let Some((p, _)) = headers.iter().find(|(p, _)| {
            rest.starts_with(p.as_slice()) && rest[p.len()..].starts_with(sep_mark.as_slice())
        }) {
            return Some(p.clone());
        }
        let sep = find_sub(&rest, &sep_mark)?;
        Some(rest[..sep].to_vec())
    };
    // `fill_metainfo()`'s own repertoire (diff.c:4860-4906): everything it can write
    // between the `diff --git` line and the headers. `index` closes the block.
    const METAINFO: [&[u8]; 9] = [
        b"old mode ",
        b"new mode ",
        b"new file mode ",
        b"deleted file mode ",
        b"similarity index ",
        b"dissimilarity index ",
        b"rename from ",
        b"rename to ",
        b"copy from ",
    ];

    // The paths that already have a section. git tests the *queue* here
    // (diff.c:7064-7070) rather than the rendered patch; the two differ only for a
    // pair whose section came out empty, which a remerge's own queue cannot
    // produce — its two sides differ by construction.
    let mut pending: Vec<&(Vec<u8>, Vec<String>)> = match inject_missing {
        false => Vec::new(),
        true => {
            let present: Vec<Vec<u8>> = body
                .split_inclusive(|&b| b == b'\n')
                .filter_map(&section_path)
                .collect();
            headers.iter().filter(|(p, _)| !present.contains(p)).collect()
        }
    };
    let mut out: Vec<u8> = Vec::with_capacity(body.len());
    let mut lines = body.split_inclusive(|&b| b == b'\n').peekable();
    while let Some(line) = lines.next() {
        if let Some(path) = section_path(line) {
            // `diffcore_fix_diff_index()` re-sorts the queue after the synthetic
            // pairs go in (diff.c:7093), so a header-only section lands in path order
            // among the real ones.
            while let Some(pos) = pending.iter().position(|(p, _)| *p < path) {
                let (p, lines) = pending.remove(pos);
                emit_git_header_painted(&mut out, (src_prefix, p), (dst_prefix, p), meta, reset);
                render(&mut out, lines);
            }
            out.extend_from_slice(line);
            // Copy the metainfo block through, then insert.
            while let Some(next) = lines.peek() {
                let plain = strip_sgr(next);
                let is_meta = METAINFO.iter().any(|p| plain.starts_with(p))
                    || plain.starts_with(b"copy to ");
                if !is_meta {
                    break;
                }
                out.extend_from_slice(lines.next().expect("peeked"));
            }
            if let Some((_, lines)) = headers.iter().find(|(p, _)| *p == path) {
                render(&mut out, lines);
            }
            continue;
        }
        out.extend_from_slice(line);
    }
    for (p, lines) in pending {
        emit_git_header_painted(&mut out, (src_prefix, p), (dst_prefix, p), meta, reset);
        render(&mut out, lines);
    }
    out
}

/// The `diff --git` line of a header-only section, in the `meta` color the rest of
/// the metainfo block carries (diff.c:3912).
fn emit_git_header_painted(
    out: &mut Vec<u8>,
    (src_prefix, old): (&[u8], &[u8]),
    (dst_prefix, new): (&[u8], &[u8]),
    meta: &str,
    reset: &str,
) {
    out.extend_from_slice(meta.as_bytes());
    out.extend_from_slice(b"diff --git ");
    out.extend_from_slice(src_prefix);
    out.extend_from_slice(old);
    out.push(b' ');
    out.extend_from_slice(dst_prefix);
    out.extend_from_slice(new);
    out.extend_from_slice(reset.as_bytes());
    out.push(b'\n');
}

/// A line with its SGR sequences removed and its newline trimmed, so a colored
/// patch can be read by the same grammar an uncolored one is.
fn strip_sgr(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    let mut rest = line;
    while let Some(esc) = rest.iter().position(|&b| b == 0x1b) {
        out.extend_from_slice(&rest[..esc]);
        match rest[esc..].iter().position(|&b| b == b'm') {
            Some(end) => rest = &rest[esc + end + 1..],
            None => {
                rest = &rest[esc..];
                break;
            }
        }
    }
    out.extend_from_slice(rest);
    while out.last() == Some(&b'\n') || out.last() == Some(&b'\r') {
        out.pop();
    }
    out
}

/// The first offset of `needle` in `haystack`.
fn find_sub(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
}

/// What `--diff-merges=remerge` turned one merge commit into.
pub(super) enum Remerge {
    /// A merge with more than two parents, which `do_remerge_diff()` never reaches:
    /// `log_tree_diff()` prints the header plus a warning and shows no diff at all
    /// (log-tree.c:1135-1141).
    Octopus,
    /// The re-merged tree to diff the recorded tree against, plus the conflict
    /// notices merge-ort recorded per path.
    Diff {
        /// `res.tree->object.oid`, the left side of
        /// `diff_tree_oid(&res.tree->object.oid, oid, "", &opt->diffopt)`
        /// (log-tree.c:1076). It lives in the scratch object directory.
        tree: ObjectId,
        /// `res.path_messages` as `setup_additional_headers()` hands them to the
        /// diff machinery (log-tree.c:1075): one path, one or more already-prefixed
        /// header lines.
        headers: Vec<(Vec<u8>, Vec<String>)>,
    },
}

/// `do_remerge_diff()`'s merge half (log-tree.c:1051-1084): re-run the recorded
/// merge of `parent1` and `parent2` and report the tree it produces together with
/// the conflict notices it recorded.
///
/// `repo` must be the scratch store's repository: the merge writes every blob it
/// has to resolve and the whole result tree, and those writes are the reason the
/// scratch store exists.
///
/// The setup is git's, line for line:
///
/// * `o.msg_header_prefix = "remerge"` and `o.record_conflict_msgs_as_headers = 1`
///   (log-tree.c:1054-1055): notices become per-path headers rather than stdout
///   lines, and `path_msg()` drops the merely-informational ones on the way
///   (`if (opt->record_conflict_msgs_as_headers && omittable_hint) return;`,
///   merge-ort.c:813-814) — which is why `Auto-merging <path>` never appears in a
///   remerge diff while `CONFLICT (…)` does.
/// * `repo_format_commit_message(parent, "%h (%s)", …)` for `o.branch1`/`o.branch2`
///   (log-tree.c:1057-1063): the labels the conflict markers carry, so a remerge's
///   `<<<<<<<` names `<abbrev> (<subject>)` rather than a branch name.
/// * `repo_get_merge_bases()` then `merge_incore_recursive()` (log-tree.c:1068-1072),
///   whose multiple-base case merges the bases into a virtual one — the same
///   recursion [`super::merge::virtual_base_tree`] performs for `git merge`.
pub(super) fn remerge_side(
    repo: &gix::Repository,
    parent1: ObjectId,
    parent2: ObjectId,
    // `ctx.abbrev = DEFAULT_ABBREV` (log-tree.c:1057): the label the conflict markers
    // carry is abbreviated to the *configured* default. `--abbrev=<n>` does not move
    // it — that sets `revs->abbrev`, a different field — so the caller passes the
    // configured value it read before folding `--abbrev` into `core.abbrev`.
    // Getting this wrong changes the marker text, and so the re-merged blob, and so
    // the `index` line of the diff.
    default_abbrev: usize,
) -> Result<Remerge> {
    let label = |id: ObjectId| -> Result<String> {
        let commit = repo.find_commit(id)?;
        let subject = super::log::subject(commit.message_raw()?);
        Ok(format!(
            "{} ({})",
            crate::abbrev::unique_abbrev(repo, &id, default_abbrev),
            String::from_utf8_lossy(&subject)
        ))
    };
    let branch1 = label(parent1)?;
    let branch2 = label(parent2)?;

    let bases = repo.merge_bases_many(parent1, &[parent2])?;
    // `merge_incore_recursive()`'s base handling, which is `merge_ort_internal()`'s
    // (merge-ort.c:5340-5395): no base at all merges against the empty tree, one is
    // used as is, and several are merged into a virtual base first.
    let ancestor_name: String;
    let base = match bases.len() {
        0 => {
            ancestor_name = "empty tree".into();
            ObjectId::empty_tree(repo.object_hash())
        }
        1 => {
            ancestor_name = crate::abbrev::unique_abbrev(repo, &bases[0].detach(), default_abbrev);
            repo.find_commit(bases[0])?.tree_id()?.detach()
        }
        _ => {
            ancestor_name = "merged common ancestors".into();
            let bases: Vec<ObjectId> = bases.iter().map(|id| id.detach()).collect();
            super::merge::virtual_base_tree(repo, &bases)?
        }
    };
    let labels = gix::merge::blob::builtin_driver::text::Labels {
        ancestor: Some(gix::bstr::BStr::new(ancestor_name.as_bytes())),
        current: Some(gix::bstr::BStr::new(branch1.as_bytes())),
        other: Some(gix::bstr::BStr::new(branch2.as_bytes())),
    };
    let ours = repo.find_commit(parent1)?.tree_id()?.detach();
    let theirs = repo.find_commit(parent2)?.tree_id()?.detach();
    let mut outcome = repo.merge_trees(base, ours, theirs, labels, repo.tree_merge_options()?)?;
    // `res.tree`, written into the scratch store — the object `diff_tree_oid()` is
    // then handed.
    let tree = outcome.tree.write()?.detach();

    // `res.path_messages`. `merge_display_update_messages()` never runs under
    // `record_conflict_msgs_as_headers`, so nothing is refused here: a class this
    // port cannot spell out degrades to the plain content notice rather than
    // aborting a diff git would have printed.
    let messages = crate::merge_msg::render(
        repo,
        &outcome.conflicts,
        &branch1,
        &branch2,
        crate::merge_msg::Operand1::Tree(ours),
        gix::merge::tree::TreatAsUnresolved::git(),
        crate::merge_msg::Strictness::Approximate,
    )?;
    let mut headers: Vec<(Vec<u8>, Vec<String>)> = Vec::new();
    for m in messages {
        // `path_msg()`'s `omittable_hint` gate (merge-ort.c:809-814): a notice whose
        // `type_short_descriptions[]` entry does not begin `CONFLICT` or `ERROR` is
        // a hint, and hints are not recorded as headers.
        if !(m.ctype.starts_with("CONFLICT") || m.ctype.starts_with("ERROR")) {
            continue;
        }
        // The header text: the prefix, then the message with a space inserted after
        // every embedded newline (merge-ort.c:854-873). The message's own trailing
        // newline is not part of the header — `add_formatted_header()` supplies one
        // per line (diff.c:3781-3795).
        let text = m.text.strip_suffix('\n').unwrap_or(&m.text);
        let line = format!("remerge {}", text.replace('\n', "\n "));
        let path = m.paths[0].to_vec();
        match headers.iter_mut().find(|(p, _)| *p == path) {
            Some((_, lines)) => lines.push(line),
            None => headers.push((path, vec![line])),
        }
    }
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Remerge::Diff { tree, headers })
}

/// One record of a commit: the header in the selected pretty format, the
/// separator, then the selected diff output.
///
/// `from` is `log->parent` (log-tree.c:1149): `Some` for each per-parent record
/// of `--diff-merges=separate`/`-m`, which diffs against that parent and carries
/// the ` (from <oid>)` header insert. `None` is every other record, whose diff is
/// against the first parent (or, for a merge under `combined`/`dense-combined`,
/// against all of them at once).
#[allow(clippy::too_many_arguments)]
fn show_commit_record(
    repo: &gix::Repository,
    out: &mut Vec<u8>,
    commit: &gix::Commit<'_>,
    pretty: &Pretty,
    selection: Selection,
    pathspecs: &[Vec<u8>],
    disp: &DisplayOpts<'_>,
    pickaxe: &Pickaxe,
    source: Option<&str>,
    shown_one: &mut bool,
    line_log_pairs: Option<&[(line_log::Pair, Vec<line_log::Range>)]>,
    from: Option<ObjectId>,
    // `--diff-merges=remerge` on a merge: the re-merged tree this record diffs
    // against instead of a parent, or the octopus case that shows no diff at all.
    remerge: Option<&Remerge>,
) -> Result<()> {
    let parents: Vec<_> = commit.parent_ids().collect();
    let is_merge = parents.len() > 1;
    // Whether `log_tree_diff()` reaches `log_tree_diff_flush()` for this record, which
    // lowers `opt->shown_dashes` before anything else (log-tree.c:929, :1188-1268): `-L`,
    // a root under `show_root_diff`, every non-merge (`cmd_show()` sets `rev.diff`), a
    // per-parent `-m`/first-parent merge record and a two-parent remerge, but not
    // `do_diff_combined()` nor `--no-diff-merges`.
    let flushed = line_log_pairs.is_some()
        || matches!(remerge, Some(Remerge::Diff { .. }))
        || match parents.len() {
            0 => disp.show_root,
            1 => true,
            _ => {
                remerge.is_none()
                    && matches!(disp.merges, super::log::DiffMerges::Separate | super::log::DiffMerges::FirstParent)
            }
        };
    if flushed {
        disp.shown_dashes.set(false);
    }
    // The tree this record diffs against: the re-merged tree under
    // `--diff-merges=remerge` (`diff_tree_oid(&res.tree->object.oid, oid, …)`,
    // log-tree.c:1076), the named parent for a `separate` record, otherwise the
    // first parent (`None` for a root commit, whose diff is against the empty
    // tree). The diff pipeline peels whichever of the two kinds it is handed.
    let against: Option<ObjectId> = match remerge {
        Some(Remerge::Diff { tree, .. }) => Some(*tree),
        _ => from.or_else(|| parents.first().map(|p| p.detach())),
    };
    let against = against.map(|id| super::log::graph_only_tree(repo, id).unwrap_or(id));
    // `res.path_messages` for this record, empty for every non-remerge one.
    let remerge_headers: &[(Vec<u8>, Vec<String>)] = match remerge {
        Some(Remerge::Diff { headers, .. }) => headers,
        _ => &[],
    };
    // `if (opt->combine_merges) return do_diff_combined(opt, commit);`
    // (log-tree.c:1144-1145) — the whole merge in one section set, headed
    // `diff --cc` or `diff --combined` as `dense_combined_merges` picks.
    let combined = is_merge
        && matches!(
            disp.merges,
            super::log::DiffMerges::Combined | super::log::DiffMerges::DenseCombined
        );
    if combined && !disp.patch.ignore_lines.is_empty() {
        return Err(crate::fatal::die(super::diff::COMBINED_IGNORE_LINES));
    }
    // The `} else return 0;` after it: a merge under neither `combine_merges` nor
    // `separate_merges` produces no diff at all, and `log_tree_commit()`'s
    // `always_show_header` then prints the header alone (log-tree.c:1151-1152,
    // 1191-1195). `--stat`, `--raw` and the rest are suppressed with it.
    // An octopus merge under `--diff-merges=remerge` is the same shape: the header
    // and nothing else, with `log_tree_diff()` returning 1 before it queues
    // anything (log-tree.c:1135-1141).
    let merge_off = (is_merge && disp.merges == super::log::DiffMerges::Off)
        || matches!(remerge, Some(Remerge::Octopus));
    // An empty user format (`--format=`) prints no header at all, and git then
    // omits the blank line that would separate the header from the diff.
    let header_empty = matches!(pretty, Pretty::User(f) if f.is_empty());

    // Resolve the file-level changes up front — before the header — so `-S`/`-G`
    // can suppress the ENTIRE commit (header included) when the pickaxe matches no
    // file, exactly as git does. `files` is computed only when a diff would be
    // shown (a real diff selection, and either a non-root commit or `--root`).
    // `revision.c:3149-3152` raises `revs->diff` for the pickaxe, `--diff-filter` and
    // `--follow` alike ("Pickaxe, diff-filter and rename following need diffs"), so
    // the queue is built under `-s` too — which is what lets `-S<needle>` suppress a
    // commit that matched nothing even when nothing would have been printed.
    // A per-parent `separate` record builds its queue whatever the output format
    // says: `cmd_show()` sets `rev.diff = 1` outright (builtin/log.c:686, git
    // 2.55.0), so `log_tree_diff()` is past its `all_need_diff` gate for every
    // commit, and `log_tree_diff_flush()` then tests the queue it built — which is
    // what decides whether the record prints at all (see the suppression below).
    // So `git show -s --diff-merges=separate` still walks each parent's diff, and so does
    // every `-s` record: `diff_tree_oid()` reads both trees, and a tree it cannot read
    // ends the command before the header (log-tree.c:1176-1180).
    let diff_shown = !(parents.is_empty() && !disp.show_root)
        && !merge_off;
    // `diffcore_pickaxe()` runs inside `diffcore_std()`, which
    // `find_paths_generic()` (combine-diff.c:1378-1420) calls once per parent — so
    // it reaches a combined merge too, and this two-way queue is the one the `i ==
    // 0` pass filters (the queue the count formats are measured on).
    let pickaxe_path = pickaxe.active();
    let mut queue_nonempty = false;
    // A blob `diff_flush()` could not read: git dies there, with `show_log()` and the
    // separator written and the formats that read nothing ahead of it (diff.c:7166-7300).
    let mut flush_death: Option<anyhow::Error> = None;
    let mut queue: Vec<FileChange> = Vec::new();
    let files: Vec<FileChange> = if line_log_pairs.is_some() {
        // `-L` renders `line_log_queue_pairs()`' pairs, not the commit's own change
        // set, so none of the collection below runs.
        Vec::new()
    } else if diff_shown {
        let mut warn = super::diffcore_rename::Warnings::default();
        // Built before the diff so `--find-copies-harder` can only draw copy sources
        // from paths the pathspec admits, which is what limiting git's tree walk does.
        let mut specs = match pathspecs.is_empty() {
            true => None,
            false => Some(super::log::PathspecMatcher::new(repo, pathspecs)?),
        };
        // `diffcore_std()` (diff.c) prefetches the queue's blobs ahead of any format that
        // reads content, so a promised blob the remote cannot supply ends the command
        // before the record's header, with the `git fetch` child's own words first.
        let reads_content = pickaxe_path
            || matches!(
                selection,
                Selection::Blocks { numstat, stat, shortstat, dirstat, patch, .. }
                    if numstat || stat || shortstat || dirstat || patch
            );
        if reads_content && remerge.is_none() && !combined && super::rev_list::has_promisor_remote(repo) {
            super::log::prefetch_diff_pairs(repo, commit.id, against, specs.as_mut())?;
        }
        // The blobs this queue reads: the pickaxe's (in `diffcore_std()`), the diffstat's, and
        // `--check`'s or a whitespace rule's re-test. The patch reads its own pairs as it
        // writes them, one by one, in `diff_flush()`.
        let content = pickaxe_path
            || selection == Selection::Check
            || disp.patch.counts_report()
            || matches!(
                selection,
                Selection::Blocks { numstat, stat, shortstat, dirstat, .. } if numstat || stat || shortstat || dirstat
            );
        let counts = matches!(
            selection,
            Selection::Blocks { numstat, stat, shortstat, dirstat, .. }
                if numstat || stat || shortstat || dirstat && disp.dirstat.by_line
        );
        // `pickaxe_match()`'s guard for `-G` (diffcore-pickaxe.c:164-168).
        let sizes = counts || pickaxe.g.is_some() && !disp.patch.text;
        let mut f = match collect_changes(repo, commit, against, &disp.patch, &mut warn, specs.as_ref(), content, sizes, disp.attr_checks) {
            Err(e) if !pickaxe_path && e.downcast_ref::<super::diff::DiedInFlush>().is_some() => {
                flush_death = Some(e);
                collect_changes(repo, commit, against, &disp.patch, &mut warn, specs.as_ref(), false, false, disp.attr_checks)?
            }
            res => res?,
        };
        // Only a pass that reached `too_many_rename_candidates()` writes the
        // `diff_options` fields (see `git log`'s `record_rename_warnings`); an
        // empty report leaves the previous commit's in place. A combined record
        // never writes them: `diff_tree_combined()` runs every rename pass, its
        // first-parent `--stat` included, on its own copy of the options
        // (`diffopts = *opt`, combine-diff.c:1518).
        if !combined && (warn.needed_rename_limit != 0 || warn.degraded_cc_to_c) {
            disp.rename_warn.borrow_mut().current = warn;
        }
        if let Some(specs) = &specs {
            f.retain(|c| specs.matches(&c.path));
        }
        if pickaxe_path {
            pickaxe.check()?;
            // Test each file's own change text, exactly as `git log` tests a
            // commit's patch. `--pickaxe-all` then decides what survives: git keeps
            // the whole queue when anything matched and empties it when nothing did
            // (`diffcore_pickaxe()`), where the default keeps just the matches.
            let hit: Vec<bool> = f
                .iter()
                .map(|c| pickaxe_pair_hit(repo, c, pickaxe, disp.patch.text))
                .collect();
            match pickaxe.all && hit.iter().any(|&h| h) {
                true => {}
                false => {
                    let mut it = hit.into_iter();
                    f.retain(|_| it.next().unwrap_or(false));
                }
            }
        }
        // `log_tree_diff_flush()` tests the queue for emptiness here, before
        // `diff_flush()` re-renders it quietly under a whitespace rule and drops the
        // pairs whose patch came out empty. A whitespace-only commit therefore still
        // separates its message from the diff it no longer prints.
        // `--relative[=<path>]`'s narrowing half (`diff_queue()`'s prefix test,
        // diff.c:7630), which every format sees; the shortening half is `strip_prefix`
        // and is applied per writer below, because `diff_summary()` and
        // `show_dirstat()` never call it.
        if !disp.relative.is_empty() {
            f.retain(|c| c.path.starts_with(disp.relative.as_bytes()));
        }
        // `diffcore_apply_filter()`: the name and stat formats report the same
        // filtered queue the patch renders.
        if let Some(filter) = &disp.patch.diff_filter {
            super::diff::retain_diff_filter(filter, &mut f, |c| (c.status, c.score));
        }
        queue_nonempty = !f.is_empty();
        if disp.patch.program_judges() && !combined {
            // The pairs `diff_flush()` starts from, which the program is asked about below.
            queue = f.clone();
        }
        if disp.patch.hides_lines() {
            f.retain(reports_change);
        }
        f
    } else {
        Vec::new()
    };
    // `o->flags.has_changes`, which `diff_result_code()` turns into the `01` bit of
    // the exit status. Two shapes never set it: `diff_tree_combined()` has no
    // `has_changes` assignment at all, so `git show --exit-code` on a merge under
    // `-c`/`--cc` reports 0 however much the merge changed; and `--check`, whose
    // `diff_flush_checkdiff()` reports through `check_failed` instead — which is
    // why `--check --exit-code` is 2 rather than 3. Under a whitespace rule the
    // queue is re-tested after the quiet re-render (`diff_from_contents`), so a
    // change that came out empty does not count.
    //
    // It is an *assignment*, not an accumulation:
    //
    // ```c
    // if (diff_queued_diff.nr && !options->flags.diff_from_contents)
    //         options->flags.has_changes = 1;
    // else
    //         options->flags.has_changes = 0;
    // ```
    //
    // closes `diffcore_std()` (diff.c:7528-7531), which runs at the top of every
    // `log_tree_diff_flush()` — so the flag holds the *last* record's answer, not
    // the disjunction of all of them, and `diff_result_code()` (diff.c:7550-7552)
    // reads it once after the walk. `git show --diff-merges=separate --exit-code`
    // on a merge that took its second parent's tree whole is 0 in git 2.55.0 for
    // exactly that reason: the final per-parent record diffed empty. Records git
    // never flushes leave the flag alone, which is why this sits under the same
    // gates the flush does.
    //
    // Under `diff_from_contents`, `diff_flush()` ends by copying `found_changes` over it
    // instead (diff.c:7264-7269), a flag no record lowers again and which the formats
    // below raise.
    if !combined && !disp.patch.from_contents() {
        disp.status.set((queue_nonempty, disp.status.get().1));
    }
    // `diff_tree_combined()` calls `show_log()` before it has scanned a single path
    // (combine-diff.c:1506-1516), so a merge whose queue the pickaxe emptied still
    // prints its header; only the two-way path can be suppressed outright.
    if pickaxe_path && diff_shown && files.is_empty() && line_log_pairs.is_none() && !combined {
        return Ok(());
    }
    // `cmd_log_init_finish()` (builtin/log.c:333) clears `always_show_header` when
    // `--diff-filter` is in play, so a commit whose queue the filter emptied prints
    // nothing at all — not even its header. A combined merge is the exception the
    // pickaxe test above makes: `diff_tree_combined()` prints the header first.
    if disp.patch.diff_filter.is_some() && diff_shown && files.is_empty() && !combined {
        return Ok(());
    }
    // ```c
    // if (diff_queue_is_empty(&opt->diffopt)) {
    //         int saved_fmt = opt->diffopt.output_format;
    //         opt->diffopt.output_format = DIFF_FORMAT_NO_OUTPUT;
    //         diff_flush(&opt->diffopt);
    //         opt->diffopt.output_format = saved_fmt;
    //         return 0;
    // }
    //
    // if (opt->loginfo && !opt->no_commit_id) {
    //         show_log(opt);
    // ```
    //
    // (log-tree.c:931-940, git 2.55.0.) The ` (from <oid>)` header belongs to the
    // flush, which tests the queue before it writes anything — so a per-parent
    // record whose queue came out empty prints nothing at all. That is why
    // `git show --diff-merges=separate` on a merge that took one side whole names
    // only the parent it really differs against. If *every* parent came out empty,
    // `log_tree_diff()` reported `shown == 0` and `log_tree_commit()`'s
    // `always_show_header` fallback (log-tree.c:1191-1195) prints one header with
    // `log.parent = NULL` — the caller's job, since it is the one that knows
    // whether any of this merge's records printed.
    if from.is_some() && !queue_nonempty {
        return Ok(());
    }

    // `show_log()`: a separator format puts the record terminator in front of
    // every record but the first — what separates two commits of
    // `git show A..B` — while a terminator format already closed the previous
    // record with one (log-tree.c:776-793). Under `-z` that byte is a NUL, since
    // it is `opt->diffopt.line_termination` in both places.
    let rec_term = if disp.z { b'\0' } else { b'\n' };
    if *shown_one && !disp.terminator {
        out.push(rec_term);
    }
    *shown_one = true;

    // `cmd_show` runs the same `cmd_log_init` and prints through the same
    // `show_log()` as `cmd_log`, so the header is rendered by `git log`'s own
    // formatter — every format name and `%` placeholder behaves identically
    // across the two commands because it is literally the same code.
    // `show_log()` renders from `repo_logmsg_reencode(commit, NULL, encoding)`
    // (pretty.c:2315-2316), so the whole object -- headers included -- is re-coded
    // before anything reads it. A *user* format takes the other road: it is re-coded
    // to UTF-8 whatever `--encoding` said (pretty.c:1734), expanded against those
    // bytes, and the finished record converted out of UTF-8 afterwards
    // (pretty.c:2026-2046). Same split `git log` makes, through the same re-coder.
    let user_format = matches!(pretty, Pretty::User(_) | Pretty::Reference);
    // Whatever comes back is read as a C string, so a re-coded UTF-16 or UTF-32
    // buffer ends at its first NUL (see [`super::log::logmsg_c_string`]).
    // The diff below still reads the stored object, so the copy gets a name of
    // its own.
    let mut recoded;
    // A user format is re-coded to UTF-8 even under `--encoding=none`.
    let reencode = user_format || !disp.output_encoding.is_empty();
    let rendered = if !reencode && !commit.data.contains(&0) {
        commit
    } else {
        recoded = commit.clone();
        if reencode {
            super::log::logmsg_reencode(
                &mut recoded.data,
                if user_format { "UTF-8" } else { disp.output_encoding },
            );
        }
        super::log::logmsg_c_string(&mut recoded.data);
        &recoded
    };
    let reflog = disp.reflog.borrow().clone();
    disp.renderer.render(
        out,
        rendered,
        pretty,
        &super::log::ShowEntry {
            abbrev_commit: disp.abbrev_commit,
            date_mode: disp.date_mode.clone(),
            decorate: disp.decorate,
            decorations: disp.decorations,
            mailmap: disp.mailmap,
            notes: disp.notes,
            notes_shown: disp.notes_shown,
            expand_tabs: disp.expand_tabs,
            email: disp.email,
            source: source.map(str::as_bytes),
            show_signature: disp.show_signature,
            from,
            reflog: reflog.as_ref(),
            date_explicit: disp.date_explicit,
            log_size: disp.log_size,
            notes_fence_shown: disp.shown_dashes.get(),
        },
    )?;
    if super::log::mail_notes_shown_dashes(repo, disp.notes, pretty, commit.id().detach())? {
        disp.shown_dashes.set(true);
    }
    // `repo_format_commit_message()`'s tail, converting a user format's record out
    // of UTF-8 (pretty.c:2026-2046), runs inside the renderer, ahead of the
    // `log size` line it is measured for.
    // The closing half of `show_log()`: a terminator format ends each record with
    // `opt->diffopt.line_termination`, except the genuinely empty user format,
    // which emits nothing at all (log-tree.c:915-919).
    // The `-g` oneline record has already ended itself: see
    // [`super::log::render_entry`].
    if disp.terminator && !header_empty && !(reflog.is_some() && matches!(pretty, Pretty::Oneline)) {
        out.push(rec_term);
    }

    // `-s` still has `diff_flush()` look for a change when the status depends on the contents.
    if selection == Selection::Disabled && !(disp.exit_code && disp.patch.from_contents()) {
        return Ok(());
    }

    // `log_tree_diff` short-circuits under `-L`: it flushes the queued pairs and
    // returns, so the merge and root-commit rules below never apply.
    if let Some(pairs) = line_log_pairs {
        if pairs.is_empty() {
            return Ok(());
        }
        if !header_empty && !matches!(pretty, Pretty::Oneline) {
            out.push(b'\n');
        }
        match selection {
            // `-L` refuses `--check` outright above, so no record reaches here
            // under it.
            Selection::Disabled | Selection::Check => {}
            Selection::Names { status } => {
                for (pair, _) in pairs {
                    if status {
                        out.push(line_log_change(repo, pair).status);
                        out.push(b'\t');
                    }
                    out.extend_from_slice(&pair.path);
                    out.push(b'\n');
                }
            }
            Selection::Blocks { raw, patch, .. } => {
                let mut wrote_block = false;
                if raw {
                    let files: Vec<FileChange> =
                        pairs.iter().map(|(p, _)| line_log_change(repo, p)).collect();
                    emit_raw(repo, out, &files, disp.z, &disp.relative)?;
                    wrote_block = true;
                }
                if patch {
                    if wrote_block {
                        out.push(b'\n');
                    }
                    let patch = super::diff::line_range_patch(repo, &mut disp.attr_checks.borrow_mut(), pairs, 3, &disp.patch)
                        .map_err(|e| {
                            // The pairs ahead of the one `diff_flush()` died on are out.
                            if let Some(died) = e.downcast_ref::<super::diff::DiedInFlush>() {
                                out.extend_from_slice(&died.written);
                            }
                            e
                        })?;
                    out.extend_from_slice(&patch);
                }
            }
        }
        return Ok(());
    }

    // `log.showRoot=false` (with no `--root`) suppresses a root commit's diff
    // against the empty tree: the header prints, but no separator and no diff.
    if parents.is_empty() && !disp.show_root {
        return Ok(());
    }

    // `--diff-merges=off` on a merge: `log_tree_diff()` returned before it queued
    // anything, so this record is the header and nothing else.
    if merge_off {
        return Ok(());
    }

    if combined {
        // `-S`/`-G` are part of what selects `find_paths_generic()`
        // (combine-diff.c:1542-1548), whose per-parent `diffcore_std()` the
        // survivors stand for; `--find-object` is masked out of that test.
        let mut combined_hdr = super::diff::CombinedHeaderOpts::from_patch_opts(
            repo,
            &disp.patch,
            disp.combined_all_paths,
            pickaxe.active() && pickaxe.objfind.is_empty(),
        );
        // `find_paths_generic()` (combine-diff.c:1378-1420) runs `diffcore_std()` —
        // and so `diffcore_pickaxe()` — against each parent in turn and intersects
        // what survives, so a path reaches a combined section only when it hit the
        // pickaxe against *every* parent. The combined set is already the
        // intersection of the unfiltered per-parent sets, so testing each path
        // against each parent and keeping the ones that hit everywhere is the same
        // answer. `None` means no pickaxe: nothing to narrow.
        //
        // `--find-object` without that scan is `combined_objfind()` over the
        // multitree paths instead (combine-diff.c:1559-1564), keeping a path whose
        // result id or any parent's id is a needle (`match_objfind()`,
        // :1448-1460). A path differs from every parent, so that is the union of
        // the per-parent hits.
        let union = combined_hdr.scan.is_none();
        let survivors: Option<Vec<Vec<u8>>> = match pickaxe.active() {
            false => None,
            true => Some(combined_pickaxe_survivors(
                repo, commit, &parents, pathspecs, disp, pickaxe, union,
            )?),
        };
        // The pathspec limit the combined writers take: the tree walk's, which the
        // rename pass sees through (combine-diff.c:1403), or the surviving paths
        // when no per-parent scan carries them. An empty survivor list means "no
        // path at all", so the writers below are skipped outright then.
        let combined_empty = survivors.as_ref().is_some_and(Vec::is_empty);
        let combined_paths: Vec<String> = match (&survivors, union) {
            (Some(kept), true) => kept.iter().map(|p| String::from_utf8_lossy(p).into_owned()).collect(),
            _ => pathspecs.iter().map(|p| String::from_utf8_lossy(p).into_owned()).collect(),
        };
        if let Some(scan) = &mut combined_hdr.scan {
            scan.keep = survivors;
        }
        // git shows a blank line after a merge's message regardless of format,
        // then the combined diff against all parents, plus `--stat` (against the
        // first parent) when requested. The empty user format prints neither the
        // blank line nor a header. `first-parent` and `separate` opt out: the
        // merge falls through to the plain two-way path below, diffing against
        // one parent like any commit.
        //
        // A combined record's separator is the record terminator, so `-z` makes it a
        // NUL — unlike the single-parent path below, where the blank line stays a
        // newline even under `-z`.
        if !header_empty {
            out.push(if disp.z { b'\0' } else { b'\n' });
        }
        // The combined record's count formats read the first parent's pairs right after this
        // separator (combine-diff.c:1600-1620).
        if let Some(e) = flush_death.take() {
            return Err(e);
        }
        // A merge's name list is the *combined* one: one status letter per parent,
        // and only the paths that differ from every parent (`diff_tree_combined()`'s
        // dense filter). `--name-only` prints the paths alone.
        if let Selection::Names { status } = selection {
            let parent_ids: Vec<ObjectId> = parents.iter().map(|p| p.detach()).collect();
            let sep = if disp.z { b'\0' } else { b'\t' };
            let end = if disp.z { b'\0' } else { b'\n' };
            let start = out.len();
            let rows = match combined_empty {
                true => Vec::new(),
                false => super::diff::merge_combined_names(
                    repo,
                    commit.id().detach(),
                    &parent_ids,
                    &combined_paths,
                    disp.combined_all_paths,
                    combined_hdr.scan.as_ref(),
                )?,
            };
            for (path, letters, names) in rows {
                if status {
                    out.extend_from_slice(letters.as_bytes());
                    out.push(sep);
                }
                // `show_raw_diff()`'s `rev->combined_all_paths` loop sits outside
                // the format test, so the name formats carry the per-parent columns
                // too: each parent's name for the path (combine-diff.c:1268-1274).
                if disp.combined_all_paths {
                    for name in &names {
                        out.extend_from_slice(&name_bytes(name, disp.z));
                        out.push(sep);
                    }
                }
                out.extend_from_slice(&name_bytes(&path, disp.z));
                out.push(end);
            }
            // `show_raw_diff()` prints the line prefix on its `--raw` branch only
            // (combine-diff.c:1244), so these records stay unprefixed.
            if out.len() != start {
                disp.no_prefix.borrow_mut().push((start, out.len()));
            }
            return Ok(());
        }
        if let Selection::Blocks {
            raw,
            numstat,
            stat,
            shortstat,
            dirstat,
            summary,
            patch,
        } = selection
        {
            let ps: &[String] = &combined_paths;
            // `diff_tree_combined()`'s `needsep` (combine-diff.c:1600-1610). It is
            // set by which format *bits* are on, not by whether they wrote
            // anything — which is why `git show --summary -p` on a merge whose
            // summary is empty still puts a blank line in front of the patch.
            let mut needsep = false;
            // `STAT_FORMAT_MASK` (combine-diff.c:1371-1375): the count formats are
            // computed solely against the first parent, inside
            // `find_paths_generic()`'s `i == 0` pass — so they run over the very
            // two-way queue `files` already holds, and they run *before* the raw
            // block below. Their order among themselves is `diff_flush()`'s.
            // The count formats read each pair's `diff` attribute (see
            // [`crate::userdiff::check_attr_source`]).
            if (numstat || stat || shortstat) && !files.is_empty() {
                crate::userdiff::check_attr_source(repo)?;
            }
            if numstat {
                emit_numstat(out, &files, &disp.relative, disp.z);
                needsep = true;
            }
            if stat {
                emit_stat(out, &files, &disp.stat, disp.compact_summary, &disp.relative, &disp.patch.colors)?;
                needsep = true;
            }
            if shortstat {
                emit_shortstat(out, &files)?;
                needsep = true;
            }
            if dirstat {
                super::diff::commit_dirstat(
                    repo,
                    commit.id,
                    against,
                    &disp.patch,
                    None,
                    &disp.dirstat,
                    out,
                )?;
                needsep = true;
            }
            if summary {
                emit_summary(out, &files)?;
                needsep = true;
            }
            // `show_raw_diff()` over the combined path set, which replaces the
            // two-way `--raw` block entirely and, per the `else if` at
            // combine-diff.c:1604, is the branch that owns `needsep` when both it
            // and a count format are asked for.
            if raw {
                if !combined_empty {
                    out.extend_from_slice(&super::diff::merge_combined_raw(
                        repo,
                        commit.id,
                        &parents.iter().map(|p| p.detach()).collect::<Vec<_>>(),
                        ps,
                        combined_raw_abbrev(repo),
                        disp.z,
                        true,
                        disp.combined_all_paths,
                        combined_hdr.scan.as_ref(),
                    )?);
                }
                needsep = true;
            }
            let wrote = needsep;
            if patch {
                // Dense combined diff of the merge's tree against every
                // parent tree, rendered by the shared `diff --cc` engine.
                let result_tree = commit.tree()?;
                let mut parent_trees = Vec::with_capacity(parents.len());
                for p in &parents {
                    parent_trees.push(repo.find_commit(p.detach())?.tree()?);
                }
                // `show_combined_header()` (combine-diff.c:944) heads each section
                // `diff --cc` under `dense_combined_merges` and `diff --combined`
                // without it, and `make_hunks()` (combine-diff.c:621) skips its
                // uninteresting-hunk pass in the same non-dense case.
                let cc = match combined_empty {
                    true => Vec::new(),
                    false => super::diff::combined_trees_patch_painted(
                        repo,
                        &result_tree,
                        &parent_trees,
                        ps,
                        // `show_patch_diff()` (combine-diff.c:1030):
                        // `context = opt->context`, so `-U<n>` reaches the
                        // combined patch too.
                        disp.patch.ctx,
                        disp.merges == super::log::DiffMerges::DenseCombined,
                        &disp.patch.colors,
                        // `show_combined_header()` (combine-diff.c:931-933) takes
                        // `--full-index` and the two path prefixes off the same
                        // `diff_options` the two-way patch reads them from.
                        &combined_hdr,
                    )?,
                };
                // `printf("%s%c", diff_line_prefix(opt), opt->line_termination)`
                // (combine-diff.c:1610): the separator is the record terminator, so
                // `-z` makes it a NUL. It is written on `needsep` alone, whether or
                // not the sections have output of their own — but the whole raw/patch
                // block sits under `if (num_paths)`, so a merge whose combined path
                // set is empty (a clean merge, or a pickaxe nothing survived) writes
                // no separator at all.
                if wrote && !cc.is_empty() {
                    out.push(if disp.z { b'\0' } else { b'\n' });
                }
                // The bare `printf()` lines take no `diff_line_prefix()`
                // (combine-diff.c:971, :1150).
                let at = out.len();
                let bare = super::diff::combined_bare_spans(&cc);
                disp.no_prefix.borrow_mut().extend(bare.into_iter().map(|(s, e)| (at + s, at + e)));
                out.extend_from_slice(&cc);
            }
        }
        return Ok(());
    }

    // `setup_additional_headers()` keeps only the paths the pathspec matches
    // (log-tree.c:1000-1007), and drops the map entirely when none do.
    let remerge_headers: Vec<(Vec<u8>, Vec<String>)> = match pathspecs.is_empty() {
        true => remerge_headers.to_vec(),
        false => {
            let specs = super::log::PathspecMatcher::new(repo, pathspecs)?;
            remerge_headers
                .iter()
                .filter(|(p, _)| specs.matches(p))
                .cloned()
                .collect()
        }
    };
    // `diff_queue_is_empty()` (diff.c:6607-6620): a queue with nothing in it is
    // still not empty when there are conflict headers to show, so a merge whose
    // re-run differs from the recorded tree in nothing but its conflict notices
    // still separates its message from a diff. The pickaxe and `--diff-filter`
    // switch that off, exactly as `include_conflict_headers` says.
    let show_conflict_headers = !pickaxe.active() && disp.patch.diff_filter.is_none();
    if show_conflict_headers && !remerge_headers.is_empty() {
        queue_nonempty = true;
    }

    // A pathspec that matched nothing leaves the message with no diff and, like git,
    // no trailing separator.
    if !queue_nonempty {
        return Ok(());
    }

    // Separator between the message and the diff output. `--oneline` and the empty
    // user format get none; a combined stat-plus-patch gets `---`; otherwise a
    // blank line. A mail format that already fenced its notes block with `---`
    // has raised `opt->shown_dashes`, which suppresses this second one.
    if !header_empty {
        match (pretty, selection) {
            (Pretty::Oneline, _) => {}
            // `if ((opt->diffopt.output_format & ~DIFF_FORMAT_NO_OUTPUT) && …)`
            // (log-tree.c:941, git 2.55.0): with nothing but `NO_OUTPUT` set there is
            // no diff to separate the message from. Only a per-parent `separate`
            // record reaches here under `-s` — every other one turned back at the
            // empty-queue test above, because `-s` never built a queue.
            (_, Selection::Disabled) => {}
            (
                _,
                Selection::Blocks {
                    stat: true,
                    patch: true,
                    ..
                },
            ) if !super::log::mail_notes_shown_dashes(
                repo,
                disp.notes,
                pretty,
                commit.id().detach(),
            )? =>
            {
                out.extend_from_slice(b"---\n")
            }
            _ => out.push(b'\n'),
        }
    }
    // `diff_flush()` writes the raw, name and summary formats from the queue alone; the
    // diffstat reads every pair before it prints (diff.c:7210-7240), as `--check` does,
    // so only the patch gets as far as the pairs ahead of the unreadable one.
    if let Some(e) = flush_death.take() {
        let reads_first = match selection {
            Selection::Blocks { numstat, stat, shortstat, dirstat, .. } => numstat || stat || shortstat || dirstat,
            _ => true,
        };
        if reads_first {
            return Err(e);
        }
        flush_death = Some(e);
    }

    // `diff_flush()` under `diff_from_contents`: the raw, name and check formats list only the
    // pairs that report a change, each of which raises `found_changes`, and `-s` looks for the
    // first one (diff.c:7180-7197, 7243-7253); `compute_diffstat()` assigns the flag (:7576).
    let mut asked: Option<Vec<FileChange>> = None;
    let mut asked_died: Option<anyhow::Error> = None;
    if disp.patch.from_contents() && !combined {
        let lists = matches!(selection, Selection::Names { .. } | Selection::Check | Selection::Blocks { raw: true, .. });
        let silent = selection == Selection::Disabled && disp.exit_code;
        let (mut found, failed) = disp.status.get();
        if (lists || silent) && disp.patch.program_judges() && !queue.is_empty() {
            let paths: Vec<String> = match pickaxe_path {
                true => files
                    .iter()
                    .flat_map(|f| std::iter::once(&f.path).chain(f.source.iter()))
                    .map(|p| String::from_utf8_lossy(p).into_owned())
                    .collect(),
                false => pathspecs.iter().map(|p| String::from_utf8_lossy(p).into_owned()).collect(),
            };
            let reported = super::diff::commit_pairs_reported(
                repo,
                &mut disp.attr_checks.borrow_mut(),
                commit.id,
                against,
                &disp.patch,
                &paths,
                false,
                !lists,
                found,
                &|path| {
                    !disp.patch.counts_report() || queue.iter().find(|f| f.path == path).is_some_and(reports_change)
                },
            )?;
            found |= !reported.paths.is_empty();
            asked_died = reported.died;
            if lists {
                queue.retain(|f| reported.paths.contains(&f.path));
                asked = Some(std::mem::take(&mut queue));
            }
        } else if lists || silent {
            found |= !files.is_empty();
        }
        if let Selection::Blocks { numstat, stat, shortstat, dirstat, .. } = selection {
            if numstat || stat || shortstat || dirstat && disp.dirstat.by_line {
                found = !files.is_empty();
            }
        }
        disp.status.set((found, failed));
    }
    let listed = asked.as_deref().unwrap_or(&files);
    if let Some(e) = asked_died.take_if(|_| matches!(selection, Selection::Disabled | Selection::Check)) {
        return Err(super::diff::died_in_flush(e, Vec::new()));
    }

    match selection {
        Selection::Disabled => {}
        // `diff_flush_checkdiff()` in place of every other format. A combined merge
        // never reaches here — `diff_tree_combined()` returned above without ever
        // looking at `DIFF_FORMAT_CHECKDIFF`.
        Selection::Check => {
            let specs: Vec<String> = pathspecs
                .iter()
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .collect();
            let names = disp.patch.from_contents().then(|| listed.iter().map(|f| f.path.clone()).collect());
            if super::diff::commit_check(repo, &mut disp.attr_checks.borrow_mut(), out, commit.id, against, &disp.patch, &specs, names.as_ref())? {
                disp.status.set((disp.status.get().0, true));
            }
        }
        Selection::Names { status } => {
            // Under `-z` every field ends in a NUL and the paths are written raw:
            // `diff_flush_name()` skips `write_name_quoted()` when there is nothing a
            // newline-delimited reader could confuse.
            let sep = if disp.z { b'\0' } else { b'\t' };
            let end = if disp.z { b'\0' } else { b'\n' };
            for f in listed {
                if status {
                    out.push(f.status);
                    // A rename names its similarity index and both paths.
                    if let Some(source) = &f.source {
                        out.extend_from_slice(format!("{:03}", f.score).as_bytes());
                        out.push(sep);
                        out.extend_from_slice(&name_bytes(shorten_path(source, &disp.relative), disp.z));
                    }
                    out.push(sep);
                }
                out.extend_from_slice(&name_bytes(shorten_path(&f.path, &disp.relative), disp.z));
                out.push(end);
            }
            if let Some(e) = asked_died.take() {
                return Err(super::diff::died_in_flush(e, Vec::new()));
            }
        }
        Selection::Blocks {
            raw,
            numstat,
            stat,
            shortstat,
            dirstat,
            summary,
            patch,
        } => {
            // `diff_flush()`'s `separator` counter, not "the buffer is non-empty":
            // `show_dirstat()` (diff.c:7238) writes without raising it, so
            // `--dirstat -p` runs the patch straight on with no blank line, while
            // `--dirstat=lines` — emitted from inside the count-format block at
            // diff.c:7233 — does earn one.
            let mut wrote_block = false;
            // `diff_flush()`'s fixed order: raw, numstat, stat, shortstat, summary,
            // then the patch.
            if raw {
                emit_raw(repo, out, listed, disp.z, &disp.relative)?;
                wrote_block = true;
            }
            if let Some(e) = asked_died.take() {
                return Err(super::diff::died_in_flush(e, Vec::new()));
            }
            if (numstat || stat || shortstat) && !files.is_empty() {
                crate::userdiff::check_attr_source(repo)?;
            }
            if numstat {
                emit_numstat(out, &files, &disp.relative, disp.z);
                wrote_block = true;
            }
            // `diff_flush()` tests the two bits separately, so `--stat --shortstat`
            // prints the stat block and then a second summary line.
            if stat {
                emit_stat(out, &files, &disp.stat, disp.compact_summary, &disp.relative, &disp.patch.colors)?;
                wrote_block = true;
            }
            if shortstat {
                emit_shortstat(out, &files)?;
                wrote_block = true;
            }
            // `diff_flush()`: dirstat sits between the stat formats and the summary.
            if dirstat {
                if disp.dirstat.by_line {
                    wrote_block = true;
                }
                super::diff::commit_dirstat(
                    repo,
                    commit.id,
                    against,
                    &disp.patch,
                    None,
                    &disp.dirstat,
                    out,
                )?;
            }
            if summary {
                let before = out.len();
                emit_summary(out, &files)?;
                // `!is_summary_empty(q)` guards the `separator++`.
                wrote_block |= out.len() != before;
            }
            if patch {
                // `diff_flush()`'s DIFF_SYMBOL_SEPARATOR between an already-written
                // block and the patch is `o->line_termination` (diff.c:1436-1440), so
                // `-z` makes it a NUL rather than a blank line.
                if wrote_block {
                    out.push(rec_term);
                }
                // The patch body comes from the shared `git diff` pipeline (the same
                // one `git log -p` renders through), so every diff option it takes —
                // `-w`, `-U<n>`, `--full-index`, the prefixes — applies here too, and
                // the two commands stay byte-identical.
                //
                // `diffcore_pickaxe()` filters the *queue*, and every format renders
                // the filtered queue — the patch included. The shared pipeline takes
                // no pickaxe, so the surviving paths are handed to it as the limit
                // instead; both sides of a rename go in, since limiting the tree
                // diff to the destination alone would hide the deletion the pair
                // needs.
                let specs: Vec<String> = match pickaxe_path {
                    true => files
                        .iter()
                        .flat_map(|f| {
                            std::iter::once(f.path.clone())
                                .chain(f.source.iter().cloned())
                        })
                        .map(|p| String::from_utf8_lossy(&p).into_owned())
                        .collect(),
                    false => pathspecs
                        .iter()
                        .map(|p| String::from_utf8_lossy(p).into_owned())
                        .collect(),
                };
                let bare;
                let body = super::diff::commit_patches_with(
                    repo,
                    &mut disp.attr_checks.borrow_mut(),
                    &[(commit.id, against)],
                    // A re-merge's notices are spliced in by the `diff --git`
                    // lines they find, so that patch is painted bare and prefixed
                    // with the rest of the record.
                    match remerge_headers.is_empty() {
                        true => &disp.patch,
                        false => {
                            bare = super::diff::PatchOpts { line_prefix: Vec::new(), ..disp.patch.clone() };
                            &bare
                        }
                    },
                    &specs,
                    false,
                )
                .map_err(|e| {
                    // The pairs ahead of the one `diff_flush()` died on are out.
                    if let Some(died) = e.downcast_ref::<super::diff::DiedInFlush>() {
                        let start = out.len();
                        out.extend_from_slice(&died.written);
                        disp.no_prefix.borrow_mut().push((start, out.len()));
                    }
                    e
                })?
                .pop()
                .unwrap_or_default();
                if disp.patch.from_contents() && disp.patch.patch_reported(commit.id, against) {
                    disp.status.set((true, disp.status.get().1));
                }
                // `additional_headers()` (diff.c:3772-3777) and the synthetic pairs
                // `create_filepairs_for_header_only_notifications()` injects
                // (diff.c:7050-7096) — the two halves of how a remerge's conflict
                // notices reach the patch.
                let start = out.len();
                let painted = remerge_headers.is_empty();
                out.extend_from_slice(&splice_remerge_headers(
                    body,
                    &remerge_headers,
                    show_conflict_headers,
                    &disp.patch.colors,
                    (&disp.patch.src_prefix, &disp.patch.dst_prefix),
                ));
                if painted && out.len() != start {
                    disp.no_prefix.borrow_mut().push((start, out.len()));
                }
            }
        }
    }

    // The patch read the pairs again and came through; the first read's death stands.
    match flush_death {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// git limits a commit's diff to paths matching the pathspecs after `--`. Without
/// pathspec magic (`:(glob)`, `:!`, …), a pathspec matches a path when they are
/// equal or the path lies under the pathspec directory. `.` matches everything.
// ---------------------------------------------------------------------------
// Change collection
// ---------------------------------------------------------------------------

/// One file-level change, with everything the four output formats need resolved
/// once so the blob contents are read at most a single time.
/// A `-L` file pair as the `--raw` renderer wants it. Only the identity fields are
/// filled: the content-bearing ones are unused by `emit_raw`, and `-L` never routes
/// its patch through this record.
fn line_log_change(repo: &gix::Repository, pair: &line_log::Pair) -> FileChange {
    let null = repo.object_hash().null();
    let mode = |s: line_log::Side| {
        s.map(|(_, k)| u32::from(gix::objs::tree::EntryMode::from(k).value()))
    };
    // `diff_resolve_rename_copy()` re-derives the status from the two filespecs of
    // the `diff_filepair_dup()` the `-L` queue holds, which carries no rename flag —
    // so a pair whose sides name different files is still a plain `M`, printed under
    // its pre-image path.
    let (status, path) = match (pair.old, pair.new) {
        (None, _) => (b'A', &pair.path),
        (_, None) => (b'D', &pair.old_path),
        _ => (b'M', &pair.old_path),
    };
    FileChange {
        path: path.to_vec(),
        status,
        source: None,
        score: 0,
        old_mode: mode(pair.old),
        new_mode: mode(pair.new),
        old_id: pair.old.map_or(null, |(id, _)| id),
        new_id: pair.new.map_or(null, |(id, _)| id),
        old_content: Vec::new(),
        new_content: Vec::new(),
        old_is_sub: matches!(pair.old, Some((_, EntryKind::Commit))),
        new_is_sub: matches!(pair.new, Some((_, EntryKind::Commit))),
        is_binary: false,
        mode_only: false,
        judged: (false, false),
        added: 0,
        deleted: 0,
    }
}

#[derive(Clone)]
struct FileChange {
    path: Vec<u8>,
    /// `A`, `D`, `M`, `T` or `R`, as used by `--raw`.
    status: u8,
    /// The path the content came from, for a rename. `None` for everything else.
    source: Option<Vec<u8>>,
    /// `similarity_index()` of the rename, in percent. Meaningless without `source`.
    score: u32,
    /// Octal entry modes; `None` on the side where the path does not exist.
    old_mode: Option<u32>,
    new_mode: Option<u32>,
    old_id: ObjectId,
    new_id: ObjectId,
    old_content: Vec<u8>,
    new_content: Vec<u8>,
    old_is_sub: bool,
    new_is_sub: bool,
    is_binary: bool,
    /// Set when only the mode changed, which suppresses the `index` line and hunks.
    mode_only: bool,
    /// Whether `diffcore_rename()` settled each side's `is_binary` from its content, so that
    /// `core.bigFileThreshold` is not asked about it ([`super::diffcore_rename::FileSpec::judged`]).
    judged: (bool, bool),
    added: usize,
    deleted: usize,
}

/// Diff `commit`'s tree against `parent`'s (or the empty tree for a root commit),
/// dropping the directory entries gix reports alongside the files it recurses into.
fn collect_changes(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    parent: Option<ObjectId>,
    // The diffcore knobs (`-M`/`-C`/`-B`) and the whitespace rule the tallies are
    // computed under, so a whitespace-only change reports nothing.
    opts: &super::diff::PatchOpts,
    // `opt->diffopt.needed_rename_limit` / `degraded_cc_to_c`: one struct for the
    // whole command, so each commit's rename pass overwrites the last — and
    // `diff_result_code()` reports whatever the final one left behind.
    warn: &mut super::diffcore_rename::Warnings,
    // `-- <pathspec>`: git limits the *tree walk* to it, so the unmodified entries
    // `--find-copies-harder` adds as copy sources are limited by it too.
    specs: Option<&super::log::PathspecMatcher>,
    // Whether a format reads the blobs in `diff_flush()`: the count formats, the patch,
    // `--check`, or a whitespace rule the queue is re-tested under.
    content: bool,
    // Whether `diff_filespec_is_binary()` meets a side before its data is read, which weighs its
    // size against `core.bigFileThreshold`: the count formats and `-G`.
    sizes: bool,
    // The `diff` check whose stack `diff_filespec_is_binary()` asks through.
    checks: &std::cell::RefCell<super::diff::AttrChecks<'_>>,
) -> Result<Vec<FileChange>> {
    // `diff_tree_oid()`'s two trees, read as `fill_tree_descriptor()` reads them (tree-walk.c:85-99).
    let new_tree = super::log::diff_tree_side(repo, commit.id)?;
    let old_tree = match parent {
        // A commit id in every caller but one: `--diff-merges=remerge` hands the
        // re-merged *tree* here, which is what `diff_tree_oid()` is given in
        // `do_remerge_diff()` (log-tree.c:1076). Peeling accepts both and is the same
        // step for a commit.
        Some(pid) => Some(super::log::diff_tree_side(repo, pid)?),
        None => None,
    };
    // `-R` (`flags.reverse_diff`): `diff_change()` and `diff_addremove()` swap
    // the two sides of every pair as the queue is built, ahead of diffcore, so
    // an addition is queued as a deletion and a rename runs back to its source.
    // Swapping the trees the queue is built from is the same queue.
    let (old_tree, new_tree) = match (opts.reverse, old_tree) {
        (false, old) => (old, Some(new_tree)),
        (true, old) => (Some(new_tree), old),
    };

    let mut changes = repo.diff_tree_to_tree(
        old_tree.as_ref(),
        new_tree.as_ref(),
        gix::diff::Options::default(),
    )?;
    changes.sort_by(|a, b| change_path(a).cmp(change_path(b)));
    // `diff_tree_oid()` walks the trees through `opt->pathspec`
    // (`skip_uninteresting()`, tree-diff.c:320-337, :469-471), so the queue
    // `diffcore_rename()` pairs within holds only the paths the pathspec names: a
    // rename whose source lies outside it is an addition, never an `R` from a
    // deletion the walk did not queue.
    if let Some(specs) = specs {
        changes.retain(|c| specs.matches(change_path(c)));
    }

    // `diffcore_rename()` reads a blob only with a source and a destination to pair, or
    // with copies or `-B` making every modification a source (diffcore-rename.c:1416-1462),
    // ahead of `show_log()`. Every other read is `diff_flush()`'s, after it, and so is
    // marked as one.
    let copies_or_break = opts.find_copies_harder
        || opts.break_opt != -1
        || opts.renames == Some(super::diffcore_rename::DETECT_COPY);
    let paired = changes.iter().any(|c| matches!(c, ChangeDetached::Addition { .. }))
        && changes.iter().any(|c| matches!(c, ChangeDetached::Deletion { .. }));
    let mut out = Vec::with_capacity(changes.len());
    for change in &changes {
        let renames_read = opts.renames != Some(0)
            && match change {
                ChangeDetached::Addition { .. } | ChangeDetached::Deletion { .. } => paired || copies_or_break,
                _ => copies_or_break,
            };
        let f = prepare_change(repo, change, opts, content || renames_read).map_err(|e| match renames_read {
            false => super::diff::died_in_flush(e, Vec::new()),
            true => e,
        })?;
        if let Some(f) = f {
            out.push(f);
        }
    }
    drop_ignored_submodules(repo, opts, &mut out)?;
    *warn = detect_renames(repo, &mut out, opts, old_tree.as_ref(), specs)?;
    let mut judge = || apply_diff_drivers(checks.borrow_mut().drivers()?.textconv(), &mut out, opts, sizes);
    match content {
        true => judge()?,
        // No diffstat reads the queue: the patch asks as it writes each pair.
        false => crate::unpack_sparse::record_lookups(judge).0?,
    }
    // `diffcore_order()` (diff.c:7519-7520); see [`super::diff_files::order_queue`].
    if let Some(order) = &opts.order {
        super::diff_files::order_queue(order, &mut out, |f| f.path.as_slice());
    }
    Ok(out)
}

/// Leave out the pairs `diff_queue_addremove()` and `diff_queue_change()` refuse: a gitlink on
/// every side, of a submodule to be ignored (diff.c:7590, 7643-7645).
fn drop_ignored_submodules(repo: &gix::Repository, opts: &super::diff::PatchOpts, files: &mut Vec<FileChange>) -> Result<()> {
    let mut failed = None;
    files.retain(|f| {
        let mut sides = [f.old_mode, f.new_mode].into_iter().flatten();
        failed.is_some()
            || !sides.all(|mode| mode == 0o160000)
            || opts.drops_gitlink(repo, &f.path).map_or_else(
                |e| {
                    failed = Some(e);
                    true
                },
                |dropped| !dropped,
            )
    });
    failed.map_or(Ok(()), Err)
}

/// `builtin_diffstat()`'s binary test (diff.c:4213-4223) is
/// `diff_filespec_is_binary()` on each side, and that asks the side's diff
/// driver before it sniffs the bytes (diff.c:3712-3734): `-diff` makes a path
/// binary whatever it holds, and `diff` or a driver's `binary` setting can make
/// it text; with `sizes`, so can a size over `core.bigFileThreshold`, whose refusal
/// is a [`super::diff::DiedInFlush`]. [`fill_counts`] only sniffs, so every pair
/// these answer differently is recounted. A rename asks the old side under its old
/// name.
fn apply_diff_drivers(
    drivers: &mut super::cat_file::Textconv<'_>,
    files: &mut [FileChange],
    xdl: &super::diff::PatchOpts,
    sizes: bool,
) -> Result<()> {
    for f in files {
        let old_path = f.source.as_deref().unwrap_or(&f.path);
        let sniffed = f.is_binary;
        // A side that is not there has nothing to measure (diff.c:3703).
        let old_judged = !sizes || f.judged.0 || f.old_mode.is_none();
        let new_judged = !sizes || f.judged.1 || f.new_mode.is_none();
        let mut is_binary = |path: &[u8], content: &[u8], judged: bool| {
            drivers
                .filespec_is_binary(path.as_bstr(), content, judged)
                .map_err(|e| super::diff::died_in_flush(e, Vec::new()))
        };
        f.is_binary = (!f.old_is_sub && is_binary(old_path, &f.old_content, old_judged)?)
            || (!f.new_is_sub && is_binary(&f.path, &f.new_content, new_judged)?);
        if f.is_binary == sniffed {
            continue;
        }
        (f.added, f.deleted) = if f.is_binary || f.mode_only {
            (0, 0)
        } else {
            xdl.changed_lines(&f.old_content, &f.new_content)?
        };
    }
    Ok(())
}

/// `diffcore_rename()`: pair each deletion with an addition that carries the same (or
/// similar enough) content, so a moved file is one `R` entry rather than a `D` plus an
/// `A`.
///
/// `git show` is a porcelain, so `init_diff_ui_defaults()` has rename detection on
/// with git's default 50% similarity; `diff.renames` and `diff.renameLimit` move it.
/// The pass is the same port `git diff` uses, so the pairing and the similarity
/// indices agree between the two commands.
fn detect_renames(
    repo: &gix::Repository,
    files: &mut Vec<FileChange>,
    popts: &super::diff::PatchOpts,
    // The pre-image tree, needed only by `--find-copies-harder`, which takes copy
    // sources from files the commit did not touch.
    old_tree: Option<&gix::Tree<'_>>,
    specs: Option<&super::log::PathspecMatcher>,
) -> Result<super::diffcore_rename::Warnings> {
    let cfg = repo.config_snapshot();
    let mut detect = popts.renames.unwrap_or_else(|| {
        super::diffcore_rename::config_rename(
            cfg.string("diff.renames").as_deref().map(|v| v.as_bstr()),
        )
    });
    // `diff_setup_done()` (diff.c:5288): `--find-copies-harder` on its own turns copy
    // detection on. `-C -C` arrives with `renames` already at `DETECT_COPY` through
    // its first `-C`, but a lone `--find-copies-harder` sets only the flag.
    if popts.find_copies_harder {
        detect = super::diffcore_rename::DETECT_COPY;
    }
    // `-B` runs on its own: `diffcore_std()` breaks rewrites whether or not rename
    // detection follows, and a break with no rename pass still reports the split.
    let wants_break = popts.break_opt != -1;
    if (detect == 0 && !wants_break)
        || (!wants_break && !files.iter().any(|f| f.status == b'A' || f.status == b'D'))
    {
        return Ok(super::diffcore_rename::Warnings::default());
    }
    let opts = super::diffcore_rename::Options {
        detect_rename: detect,
        rename_score: popts.rename_score,
        find_copies_harder: popts.find_copies_harder,
        break_opt: popts.break_opt,
        rename_empty: popts.rename_empty,
        // `-l<n>`, else `diff.renameLimit` (diff.c:5317-5318).
        rename_limit: match popts.rename_limit < 0 {
            true => cfg.integer("diff.renameLimit").unwrap_or(super::diffcore_rename::DEFAULT_RENAME_LIMIT),
            false => popts.rename_limit,
        },
        hash_kind: repo.object_hash(),
        ..Default::default()
    };

    let mut q = super::diffcore_rename::Queue::default();
    for f in files.iter() {
        let one = q.add_spec(super::diffcore_rename::FileSpec::new(
            f.path.clone().into(),
            f.old_mode.unwrap_or(0),
            f.old_id,
            f.old_mode.is_some(),
        ));
        let two = q.add_spec(super::diffcore_rename::FileSpec::new(
            f.path.clone().into(),
            f.new_mode.unwrap_or(0),
            f.new_id,
            f.new_mode.is_some(),
        ));
        let idx = q.add_pair(one, two);
        q.pairs[idx].status = f.status;
    }

    // `--find-copies-harder`: `tree-diff.c:517-532` skips emitting an entry that is
    // identical on both sides only `if (!opt->flags.find_copies_harder)`, so with the
    // flag every unchanged path is queued as an unmodified pair and can serve as a
    // rename source. Append one per pre-image blob the change list does not already
    // cover; `diffcore_rename()`'s write-back leaves the ones that did not become
    // copy sources unmatched, and the rebuild below finds no `files` entry for them
    // and drops them, so they never reach the output on their own.
    if popts.find_copies_harder && detect == super::diffcore_rename::DETECT_COPY {
        if let Some(tree) = old_tree {
            let seen: std::collections::BTreeSet<Vec<u8>> = files
                .iter()
                .filter(|f| f.old_mode.is_some())
                .map(|f| f.path.clone())
                .collect();
            let mut recorder = gix::traverse::tree::Recorder::default();
            tree.traverse().breadthfirst(&mut recorder)?;
            for entry in recorder.records {
                if !entry.mode.is_blob_or_symlink() {
                    continue;
                }
                let path = entry.filepath.to_vec();
                if seen.contains(&path) {
                    continue;
                }
                if specs.is_some_and(|specs| !specs.matches(&path)) {
                    continue;
                }
                let mode = u32::from(entry.mode.value());
                let one = q.add_spec(super::diffcore_rename::FileSpec::new(
                    path.clone().into(),
                    mode,
                    entry.oid,
                    true,
                ));
                let two = q.add_spec(super::diffcore_rename::FileSpec::new(
                    path.into(),
                    mode,
                    entry.oid,
                    true,
                ));
                q.add_pair(one, two);
            }
        }
    }

    let mut content = super::diffcore_rename::OdbContent { repo };
    // `too_many_rename_candidates()` records what limit would have sufficed in
    // `opt->diffopt`, and `diff_result_code()` prints it once when the command
    // ends — `cmd_show` returns through it just as `cmd_log` does.
    let warnings = super::diffcore_rename::run(&mut q, &opts, &mut content);
    super::diffcore_rename::resolve_rename_copy(&mut q);

    // Rebuild the list from the resolved queue: a rename replaces the deletion and the
    // addition it was made of, and everything else comes back unchanged.
    let mut rebuilt = Vec::with_capacity(q.pairs.len());
    for pair in &q.pairs {
        let source = &q.specs[pair.one];
        let dest = &q.specs[pair.two];
        let status = if pair.status == 0 { b'M' } else { pair.status };
        if !matches!(status, b'R' | b'C') {
            // Not a rename: the entry this pair was built from already has its
            // contents and counts, and both of its sides carry that one path. A `-B`
            // rewrite that stayed a modification carries a score, which `--summary`
            // prints as its ` rewrite ... (n%)` line.
            if let Some(at) = files.iter().position(|f| f.path == dest.path.as_slice()) {
                let mut kept = files.swap_remove(at);
                kept.score = super::diffcore_rename::similarity_index(pair.score);
                kept.judged = (source.judged, dest.judged);
                rebuilt.push(kept);
            }
            continue;
        }
        let old_is_sub = source.mode & 0o170000 == 0o160000;
        let new_is_sub = dest.mode & 0o170000 == 0o160000;
        let mut f = FileChange {
            path: dest.path.to_vec(),
            status,
            source: Some(source.path.to_vec()),
            score: super::diffcore_rename::similarity_index(pair.score),
            old_mode: Some(source.mode),
            new_mode: Some(dest.mode),
            old_id: source.oid,
            new_id: dest.oid,
            old_content: content_of(repo, source.oid, old_is_sub)?,
            new_content: content_of(repo, dest.oid, new_is_sub)?,
            old_is_sub,
            new_is_sub,
            is_binary: false,
            // A pure rename has nothing to show below the header, exactly as a
            // mode-only change has not.
            mode_only: source.oid == dest.oid,
            judged: (source.judged, dest.judged),
            added: 0,
            deleted: 0,
        };
        fill_counts(&mut f, popts)?;
        rebuilt.push(f);
    }
    rebuilt.sort_by(|a, b| a.path.cmp(&b.path));
    *files = rebuilt;
    Ok(warnings)
}

/// Turn one gix change into a [`FileChange`], or `None` for the directory entries
/// git does not report (gix emits those *and* recurses into them).
fn prepare_change(
    repo: &gix::Repository,
    change: &ChangeDetached,
    xdl: &super::diff::PatchOpts,
    // Whether the blobs are read: only a format that shows content, the pickaxe or
    // `diffcore_rename()` reads them (diff.c:4596-4598 is the read).
    read: bool,
) -> Result<Option<FileChange>> {
    let null = ObjectId::null(repo.object_hash());
    // The sides `diff_populate_filespec()` left `NULL`, in the order they were read.
    let null_sides = std::cell::RefCell::new(Vec::new());
    let blob_of = |repo: &gix::Repository, id: ObjectId, is_sub: bool| -> Result<Vec<u8>> {
        if !read {
            return Ok(Vec::new());
        }
        Ok(populate(repo, id, is_sub)?.unwrap_or_else(|| {
            null_sides.borrow_mut().push(id);
            Vec::new()
        }))
    };
    let mut f = match change {
        ChangeDetached::Addition {
            location,
            entry_mode,
            id,
            ..
        } => {
            if entry_mode.is_tree() {
                return Ok(None);
            }
            let is_sub = entry_mode.is_commit();
            FileChange {
                path: location.to_vec(),
                status: b'A',
                source: None,
                score: 0,
                old_mode: None,
                new_mode: Some(entry_mode.value().into()),
                old_id: null,
                new_id: *id,
                old_content: Vec::new(),
                new_content: blob_of(repo, *id, is_sub)?,
                old_is_sub: false,
                new_is_sub: is_sub,
                is_binary: false,
                mode_only: false,
                judged: (false, false),
                added: 0,
                deleted: 0,
            }
        }
        ChangeDetached::Deletion {
            location,
            entry_mode,
            id,
            ..
        } => {
            if entry_mode.is_tree() {
                return Ok(None);
            }
            let is_sub = entry_mode.is_commit();
            FileChange {
                path: location.to_vec(),
                status: b'D',
                source: None,
                score: 0,
                old_mode: Some(entry_mode.value().into()),
                new_mode: None,
                old_id: *id,
                new_id: null,
                old_content: blob_of(repo, *id, is_sub)?,
                new_content: Vec::new(),
                old_is_sub: is_sub,
                new_is_sub: false,
                is_binary: false,
                mode_only: false,
                judged: (false, false),
                added: 0,
                deleted: 0,
            }
        }
        ChangeDetached::Modification {
            location,
            previous_entry_mode,
            previous_id,
            entry_mode,
            id,
        } => {
            // A directory whose contents changed; the changed files themselves are
            // reported separately by the recursive walk.
            if entry_mode.is_tree() && previous_entry_mode.is_tree() {
                return Ok(None);
            }
            let old_is_sub = previous_entry_mode.is_commit();
            let new_is_sub = entry_mode.is_commit();
            let status = if type_class(previous_entry_mode.kind()) == type_class(entry_mode.kind()) {
                b'M'
            } else {
                b'T'
            };
            FileChange {
                path: location.to_vec(),
                status,
                source: None,
                score: 0,
                old_mode: Some(previous_entry_mode.value().into()),
                new_mode: Some(entry_mode.value().into()),
                old_id: *previous_id,
                new_id: *id,
                old_content: blob_of(repo, *previous_id, old_is_sub)?,
                new_content: blob_of(repo, *id, new_is_sub)?,
                old_is_sub,
                new_is_sub,
                is_binary: false,
                mode_only: previous_id == id,
                judged: (false, false),
                added: 0,
                deleted: 0,
            }
        }
        // Never produced: rewrite tracking is disabled via Options::default().
        ChangeDetached::Rewrite { .. } => bail!("rename/copy detection is not supported"),
    };

    fill_counts(&mut f, xdl)?;
    // The tallies are `builtin_diffstat()`'s, whose `fill_mmfile()` reads a `NULL` side again.
    if !f.is_binary && !f.mode_only {
        fill_mmfile_again(repo, null_sides.into_inner())?;
    }
    Ok(Some(f))
}

/// Whether a pair still has something to report once a whitespace rule has been
/// applied — `diff_flush_patch_quietly()`'s test, stated over the change list: a
/// creation, deletion, mode change, rename or binary difference always prints a
/// header, and everything else survives only if lines actually differ.
fn reports_change(f: &FileChange) -> bool {
    f.old_mode.is_none()
        || f.new_mode.is_none()
        || f.old_mode != f.new_mode
        || f.source.is_some()
        || (f.is_binary && f.old_id != f.new_id)
        || f.added != 0
        || f.deleted != 0
}

/// The per-file tallies every format needs: whether the pair is binary, and the
/// insert/delete counts when it is not.
fn fill_counts(f: &mut FileChange, xdl: &super::diff::PatchOpts) -> Result<()> {
    f.is_binary = (!f.old_is_sub && is_binary(&f.old_content))
        || (!f.new_is_sub && is_binary(&f.new_content));
    if !f.is_binary && !f.mode_only {
        let (added, deleted) = xdl.changed_lines(&f.old_content, &f.new_content)?;
        f.added = added;
        f.deleted = deleted;
    }
    Ok(())
}

/// git's status letters distinguish a change of file *type* (`T`) from a change of
/// contents or permissions (`M`); regular and executable files are the same type.
fn type_class(kind: EntryKind) -> u8 {
    match kind {
        EntryKind::Tree => 0,
        EntryKind::Blob | EntryKind::BlobExecutable => 1,
        EntryKind::Link => 2,
        EntryKind::Commit => 3,
    }
}

// ---------------------------------------------------------------------------
// --raw
// ---------------------------------------------------------------------------

/// `:<old mode> <new mode> <old sha> <new sha> <status>\t<path>`.
fn emit_raw(
    repo: &gix::Repository,
    out: &mut Vec<u8>,
    files: &[FileChange],
    z: bool,
    rel: &str,
) -> Result<()> {
    // `-z` swaps the field separator and the record terminator for NULs and drops
    // the path quoting, exactly as in the name-status form.
    let sep = if z { b'\0' } else { b'\t' };
    let end = if z { b'\0' } else { b'\n' };
    for f in files {
        write!(out, ":{:06o} {:06o} ", f.old_mode.unwrap_or(0), f.new_mode.unwrap_or(0))?;
        // `diff_flush_raw()` (diff.c:6477-6479) runs both ids through
        // `diff_aligned_abbrev()`, whose dot padding `GIT_PRINT_SHA1_ELLIPSIS=yes`
        // turns on. The `index` line shares `short_oid()` but not this step.
        let requested = crate::abbrev::configured_abbrev(repo, repo.object_hash().len_in_hex())
            .max(MINIMUM_ABBREV);
        let pad = |hex: String, id: &ObjectId| {
            crate::abbrev::aligned_ellipsis(hex, requested, &id.to_hex().to_string())
        };
        let old = pad(short_oid(repo, &f.old_id, f.old_mode.is_none() || f.old_is_sub)?, &f.old_id);
        let new = pad(short_oid(repo, &f.new_id, f.new_mode.is_none() || f.new_is_sub)?, &f.new_id);
        out.extend_from_slice(old.as_bytes());
        out.push(b' ');
        out.extend_from_slice(new.as_bytes());
        out.push(b' ');
        out.push(f.status);
        // `diff_flush_raw()`: a rename carries its similarity index and both paths.
        if let Some(source) = &f.source {
            write!(out, "{:03}", f.score)?;
            out.push(sep);
            out.extend_from_slice(&name_bytes(shorten_path(source, rel), z));
        }
        out.push(sep);
        out.extend_from_slice(&name_bytes(shorten_path(&f.path, rel), z));
        out.push(end);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// --stat
// ---------------------------------------------------------------------------

/// Whether `builtin_diffstat()` keeps `f`: it drops a modification of two valid sides whose
/// mode is unchanged and in which xdiff found no line to count (diff.c:4245-4265), which a
/// side read with no content (see [`super::filespec::populate`]) can leave. A `-B` rewrite, which
/// carries a score, and a binary pair are counted elsewhere and always kept.
fn in_diffstat(f: &&FileChange) -> bool {
    !(f.status == b'M'
        && f.score == 0
        && !f.is_binary
        && f.added == 0
        && f.deleted == 0
        && f.old_mode == f.new_mode
        && f.old_id != f.new_id)
}

/// The rows [`super::diffstat::show_stats`] renders. For a binary file the two
/// "counts" are the byte sizes, which is what `builtin_diffstat()` stores.
fn stat_rows(files: &[FileChange], compact: bool, rel: &str) -> Vec<diffstat::StatFile> {
    files
        .iter()
        .filter(in_diffstat)
        .map(|f| diffstat::StatFile {
            print_name: stat_name(f, compact, rel),
            added: match f.is_binary {
                // A binary pair with equal ids counts nothing (diff.c:4195-4197).
                true if f.old_id == f.new_id => 0,
                true => f.new_content.len() as u64,
                false => f.added as u64,
            },
            deleted: match f.is_binary {
                true if f.old_id == f.new_id => 0,
                true => f.old_content.len() as u64,
                false => f.deleted as u64,
            },
            binary: f.is_binary,
            // `show` renders committed pairs, so nothing here is ever unmerged.
            is_unmerged: false,
        })
        .collect()
}

/// `--stat` (`show_stats()`), rendered by the shared port.
fn emit_stat(
    out: &mut Vec<u8>,
    files: &[FileChange],
    sw: &StatWidths,
    compact: bool,
    rel: &str,
    colors: &diff_color::DiffColors,
) -> Result<()> {
    diffstat::show_stats(out, &stat_rows(files, compact, rel), sw, colors);
    Ok(())
}

/// `diff_opt_char()` (diff.c:5593): store `arg[0]` in the named
/// `output_indicators[]` slot, refusing anything longer than one byte. An empty
/// value stores the NUL that terminates it, which `emit_line_0()` declines to write.
fn set_indicator(
    opts: &mut super::diff::PatchOpts,
    name: &str,
    val: &str,
) -> std::result::Result<(), String> {
    if val.len() > 1 {
        return Err(format!("error: {} expects a character, got '{val}'", &name[2..]));
    }
    let c = val.as_bytes().first().copied().unwrap_or(0);
    match name {
        "--output-indicator-new" => opts.indicators.0 = c,
        "--output-indicator-old" => opts.indicators.1 = c,
        _ => opts.indicators.2 = c,
    }
    Ok(())
}



/// `--numstat` (`show_numstat()`, diff.c:3243-3277): added, deleted, name — with
/// `-` counts for a binary pair, and the rename form for a moved file.
///
/// The name half has two shapes, and `options->line_termination` picks between
/// them (diff.c:3261-3276). With a newline terminator the single `print_name`
/// `fill_print_name()` built is written — `<from> => <to>` for a rename, quoted
/// where `quote_c_style()` would quote. Under `-z` the terminator is NUL and the
/// pair is split instead: a NUL, the pre-image path, a NUL, the post-image path,
/// a NUL — three fields for a rename and one for everything else, none of them
/// quoted, since `write_name_quoted()` writes the name raw when its terminator
/// is NUL.
fn emit_numstat(out: &mut Vec<u8>, files: &[FileChange], rel: &str, z: bool) {
    for f in files.iter().filter(in_diffstat) {
        if f.is_binary {
            out.extend_from_slice(b"-\t-\t");
        } else {
            out.extend_from_slice(format!("{}\t{}\t", f.added, f.deleted).as_bytes());
        }
        if z {
            if let Some(source) = &f.source {
                out.push(b'\0');
                out.extend_from_slice(shorten_path(source, rel));
                out.push(b'\0');
            }
            out.extend_from_slice(shorten_path(&f.path, rel));
            out.push(b'\0');
            continue;
        }
        out.extend_from_slice(&stat_name(f, false, rel));
        out.push(b'\n');
    }
}

/// `--shortstat` (`show_shortstats()`): the `--stat` summary line on its own.
fn emit_shortstat(out: &mut Vec<u8>, files: &[FileChange]) -> Result<()> {
    diffstat::show_shortstats(out, &stat_rows(files, false, ""));
    Ok(())
}
/// `diff_summary()` (diff.c): the `create`/`delete`/`mode change`/`rename` lines that
/// follow the diffstat.
fn emit_summary(out: &mut Vec<u8>, files: &[FileChange]) -> Result<()> {
    for f in files {
        match (f.old_mode, f.new_mode, &f.source) {
            // `show_rename_copy()`: the paired name, then the mode-change line with
            // its name suppressed — the rename line above already carried one.
            (_, _, Some(source)) => {
                writeln!(
                    out,
                    " {} {} ({}%)",
                    if f.status == b'C' { "copy" } else { "rename" },
                    String::from_utf8_lossy(&super::diff_pairs::pprint_rename(source, &f.path)),
                    f.score
                )?;
                summary_mode_change(out, f, false)?;
            }
            (None, Some(new), None) => summary_mode_name(out, "create", new, &f.path)?,
            (Some(old), None, None) => summary_mode_name(out, "delete", old, &f.path)?,
            // `diff_summary()`'s default arm: a `-B` rewrite that stayed a
            // modification announces itself and suppresses the mode-change name.
            _ if f.score != 0 => {
                out.extend_from_slice(b" rewrite ");
                out.extend_from_slice(&super::diff_files::quoted_name_bytes(&f.path));
                write!(out, " ({}%)\n", f.score)?;
                summary_mode_change(out, f, false)?;
            }
            _ => summary_mode_change(out, f, true)?,
        }
    }
    Ok(())
}

/// `show_file_mode_name()`: ` create mode <mode> <path>` / ` delete mode …`.
fn summary_mode_name(out: &mut Vec<u8>, verb: &str, mode: u32, path: &[u8]) -> Result<()> {
    write!(out, " {verb} mode {mode:06o} ")?;
    out.extend_from_slice(&super::diff_files::quoted_name_bytes(path));
    out.push(b'\n');
    Ok(())
}

/// `show_mode_change()`: the ` mode change <old> => <new>` line, named only when no
/// other summary line for this pair printed the path.
fn summary_mode_change(out: &mut Vec<u8>, f: &FileChange, show_name: bool) -> Result<()> {
    let (Some(old), Some(new)) = (f.old_mode, f.new_mode) else {
        return Ok(());
    };
    if old == new {
        return Ok(());
    }
    write!(out, " mode change {old:06o} => {new:06o}")?;
    if show_name {
        out.push(b' ');
        out.extend_from_slice(&super::diff_files::quoted_name_bytes(&f.path));
    }
    out.push(b'\n');
    Ok(())
}

/// The name the stat formats print for a file: a rename shows both sides through
/// `pprint_rename()`, which factors out a shared prefix and suffix
/// (`dir/{old => new}.txt`) and otherwise prints `old => new`.
/// `strip_prefix()` (diff.c:5009): advance a reported name past `--relative`'s
/// prefix. Called only from the writers git calls it from.
fn shorten_path<'a>(path: &'a [u8], rel: &str) -> &'a [u8] {
    match path.starts_with(rel.as_bytes()) {
        true => &path[rel.len()..],
        false => path,
    }
}

fn stat_name(f: &FileChange, compact: bool, rel: &str) -> Vec<u8> {
    let mut name = match &f.source {
        // `pprint_rename()` quotes the pair itself; a plain name goes through
        // `quote_c_style()` in `fill_print_name()`.
        Some(source) => {
            super::diff_pairs::pprint_rename(shorten_path(source, rel), shorten_path(&f.path, rel))
        }
        None => super::diff_files::quoted_name_bytes(shorten_path(&f.path, rel)),
    };
    // `--compact-summary`'s ` (<comment>)` suffix (`fill_print_name()`).
    if compact {
        if let Some(c) = super::diff::compact_comment_for_modes(f.old_mode, f.new_mode) {
            name.push(b' ');
            name.push(b'(');
            name.extend_from_slice(c.as_bytes());
            name.push(b')');
        }
    }
    name
}


// ---------------------------------------------------------------------------
// -p / --patch
// ---------------------------------------------------------------------------

/// Render one file-level change as a `diff --git` block.
fn emit_patch(repo: &gix::Repository, out: &mut Vec<u8>, f: &FileChange) -> Result<()> {
    // A rename names both sides in the header, and `fill_metainfo()` follows it with
    // the similarity index and the two `rename` lines.
    let old_path = f.source.as_deref().unwrap_or(&f.path);
    emit_git_header(out, old_path, &f.path);

    match (f.old_mode, f.new_mode) {
        (None, Some(new)) => writeln!(out, "new file mode {new:o}")?,
        (Some(old), None) => writeln!(out, "deleted file mode {old:o}")?,
        (Some(old), Some(new)) if old != new => {
            writeln!(out, "old mode {old:o}")?;
            writeln!(out, "new mode {new:o}")?;
        }
        _ => {}
    }
    if let Some(source) = &f.source {
        writeln!(out, "similarity index {}%", f.score)?;
        out.extend_from_slice(b"rename from ");
        out.extend_from_slice(source);
        out.push(b'\n');
        out.extend_from_slice(b"rename to ");
        out.extend_from_slice(&f.path);
        out.push(b'\n');
    }

    // A pure mode change (identical content) prints no index line and no hunks — and
    // so does a rename that moved the content unchanged.
    if f.mode_only {
        return Ok(());
    }

    let old_short = short_oid(repo, &f.old_id, f.old_mode.is_none() || f.old_is_sub)?;
    let new_short = short_oid(repo, &f.new_id, f.new_mode.is_none() || f.new_is_sub)?;
    match (f.old_mode, f.new_mode) {
        // The mode suffix is dropped when a mode change was already reported above.
        (Some(old), Some(new)) if old == new => writeln!(out, "index {old_short}..{new_short} {new:o}")?,
        _ => writeln!(out, "index {old_short}..{new_short}")?,
    }

    let old_path = f.old_mode.map(|_| old_path);
    let new_path = f.new_mode.map(|_| f.path.as_slice());
    if f.is_binary {
        emit_binary_line(out, old_path, new_path);
        return Ok(());
    }
    emit_body(out, old_path, new_path, &f.old_content, &f.new_content)
}

/// `diff --git a/<old> b/<new>` line, preserving raw path bytes. The two differ only
/// for a rename.
fn emit_git_header(out: &mut Vec<u8>, old_path: &[u8], new_path: &[u8]) {
    out.extend_from_slice(b"diff --git a/");
    out.extend_from_slice(old_path);
    out.extend_from_slice(b" b/");
    out.extend_from_slice(new_path);
    out.push(b'\n');
}

/// `Binary files <a> and <b> differ`, where a `None` side is `/dev/null`.
fn emit_binary_line(out: &mut Vec<u8>, old: Option<&[u8]>, new: Option<&[u8]>) {
    out.extend_from_slice(b"Binary files ");
    match old {
        Some(p) => {
            out.extend_from_slice(b"a/");
            out.extend_from_slice(p);
        }
        None => out.extend_from_slice(b"/dev/null"),
    }
    out.extend_from_slice(b" and ");
    match new {
        Some(p) => {
            out.extend_from_slice(b"b/");
            out.extend_from_slice(p);
        }
        None => out.extend_from_slice(b"/dev/null"),
    }
    out.extend_from_slice(b" differ\n");
}

/// Emit the `---`/`+++` file headers and hunks, but only when there is an actual
/// textual change (an empty-file add/delete produces no header lines, like git).
fn emit_body(
    out: &mut Vec<u8>,
    old: Option<&[u8]>,
    new: Option<&[u8]>,
    old_content: &[u8],
    new_content: &[u8],
) -> Result<()> {
    let mut hunks: Vec<u8> = Vec::new();
    emit_text_hunks(&mut hunks, old_content, new_content)?;
    if hunks.is_empty() {
        return Ok(());
    }

    out.extend_from_slice(b"--- ");
    match old {
        Some(p) => {
            out.extend_from_slice(b"a/");
            out.extend_from_slice(p);
        }
        None => out.extend_from_slice(b"/dev/null"),
    }
    out.push(b'\n');

    out.extend_from_slice(b"+++ ");
    match new {
        Some(p) => {
            out.extend_from_slice(b"b/");
            out.extend_from_slice(p);
        }
        None => out.extend_from_slice(b"/dev/null"),
    }
    out.push(b'\n');

    out.extend_from_slice(&hunks);
    Ok(())
}

/// Compute the unified diff of two blobs into `out` using git's default settings.
fn emit_text_hunks(out: &mut Vec<u8>, old: &[u8], new: &[u8]) -> Result<()> {
    let input = InternedInput::new(old, new);
    let diff = diff_with_slider_heuristics(Algorithm::Myers, &input);
    let before_lines: Vec<&[u8]> = input.before.iter().map(|&t| input.interner[t]).collect();
    let writer = HunkWriter { out, before_lines };
    UnifiedDiff::new(&diff, &input, writer, ContextSize::symmetrical(3)).consume()?;
    Ok(())
}

/// Writes each hunk in git's unified-diff style: `@@ -a +b @@ <func>` headers with
/// the git length-1 abbreviation, per-line prefixes, and the no-newline marker.
struct HunkWriter<'a> {
    out: &'a mut Vec<u8>,
    /// Pre-image lines, for resolving the function context of each hunk header.
    before_lines: Vec<&'a [u8]>,
}

impl<'a> HunkWriter<'a> {
    /// Find the nearest "function" line above the hunk's leading context, mirroring
    /// git's default (no `xfuncname`) heuristic: a line whose first byte is a letter,
    /// `_`, or `$`. Returns the trimmed line, or `None` if none is found.
    fn find_func(&self, before_hunk_start: u32) -> Option<&'a [u8]> {
        // 0-based index of the hunk's first shown line; scan strictly above it.
        let ctx_start = before_hunk_start.saturating_sub(1);
        let mut idx = ctx_start as i64 - 1;
        while idx >= 0 {
            // xdiff/xemit.c:124: the shared `def_ff()`, clipped to `struct func_line`.
            if let Some(line) = super::diff::def_ff(self.before_lines[idx as usize], super::diff::FUNC_LINE_MAX) {
                return Some(line);
            }
            idx -= 1;
        }
        None
    }
}

impl<'a> ConsumeHunk for HunkWriter<'a> {
    type Out = ();

    fn consume_hunk(&mut self, header: HunkHeader, lines: &[(DiffLineKind, &[u8])]) -> std::io::Result<()> {
        self.out.extend_from_slice(b"@@ -");
        write_range(self.out, header.before_hunk_start, header.before_hunk_len);
        self.out.extend_from_slice(b" +");
        write_range(self.out, header.after_hunk_start, header.after_hunk_len);
        self.out.extend_from_slice(b" @@");
        if let Some(func) = self.find_func(header.before_hunk_start) {
            self.out.push(b' ');
            self.out.extend_from_slice(func);
        }
        self.out.push(b'\n');

        for &(kind, content) in lines {
            self.out.push(match kind {
                DiffLineKind::Context => b' ',
                DiffLineKind::Add => b'+',
                DiffLineKind::Remove => b'-',
            });
            self.out.extend_from_slice(content);
            if !content.ends_with(b"\n") {
                self.out.push(b'\n');
                self.out.extend_from_slice(b"\\ No newline at end of file\n");
            }
        }
        Ok(())
    }

    fn finish(self) {}
}

/// git omits the `,len` field when the hunk spans exactly one line, and points an
/// empty side at the line *before* the change rather than at a line that is not there.
fn write_range(out: &mut Vec<u8>, start: u32, len: u32) {
    match len {
        0 => {
            let _ = write!(out, "{},0", start.saturating_sub(1));
        }
        1 => {
            let _ = write!(out, "{start}");
        }
        _ => {
            let _ = write!(out, "{start},{len}");
        }
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Abbreviated object id for the `index` and raw lines. Real objects are
/// disambiguated against the odb, as git's `diff_unique_abbrev` does; an absent
/// side is all zeros, and a submodule commit (which this odb does not have) is
/// plainly truncated.
fn short_oid(repo: &gix::Repository, id: &ObjectId, plain: bool) -> Result<String> {
    // git abbreviates the `index` line to `core.abbrev` (default auto), and pads
    // the all-zero/submodule side to that same width — never a hardcoded 7.
    let abbrev = crate::abbrev::configured_abbrev(repo, repo.object_hash().len_in_hex())
        .max(MINIMUM_ABBREV);
    if id.is_null() {
        return Ok("0".repeat(abbrev));
    }
    if plain {
        return Ok(id.to_hex_with_len(abbrev).to_string());
    }
    Ok(id.attach(repo).shorten()?.to_string())
}

/// `pickaxe_match()` (diffcore-pickaxe.c:129-182) for one pair of a commit's queue.
///
/// `--find-object` compares the ids of the valid sides (:140-145). `-G` passes over
/// a pair either of whose sides is binary unless `--text` is given (:162-167), and
/// with `--text` reads the binary sides as lines, which the binary patch line
/// [`emit_patch`] writes for them would hide.
fn pickaxe_pair_hit(repo: &gix::Repository, c: &FileChange, pickaxe: &Pickaxe, text: bool) -> bool {
    if !pickaxe.objfind.is_empty() {
        let found = |mode: Option<u32>, id: ObjectId| mode.is_some() && pickaxe.objfind.contains(&id);
        return found(c.old_mode, c.old_id) || found(c.new_mode, c.new_id);
    }
    let mut buf = Vec::new();
    let rendered = match (c.is_binary, pickaxe.g.is_some()) {
        (true, true) if !text => return false,
        (true, true) => emit_text_hunks(&mut buf, &c.old_content, &c.new_content),
        _ => emit_patch(repo, &mut buf, c),
    };
    rendered.is_ok() && super::log::pickaxe_hit_needle(&buf, pickaxe.s.as_ref(), pickaxe.g.as_ref())
}

/// The paths a combined merge's sections survive the pickaxe with.
///
/// `find_paths_generic()` (combine-diff.c:1378-1420) diffs the merge against each
/// parent in turn, runs `diffcore_std()` — pathspec, rename detection and
/// `diffcore_pickaxe()` — over that queue, and intersects the surviving path sets.
/// So a path is kept exactly when it hit the pickaxe against every parent, and
/// `--pickaxe-all` widens that per parent: a parent whose queue matched anywhere
/// contributes all of its paths.
fn combined_pickaxe_survivors(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    parents: &[gix::Id<'_>],
    pathspecs: &[Vec<u8>],
    disp: &DisplayOpts<'_>,
    pickaxe: &Pickaxe,
    // Fold the per-parent hits by union rather than intersection: `combined_objfind()`'s
    // answer, for a `--find-object` the multitree scan carries.
    union: bool,
) -> Result<Vec<Vec<u8>>> {
    let specs = match pathspecs.is_empty() {
        true => None,
        false => Some(super::log::PathspecMatcher::new(repo, pathspecs)?),
    };
    pickaxe.check()?;
    let mut survivors: Option<Vec<Vec<u8>>> = None;
    for parent in parents {
        let mut warn = super::diffcore_rename::Warnings::default();
        let mut f = collect_changes(repo, commit, Some(parent.detach()), &disp.patch, &mut warn, specs.as_ref(), true, pickaxe.g.is_some() && !disp.patch.text, disp.attr_checks)?;
        if let Some(specs) = &specs {
            f.retain(|c| specs.matches(&c.path));
        }
        let hit: Vec<bool> = f
            .iter()
            .map(|c| pickaxe_pair_hit(repo, c, pickaxe, disp.patch.text))
            .collect();
        let keep_all = pickaxe.all && hit.iter().any(|&h| h);
        let kept: Vec<Vec<u8>> = f
            .iter()
            .zip(hit)
            .filter(|(_, h)| keep_all || *h)
            .map(|(c, _)| c.path.clone())
            .collect();
        survivors = Some(match survivors {
            None => kept,
            Some(mut prev) if union => {
                prev.extend(kept.into_iter().filter(|p| !prev.contains(p)).collect::<Vec<_>>());
                prev
            }
            Some(prev) => prev.into_iter().filter(|p| kept.contains(p)).collect(),
        });
    }
    Ok(survivors.unwrap_or_default())
}

/// The width the combined `--raw` columns abbreviate object names to. Same
/// `core.abbrev`-derived width [`short_oid`] uses for the two-way form, since
/// `show_raw_diff()` (combine-diff.c:1228) prints through
/// `find_unique_abbrev()` with `opt->abbrev` just as `diff_flush_raw()` does.
fn combined_raw_abbrev(repo: &gix::Repository) -> usize {
    crate::abbrev::configured_abbrev(repo, repo.object_hash().len_in_hex()).max(MINIMUM_ABBREV)
}

/// [`super::diff::apply_line_prefix`] over everything outside `exempt`.
///
/// The exempt ranges are whole records, each ending in its own terminator, so
/// splitting the buffer at their edges and prefixing each surviving piece on its
/// own reproduces `emit_line_0()`'s placement exactly: a piece gets a prefix at its
/// first byte and after each of its interior newlines, and the byte that follows an
/// exempt record is the first byte of the next piece.
fn apply_line_prefix_except(out: Vec<u8>, prefix: &[u8], exempt: &[(usize, usize)]) -> Vec<u8> {
    if prefix.is_empty() || exempt.is_empty() {
        return super::diff::apply_line_prefix(out, prefix);
    }
    let mut spans: Vec<(usize, usize)> = exempt.to_vec();
    spans.sort_unstable();
    let mut res: Vec<u8> = Vec::with_capacity(out.len());
    let mut at = 0usize;
    for (start, end) in spans {
        if start > at {
            res.extend_from_slice(&super::diff::apply_line_prefix(out[at..start].to_vec(), prefix));
        }
        res.extend_from_slice(&out[start..end]);
        at = end;
    }
    if at < out.len() {
        res.extend_from_slice(&super::diff::apply_line_prefix(out[at..].to_vec(), prefix));
    }
    res
}

/// The path of a change, for stable diff ordering.
fn change_path(change: &ChangeDetached) -> &[u8] {
    match change {
        ChangeDetached::Addition { location, .. }
        | ChangeDetached::Deletion { location, .. }
        | ChangeDetached::Modification { location, .. }
        | ChangeDetached::Rewrite { location, .. } => location,
    }
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------
//
// `cmd_show` runs `cmd_log_init`, so `--date=`/`log.date` are parsed and rendered
// by `git log`'s own `parse_date_mode`/`fmt_time` — a second copy here could only
// drift from them.


/// `commit->date` as `parse_commit_buffer()` leaves it: the committer date read
/// by `parse_commit_date()` (commit.c:128-194), 0 when the author or committer
/// line cannot be read, so a malformed ident never stops the walk.
fn commit_date(commit: &gix::Commit<'_>) -> i64 {
    gix::objs::commit::walk::WalkInfo::from_bytes(&commit.data, commit.id().kind()).map_or(0, |info| info.date)
}
