//! `git range-diff` — compare two versions of a patch series.
//!
//! A port of upstream `range-diff.c`, `builtin/range-diff.c` and
//! `linear-assignment.c` on top of the vendored gitoxide. The pipeline is
//! reproduced stage for stage:
//!
//! 1. `read_patches()` — walk each commit range (merges excluded, oldest first)
//!    and render every commit into the *canonical patch text* upstream builds by
//!    post-processing `git log --no-color -p --no-merges --reverse --date-order
//!    --no-prefix --pretty=medium` output: a ` ## Metadata ##` block holding the
//!    (mailmap-resolved) `Author:` line, a ` ## Commit message ##` block holding
//!    the 4-space-indented, right-trimmed message, and one ` ## <path> ##`
//!    section per changed file whose hunk headers are rewritten to
//!    `@@ <path>: <function>` — so hunk line numbers never enter the comparison.
//!    That log reads `diff.orderFile`, so the sections follow the order file, and
//!    one it cannot read is its `fatal:` plus `could not parse log`, exit 255.
//!    Because upstream feeds the `diff --git` header block through
//!    `parse_git_diff_header()`, the `index`/`--- `/`+++ `/`new file mode` lines
//!    are consumed rather than kept: abbreviated blob ids are irrelevant to the
//!    output, and this port does not compute them.
//! 2. `find_exact_matches()` — hash the diff portion of every left patch and
//!    pair off byte-identical right patches. Upstream's hashmap chains are LIFO,
//!    so duplicate left patches match highest-index-first; reproduced.
//! 3. `get_correspondences()` — build the `n x n` cost matrix from `diffsize()`
//!    (a 3-context diff-of-diffs *without* the indent heuristic, counting hunks
//!    plus lines), pad it with `diffsize * creation_factor / 100` create/delete
//!    entries, and solve it with `compute_assignment()`, a direct port of
//!    `linear-assignment.c` (Jonker–Volgenant shortest augmenting path).
//! 4. `output()` — emit the `1:  abc123 ! 2:  def456 <subject>` pair headers and,
//!    for each matched pair, the diff-of-diffs indented by four spaces, with no
//!    file headers (`suppress_diff_headers`) and the hunk header reduced to `@@`
//!    plus a section name (`suppress_hunk_header_line_count`). The section name
//!    comes from upstream's `section_headers` userdiff driver — the two patterns
//!    `^ ## (.*) ##$` and `^.?@@ (.*)$` — compiled as a [`crate::userdiff::FuncName`],
//!    whose `ff_regexp()` applies the 80-byte cap and trailing-whitespace trim. The
//!    hunks themselves come from [`super::diff_pairs::emit_hunks`], the
//!    `xdl_emit_diff()` port `git diff` uses, so the backwards search bounded by the
//!    previous hunk and the quirk that a hunk with no match repeats the previous
//!    hunk's section name are the shared ones.
//!
//! ### Covered (stdout byte-identical to stock git, exit code included)
//!
//! * `range-diff <range1> <range2>`, `range-diff <rev1>...<rev2>` and
//!   `range-diff <base> <rev1> <rev2>`, dispatched with upstream's precedence
//!   (three committishes first, then two ranges, then one symmetric range). A
//!   `--` at argv index 1, 2 or 3 *forces* the matching form, reporting the same
//!   `not a symmetric range` / `not a commit range` / `not a revision` usage
//!   errors when its operands do not fit.
//! * Ranges spelled `<a>..<b>` or `<a>...<b>`, either side defaulting to `HEAD`
//!   when empty, plus every other spelling gitoxide's rev-parse resolves —
//!   `<rev>^!`, `<rev>^@`, `^<rev>` — recognised both as a range operand and for
//!   the walk.
//! * A trailing `-- <path>...` pathspec of plain paths and directory prefixes,
//!   which limits the range to commits touching a matched path and each rendered
//!   patch to the matched file sections, exactly as `git log -- <path>` does. A
//!   magic (`:(glob)`, `:!exclude`, …) or wildcard pathspec stops rather than
//!   match with different semantics.
//! * `--creation-factor=<n>` (and its `--creation-factor <n>` /
//!   `--no-creation-factor` spellings), `--left-only`, `--right-only` and `-p` /
//!   `-u` / `--patch`.
//! * Color in every form: `--color[=<when>]`, `--no-color`, `color.ui` /
//!   `color.diff`, the whole `color.diff.<slot>` palette, and both
//!   `--dual-color` (the default, which also *forces* color on and so overrides
//!   `--no-color`) and `--no-dual-color`. The diff-of-diffs body carries git's
//!   dual-color markup: each line's outer sign is reversed and painted from
//!   `old`/`new`, while the content is re-painted from the *inner* diff's own
//!   marker through `contextBold`/`oldBold`/`newBold` under an outer `+` and
//!   `contextDimmed`/`oldDimmed`/`newDimmed` under an outer `-`
//!   (diff.c:1441-1546). Dual and simple coloring are byte-identical once color
//!   is off, which is why `format-patch --range-diff` is unaffected by either.
//! * `--ws-error-highlight=<kind>` and `diff.wsErrorHighlight`, plus
//!   `core.whitespace`: with color on, an outer `+`/`-`/context line whose side is
//!   selected has its whitespace errors painted with `color.diff.whitespace`,
//!   through the same `ws_check_emit()` split `git diff` uses. The dual `+` arm
//!   clears the whole whitespace mask (diff.c:1497), so only the `-` and context
//!   sides can show it in a dual-color run.
//! * `--notes[=<ref>]` / `--no-notes`, upstream's `notes_callback()` reproduced
//!   through [`super::notes::DisplayOpt`]: notes are on by default (the inner
//!   `git log` uses a built-in pretty format, so `cmd_log_init_finish()` enables
//!   the default tree), a bare `--notes` re-adds that tree plus
//!   `notes.displayRef`, `--notes=<ref>` adds `<ref>` *instead* of the default —
//!   its block reads ` ## Notes (<ref>) ##` — and the two together print both
//!   blocks, in that order.
//! * `-s` / `--no-patch`: `DIFF_FORMAT_NO_OUTPUT`, which keeps the pair headers
//!   (`=`/`!`/`<`/`>` and the abbreviated ids) and drops every diff-of-diffs
//!   body — reproduced by suppressing the inner `patch_diff()` call. `--quiet`
//!   is the same output: `flags.quick` assigns `DIFF_FORMAT_NO_OUTPUT` and
//!   `exit_with_status` (diff.c:5348-5352), and the status is never read here.
//! * `--max-memory=<size>`: the cost matrix budget, checked in
//!   [`get_correspondences`] before any pairing is computed, so it fires even
//!   when one range is empty. The refusal is upstream's `die()` verbatim,
//!   `strbuf_humanise_bytes()` rendering included.
//! * `--output=<file>`: the whole page — pair headers included, since
//!   `output_pair_header()` also writes to `diffopt->file` — goes to the file
//!   and stdout stays empty. The file is opened while options are parsed, so a
//!   path that cannot be created is fatal ahead of every other check and a path
//!   that can is truncated even when the run then fails.
//! * The diff-of-diffs body format: `--diff-algorithm=<myers|minimal|patience|
//!   histogram>` with its `--minimal` / `--patience` / `--histogram` aliases,
//!   `--indent-heuristic` / `--no-indent-heuristic`, `-U<n>` / `--unified=<n>`,
//!   and the three `--output-indicator-*` markers (an empty value stores NUL,
//!   which drops the marker column entirely). None of them reaches
//!   [`diffsize`], whose `xpparam_t` upstream leaves zeroed, so the *matching*
//!   is unchanged by all of them.
//! * The whitespace bits of the outer diff's `xpp.flags`: `-w` /
//!   `--ignore-all-space`, `-b` / `--ignore-space-change`, `--ignore-space-at-eol`
//!   and `--ignore-cr-at-eol` (diff.c:6196-6207). Records compare under the
//!   strongest bit given, as `xdl_recmatch()` tests them (xdiff/xutils.c:173-222),
//!   context lines print from the post-image, and the stat group counts under
//!   the same flags. Like the algorithm, they never reach [`diffsize`].
//! * The outer hunk geometry `xdl_emit_diff()` owns: `-W` / `--function-context`
//!   (grown to the lines the `section_headers` driver matches),
//!   `--inter-hunk-context=<n>`, and the `ignore` bit `--ignore-blank-lines` and
//!   `-I<regex>` set on an all-blank or all-matching change. A pair those flags
//!   reduce to no `+`/`-` record has no stat row either, as `builtin_diffstat()`
//!   drops it (diff.c:4256-4273).
//! * `--anchored=<text>` (diff.c:5544-5555): patience with anchor lines, matched
//!   against the outer records — patch lines — and dropped by a later
//!   `--patience` (diff.c:5838-5857).
//! * The pickaxe filters `-S` (literal, or a regex count under
//!   `--pickaxe-regex`), `-G` and `--find-object`, through the same
//!   `pickaxe_match()` test `git diff` runs: `diffcore_pickaxe()` can drop the
//!   one filepair, and `diff_flush()` then writes nothing in any format. The
//!   two filespecs carry the null id, so `--find-object` keeps the pair only
//!   when it names that id. All five pickaxe options contribute their
//!   `pickaxe_opts` bit, for the three refusals listed above.
//! * `--diff-filter=<letters>` (diff.c:5470-5500), applied last in
//!   `diffcore_std()` (diff.c:7526) to the one pair, a plain `M`; an unknown
//!   letter is the 129 parse-time error.
//! * The two `die()`s `diffcore_std()` can raise from inside `patch_diff()`
//!   (diff.c:7517-7520), so on the first matched pair whose body is rendered and
//!   with every pair header before it already written: a `-G` / `--pickaxe-regex
//!   -S` needle that does not compile (`regcomp_or_die()`,
//!   diffcore-pickaxe.c:219-228, worded through [`super::diff_pickaxe::compile_regex`]),
//!   then an `-O<orderfile>` that cannot be read (`prepare_order()`), which is only
//!   opened while the pickaxe left the pair queued (diffcore-order.c:118-119). A
//!   readable order file cannot reorder a one-pair queue, so it changes nothing.
//! * `--abbrev` / `--no-abbrev` / `--abbrev=<n>`: the abbreviation length of the
//!   ids in every pair header, ported from `find_unique_abbrev()` and
//!   `parse_opt_abbrev_cb()` (bare `--abbrev` is 7, `--no-abbrev` / `--abbrev=0`
//!   the full id, `--abbrev=<n>` clamps `<n>` to `[4, 40]`, and a non-numeric
//!   `<n>` is the 129 `error: option 'abbrev' expects a numerical value`).
//! * Every `--diff-merges` spelling (`--diff-merges=<fmt>`, `--remerge-diff`,
//!   `--no-diff-merges`, and the `--no-remerge-diff` the inner log refuses)
//!   sets `include_merges` (builtin/range-diff.c:93-97). Such a run reads both
//!   ranges the way `read_patches()` does: from a `git log` child, its output
//!   folded into patches (see [`read_patches_log`]), so a merge is rendered in
//!   whatever form its style gives it.
//! * The diff options that upstream forwards but that touch only patch bytes
//!   this port already discards, or that address machinery the diff-of-diffs
//!   does not have, so accepting them changes nothing. Each was verified
//!   byte-identical to the flagless run on a both-sides-non-empty range against
//!   git 2.55.0, and each is accepted silently rather than deferred:
//!   * `--full-index` (the abbreviated/full `index` line is dropped) and
//!     `--binary` (text files gain no binary hunk; the `Binary files … differ`
//!     label is unchanged).
//!   * `--textconv` / `--no-textconv`: `get_textconv()` (diff.c:3762) asks
//!     `diff_filespec_load_driver()`, which returns immediately because a driver
//!     is already set (diff.c:2312-2313) — the hardcoded `section_headers`
//!     (range-diff.c:486), whose NULL `.textconv` makes
//!     `userdiff_get_textconv()` give up (userdiff.c:551-552).
//!   * `--src-prefix=` / `--dst-prefix=` / `--no-prefix` / `--default-prefix`:
//!     the prefixes only reach the `diff --git`, `---` and `+++` lines, which
//!     `suppress_diff_headers` drops (range-diff.c:523).
//!   * `--line-prefix=`: overwritten by the four-space `output_prefix_data`
//!     (range-diff.c:527-529) after the user's `diff_options` is memcpy'd in.
//!   * `--exit-code` / `--no-exit-code`: `cmd_range_diff()` returns
//!     `show_range_diff()`'s value (builtin/range-diff.c:189-196) and never
//!     calls `diff_result_code()`, so the status stays 0.
//!   * `--relative` / `--no-relative`, `--ignore-submodules[=<when>]`,
//!     `--submodule[=<fmt>]`, `--ita-invisible-in-index`,
//!     `--ita-visible-in-index` and `--max-depth=<n>`: there is no tree walk, no
//!     submodule and no index here — the two filespecs are the `is_stdin`
//!     buffers `get_filespec()` builds (range-diff.c:477-489).
//!   * `-M` / `--find-renames`, `-C` / `--find-copies`, `--find-copies-harder`,
//!     `--no-renames`, `--[no-]rename-empty` and `-l<n>`: the one pair is a
//!     modification, and `diffcore_rename()` pairs deletions with creations.
//!     Their scores and limit are still validated at parse time.
//!   * `-B` / `--break-rewrites[=<n>[/<m>]]`: `diffcore_break()` only splits a pair
//!     whose two paths match (diffcore-break.c:188-191), and these are `a`
//!     and `b`. Its `<n>/<m>` is still validated at parse time.
//!   * `-D` / `--irreversible-delete`, `-R`, `-a` / `--text`
//!     and `--rotate-to` / `--skip-to`: `-R` swaps sides only in
//!     `diff_change()` / `diff_addremove()`, which `diff_queue()` bypasses, a
//!     patch text holds no NUL for the binary test, and rotation is non-strict.
//! * `--[no-]ext-diff` (`flags.allow_external`): with it up, `run_diff_cmd()`
//!   hands the pair to `diff.external` / `GIT_EXTERNAL_DIFF`, or to path `a`'s
//!   `diff.<driver>.command`, through [`diff_pairs::run_external_diff`] — the
//!   driver's stdout, unindented, replaces the patch body of every matched pair,
//!   `=` pairs included, while the stat formats are still computed here. Neither
//!   side has an object id, so the program reads the worktree's `a` and `b`
//!   when they exist and `/dev/null` otherwise (diff.c:4698-4750).
//! * `--word-diff[=plain|color]`, `--color-words[=<re>]`, `--word-diff-regex`,
//!   `--[no-]color-moved[=<mode>]` and `--[no-]color-moved-ws`, over the
//!   `diff.colorMoved` / `diff.colorMovedWS` / `diff.wordRegex` defaults
//!   `git_diff_ui_config()` supplies. The outer patch then goes through the
//!   symbol pass `git diff` uses ([`diff_color::colorize_patch_ex`]) with
//!   range-diff's `suppress_hunk_header_line_count` and
//!   `dual_color_diffed_diffs` set, and the indent in front of every line.
//! * The output formats `diff_flush()` writes for the one filepair
//!   `patch_diff()` queues, rendered by [`flush_pair`] in `diff_flush()`'s own
//!   order: `--raw`, `--name-only`, `--name-status` and `--check` first, then
//!   `--stat` / `--numstat` / `--shortstat`, then the patch — with the
//!   `separator` between the groups that `DIFF_FORMAT_PATCH` turns into one
//!   four-space line. `--patch-with-raw` and `--patch-with-stat` are the two
//!   spellings that set a group *and* the patch, so they are the two that show
//!   it. The filepair is fixed at paths `a`/`b`, mode `0100644`, both valid with
//!   the null id (range-diff.c:477-489), which is what makes `--raw`'s two id
//!   columns a run of zeroes, `--name-only` print `b` and `--name-status` print
//!   `M	a`. `-z` turns their tab and line ends, the renamed `--numstat` row
//!   and the separator before the patch into NUL (diff.c:1436-1440, 6471-6501).
//! * Rename and copy detection inside the patches. The inner `git log` runs with
//!   no `-M` of its own (range-diff.c:44-59), so it detects with whatever
//!   `diff.renames` says — on, at the default 50% similarity, unless the config
//!   turns it off or asks for copies — and at `diff.renameLimit`. This port runs
//!   the same [`super::diffcore_rename`] `git diff` and `git log` use, over the
//!   already pathspec-limited tree diff, so a rename gets upstream's
//!   ` ## <old> => <new> ##` section header (a copy keeps the bare destination,
//!   because `read_patches()` tests `patch.is_rename`, which `gitdiff_copysrc()`
//!   never sets), the destination path in its `@@ <path>:` hunk headers and in
//!   both `Binary files … differ` labels, and the queue position of the
//!   destination with the source's deletion collapsed away
//!   (diffcore-rename.c:1634-1691). Exceeding the rename limit reproduces
//!   upstream's two `warning:` lines on stderr, once per commit that hit it, in
//!   the order the two ranges are read in.
//! * The failure paths, with upstream's exit status: a bad argument shape exits
//!   129, a two-range operand that names nothing exits 128 (`bad revision`, the
//!   fatal `is_range_diff_range()` raises), `--left-only` together with
//!   `--right-only` exits 255, and a range naming an unknown revision exits 255.
//!   Ahead of all of those come the four `diff_setup_done()` refusals, raised
//!   before any revision is resolved and in this order (diff.c:5259-5273,
//!   5364-5365), each exit 128:
//!   1. two or more of `--name-only` / `--name-status` / `--check` / `-s`;
//!   2. two or more of `-G` / `-S` / `--find-object`;
//!   3. `-G` together with `--pickaxe-regex`;
//!   4. `--pickaxe-all` together with `--find-object`;
//!   5. `--follow` in any form — range-diff routes a `-- <path>` to `log_arg`
//!      rather than to `diffopt.pathspec` (builtin/range-diff.c:128/148/179), so
//!      that pathspec is always empty and `diff_check_follow_pathspec()` always
//!      takes its `--follow requires exactly one pathspec` die.
//!
//! ### Option handling — nothing is silently ignored
//!
//! Upstream forwards most of the `git diff` option set to the inner patch
//! rendering. This port implements only the options listed above; every other
//! option is *deferred*, meaning it is recorded and never applied:
//!
//! * A deferred option configures the *outer* diff — the diff-of-diffs — and
//!   nothing else. `add_diff_options()` binds the whole `git diff` table to
//!   `diffopt` (builtin/range-diff.c:83), and only `--notes`, `--diff-merges`
//!   and `--remerge-diff` are `OPT_PASSTHRU_ARGV` entries that reach the inner
//!   `git log` (builtin/range-diff.c:56-66). The matching is out of reach too:
//!   `diffsize()` builds its own zeroed `xpparam_t` (range-diff.c:307).
//! * That outer diff runs in exactly one place — `patch_diff()`, which
//!   `output()` calls only for a *matched* pair and only when the format is not
//!   `DIFF_FORMAT_NO_OUTPUT` (range-diff.c:567-573). So when no pair matched, or
//!   `-s`/`--quiet` suppressed the bodies, no byte of the page can depend on a
//!   deferred option and the page is emitted (exit 0) exactly as upstream emits
//!   it — which covers the common `<old>...<new>` ancestor case, where one range
//!   is empty, and every disjoint pair of ranges besides. Otherwise, if a body
//!   would be produced, the run stops with a terse `unsupported flag` message on
//!   stderr rather than emitting a diff-of-diffs that ignored the option.
//! * A pair that matched *byte-identically* — the `=` pair, decided by
//!   `strcmp(a_util->patch, b_util->patch)` (range-diff.c:429) — is a third
//!   empty body, and the one that is easy to miss: `patch_diff()` does run, but
//!   the filepair it queues has nothing to report, so `diff_flush()` writes
//!   nothing under `-p`, `--stat`, `--numstat`, `--shortstat`,
//!   `--compact-summary`, `--dirstat`, `--summary` or `--check` — the last three
//!   groups all open with `diff_unmodified_pair()`, which is what
//!   [`flush_pair`]'s `unmodified` arm reproduces — and the deferred option that
//!   asked for one of them is again unobservable. The
//!   exceptions are `--raw`, `--name-only` and `--name-status`, whose loop is
//!   gated on `check_pair_status()` alone and lists the pair whatever its
//!   content — `diff_unmodified_pair()` compares the two filespec *paths*, which
//!   `get_filespec()` always names `a` and `b` — and the stat group *together
//!   with* `-p`, where the empty stat still bumps `separator` and
//!   `DIFF_FORMAT_PATCH` turns that into one four-space line (diff.c:7197-7258).
//!   Those still stop.
//! * If the run instead ends earlier — a usage error, or a range that names an
//!   unknown revision — the deferred option never becomes observable, because
//!   upstream's behaviour on those two paths does not depend on it. That was
//!   checked against git 2.55 by running every flag this subcommand's parity
//!   grammar can emit with no range argument: all 84 produce the same
//!   `fatal: need two commit ranges` and the same exit status 129.
//! * The exception is an option upstream *validates while parsing*, before any
//!   revision is resolved: `--creation-factor` (`OPTION_INTEGER`),
//!   `--inter-hunk-context` and `--max-memory` (both k/m/g magnitudes via
//!   [`git_parse_unsigned`]), and `--find-object`, whose value
//!   `diff_opt_find_object()` resolves against the repository before it records
//!   anything (diff.c:5531). A malformed value for any of them is the 129
//!   `error:` upstream reports at parse time, not a deferred `unsupported
//!   flag`. A `--find-object` value upstream accepts is deferred like the rest,
//!   because honouring it would change the rendered patch text.
//!
//! An option this port does not recognise at all is deferred too, rather than
//! rejected: upstream accepts the whole `git diff` option list here, and
//! guessing at that list would turn an accepted option into a bogus usage
//! error. The one place the spelling still matters is arity — the long and
//! short options that take their value as a separate argv element are listed in
//! [`LONG_TAKES_VALUE`] and [`SHORT_TAKES_VALUE`] so the value is consumed and
//! not mistaken for a revision.
//!
//! ### Not covered — these stop rather than emit output that would diverge
//!
//! * `--compact-summary`. `--stat`, `--stat=<w>[,<n>[,<c>]]` and the
//!   `--stat-*` spellings are rendered: what they set reaches
//!   [`diffstat::show_stats`], and what they leave is the zeroes
//!   `repo_diff_setup()` gives it — `builtin/range-diff.c` never calls
//!   `init_diffstat_widths()`, so there is no `$COLUMNS` and no
//!   `diff.stat*Width`.
//! * A magic (`:(glob)`, `:!exclude`, …) or wildcard pathspec, and every other
//!   `git diff` option upstream forwards to the inner patches.
//! * `-h`: upstream's usage text concatenates the entire `git diff` option list,
//!   which is not ported.
//!
//! ### Known deviations, stated rather than hidden
//!
//! * Upstream orders each range with `--date-order`, i.e. commit-date order
//!   constrained by topology. This port implements the topological constraint
//!   exactly (Kahn's algorithm over in-range child counts, newest commit date
//!   first), and a commit-date tie falls back to the position the traversal
//!   reached the commit at — the stand-in for `prio_queue`'s insertion counter,
//!   which is what breaks the tie in `sort_in_topological_order()`. That
//!   traversal is asked for commit-date order so it mirrors the `revs->commits`
//!   list `prepare_revision_walk()` hands that function, rather than gitoxide's
//!   default breadth-first. What is *not* established is that gitoxide's own
//!   ordering of two commits sharing a second matches git's insertion order, so
//!   a merge-heavy range with tied commit dates may still order the tied
//!   commits differently. No such case has been produced: 100 randomly
//!   generated merge histories whose commit dates were drawn from three values
//!   (so ties are the norm) all matched git 2.55.0 exactly, both before and
//!   after the traversal order was changed.
//! * A usage error prints `fatal: <reason>` and the three-line synopsis on
//!   stderr and exits 129 like upstream, but without the ~90-line option list
//!   upstream prints after the synopsis. Stdout is empty either way.
//! * An unrecognised option reaches the usage error as "need two commit ranges"
//!   rather than upstream's "unknown option", because unrecognised options are
//!   deferred (see above). The exit status, 129, is the same.
//! * Past `--end-of-options` an operand may start with `-` (a branch named
//!   `-x`). The inner `git log` reads such a range or forwarded operand as an
//!   option: one it leaves over is reproduced (`fatal: unrecognized argument`,
//!   then `could not parse log`, 255), while one it claims — `-p`, `--stat`, a
//!   `git log` option — stops the run as an unsupported flag instead of drawing
//!   output the claimed option would have changed.
//! * `is_range_diff_range()` counts the *objects* `setup_revisions()` left
//!   pending and demands at least one positive and one negative. When both ends
//!   of `<a>..<b>` name the same commit, upstream sees one object carrying
//!   `UNINTERESTING`, counts zero positives, and rejects the operand — so
//!   `range-diff <tag>..<branch> …` with the tag *on* the branch tip is
//!   upstream's `need two commit ranges` (129) while this port accepts it and
//!   prints a page. Confirmed against git 2.55.0.
//! * `diff.algorithm` in config is not read: upstream's
//!   `repo_config(git_diff_ui_config)` (builtin/range-diff.c:79) makes it the
//!   default the command line then overrides, while this port always starts from
//!   Myers. Only a repository that sets that key is affected.

use anyhow::{anyhow, bail, Result};
use std::collections::{BinaryHeap, HashMap};
use std::io::Write;
use std::process::ExitCode;

use gix::bstr::{BStr, BString};
use gix::diff::blob::unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader};
use gix::diff::blob::{diff_with_slider_heuristics, Algorithm, Diff, InternedInput, UnifiedDiff};
use gix::hash::ObjectId;
use gix::object::tree::diff::ChangeDetached;
use gix::prelude::ObjectIdExt;

use super::{diff, diff_color, diff_files, diff_pairs, diffstat, Arg, LongOpt};
use crate::objname;

/// `RANGE_DIFF_CREATION_FACTOR_DEFAULT`.
const CREATION_FACTOR_DEFAULT: i64 = 60;
/// `COST_MAX` from `linear-assignment.h`, the cost cap that prevents overflow.
const COST_MAX: i64 = 1 << 16;
/// `sizeof(struct func_line.buf)` — the hard cap on a hunk header's section name.
const FUNC_BUF_SIZE: usize = 80;
/// `FIRST_FEW_BYTES` — how far `buffer_is_binary()` looks for a NUL byte.
const FIRST_FEW_BYTES: usize = 8000;
/// The four-space `output_prefix` upstream installs for the diff-of-diffs.
const INDENT: &[u8] = b"    ";
/// `RANGE_DIFF_MAX_MEMORY_DEFAULT` — the cost matrix budget `--max-memory`
/// overrides, which `git range-diff -h` documents as "default 4G".
const MAX_MEMORY_DEFAULT: u64 = 4 * 1024 * 1024 * 1024;
/// `sizeof(int)`, the element size `get_correspondences()` multiplies the `n*n`
/// cost matrix by (range-diff.c:334).
const COST_ELEMENT_SIZE: u64 = 4;
/// Indices into [`Opts::indicators`], upstream's `OUTPUT_INDICATOR_*`.
const IND_NEW: usize = 0;
const IND_OLD: usize = 1;
const IND_CONTEXT: usize = 2;

/// The `diff_setup_done()` pickaxe bits (`diff.h`), each set by the option that
/// names it and never cleared. Upstream reports three separate `cannot be used
/// together` fatals over them (diff.c:5263-5273), all before any revision is
/// resolved.
const PICKAXE_ALL: u32 = 1;
const PICKAXE_REGEX: u32 = 1 << 1;
const PICKAXE_KIND_S: u32 = 1 << 2;
const PICKAXE_KIND_G: u32 = 1 << 3;
const PICKAXE_KIND_OBJFIND: u32 = 1 << 4;
/// `DIFF_PICKAXE_KINDS_MASK`: two or more of `-G`, `-S`, `--find-object`.
const PICKAXE_KINDS_MASK: u32 = PICKAXE_KIND_S | PICKAXE_KIND_G | PICKAXE_KIND_OBJFIND;
/// `DIFF_PICKAXE_KINDS_G_REGEX_MASK`: `-G` together with `--pickaxe-regex`.
const PICKAXE_G_REGEX_MASK: u32 = PICKAXE_KIND_G | PICKAXE_REGEX;
/// `DIFF_PICKAXE_KINDS_ALL_OBJFIND_MASK`: `--pickaxe-all` with `--find-object`.
const PICKAXE_ALL_OBJFIND_MASK: u32 = PICKAXE_ALL | PICKAXE_KIND_OBJFIND;

/// The `diff.h` `DIFF_FORMAT_*` bits, tracked because `diff_flush()` decides
/// from them whether the diff-of-diffs body is written at all and, for the
/// formats this port does not render, whether a deferred option is observable.
///
/// The first four are the group `diff_setup_done()` forbids combining
/// (diff.c:5259): two or more of `--name-only`, `--name-status`, `--check` and
/// `-s` is the fatal `cannot be used together` (exit 128) raised before any
/// revision is resolved. `-s`/`--no-patch` *assigns* `DIFF_FORMAT_NO_OUTPUT`,
/// clearing the earlier bits, so `--name-only -s` is one bit but `-s
/// --name-only` is two.
const FMT_NAME: u32 = 1 << 0;
const FMT_NAME_STATUS: u32 = 1 << 1;
const FMT_CHECKDIFF: u32 = 1 << 2;
const FMT_NO_OUTPUT: u32 = 1 << 3;
const FMT_RAW: u32 = 1 << 4;
const FMT_NUMSTAT: u32 = 1 << 5;
const FMT_DIFFSTAT: u32 = 1 << 6;
const FMT_SHORTSTAT: u32 = 1 << 7;
const FMT_DIRSTAT: u32 = 1 << 8;
const FMT_SUMMARY: u32 = 1 << 9;
const FMT_PATCH: u32 = 1 << 10;

/// `HAS_MULTI_BITS`'s operand in `diff_setup_done()` (diff.c:5259) — and, one
/// line later, the test that clears [`FMT_CLEARED_BY_EXCLUSIVE`].
const FMT_EXCLUSIVE: u32 = FMT_NAME | FMT_NAME_STATUS | FMT_CHECKDIFF | FMT_NO_OUTPUT;

/// The bits any of [`FMT_EXCLUSIVE`] wipes out (diff.c:5261-5262), which is why
/// `--check` prints no patch even next to an explicit `-p`.
const FMT_CLEARED_BY_EXCLUSIVE: u32 =
    FMT_RAW | FMT_NUMSTAT | FMT_DIFFSTAT | FMT_SHORTSTAT | FMT_DIRSTAT | FMT_SUMMARY | FMT_PATCH;

/// The three formats `diff_flush()` computes from one `diffstat_t` and closes
/// with a single `separator++` (diff.c:7197-7223) — the reason `-p --stat` puts
/// a blank line between the stat and the patch even when the stat is empty.
const FMT_STAT_GROUP: u32 = FMT_NUMSTAT | FMT_DIFFSTAT | FMT_SHORTSTAT;

/// The `output_format` bits `name` sets, and whether it leaves
/// `flags.dirstat_by_line` on — `None` for an option that is not an output
/// format at all.
///
/// Every entry that is not one of `--name-only`, `--name-status` or `--check`
/// also *unsets* `DIFF_FORMAT_NO_OUTPUT`, so meeting it revives the output an
/// earlier `-s` suppressed: that is the unset mask on `add_diff_options()`'s
/// `OPT_BITOP` entries (diff.c:6043-6099) and the explicit clear in the four
/// callbacks that set a bit by hand — `diff_opt_stat()` (diff.c:5445),
/// `parse_dirstat_opt()` (diff.c:5465), `enable_patch_output()` (diff.c:5502,
/// 5564, 5961) and `diff_opt_compact_summary()` (diff.c:5667). The three
/// exceptions are `OPT_BIT_F` entries with no unset mask, which is why `-s
/// --name-only` is still the `cannot be used together` fatal while `-s --patch
/// --name-only` is not.
///
/// Only positive spellings are listed. A `--no-<format>` reaches its callback's
/// `unset` branch, which leaves `output_format` alone.
fn format_bits(name: &str, inline: Option<&str>) -> Option<(u32, bool)> {
    // `parse_dirstat_opt()` walks the comma-separated parameters in order, so
    // the last of `lines`/`files` wins. The synonyms only prepend a parameter —
    // `--dirstat-by-file` a `files` and `--cumulative` a `cumulative` — and
    // neither can outrank a `lines` that follows it, so both start from off.
    let dirstat_by_line = || {
        let mut by_line = false;
        for param in inline.unwrap_or_default().split(',') {
            match param {
                "lines" => by_line = true,
                "files" => by_line = false,
                _ => {}
            }
        }
        by_line
    };
    if name.starts_with("-U") {
        return Some((FMT_PATCH, false));
    }
    let bits = match name {
        "-p" | "-u" | "--patch" | "--unified" | "--binary" => FMT_PATCH,
        "--raw" => FMT_RAW,
        "--patch-with-raw" => FMT_PATCH | FMT_RAW,
        "--patch-with-stat" => FMT_PATCH | FMT_DIFFSTAT,
        "--numstat" => FMT_NUMSTAT,
        "--shortstat" => FMT_SHORTSTAT,
        "--stat" | "--stat-width" | "--stat-name-width" | "--stat-graph-width"
        | "--stat-count" | "--compact-summary" => FMT_DIFFSTAT,
        "--summary" => FMT_SUMMARY,
        "-X" | "--dirstat" | "--cumulative" | "--dirstat-by-file" => {
            return Some((FMT_DIRSTAT, dirstat_by_line()))
        }
        "--name-only" => FMT_NAME,
        "--name-status" => FMT_NAME_STATUS,
        "--check" => FMT_CHECKDIFF,
        _ => return None,
    };
    Some((bits, false))
}

/// Whether `diff_flush()` writes a byte for range-diff's one filepair under
/// `output_format`, leaving out [`FMT_PATCH`], which this port renders itself.
///
/// The filepair is always the same shape — `get_filespec()` builds two `is_stdin`
/// buffers named `a` and `b`, both mode `0100644`, both present (range-diff.c:
/// 477-489) — which fixes three of the answers regardless of content:
///
/// * `--raw`, `--name-only` and `--name-status` always list it. Their loop is
///   gated on `check_pair_status()` alone, and `diff_unmodified_pair()` compares
///   the two filespec *paths*, so the pair counts as modified even when the two
///   texts are identical.
/// * `--summary` never writes: `is_summary_empty()` is true for a pair with no
///   creation, deletion, rename, copy or mode change, and this pair can have
///   none of them. It does not reach the `separator++` either.
/// * `--dirstat` never writes: both paths sit at the root, and `show_dirstat()`
///   reports directories. `--dirstat=lines` is the exception to the exception —
///   it rides inside the stat group's block (diff.c:7197-7223) and so bumps
///   `separator`, which `FMT_PATCH` turns into one four-space line.
///
/// The stat group writes only when the diff is non-empty, but bumps `separator`
/// either way. `--check` is the one format whose output cannot be predicted from
/// the pair's shape — it writes when an added line carries a whitespace error —
/// so it counts as writing.
fn format_writes(output_format: u32, dirstat_by_line: bool, diff_is_empty: bool) -> bool {
    if output_format & (FMT_RAW | FMT_NAME | FMT_NAME_STATUS | FMT_CHECKDIFF) != 0 {
        return true;
    }
    let bumps_separator =
        output_format & FMT_STAT_GROUP != 0 || (output_format & FMT_DIRSTAT != 0 && dirstat_by_line);
    (output_format & FMT_STAT_GROUP != 0 && !diff_is_empty)
        || (bumps_separator && output_format & FMT_PATCH != 0)
}

/// The terse rejection for a flag `git range-diff` accepts and this port has not
/// implemented.
///
/// It deliberately carries no inventory of what *is* ported: that list is an
/// implementation detail of this module, it goes stale the moment a flag lands,
/// and stock git never prints anything like it. A flag stock git itself does not
/// know takes the [`unknown_option`] path instead, which is parse-options' own
/// refusal.
fn unsupported_flag(flag: &str) -> String {
    format!("unsupported flag {flag:?}")
}

/// One commit rendered into its canonical patch text: upstream's
/// `struct patch_util` fused with the `string_list` item holding the text.
struct Patch {
    /// The commit, upstream's `util->oid`.
    id: ObjectId,
    /// Position within its range, upstream's `util->i`.
    index: usize,
    /// `find_unique_abbrev()` of the commit id, for the pair header.
    abbrev: String,
    /// One-line subject (`CMIT_FMT_ONELINE`), for the pair header.
    subject: Vec<u8>,
    /// The full patch: metadata, message, and every file section.
    text: Vec<u8>,
    /// Offset of the first ` ## <path> ##` section. Left at 0 for a commit with
    /// no diff, exactly as upstream leaves `diff_offset` zeroed there, so that
    /// `diff()` then covers the whole patch.
    diff_offset: usize,
    /// Number of diff lines, upstream's `diffsize`, used for the creation cost.
    diffsize: i64,
    /// Index of the corresponding patch in the other range, or -1.
    matching: i64,
    /// Whether this left-hand patch has already been printed.
    shown: bool,
}

impl Patch {
    /// Upstream's `util->diff`: the patch text from the first file section on.
    fn diff(&self) -> &[u8] {
        &self.text[self.diff_offset..]
    }
}

/// `usage_with_options()` over `builtin_range_diff_usage` and range-diff's
/// option table — which is most of diff's, since `OPT_DIFF_OPTIONS` splices the
/// whole diff UI in. Reproduced in full: `-h` puts this on the user's stdout, so
/// the three synopsis lines the port used to print were visibly short.
const USAGE: &str = r#"usage: git range-diff [<options>] <old-base>..<old-tip> <new-base>..<new-tip>
   or: git range-diff [<options>] <old-tip>...<new-tip>
   or: git range-diff [<options>] <base> <old-tip> <new-tip>

    --[no-]creation-factor <n>
                          percentage by which creation is weighted
    --no-dual-color       use simple diff colors
    --dual-color          opposite of --no-dual-color
    --[no-]notes[=<notes>]
                          passed to 'git log'
    --[no-]diff-merges <style>
                          passed to 'git log'
    --[no-]max-memory <size>
                          maximum memory for cost matrix (default 4G)
    --[no-]remerge-diff   passed to 'git log'
    --[no-]left-only      only emit output related to the first range
    --[no-]right-only     only emit output related to the second range

Diff output format options
    -p, --patch           generate patch
    -s, --no-patch        suppress diff output
    -u                    generate patch
    -U, --unified[=<n>]   generate diffs with <n> lines context
    -W, --[no-]function-context
                          generate diffs with <n> lines context
    --raw                 generate the diff in raw format
    --patch-with-raw      synonym for '-p --raw'
    --patch-with-stat     synonym for '-p --stat'
    --numstat             machine friendly --stat
    --shortstat           output only the last line of --stat
    -X, --dirstat[=<param1>,<param2>...]
                          output the distribution of relative amount of changes for each sub-directory
    --cumulative          synonym for --dirstat=cumulative
    --dirstat-by-file[=<param1>,<param2>...]
                          synonym for --dirstat=files,<param1>,<param2>...
    --check               warn if changes introduce conflict markers or whitespace errors
    --summary             condensed summary such as creations, renames and mode changes
    --name-only           show only names of changed files
    --name-status         show only names and status of changed files
    --stat[=<width>[,<name-width>[,<count>]]]
                          generate diffstat
    --stat-width <width>  generate diffstat with a given width
    --stat-name-width <width>
                          generate diffstat with a given name width
    --stat-graph-width <width>
                          generate diffstat with a given graph width
    --stat-count <count>  generate diffstat with limited lines
    --[no-]compact-summary
                          generate compact summary in diffstat
    --binary              output a binary diff that can be applied
    --[no-]full-index     show full pre- and post-image object names on the "index" lines
    --[no-]color[=<when>] show colored diff
    --ws-error-highlight <kind>
                          highlight whitespace errors in the 'context', 'old' or 'new' lines in the diff
    -z                    do not munge pathnames and use NULs as output field terminators in --raw or --numstat
    --[no-]abbrev[=<n>]   use <n> digits to display object names
    --src-prefix <prefix> show the given source prefix instead of "a/"
    --dst-prefix <prefix> show the given destination prefix instead of "b/"
    --line-prefix <prefix>
                          prepend an additional prefix to every line of output
    --no-prefix           do not show any source or destination prefix
    --default-prefix      use default prefixes a/ and b/
    --inter-hunk-context <n>
                          show context between diff hunks up to the specified number of lines
    --output-indicator-new <char>
                          specify the character to indicate a new line instead of '+'
    --output-indicator-old <char>
                          specify the character to indicate an old line instead of '-'
    --output-indicator-context <char>
                          specify the character to indicate a context instead of ' '

Diff rename options
    -B, --break-rewrites[=<n>[/<m>]]
                          break complete rewrite changes into pairs of delete and create
    -M, --find-renames[=<n>]
                          detect renames
    -D, --irreversible-delete
                          omit the preimage for deletes
    -C, --find-copies[=<n>]
                          detect copies
    --[no-]find-copies-harder
                          use unmodified files as source to find copies
    --no-renames          disable rename detection
    --[no-]rename-empty   use empty blobs as rename source
    --[no-]follow         continue listing the history of a file beyond renames
    -l <n>                limit to cheap rename/copy detection if the number of rename/copy targets exceeds this value

Diff algorithm options
    --minimal             produce the smallest possible diff
    -w, --ignore-all-space
                          ignore whitespace when comparing lines
    -b, --ignore-space-change
                          ignore changes in amount of whitespace
    --ignore-space-at-eol ignore changes in whitespace at EOL
    --ignore-cr-at-eol    ignore carrier-return at the end of line
    --ignore-blank-lines  ignore changes whose lines are all blank
    -I, --[no-]ignore-matching-lines <regex>
                          ignore changes whose all lines match <regex>
    --[no-]indent-heuristic
                          heuristic to shift diff hunk boundaries for easy reading
    --patience            generate diff using the "patience diff" algorithm
    --histogram           generate diff using the "histogram diff" algorithm
    --diff-algorithm <algorithm>
                          choose a diff algorithm
    --anchored <text>     generate diff using the "anchored diff" algorithm
    --word-diff[=<mode>]  show word diff, using <mode> to delimit changed words
    --word-diff-regex <regex>
                          use <regex> to decide what a word is
    --color-words[=<regex>]
                          equivalent to --word-diff=color --word-diff-regex=<regex>
    --[no-]color-moved[=<mode>]
                          moved lines of code are colored differently
    --[no-]color-moved-ws <mode>
                          how white spaces are ignored in --color-moved

Other diff options
    --[no-]relative[=<prefix>]
                          when run from subdir, exclude changes outside and show relative paths
    -a, --[no-]text       treat all files as text
    -R                    swap two inputs, reverse the diff
    --[no-]exit-code      exit with 1 if there were differences, 0 otherwise
    --[no-]quiet          disable all output of the program
    --[no-]ext-diff       allow an external diff helper to be executed
    --[no-]textconv       run external text conversion filters when comparing binary files
    --ignore-submodules[=<when>]
                          ignore changes to submodules in the diff generation
    --submodule[=<format>]
                          specify how differences in submodules are shown
    --ita-invisible-in-index
                          hide 'git add -N' entries from the index
    --ita-visible-in-index
                          treat 'git add -N' entries as real in the index
    -S <string>           look for differences that change the number of occurrences of the specified string
    -G <regex>            look for differences that change the number of occurrences of the specified regex
    --pickaxe-all         show all changes in the changeset with -S or -G
    --pickaxe-regex       treat <string> in -S as extended POSIX regular expression
    -O <file>             control the order in which files appear in the output
    --rotate-to <path>    show the change in the specified path first
    --skip-to <path>      skip the output to the specified path
    --find-object <object-id>
                          look for differences that change the number of occurrences of the specified object
    --diff-filter [(A|C|D|M|R|T|U|X|B)...[*]]
                          select files by diff type
    --max-depth <depth>   maximum tree depth to recurse
    --output <file>       output to a specific file

"#;

/// Long options of `git range-diff -h` whose value is a separate argv element
/// when the option is spelled without `=`. Consuming it keeps a value like the
/// `myers` of `--diff-algorithm myers` from being classified as a revision.
const LONG_TAKES_VALUE: &[&str] = &[
    "--anchored",
    "--color-moved-ws",
    "--creation-factor",
    "--diff-algorithm",
    "--diff-merges",
    "--dst-prefix",
    "--find-object",
    "--ignore-matching-lines",
    "--inter-hunk-context",
    "--line-prefix",
    "--max-depth",
    "--max-memory",
    "--output",
    "--output-indicator-context",
    "--output-indicator-new",
    "--output-indicator-old",
    "--rotate-to",
    "--skip-to",
    "--src-prefix",
    "--stat-count",
    "--stat-graph-width",
    "--stat-name-width",
    "--stat-width",
    "--word-diff-regex",
    "--ws-error-highlight",
];

/// Every long option `git range-diff` accepts, in `struct option` order: its own
/// `range_diff_options[]` (builtin/range-diff.c:50) followed by everything
/// `add_diff_options()` appends (diff.c:6041), since that call is
/// `parse_options_concat(range_diff_options, parseopts)` — verb table first.
///
/// `parse_options()` resolves an argument against this table before any revision is
/// looked at, so a name no entry claims is `error: unknown option` and 129 no matter
/// what the rest of the command line says — which is why an unrecognised option
/// cannot be deferred like an unimplemented one. Order is load-bearing twice over:
/// it decides which two spellings an `ambiguous option:` sentence names, and
/// `--no-patch` / `--no-prefix` / `--no-renames` are entries spelled with their own
/// `no-`, which parse-options reads as the *unset* sense of the stem.
pub(super) const LONG_OPTS: &[LongOpt] = &[
    LongOpt { name: "creation-factor",             neg: true,  arg: Arg::Required },
    LongOpt { name: "no-dual-color",               neg: true,  arg: Arg::None },
    LongOpt { name: "notes",                       neg: true,  arg: Arg::Optional },
    LongOpt { name: "diff-merges",                 neg: true,  arg: Arg::Required },
    LongOpt { name: "max-memory",                  neg: true,  arg: Arg::Required },
    LongOpt { name: "remerge-diff",                neg: true,  arg: Arg::None },
    LongOpt { name: "left-only",                   neg: true,  arg: Arg::None },
    LongOpt { name: "right-only",                  neg: true,  arg: Arg::None },
    LongOpt { name: "patch",                       neg: false, arg: Arg::None },
    LongOpt { name: "no-patch",                    neg: true,  arg: Arg::None },
    LongOpt { name: "unified",                     neg: false, arg: Arg::Optional },
    LongOpt { name: "function-context",            neg: true,  arg: Arg::None },
    LongOpt { name: "raw",                         neg: false, arg: Arg::None },
    LongOpt { name: "patch-with-raw",              neg: false, arg: Arg::None },
    LongOpt { name: "patch-with-stat",             neg: false, arg: Arg::None },
    LongOpt { name: "numstat",                     neg: false, arg: Arg::None },
    LongOpt { name: "shortstat",                   neg: false, arg: Arg::None },
    LongOpt { name: "dirstat",                     neg: false, arg: Arg::Optional },
    LongOpt { name: "cumulative",                  neg: false, arg: Arg::None },
    LongOpt { name: "dirstat-by-file",             neg: false, arg: Arg::Optional },
    LongOpt { name: "check",                       neg: false, arg: Arg::None },
    LongOpt { name: "summary",                     neg: false, arg: Arg::None },
    LongOpt { name: "name-only",                   neg: false, arg: Arg::None },
    LongOpt { name: "name-status",                 neg: false, arg: Arg::None },
    LongOpt { name: "stat",                        neg: false, arg: Arg::Optional },
    LongOpt { name: "stat-width",                  neg: false, arg: Arg::Required },
    LongOpt { name: "stat-name-width",             neg: false, arg: Arg::Required },
    LongOpt { name: "stat-graph-width",            neg: false, arg: Arg::Required },
    LongOpt { name: "stat-count",                  neg: false, arg: Arg::Required },
    LongOpt { name: "compact-summary",             neg: true,  arg: Arg::None },
    LongOpt { name: "binary",                      neg: false, arg: Arg::None },
    LongOpt { name: "full-index",                  neg: true,  arg: Arg::None },
    LongOpt { name: "color",                       neg: true,  arg: Arg::Optional },
    LongOpt { name: "ws-error-highlight",          neg: false, arg: Arg::Required },
    LongOpt { name: "abbrev",                      neg: true,  arg: Arg::Optional },
    LongOpt { name: "src-prefix",                  neg: false, arg: Arg::Required },
    LongOpt { name: "dst-prefix",                  neg: false, arg: Arg::Required },
    LongOpt { name: "line-prefix",                 neg: false, arg: Arg::Required },
    LongOpt { name: "no-prefix",                   neg: false, arg: Arg::None },
    LongOpt { name: "default-prefix",              neg: false, arg: Arg::None },
    LongOpt { name: "inter-hunk-context",          neg: false, arg: Arg::Required },
    LongOpt { name: "output-indicator-new",        neg: false, arg: Arg::Required },
    LongOpt { name: "output-indicator-old",        neg: false, arg: Arg::Required },
    LongOpt { name: "output-indicator-context",    neg: false, arg: Arg::Required },
    LongOpt { name: "break-rewrites",              neg: false, arg: Arg::Optional },
    LongOpt { name: "find-renames",                neg: false, arg: Arg::Optional },
    LongOpt { name: "irreversible-delete",         neg: false, arg: Arg::None },
    LongOpt { name: "find-copies",                 neg: false, arg: Arg::Optional },
    LongOpt { name: "find-copies-harder",          neg: true,  arg: Arg::None },
    LongOpt { name: "no-renames",                  neg: false, arg: Arg::None },
    LongOpt { name: "rename-empty",                neg: true,  arg: Arg::None },
    LongOpt { name: "follow",                      neg: true,  arg: Arg::None },
    LongOpt { name: "minimal",                     neg: false, arg: Arg::None },
    LongOpt { name: "ignore-all-space",            neg: false, arg: Arg::None },
    LongOpt { name: "ignore-space-change",         neg: false, arg: Arg::None },
    LongOpt { name: "ignore-space-at-eol",         neg: false, arg: Arg::None },
    LongOpt { name: "ignore-cr-at-eol",            neg: false, arg: Arg::None },
    LongOpt { name: "ignore-blank-lines",          neg: false, arg: Arg::None },
    LongOpt { name: "ignore-matching-lines",       neg: true,  arg: Arg::Required },
    LongOpt { name: "indent-heuristic",            neg: true,  arg: Arg::None },
    LongOpt { name: "patience",                    neg: false, arg: Arg::None },
    LongOpt { name: "histogram",                   neg: false, arg: Arg::None },
    LongOpt { name: "diff-algorithm",              neg: false, arg: Arg::Required },
    LongOpt { name: "anchored",                    neg: false, arg: Arg::Required },
    LongOpt { name: "word-diff",                   neg: false, arg: Arg::Optional },
    LongOpt { name: "word-diff-regex",             neg: false, arg: Arg::Required },
    LongOpt { name: "color-words",                 neg: false, arg: Arg::Optional },
    LongOpt { name: "color-moved",                 neg: true,  arg: Arg::Optional },
    LongOpt { name: "color-moved-ws",              neg: true,  arg: Arg::Required },
    LongOpt { name: "relative",                    neg: true,  arg: Arg::Optional },
    LongOpt { name: "text",                        neg: true,  arg: Arg::None },
    LongOpt { name: "exit-code",                   neg: true,  arg: Arg::None },
    LongOpt { name: "quiet",                       neg: true,  arg: Arg::None },
    LongOpt { name: "ext-diff",                    neg: true,  arg: Arg::None },
    LongOpt { name: "textconv",                    neg: true,  arg: Arg::None },
    LongOpt { name: "ignore-submodules",           neg: false, arg: Arg::Optional },
    LongOpt { name: "submodule",                   neg: false, arg: Arg::Optional },
    LongOpt { name: "ita-invisible-in-index",      neg: false, arg: Arg::None },
    LongOpt { name: "ita-visible-in-index",        neg: false, arg: Arg::None },
    LongOpt { name: "pickaxe-all",                 neg: false, arg: Arg::None },
    LongOpt { name: "pickaxe-regex",               neg: false, arg: Arg::None },
    LongOpt { name: "rotate-to",                   neg: false, arg: Arg::Required },
    LongOpt { name: "skip-to",                     neg: false, arg: Arg::Required },
    LongOpt { name: "find-object",                 neg: false, arg: Arg::Required },
    LongOpt { name: "diff-filter",                 neg: false, arg: Arg::Required },
    LongOpt { name: "max-depth",                   neg: false, arg: Arg::Required },
    LongOpt { name: "output",                      neg: false, arg: Arg::Required },
];

/// Every short option the same table accepts, `-h` aside (answered before this).
const KNOWN_SHORT: &[u8] = b"aBbCDGIlMOpRSsUuWwXz";

/// Short options whose value is a separate argv element. The remaining short
/// options either take no value (`-p`, `-R`, `-w`, …) or attach it (`-U1`,
/// `-M50`, …), so neither consumes the next element.
const SHORT_TAKES_VALUE: &[&str] = &["-G", "-I", "-O", "-S", "-l"];

/// Whether `parse_options()` would resolve `name` against the range-diff option table.
///
/// `name` has already had any `=<value>` split off. A short option carries its value
/// attached, so only its first letter is looked up.
fn is_known_option(name: &str) -> bool {
    match name.strip_prefix("--") {
        // The caller has already run the name through [`super::canonical_long`], so
        // an abbreviation arrives spelled out; the lookup still goes through the
        // resolver rather than a second list, to keep one table as the only
        // statement of what the command accepts.
        Some(body) => matches!(
            super::resolve_long(LONG_OPTS, body),
            super::Resolved::One(..)
        ),
        // `-` alone never reaches here; the parse loop treats it as an operand.
        None => name
            .as_bytes()
            .get(1)
            .is_some_and(|c| KNOWN_SHORT.contains(c)),
    }
}

/// git's unknown-option convention: the complaint, then the usage block, exit 129.
///
/// `arg` is the whole argument as typed. A long option is quoted in full, `=<value>`
/// and all (`--bogus=1` reports ``unknown option `bogus=1'``); a short one is reported
/// by its letter alone, since the rest of the argument is that option's value.
fn unknown_option(arg: &str) -> ExitCode {
    match arg.strip_prefix("--") {
        Some(rest) => eprintln!("error: unknown option `{rest}'"),
        None => eprintln!("error: unknown switch `{}'", &arg[1..2]),
    }
    eprint!("{USAGE}");
    ExitCode::from(129)
}

/// How the abbreviated commit id in every pair header is computed.
enum Abbrev {
    /// No `--abbrev`/`--no-abbrev` was given: use gitoxide's `core.abbrev`
    /// default, which is `find_unique_abbrev()` with `DEFAULT_ABBREV` (7).
    Default,
    /// `find_unique_abbrev()` with this minimum hex length. `Len(40)` is the
    /// full id (`--no-abbrev` / `--abbrev=0`), since a 40-hex prefix is always
    /// unambiguous.
    Len(usize),
}

/// Parsed command line.
struct Opts {
    creation_factor: i64,
    left_only: bool,
    right_only: bool,
    /// The notes trees upstream's inner `git log` would render, built by
    /// `--notes[=<ref>]` / `--no-notes` exactly as `notes_callback()` builds
    /// `struct display_notes_opt`. Range-diff renders notes by default, because
    /// its `git log` uses a built-in pretty format and so takes
    /// `cmd_log_init_finish()`'s default-notes branch.
    notes: super::notes::DisplayOpt,
    /// `diffopt.output_format` as `diff_setup_done()` leaves it — the `FMT_*`
    /// bits [`flush_pair`] dispatches on, `DIFF_FORMAT_NO_OUTPUT` (`-s` /
    /// `--no-patch` / `--quiet`) included.
    output_format: u32,
    /// `o->flags.dirstat_by_line`: `--dirstat=lines` writes nothing for this
    /// filepair but still rides inside the stat group's block, so it bumps the
    /// separator `DIFF_FORMAT_PATCH` turns into one four-space line.
    dirstat_by_line: bool,
    /// `--max-memory=<size>`: the cost matrix's byte budget, checked in
    /// [`get_correspondences`] (range-diff.c:335-344). The default is the 4 GiB
    /// `RANGE_DIFF_MAX_MEMORY_DEFAULT` the `-h` text spells "default 4G".
    max_memory: u64,
    /// The xdiff algorithm of the *outer* diff-of-diffs: `--diff-algorithm=`,
    /// `--minimal`, `--patience`, `--histogram` (diff.c:3825-3838, where each
    /// spelling clears the previous one, so the last flag wins). It does not
    /// reach [`diffsize`], whose `xpparam_t` is zeroed (range-diff.c:307).
    algorithm: Algorithm,
    /// `XDF_INDENT_HEURISTIC`, on by default and cleared by
    /// `--no-indent-heuristic` (diff.c:6214-6216).
    indent_heuristic: bool,
    /// The `XDF_*` whitespace bits of `diffopt.xdl_opts` — `-w`, `-b`,
    /// `--ignore-space-at-eol`, `--ignore-cr-at-eol` (diff.c:6196-6207) — that the
    /// outer diff compares records under. Like the algorithm, they never reach
    /// [`diffsize`].
    ws: diff::Whitespace,
    /// `-W` / `--function-context`: `flags.funccontext` (diff.c:6054), which
    /// `builtin_diff()` turns into `XDL_EMIT_FUNCCONTEXT` (diff.c:4061-4062) — each
    /// outer hunk grows to the enclosing ` ## <section> ##` or inner `@@` line
    /// the `section_headers` driver finds.
    func_context: bool,
    /// `--inter-hunk-context=<n>`: `xecfg.interhunkctxlen`, the gap two outer
    /// changes may span and still share one hunk.
    inter_hunk_ctx: usize,
    /// `--ignore-blank-lines` (`XDF_IGNORE_BLANK_LINES`, diff.c:6208-6210) and
    /// `-I<regex>` (`xpp.ignore_regex`, diff.c:5859-5877): an outer change whose
    /// every record is blank, or matches one of the patterns, gets no hunk of its
    /// own.
    ignore_blank_lines: bool,
    ignore_lines: Vec<super::diff_pickaxe::Needle>,
    /// `diffopt.context`: `-U<n>` / `--unified=<n>` (diff.c:5945-5960),
    /// three lines by default.
    context: u32,
    /// `output_indicators[NEW/OLD/CONTEXT]` (diff.c:5143-5145), the three
    /// markers `--output-indicator-*` rewrites. A `0` byte is the empty value
    /// `diff_opt_char()` stores, which `emit_line_0()` writes as nothing at all
    /// (`if (first) fputc(first, file)`, diff.c:786-787).
    indicators: [u8; 3],
    /// `--output=<file>`: the sink `diffopt.file` names, opened while
    /// parse-options runs (diff.c:5821-5835) so the pair headers
    /// `output_pair_header()` writes with `fwrite(…, diffopt->file)`
    /// (range-diff.c:467) land there too.
    output: Option<std::fs::File>,
    /// Abbreviation length for the ids printed in every pair header, driven by
    /// `--abbrev` / `--no-abbrev` / `--abbrev=<n>`.
    abbrev: Abbrev,
    /// The first option this port recognises as real but does not implement,
    /// held until the run is about to produce output. See the module docs.
    deferred: Option<String>,
    /// `diff_get_color_opt()`'s palette for the pair header and the diff-of-diffs
    /// body, empty strings when `diffopt.use_color` is off — which is the default,
    /// since output is not a terminal. `--dual-color` and `--color=always` turn it on.
    colors: diff_color::DiffColors,
    /// `opts.flags.dual_color_diffed_diffs`, which `output()` fills from
    /// `range_diff_opts->dual_color` (range-diff.c:524-525) and
    /// `builtin/range-diff.c:186` computes as `simple_color < 1` — so it is on
    /// unless `--no-dual-color` was given. With color off it changes nothing:
    /// every sequence the dual arms select is the empty string and
    /// `GIT_COLOR_REVERSE` is gated on `want_color()` (diff.c:776).
    dual: bool,
    /// `o->word_diff` / `o->word_regex` / `o->color_moved` /
    /// `o->color_moved_ws_handling`: the flags over `git_diff_ui_config()`'s
    /// `diff.colorMoved`, `diff.colorMovedWS` and `diff.wordRegex`, which
    /// `builtin/range-diff.c` reads before it parses its options. `Err` is the
    /// `regcomp_or_die()` a word diff raises once it first compiles its regex, in
    /// `init_diff_words_data()` from the first rendered patch (diff.c:2346-2355).
    extra: std::result::Result<diff_color::ExtraPaint, String>,
    /// `o->ws_error_highlight`: `--ws-error-highlight=<kind>`, else
    /// `diff.wsErrorHighlight`, else `WSEH_NEW`.
    ws_error_highlight: u32,
    /// `-S` / `-G` / `--find-object`: the `diffcore_pickaxe()` filter that runs in
    /// `diffcore_std()` ahead of `diff_flush()` and can drop the filepair.
    pickaxe: Option<super::diff_pickaxe::Kind>,
    /// A `-G` / `--pickaxe-regex -S` needle that did not compile: `regcomp_or_die()`
    /// (diffcore-pickaxe.c:219-228) fires from the first `patch_diff()` call, i.e.
    /// after the first matched pair's header is out.
    pickaxe_fatal: Option<String>,
    /// `-O<orderfile>` (`OPT_FILENAME`, last one wins). `diffcore_order()` cannot
    /// reorder a one-pair queue, so the file matters only in that
    /// `prepare_order()` must be able to read it, from the first `patch_diff()`.
    orderfile: Option<String>,
    /// `-z`: `line_termination = 0` (diff.c `OPT_SET_INT('z')`), which turns the
    /// tab between `--raw`/`--name-status` fields and every line end of `--raw`,
    /// `--name-only`, `--name-status` and `--numstat` into NUL.
    nul_terminated: bool,
    /// `--diff-filter=<letters>`, accumulated across occurrences as
    /// `diff_opt_diff_filter()` does (diff.c:5470-5500) and applied last in
    /// `diffcore_std()` by `diffcore_apply_filter()`.
    diff_filter: super::diff_filter::Filter,
    /// `--[no-]ext-diff`: `flags.allow_external` (diff.c:6260), last one wins.
    /// With it up, `run_diff_cmd()` hands the `a`/`b` filepair to the program
    /// `external_diff()` or path `a`'s `diff.<driver>.command` names.
    allow_external: bool,
    /// `stat_width`, `stat_name_width`, `stat_graph_width` and `stat_count`,
    /// which `--stat=<w>[,<n>[,<c>]]` and the `--stat-*` options set
    /// (`diff_opt_stat()`, diff.c:5381-5427) on top of the zeroes
    /// `repo_diff_setup()` leaves.
    stat_widths: diffstat::StatWidths,
}

impl Opts {
    /// Record an unimplemented option. Upstream reports the *first* offending
    /// option, so a later one never overwrites an earlier one.
    fn defer(&mut self, reason: String) {
        if self.deferred.is_none() {
            self.deferred = Some(reason);
        }
    }
}

pub fn range_diff(args: &[String]) -> Result<ExitCode> {
    let mut opts = Opts {
        creation_factor: CREATION_FACTOR_DEFAULT,
        left_only: false,
        right_only: false,
        // Left at `given == false` here: the inner `git log` only falls back to
        // the default notes tree when no `--notes`/`--no-notes` reached it, so
        // the fallback is applied after the whole command line has been read.
        notes: super::notes::DisplayOpt::default(),
        output_format: FMT_PATCH,
        dirstat_by_line: false,
        max_memory: MAX_MEMORY_DEFAULT,
        algorithm: Algorithm::Myers,
        indent_heuristic: true,
        ws: diff::Whitespace::Keep,
        func_context: false,
        inter_hunk_ctx: 0,
        ignore_blank_lines: false,
        ignore_lines: Vec::new(),
        context: 3,
        indicators: [b'+', b'-', b' '],
        output: None,
        abbrev: Abbrev::Default,
        deferred: None,
        colors: diff_color::DiffColors::disabled(),
        dual: true,
        extra: Ok(diff_color::ExtraPaint::default()),
        ws_error_highlight: diff_color::WSEH_NEW,
        pickaxe: None,
        pickaxe_fatal: None,
        orderfile: None,
        nul_terminated: false,
        diff_filter: super::diff_filter::Filter::default(),
        allow_external: false,
        stat_widths: diffstat::StatWidths::plumbing(),
    };
    // `--ws-error-highlight=<kind>`, held until the config default can be read.
    let mut ws_error_highlight: Option<u32> = None;
    // `simple_color` is upstream's tri-state: -1 until `--dual-color` sets it to 0 or
    // `--no-dual-color` sets it to 1 (builtin/range-diff.c:49). Only the 0 case forces
    // color, and it does so after `diff_setup_done()` — which is why `--dual-color
    // --no-color` still comes out colored.
    let mut simple_color: i8 = -1;
    let mut color_when: Option<diff_color::ColorWhen> = None;
    // `--word-diff[=<mode>]`, `--word-diff-regex`, `--color-words[=<re>]`,
    // `--[no-]color-moved[=<mode>]` and `--[no-]color-moved-ws`, from the
    // `add_diff_options()` table range-diff's parser carries.
    let mut move_word = diff_color::MoveWordOpts::default();
    // `args` excludes the `range-diff` verb: `dispatch::run` takes the
    // subcommand separately, so option parsing starts at index 0. Positionals
    // are collected in order into `pos`, and the `--` end-of-options marker is
    // *kept* in that list the way upstream's `PARSE_OPT_KEEP_DASHDASH` keeps it,
    // because the classifier below reads its position (see [`classify`]).
    let mut pos: Vec<String> = Vec::new();
    let mut after_dash_dash = false;
    let mut options_done = false;

    // `diffopt.output_format` (see [`FMT_NAME`]) and `diffopt.flags.
    // dirstat_by_line`, accumulated by [`format_bits`] as each argument is read.
    let mut output_format: u32 = 0;
    let mut dirstat_by_line = false;
    // `diffopt.flags.quick`, which `--quiet` sets and `diff_setup_done()` turns
    // into `DIFF_FORMAT_NO_OUTPUT` once every argument has been parsed.
    let mut quick = false;
    // The accumulated `diffopt.pickaxe_opts` bits (see [`PICKAXE_ALL`]) and
    // `diffopt.flags.follow_renames`, the other two things `diff_setup_done()`
    // refuses before any revision is resolved.
    let mut pickaxe_mask: u32 = 0;
    // `options->pickaxe` — the last `-S`/`-G` value — and the `--find-object`
    // ids, which [`pickaxe_keeps`] tests the filepair against.
    let mut pickaxe_arg: Option<Vec<u8>> = None;
    let mut find_object_ids: Vec<ObjectId> = Vec::new();
    let mut follow = false;
    // `--find-object` resolves its value against the repository while
    // parse-options runs (diff.c:5531), so discovery has to happen here rather
    // than after the loop; the handle is reused below.
    let mut repo: Option<gix::Repository> = None;

    // `diffopt.anchors`, the `--anchored=<text>` list of the outer diff.
    let mut anchors: Vec<String> = Vec::new();

    // `log_arg` and `diff_merges_arg` (builtin/range-diff.c:41-42): the
    // `OPT_PASSTHRU_ARGV` spellings `recreate_opt()` rebuilds as
    // `--[no-]<long-name>[=<arg>]` (parse-options-cb.c:271-293), in command-line
    // order. Any `--diff-merges` spelling makes the inner logs include merges
    // (builtin/range-diff.c:93-97), and those patches are then read from a real
    // `git log` child exactly as `read_patches()` does (see [`read_patches_log`]).
    let mut notes_arg: Vec<String> = Vec::new();
    let mut diff_merges_arg: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if after_dash_dash {
            pos.push(a.to_string());
            i += 1;
            continue;
        }
        if a == "--" {
            pos.push("--".to_string());
            after_dash_dash = true;
            i += 1;
            continue;
        }
        // `--end-of-options` ends parse_options_step() and is consumed there
        // (parse-options.c:1119-1124, no PARSE_OPT_KEEP_UNKNOWN_OPT): every word
        // after it is an operand, while a later `--` is still the one
        // `cmd_range_diff()` looks for (builtin/range-diff.c:97-101).
        if a == "--end-of-options" && !options_done {
            options_done = true;
            i += 1;
            continue;
        }
        // A bare `-` is a revision-ish operand, not an option.
        if options_done || a.len() < 2 || !a.starts_with('-') {
            pos.push(a.to_string());
            i += 1;
            continue;
        }
        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1124) is a bare `strcmp` ahead of `parse_long_opt()`,
        // so the name neither abbreviates nor takes a value: matching it after
        // the `=` split below accepted `--help-all=x` as a help request where
        // stock git answers ``error: unknown option `help-all=x'``. This table
        // has no `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` is the `-h` block.
        if a == "--help-all" {
            return Ok(super::show_usage(USAGE));
        }

        // Respell a unique abbreviation as the name it resolves to, so `--creation-fac`
        // reaches the same arm as `--creation-factor` — including the arm that defers
        // an option this port has not implemented. Short options pass through untouched.
        let canonical;
        if let Some(code) = super::long_takes_no_value(a, LONG_OPTS) {
            return Ok(code);
        }
        let a = match super::canonical_long(a, LONG_OPTS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(a, &first, &second, USAGE))
            }
        };

        // `--name=value` splits; a short option's value is always attached, so
        // an `=` inside one belongs to the value.
        let (name, inline) = match a.find('=') {
            Some(p) if a.starts_with("--") => (&a[..p], Some(&a[p + 1..])),
            _ => (a, None),
        };

        // The shared `add_diff_options()` value checks (`--submodule`,
        // `--word-diff`, `--unified`/`-U`, `--diff-algorithm`, the `--stat-*`
        // widths). They run inside `parse_options()`, so a bad value is reported
        // here — before any operand is classified or resolved — even though this
        // port defers the rendering those options ask for.
        let (shared_name, shared_value) = match a.strip_prefix("-U") {
            // `-U` carries its value attached; a bare `-U` is the same as a bare
            // `--unified` and passes no value to the callback.
            Some("") => ("unified", None),
            Some(v) => ("unified", Some(v)),
            None => {
                let bare = name.trim_start_matches('-');
                // Options whose value may also be the next argv element see it
                // either way. The ones that take an *optional* value
                // (`--submodule`, `--word-diff`) are absent from that list, so
                // they correctly never look past their own token.
                let value = match inline {
                    Some(v) => Some(v),
                    None if LONG_TAKES_VALUE.contains(&name) => {
                        args.get(i + 1).map(String::as_str)
                    }
                    None => None,
                };
                (bare, value)
            }
        };
        if let Err(msg) = crate::diffopt::check(shared_name, shared_value) {
            return Ok(option_error(&msg));
        }

        match name {
            "--left-only" => opts.left_only = true,
            "--no-left-only" => opts.left_only = false,
            "--right-only" => opts.right_only = true,
            "--no-right-only" => opts.right_only = false,
            // `OPT_BOOL(0, "no-dual-color", &simple_color, …)`: the spelled option sets
            // it, and the negation `parse_options()` derives clears it.
            "--no-dual-color" => simple_color = 1,
            "--dual-color" => simple_color = 0,
            "--no-color" => color_when = Some(diff_color::ColorWhen::Never),
            "--color" => {
                // A bare `--color` is `always`; a value is parsed as `git_config_colorbool`
                // reads it, and an unrecognised one is a usage error at 129.
                let when = match inline {
                    None => diff_color::ColorWhen::Always,
                    Some(v) => match diff_color::parse_color_when(v) {
                        Some(w) => w,
                        None => {
                            return Ok(option_error(&format!(
                                "option `color' expects \"always\", \"auto\", or \"never\""
                            )))
                        }
                    },
                };
                color_when = Some(when);
            }
            // Patch output is what this port emits; `-p`/`-u` ask for it.
            "-p" | "-u" | "--patch" => {}
            // `--notes` is an `OPT_PASSTHRU_ARGV` with `PARSE_OPT_OPTARG`
            // (builtin/range-diff.c:56-58): the spelling reaches the inner `git
            // log` verbatim, so these are `notes_callback()`'s three cases and
            // the value is an attached OPTARG — a separate argv element is never
            // consumed. A bare `--notes` re-enables the default tree (plus
            // `notes.displayRef`), `--notes=<ref>` adds that ref *instead* of
            // the default, so both together print both blocks, and `--no-notes`
            // forgets every ref asked for.
            "--no-notes" => {
                opts.notes.disable();
                opts.notes.given = true;
                notes_arg.push("--no-notes".into());
            }
            "--notes" => {
                match inline {
                    Some(v) => opts.notes.enable_ref(v),
                    None => opts.notes.enable_default(),
                }
                opts.notes.given = true;
                notes_arg.push(match inline {
                    Some(v) => format!("--notes={v}"),
                    None => "--notes".into(),
                });
            }
            // `--abbrev`/`--no-abbrev`/`--abbrev=<n>` rewrite the abbreviated id
            // printed in every pair header. Upstream's `parse_opt_abbrev_cb`:
            // a bare `--abbrev` is `DEFAULT_ABBREV` (7), `--no-abbrev` is 0 (the
            // full id), and `--abbrev=<n>` parses `<n>` as a C `int` — a value
            // that is not a whole number (empty, trailing junk, non-digits) is
            // the 129 `error:` reported at parse time.
            "--no-abbrev" => opts.abbrev = Abbrev::Len(40),
            "--abbrev" => {
                opts.abbrev = match inline {
                    None => Abbrev::Len(7),
                    Some(v) => match crate::abbrev::parse_opt_abbrev_value(v) {
                        Some(0) => Abbrev::Len(40),
                        Some(n) => Abbrev::Len(n.clamp(4, 40) as usize),
                        None => {
                            return Ok(option_error(
                                "option `abbrev' expects a numerical value",
                            ))
                        }
                    },
                };
            }
            // Forwarded to the inner `git log`, but touch only patch bytes this
            // port already discards: `--full-index` only lengthens the `index`
            // line (dropped with the rest of the diff header), `--binary` adds a
            // binary hunk to text files that have none and leaves the `Binary
            // files … differ` label untouched. So they are genuine no-ops here,
            // not deferrals — accept them silently.
            //
            // `--binary` carries `PARSE_OPT_NONEG` (diff.c:6089), so `--no-binary` is
            // not a spelling parse-options resolves at all; it falls through to the
            // `unknown option` refusal below, exactly as stock rejects it.
            "--full-index" | "--binary" => {}
            // `OPT_PASSTHRU_ARGV` into `diff_merges_arg` (builtin/range-diff.c:
            // 59-60, 65-66), negations included: the inner log is the one that
            // refuses `--no-remerge-diff`.
            "--no-diff-merges" | "--remerge-diff" | "--no-remerge-diff" => {
                diff_merges_arg.push(name.into())
            }
            // The rest of the provable no-ops, each one a diff option
            // `add_diff_options()` wires to the *outer* diff-of-diffs
            // (builtin/range-diff.c:83) whose effect that diff cannot have:
            //
            // * `--textconv`/`--no-textconv`: `get_textconv()` asks
            //   `diff_filespec_load_driver()` for a driver, which returns at
            //   once because one is already set (diff.c:2312-2313) — the
            //   hardcoded `section_headers` (range-diff.c:486), whose
            //   `.textconv` is NULL, so `userdiff_get_textconv()` gives up
            //   (userdiff.c:551-552).
            // * `--src-prefix`/`--dst-prefix`/`--no-prefix`/`--default-prefix`:
            //   the prefixes only reach the `diff --git`, `---` and `+++` lines,
            //   which `suppress_diff_headers` drops (range-diff.c:523).
            // * `--line-prefix`: overwritten by the four-space
            //   `output_prefix_data` (range-diff.c:527-529) after the user's
            //   `diff_options` is memcpy'd in.
            // * `--exit-code`/`--no-exit-code`: `cmd_range_diff()` returns
            //   `show_range_diff()`'s value (builtin/range-diff.c:189-196) and
            //   never calls `diff_result_code()`, so the status stays 0.
            // * `--relative`, `--ignore-submodules`, `--submodule`,
            //   `--ita-*-in-index`, `--max-depth`: there is no tree walk, no
            //   submodule and no index here — the two filespecs are `is_stdin`
            //   buffers built by `get_filespec()` (range-diff.c:477-489).
            //
            // Verified byte-identical to the flagless run on a both-sides
            // non-empty range against git 2.55.0.
            "--textconv" | "--no-textconv" | "--no-prefix" | "--default-prefix"
            | "--exit-code" | "--no-exit-code" | "--relative" | "--no-relative"
            | "--ignore-submodules" | "--submodule" | "--ita-invisible-in-index"
            | "--ita-visible-in-index" => {}
            // The same, for the ones whose value can be a separate argv element
            // (`LONG_TAKES_VALUE`), which has to be consumed so it is not
            // classified as a revision.
            "--src-prefix" | "--dst-prefix" | "--line-prefix" | "--max-depth" => {
                if inline.is_none() {
                    i += 1;
                }
            }
            // More options the one filepair `get_filespec()` builds cannot show —
            // a *modified* pair named `a` → `b`, both valid, both mode 0100644
            // (range-diff.c:477-489) — each verified byte-identical to the
            // flagless run against git 2.55.0 under patch, `--raw`,
            // `--name-status`, `--stat` and `--numstat`, colored or not:
            //
            // * `-M`/`--find-renames`, `-C`/`--find-copies`,
            //   `--find-copies-harder`, `--no-renames`, `--[no-]rename-empty`
            //   and `-l<n>` (diff.c:6167-6190): `diffcore_rename()` pairs
            //   deletions with creations, and the queue holds neither.
            // * `-D`/`--irreversible-delete` (diff.c:6171): read only for a
            //   deleted pair.
            // * `-R` (diff.c:6254): `flags.reverse_diff` swaps sides in
            //   `diff_change()`/`diff_addremove()` (diff.c:7625, 7667), which
            //   `patch_diff()` bypasses by calling `diff_queue()`, and swaps the
            //   `a/`/`b/` prefixes (diff.c:1891, 3862) the suppressed headers
            //   would carry.
            // * `-a`/`--text` (diff.c:6252): the binary test (diff.c:3964) never
            //   fires on a patch text, whose size is its `strlen()`
            //   (range-diff.c:483), so it has no NUL to find.
            // * `--rotate-to`/`--skip-to` (diff.c:6293-6298): range-diff leaves
            //   `rotate_to_strict` clear, so `diffcore_rotate()` either finds the
            //   one pair first or returns (diffcore-rotate.c:20-32).
            // * `-B`/`--break-rewrites` (diff.c:6159): `diffcore_break()` only
            //   splits a pair whose two paths are equal (diffcore-break.c:188-191),
            //   and this pair's are `a` and `b`, so nothing is ever broken and
            //   `diffcore_merge_broken()` has nothing to merge.
            //
            // The score of `-M`/`-C`/`-B` and the `-l` limit are still validated
            // as parse-options does, before any revision is resolved.
            _ if name.starts_with("-B") || name == "--break-rewrites" => {
                let score = match name.strip_prefix("--") {
                    Some(_) => inline,
                    None => Some(&name[2..]).filter(|v| !v.is_empty()),
                };
                if let Some(v) = score {
                    if super::diffcore_rename::parse_break_opt(v).is_err() {
                        return Ok(option_error("break-rewrites expects <n>/<m> form"));
                    }
                }
            }
            _ if name.starts_with("-M")
                || name.starts_with("-C")
                || name == "--find-renames"
                || name == "--find-copies" =>
            {
                let long = match name.starts_with("-M") || name == "--find-renames" {
                    true => "find-renames",
                    false => "find-copies",
                };
                let score = match name.strip_prefix("--") {
                    Some(_) => inline,
                    None => Some(&name[2..]).filter(|v| !v.is_empty()),
                };
                if let Some(v) = score {
                    if let Err(msg) = crate::diffopt::check_rename_score(long, v) {
                        return Ok(option_error(&msg));
                    }
                }
            }
            _ if name.starts_with("-l") => {
                let value = match &name[2..] {
                    "" => {
                        i += 1;
                        match args.get(i) {
                            Some(v) => v.clone(),
                            None => return Ok(option_error("switch `l' requires a value")),
                        }
                    }
                    v => v.to_string(),
                };
                match git_parse_signed(&value, i32::MIN as i64, i32::MAX as i64) {
                    Ok(_) => {}
                    Err(MagnitudeError::Range) => {
                        return Ok(option_error(&format!(
                            "value {value} for switch `l' not in range [-2147483648,2147483647]"
                        )))
                    }
                    Err(MagnitudeError::Invalid) => {
                        return Ok(option_error(
                            "switch `l' expects an integer value with an optional k/m/g suffix",
                        ))
                    }
                }
            }
            "-z" => opts.nul_terminated = true,
            "--diff-filter" => {
                let value = match required_value(args, &mut i, name, inline) {
                    Ok(v) => v,
                    Err(code) => return Ok(code),
                };
                if let Err(bad) = opts.diff_filter.accumulate(&value) {
                    return Ok(option_error(&format!(
                        "unknown change class '{bad}' in --diff-filter={value}"
                    )));
                }
            }
            "--find-copies-harder" | "--no-find-copies-harder" | "--no-renames"
            | "--rename-empty" | "--no-rename-empty" | "-D" | "--irreversible-delete"
            | "-R" | "-a" | "--text" | "--no-text" => {}
            "--ext-diff" => opts.allow_external = true,
            "--no-ext-diff" => opts.allow_external = false,
            "--rotate-to" | "--skip-to" => {
                if inline.is_none() {
                    i += 1;
                }
            }
            // `--quiet` is `flags.quick`, which `diff_setup_done()` turns into
            // `DIFF_FORMAT_NO_OUTPUT` plus `exit_with_status` (diff.c:5348-5352)
            // — and the status is never read here, so the page it leaves is the
            // one `-s` leaves. It is *not* the same option, though: it is applied
            // after every argument has been parsed, so it never joins the
            // `cannot be used together` fatal (diff.c:5259, earlier), and no
            // later format option can revive the output it suppressed — where a
            // later format option does exactly that to `-s` (see
            // [`clears_no_output`]). Kept apart from `no_patch` for that reason
            // and folded in below.
            "--quiet" => quick = true,
            "--no-quiet" => quick = false,
            // `--output=<file>` is opened by `xfopen()` while parse-options runs
            // (diff.c:5829-5830), so a path that cannot be created is fatal
            // before every other check, and a path that can is truncated even
            // when the run then fails. It also forces colour off unless
            // `--color=always` already turned it on (diff.c:5832-5833).
            "--output" => {
                let path = match required_value(args, &mut i, name, inline) {
                    Ok(v) => v,
                    Err(code) => return Ok(code),
                };
                match std::fs::File::create(&path) {
                    Ok(f) => opts.output = Some(f),
                    Err(e) => {
                        crate::git_fatal!(
                            "could not open '{path}' for writing: {}",
                            io_reason(&e)
                        );
                    }
                }
                if color_when != Some(diff_color::ColorWhen::Always) {
                    color_when = Some(diff_color::ColorWhen::Never);
                }
            }
            // `parse_max_memory()` (builtin/range-diff.c:20-33): a
            // `git_parse_unsigned` magnitude bounded by `SIZE_MAX`, whose single
            // failure message is reported at parse time. `--no-max-memory`
            // returns early *without* touching the value, so it does not restore
            // the default.
            "--no-max-memory" => {}
            "--max-memory" => {
                let value = match required_value(args, &mut i, name, inline) {
                    Ok(v) => v,
                    Err(code) => return Ok(code),
                };
                match git_parse_unsigned(&value, u64::MAX) {
                    Ok(n) => opts.max_memory = n,
                    Err(_) => {
                        return Ok(option_error(&format!("invalid max-memory value: {value}")))
                    }
                }
            }
            // `--follow` sets `flags.follow_renames`, and `diff_setup_done()`
            // then hands `diffopt.pathspec` to `diff_check_follow_pathspec()`
            // (diff.c:5364-5365). Range-diff never fills that pathspec in — a
            // trailing `-- <path>` goes to `log_arg` instead
            // (builtin/range-diff.c:128/148/179) — so `ps->nr` is always 0 and
            // the check always dies (diff.c:5223-5226).
            "--follow" => follow = true,
            "--no-follow" => follow = false,
            // The pickaxe options. Their `pickaxe_opts` bits are tracked for the
            // three fatals `diff_setup_done()` raises before any revision is
            // resolved (diff.c:5263-5273).
            //
            // `--pickaxe-all` and `--pickaxe-regex` are modifiers, not filters:
            // `diffcore_std()` only reaches `diffcore_pickaxe()` when a *kind*
            // bit is set (`options->pickaxe_opts & DIFF_PICKAXE_KINDS_MASK`,
            // diff.c:7517), so on their own they cannot change a byte.
            "--pickaxe-all" => pickaxe_mask |= PICKAXE_ALL,
            "--pickaxe-regex" => pickaxe_mask |= PICKAXE_REGEX,
            // `-S`, `-G` and `--find-object` filter the one filepair
            // `patch_diff()` queues (see [`pickaxe_keeps`]). `-S` and `-G` both
            // store `options->pickaxe`, so the last value wins, carried either
            // attached (`-Sfoo`) or as the next argv element (`-S foo`); the bit is
            // set for each spelling.
            // `OPT_FILENAME('O', …, &options->orderfile)`: attached or the next
            // argv element, the last one winning. Read only when `patch_diff()`
            // first runs, like `prepare_order()`.
            // A missing `:(optional)<file>` keeps the earlier one (parse-options.c:226-229).
            _ if name.starts_with("-O") => {
                let value = match name.len() {
                    2 => {
                        i += 1;
                        args.get(i).map(String::as_str)
                    }
                    _ => Some(&name[2..]),
                };
                match value {
                    Some(v) => {
                        crate::parseopt::opt_filename(&mut opts.orderfile, v, crate::parseopt::discovered_prefix)?;
                    }
                    None => opts.orderfile = None,
                }
            }
            _ if name.starts_with("-S") || name.starts_with("-G") => {
                pickaxe_mask |= match name.as_bytes()[1] {
                    b'S' => PICKAXE_KIND_S,
                    _ => PICKAXE_KIND_G,
                };
                pickaxe_arg = match name.len() {
                    2 => {
                        i += 1;
                        args.get(i).map(|v| v.as_bytes().to_vec())
                    }
                    _ => Some(name.as_bytes()[2..].to_vec()),
                };
            }
            // `diff_opt_find_object()` resolves its value before it sets the
            // bit, and an unresolvable one is the 129 `error:` it reports
            // instead (diff.c:5531-5537).
            "--find-object" => {
                let value = match required_value(args, &mut i, name, inline) {
                    Ok(v) => v,
                    Err(code) => return Ok(code),
                };
                // `diff_opt_find_object()`'s own `--find-object requires a git
                // repository` (diff.c:5529) is unreachable from here: `git.c`
                // marks `range-diff` `RUN_SETUP`, so a run outside a repository
                // has already died with `not a git repository` — which is what
                // this discovery failure reports too.
                if repo.is_none() {
                    repo = Some(crate::setup::discover()?);
                }
                // `repo_get_oid()`, which decodes a full-length hex without
                // consulting the object database (see [`crate::objname`]) — so
                // `--find-object <absent-full-hex>` is a perfectly good filter
                // that simply matches nothing, and the run continues.
                let Some(id) = objname::resolve(repo.as_ref().expect("discovered just above"), &value)
                else {
                    return Ok(option_error(&format!("unable to resolve '{value}'")));
                };
                pickaxe_mask |= PICKAXE_KIND_OBJFIND;
                find_object_ids.push(id);
            }
            // The xdiff algorithm of the diff-of-diffs. `set_diff_algorithm()`
            // clears the previous choice before setting the new one
            // (diff.c:3833-3835), so the last spelling on the line wins, and
            // `--minimal`/`--patience`/`--histogram` are the same callback with
            // the option's own name as the value (diff.c:5689-5704).
            // `parse_algorithm_value()` is case-insensitive (diff.c:220-236) and
            // `crate::diffopt::check` has already rejected an unknown name.
            "--minimal" => opts.algorithm = Algorithm::MyersMinimal,
            // `diff_opt_patience()` drops every anchor given so far — "Both --patience
            // and --anchored use PATIENCE_DIFF internally" (diff.c:5838-5857) — where
            // `--diff-algorithm=patience` leaves them.
            "--patience" => {
                opts.algorithm = Algorithm::Patience;
                anchors.clear();
            }
            // `diff_opt_anchored()` (diff.c:5544-5555): patience, plus one more
            // anchor. The list reaches [`diff_pairs::compute_compacted`] through
            // [`diff_pairs::set_anchor_texts`] once the command line is read.
            "--anchored" => {
                let value = match required_value(args, &mut i, name, inline) {
                    Ok(v) => v,
                    Err(code) => return Ok(code),
                };
                opts.algorithm = Algorithm::Patience;
                anchors.push(value);
            }
            "--histogram" => opts.algorithm = Algorithm::Histogram,
            "--diff-algorithm" => {
                let value = match required_value(args, &mut i, name, inline) {
                    Ok(v) => v,
                    Err(code) => return Ok(code),
                };
                opts.algorithm = match value.to_ascii_lowercase().as_str() {
                    "minimal" => Algorithm::MyersMinimal,
                    "patience" => Algorithm::Patience,
                    "histogram" => Algorithm::Histogram,
                    // `myers` and `default`, the only names left once
                    // `crate::diffopt::check` has run.
                    _ => Algorithm::Myers,
                };
            }
            // `XDF_INDENT_HEURISTIC` is an `OPT_BIT` (diff.c:6214), on by
            // default, so only `--no-indent-heuristic` changes anything.
            // The whitespace bits of `xpp.flags` for the outer diff, `OPT_BIT_F`s with
            // no negation (diff.c:6196-6207); [`diff::Whitespace::with`] keeps the
            // strongest, which is the one `xdl_recmatch()` honours.
            "-w" | "--ignore-all-space" => opts.ws = opts.ws.with(diff::Whitespace::IgnoreAll),
            "-b" | "--ignore-space-change" => {
                opts.ws = opts.ws.with(diff::Whitespace::IgnoreChange)
            }
            "--ignore-space-at-eol" => opts.ws = opts.ws.with(diff::Whitespace::IgnoreAtEol),
            "--ignore-cr-at-eol" => opts.ws = opts.ws.with(diff::Whitespace::IgnoreCrAtEol),
            // `OPT_BOOL('W', "function-context")` (diff.c:6054), negatable.
            "-W" | "--function-context" => opts.func_context = true,
            "--no-function-context" => opts.func_context = false,
            "--ignore-blank-lines" => opts.ignore_blank_lines = true,
            // `diff_opt_ignore_regex()` (diff.c:5859-5877) compiles each pattern as it
            // is met, so a bad one is the 129 `error:` at parse time. The value is
            // glued on or the next argv element.
            _ if name == "--ignore-matching-lines" || name.starts_with("-I") => {
                let value = match name.strip_prefix("-I") {
                    Some(v) if !v.is_empty() => v.to_string(),
                    // parse-options names a short option a `switch`.
                    Some(_) if i + 1 >= args.len() => {
                        return Ok(option_error("switch `I' requires a value"))
                    }
                    _ => match required_value(args, &mut i, name, inline) {
                        Ok(v) => v,
                        Err(code) => return Ok(code),
                    },
                };
                match super::diff_pickaxe::compile_regex(value.as_bytes()) {
                    Ok(re) => opts.ignore_lines.push(super::diff_pickaxe::Needle::Regex(re)),
                    Err(_) => {
                        return Ok(option_error(&format!("invalid regex given to -I: '{value}'")))
                    }
                }
            }
            "--indent-heuristic" => opts.indent_heuristic = true,
            "--no-indent-heuristic" => opts.indent_heuristic = false,
            // `-U<n>` / `--unified[=<n>]`, the context size of the
            // diff-of-diffs. `diff_opt_unified()` only assigns when a value came
            // with the option (`if (arg)`, diff.c:5953), and the option is
            // `PARSE_OPT_OPTARG`, so a bare `-U` / `--unified` leaves the
            // default 3 alone and never eats the next argv element.
            // `crate::diffopt::check` has already refused a non-numeric or
            // negative value, so `shared_value` parses here.
            _ if name == "--unified" || name.starts_with("-U") => {
                if let Some(v) = shared_value {
                    opts.context = crate::diffopt::strtol_long(v).unwrap_or(3).max(0) as u32;
                }
            }
            // The three `--output-indicator-*` markers. `diff_opt_char()` stores
            // `arg[0]`, so an empty value stores NUL and the marker column
            // disappears; a value longer than one byte was already rejected by
            // `crate::diffopt::check`.
            "--output-indicator-new" | "--output-indicator-old"
            | "--output-indicator-context" => {
                let value = match required_value(args, &mut i, name, inline) {
                    Ok(v) => v,
                    Err(code) => return Ok(code),
                };
                let slot = match name {
                    "--output-indicator-new" => IND_NEW,
                    "--output-indicator-old" => IND_OLD,
                    _ => IND_CONTEXT,
                };
                opts.indicators[slot] = value.as_bytes().first().copied().unwrap_or(0);
            }
            // `--diff-merges` is an `OPT_PASSTHRU_ARGV`, so its value is not
            // checked here — it is handed to the inner `git log`, which dies on
            // a style it does not know.
            "--diff-merges" => {
                let value = match inline {
                    Some(v) => Some(v.to_string()),
                    None => {
                        i += 1;
                        args.get(i).cloned()
                    }
                };
                if let Some(v) = value {
                    diff_merges_arg.push(format!("--diff-merges={v}"));
                }
            }
            // `-s`/`--no-patch` assigns `DIFF_FORMAT_NO_OUTPUT`, clearing the
            // other format bits, and suppresses the diff-of-diffs body entirely
            // — leaving the pair headers, which this port renders. So it is
            // implemented here, not deferred.
            "-s" | "--no-patch" => output_format = FMT_NO_OUTPUT,
            // `--ws-error-highlight=<kind>` (`diff_opt_ws_error_highlight()`),
            // which `emit_line_ws_markup()` reads when it decides whether a line's
            // whitespace errors are painted. A value the parser rejects is an
            // `error:` at parse time, 129, ahead of everything the run would
            // otherwise check.
            "--ws-error-highlight" => {
                let raw = match required_value(args, &mut i, name, inline) {
                    Ok(v) => v,
                    Err(code) => return Ok(code),
                };
                match diff_color::parse_ws_error_highlight(&raw) {
                    Ok(v) => ws_error_highlight = Some(v),
                    Err(accepted) => {
                        return Ok(option_error(&format!(
                            "unknown value after ws-error-highlight={}",
                            &raw[..accepted]
                        )))
                    }
                }
            }
            // Upstream parses `--inter-hunk-context` as `OPTION_UNSIGNED` at
            // parse time, before any revision is resolved, so a bad value is
            // reported here (exit 129) rather than deferred to output. A value
            // upstream accepts is recorded and deferred like any other diff
            // option this port does not render.
            "--inter-hunk-context" => {
                let arg = match inline {
                    Some(v) => v.to_string(),
                    None => {
                        i += 1;
                        match args.get(i) {
                            Some(v) => v.clone(),
                            None => {
                                return Ok(option_error(
                                    "option `inter-hunk-context' requires a value",
                                ))
                            }
                        }
                    }
                };
                // `else if (!*arg)` in the `OPTION_UNSIGNED` case: an empty
                // value has its own message, distinct from a malformed one.
                if arg.is_empty() {
                    return Ok(option_error(
                        "option `inter-hunk-context' expects a numerical value",
                    ));
                }
                // `interhunkcontext` has 4-byte precision, so the bound is
                // `UINTMAX_MAX >> (64 - 32)` = `u32::MAX`.
                match git_parse_unsigned(&arg, u32::MAX as u64) {
                    Ok(n) => opts.inter_hunk_ctx = n as usize,
                    Err(MagnitudeError::Range) => {
                        return Ok(option_error(&format!(
                            "value {arg} for option `inter-hunk-context' not in range \
                             [0,4294967295]"
                        )))
                    }
                    Err(MagnitudeError::Invalid) => {
                        return Ok(option_error(
                            "option `inter-hunk-context' expects a non-negative integer \
                             value with an optional k/m/g suffix",
                        ))
                    }
                }
            }
            // `--no-<int-option>` takes `OPTION_INTEGER`'s unset branch, which
            // stores 0 — *not* the value the struct was initialised with. So
            // `--no-creation-factor` weights creation at zero and nothing ever
            // pairs, where the default 60 pairs a lightly edited commit.
            "--no-creation-factor" => opts.creation_factor = 0,
            "--creation-factor" => {
                let value = match inline {
                    Some(v) => v.to_string(),
                    None => {
                        i += 1;
                        match args.get(i) {
                            Some(v) => v.clone(),
                            None => {
                                return Ok(option_error(
                                    "option `creation-factor' requires a value",
                                ))
                            }
                        }
                    }
                };
                // `OPTION_INTEGER`'s three failures, all `error:` at 129 with no
                // usage block: an empty value, a malformed one, and one outside
                // the `int` the option writes into.
                if value.is_empty() {
                    return Ok(option_error("option `creation-factor' expects a numerical value"));
                }
                match git_parse_signed(&value, i32::MIN as i64, i32::MAX as i64) {
                    Ok(n) => opts.creation_factor = n,
                    Err(MagnitudeError::Range) => {
                        return Ok(option_error(&format!(
                            "value {value} for option `creation-factor' not in range \
                             [-2147483648,2147483647]"
                        )))
                    }
                    Err(MagnitudeError::Invalid) => {
                        return Ok(option_error(
                            "option `creation-factor' expects an integer value with an \
                             optional k/m/g suffix",
                        ))
                    }
                }
            }
            // parse_options_step() answers `-h` where it meets it, on stdout at
            // 129 — ahead of `unknown_option()`, whose `error:` line and stderr
            // belong to rejections.
            // `--help-all` reaches the same renderer with USAGE_FULL, which this
            // table renders identically: it has no `PARSE_OPT_HIDDEN` entry.
            "-h" => return Ok(super::show_usage(USAGE)),
            // A name `parse_options()` has never heard of loses immediately — it never
            // reaches the revision arguments, so unlike an unimplemented option there is
            // nothing to defer it behind.
            "--word-diff" | "--word-diff-regex" | "--color-words" | "--color-moved"
            | "--no-color-moved" | "--color-moved-ws" | "--no-color-moved-ws" => {
                let flag = match (inline, diff_color::needs_separate_value(name)) {
                    (Some(v), _) => format!("{name}={v}"),
                    (None, true) => {
                        i += 1;
                        match args.get(i) {
                            Some(v) => format!("{name}={v}"),
                            None => return Ok(option_error(&diff_color::missing_value(name))),
                        }
                    }
                    (None, false) => name.to_string(),
                };
                match move_word.parse_flag(&flag, &mut color_when) {
                    Some(Ok(())) => {}
                    Some(Err(msg)) => {
                        eprintln!("{msg}");
                        return Ok(ExitCode::from(129));
                    }
                    None => opts.defer(unsupported_flag(a)),
                }
            }
            _ if !is_known_option(name) => return Ok(unknown_option(a)),
            _ => {
                // `--summary` and the `--dirstat` family (short of
                // `--dirstat=lines`) are the two formats that provably write
                // nothing for range-diff's filepair — see [`format_writes`] — so
                // there is nothing to defer them behind. They are still recorded
                // below, because setting *any* format bit suppresses the
                // `DIFF_FORMAT_PATCH` fallback and so does change the page.
                let writes_nothing = matches!(
                    format_bits(name, inline),
                    Some((FMT_SUMMARY, _)) | Some((FMT_DIRSTAT, false))
                );
                // `diff_opt_stat()` (diff.c:5381-5427) folds each `--stat`
                // spelling into the geometry `show_stats()` reads: `--stat=<w>`
                // always sets the width and a comma-introduced field the name
                // width and count, leaving the rest as they were.
                let geometry = match name {
                    "--stat" => {
                        if let Some(spec) = inline {
                            diffstat::parse_stat_geometry(&mut opts.stat_widths, spec);
                        }
                        true
                    }
                    flag if diff::is_stat_width_flag(flag) => {
                        if let (Some(slot), Some(v)) =
                            (diff::stat_width_slot_of(&mut opts.stat_widths, flag), shared_value)
                        {
                            *slot = v.trim().parse().unwrap_or(0);
                        }
                        true
                    }
                    _ => false,
                };
                // The formats [`flush_pair`] renders itself. Their bytes are
                // fixed by the filepair's shape (`--raw`, `--name-only`,
                // `--name-status`) or derived from the same outer diff the patch
                // body is (`--check` and the stat group), so nothing is left for
                // a later flag to change.
                let rendered = matches!(
                    name,
                    "--raw"
                        | "--name-only"
                        | "--name-status"
                        | "--check"
                        | "--patch-with-raw"
                        | "--patch-with-stat"
                        | "--numstat"
                        | "--shortstat"
                ) || geometry;
                if !writes_nothing && !rendered {
                    opts.defer(unsupported_flag(a));
                }
                if inline.is_none()
                    && (LONG_TAKES_VALUE.contains(&name) || SHORT_TAKES_VALUE.contains(&name))
                {
                    i += 1;
                }
            }
        }
        // Accumulated here rather than in each arm because two dozen spellings
        // share it, most of them reaching the catch-all above. `-s`/`--no-patch`
        // is the one option that *assigns* `output_format`, so it is not listed
        // in [`format_bits`] and its arm has already run.
        if let Some((bits, by_line)) = format_bits(name, inline) {
            output_format |= bits;
            if bits & FMT_DIRSTAT != 0 {
                dirstat_by_line = by_line;
            }
            // Every format but the three `OPT_BIT_F` ones unsets `NO_OUTPUT`.
            if bits & (FMT_NAME | FMT_NAME_STATUS | FMT_CHECKDIFF) == 0 {
                output_format &= !FMT_NO_OUTPUT;
            }
        }
        i += 1;
    }

    // Only the outer diff has anchors: `diffsize()` builds its own zeroed
    // `xpparam_t` (range-diff.c:307) and the inner patches come from a separate
    // `git log`, and neither of those reaches [`diff_pairs::compute_compacted`].
    diff_pairs::set_anchor_texts(anchors);

    // `cmd_log_init_finish()`: with no `--notes`/`--no-notes` of its own, a run
    // whose pretty format is a built-in one — and the inner `git log` uses
    // `--pretty=medium` — renders the default notes tree.
    if !opts.notes.given {
        opts.notes.enable_default();
    }

    // `diff_setup_done()` runs before any revision is resolved: two or more of
    // `--name-only`/`--name-status`/`--check`/`-s` is a fatal (128) here, ahead
    // of the argument-shape (129), `--left-only`/`--right-only` (255) and range
    // (128/255) checks below. Value errors (`--creation-factor`,
    // `--inter-hunk-context`) already returned 129 inside the loop, matching
    // upstream's parse-options-first ordering.
    if (output_format & FMT_EXCLUSIVE).count_ones() >= 2 {
        eprintln!(
            "fatal: options '--name-only', '--name-status', '--check', and '-s' \
             cannot be used together"
        );
        return Ok(ExitCode::from(128));
    }
    // One of those four wipes out every other format (diff.c:5261-5262), which
    // is why `--check` prints no patch even next to an explicit `-p`.
    if output_format & FMT_EXCLUSIVE != 0 {
        output_format &= !FMT_CLEARED_BY_EXCLUSIVE;
    }
    // `flags.quick` becomes `DIFF_FORMAT_NO_OUTPUT` here (diff.c:5348-5352),
    // *after* the test above and after the whole argv has been read — so
    // `--quiet` neither joins that fatal nor loses to a format option that
    // follows it, which is the whole reason it is not folded into `-s`.
    if quick {
        output_format = FMT_NO_OUTPUT;
    }
    // `show_range_diff()`'s fallback (range-diff.c:551-552): a run that named no
    // format at all gets `DIFF_FORMAT_PATCH`. Any format bit at all — even one
    // that writes nothing, like `--summary` — suppresses it, which is why
    // `range-diff --summary` prints pair headers and no bodies.
    if output_format == 0 {
        output_format = FMT_PATCH;
    }
    // `diff_setup_done()` is finished with `output_format`; from here on it is
    // [`flush_pair`]'s dispatch table.
    opts.output_format = output_format;
    opts.dirstat_by_line = dirstat_by_line;
    // The three pickaxe refusals, in `diff_setup_done()`'s own order
    // (diff.c:5263-5273), each a `HAS_MULTI_BITS` test on `pickaxe_opts`.
    for (mask, message) in [
        (
            PICKAXE_KINDS_MASK,
            "options '-G', '-S', and '--find-object' cannot be used together",
        ),
        (
            PICKAXE_G_REGEX_MASK,
            "options '-G' and '--pickaxe-regex' cannot be used together, \
             use '--pickaxe-regex' with '-S'",
        ),
        (
            PICKAXE_ALL_OBJFIND_MASK,
            "options '--pickaxe-all' and '--find-object' cannot be used together, \
             use '--pickaxe-all' with '-G' and '-S'",
        ),
    ] {
        if (pickaxe_mask & mask).count_ones() >= 2 {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
    }
    // `diffcore_pickaxe()` (diffcore-pickaxe.c:233-280): `-G` is always a regex and
    // `-S` a literal unless `--pickaxe-regex`, while `--find-object` wins over both
    // because `pickaxe_match()` tests `o->objfind` first (diffcore-pickaxe.c:140).
    // A pattern that does not compile is `die("invalid regex: …")` from inside
    // `patch_diff()`, with libc's `regerror()` text, which this port cannot
    // reproduce — that one case stays deferred.
    opts.pickaxe = if !find_object_ids.is_empty() {
        Some(super::diff_pickaxe::Kind::ObjFind(find_object_ids))
    } else if let Some(pat) = pickaxe_arg {
        let grep = pickaxe_mask & PICKAXE_KIND_G != 0;
        if !grep && pickaxe_mask & PICKAXE_REGEX == 0 {
            Some(super::diff_pickaxe::Kind::Occurrences(super::diff_pickaxe::Needle::Literal(pat)))
        } else {
            match super::diff_pickaxe::compile_regex(&pat) {
                Ok(re) => {
                    let needle = super::diff_pickaxe::Needle::Regex(re);
                    Some(match grep {
                        true => super::diff_pickaxe::Kind::Grep(needle),
                        false => super::diff_pickaxe::Kind::Occurrences(needle),
                    })
                }
                Err(msg) => {
                    opts.pickaxe_fatal = Some(format!("invalid regex: {msg}"));
                    None
                }
            }
        }
    } else {
        None
    };
    // `--follow` last (diff.c:5364-5365), and unconditionally: range-diff routes
    // every `-- <path>` to `log_arg`, so `diffopt.pathspec` is always empty and
    // `diff_check_follow_pathspec()` always takes its `ps->nr != 1` die.
    if follow {
        eprintln!("fatal: --follow requires exactly one pathspec");
        return Ok(ExitCode::from(128));
    }

    let repo = match repo {
        Some(r) => r,
        None => crate::setup::discover()?,
    };

    // builtin/range-diff.c:89 — "force color when --dual-color was used", applied after
    // `diff_setup_done()` so it overrides `--no-color` and the `color.diff`/`color.ui`
    // config alike. Without it the palette is the ordinary `git_diff_ui_config()` one,
    // which resolves to off whenever stdout is not a terminal.
    let want_color = simple_color == 0 || diff_color::resolve_color(&repo, color_when);
    opts.colors = diff_color::DiffColors::resolve(&repo, want_color);
    // `range_diff_opts.dual_color = simple_color < 1` (builtin/range-diff.c:186):
    // dual unless `--no-dual-color` was spelled out, which is why the *default*
    // colored range-diff is the dual one.
    opts.dual = simple_color < 1;
    opts.extra = move_word
        .resolve(&repo)
        .map_err(|msg| msg.trim_start_matches("fatal: ").to_string());
    // `o->ws_error_highlight`, read only by `emit_line_ws_markup()` and so invisible
    // until color is on. The rule it masks is asked per pair, see [`OuterWs`].
    opts.ws_error_highlight = match ws_error_highlight {
        Some(v) => v,
        None => diff_color::ws_error_highlight_default(&repo).unwrap_or(diff_color::WSEH_NEW),
    };

    // Upstream's order: the argument shape is checked first (a bad shape is 129
    // even when `--left-only --right-only` were also given), and the two-range
    // form resolves each operand through `is_range_diff_range()`, which exits
    // 128 the moment `setup_revisions()` meets a token it cannot resolve.
    let dash_dash = pos.iter().position(|s| s.as_str() == "--");
    let Classified {
        range1,
        range2,
        extra,
    } = match classify(&repo, &pos, dash_dash) {
        Ok(c) => c,
        Err(code) => return Ok(code),
    };
    // `strvec_pushv(&log_arg, argv + …)` (builtin/range-diff.c:128/148/179): the
    // operands the form did not consume, `--` included, follow the passthrough
    // `--notes` spellings and the `--diff-merges` ones (builtin/range-diff.c:93-97).
    let include_merges = !diff_merges_arg.is_empty();
    let log_arg: Vec<String> =
        notes_arg.into_iter().chain(diff_merges_arg).chain(extra.iter().cloned()).collect();

    if opts.left_only && opts.right_only {
        // Upstream's `error()`, whose -1 return becomes git's exit status 255.
        eprintln!("error: options '--left-only' and '--right-only' cannot be used together");
        return Ok(ExitCode::from(255));
    }

    // A run that includes merges hands both ranges to the `git log` children
    // upstream starts (range-diff.c:54-81, see [`read_patches_log`]), oldest
    // range first: each check the branch below emulates is one those logs make
    // themselves, in their own words and order.
    let (mut a, mut b) = if include_merges {
        let a = match read_patches_log(&repo, &range1, &log_arg, &opts.abbrev)? {
            Ok(p) => p,
            Err(code) => return Ok(code),
        };
        let b = match read_patches_log(&repo, &range2, &log_arg, &opts.abbrev)? {
            Ok(p) => p,
            Err(code) => return Ok(code),
        };
        (a, b)
    } else {
        // The inner `git log` opens with `repo_config(git_log_config)` and
        // `repo_init_revisions()`'s `grep_config` pass, so a value they refuse is the log's
        // `fatal:` followed by `could not parse log`, ahead of resolving the range. The
        // parent runs neither, which is why a usage error (`need two commit ranges`)
        // above is never pre-empted by one.
        if let Some(code) = inner_log_config_refusal(&repo, &range1) {
            return Ok(code);
        }

        // Upstream resolves each range by running `git log` over it, oldest range
        // first; a range naming an unknown revision is fatal before any patch is
        // read, and `git log`'s -1 return becomes exit status 255.
        if let Some(code) = inner_log_options(&repo, &range1, &extra, true)? {
            return Ok(code);
        }
        let mut ends1 = match endpoints(&repo, &range1) {
            Ok(e) => walkable(&repo, e),
            Err(_) => return Ok(could_not_parse_log(&repo, &range1)),
        };
        // Everything from the form's consumed count onward — the `--` included — is
        // what upstream hands that same `git log` after its range
        // (`strvec_pushv(&log_arg, argv + …)`, builtin/range-diff.c:128/148/179,
        // spliced in at range-diff.c:71-73). It is resolved here, between the two
        // ranges, because range1's log is the one that meets it first: an operand it
        // rejects is reported against range1, and range2's log never runs.
        let operands = match extra_operands(&repo, &range1, &extra) {
            Ok(e) => e,
            Err(code) => return Ok(code),
        };
        // A pathspec limits both which commits appear and which file sections each
        // rendered patch carries. `setup_revisions()` parses it in range1's log, so
        // one it refuses is that log's `die()`, and range2's never runs.
        let matcher = match build_matcher(&repo, &operands.pathspec) {
            Ok(m) => m,
            Err(e) => match e.downcast::<crate::fatal::Fatal>() {
                Ok(fatal) => {
                    eprintln!("fatal: {fatal}");
                    return Ok(log_parse_failed(&range1));
                }
                Err(e) => return Err(e),
            },
        };
        if let Some(code) = inner_log_options(&repo, &range2, &extra, false)? {
            return Ok(code);
        }
        let mut ends2 = match endpoints(&repo, &range2) {
            Ok(e) => walkable(&repo, e),
            Err(_) => return Ok(could_not_parse_log(&repo, &range2)),
        };
        // range2's log is a *second* process handed the same `log_arg` list, so it
        // resolves every one of those operands over again. That is observable: an
        // operand that is a full-length hex and also a ref name earns
        // `get_oid_basic()`'s `warning: refname … is ambiguous.` once per log, and
        // stock 2.55.0 prints it twice for `range-diff <r1> <r2> <40-hex>`. Resolving
        // once and reusing the ids under-warns by exactly one. The result is
        // discarded — it can only equal the first pass's — for the same reason
        // `notes1` and `notes2` are loaded separately below: what is being reproduced
        // is the second log's side effects, not a second answer.
        if let Err(code) = extra_operands(&repo, &range2, &extra) {
            return Ok(code);
        }
        let extra = operands;

        // The one `log_arg` list is appended to *both* logs, so a revision operand
        // widens each walk alike.
        for (tips, hidden) in [&mut ends1, &mut ends2] {
            tips.extend(extra.tips.iter().copied());
            hidden.extend(extra.hidden.iter().copied());
        }

        let mailmap = crate::mailmap::Mailmap::read(Some(&repo));
        // `--notes[=<ref>]`/`--no-notes` are passed straight to the `git log`
        // upstream runs, so the display refs are the ones that log would have used.
        // Loaded once per range because upstream runs one log per range: a ref that
        // does not resolve warns once for each of them.
        let notes1 = super::notes::load_display(&repo, &opts.notes)?;
        let a = match read_patches(&repo, ends1, &mailmap, matcher.as_ref(), &opts.abbrev, &notes1, &range1)? {
            Ok(p) => p,
            Err(code) => return Ok(code),
        };
        let notes2 = super::notes::load_display(&repo, &opts.notes)?;
        let b = match read_patches(&repo, ends2, &mailmap, matcher.as_ref(), &opts.abbrev, &notes2, &range2)? {
            Ok(p) => p,
            Err(code) => return Ok(code),
        };
        (a, b)
    };

    find_exact_matches(&mut a, &mut b);
    if let Err(msg) = get_correspondences(&mut a, &mut b, opts.creation_factor, opts.max_memory) {
        crate::git_fatal!("{msg}");
    }

    // A deferred (unimplemented) diff option configures the *outer* diff, the
    // diff-of-diffs, and nothing else: `add_diff_options()` binds the whole diff
    // table to `diffopt` (builtin/range-diff.c:83) and only `--notes`,
    // `--diff-merges` and `--remerge-diff` are `OPT_PASSTHRU_ARGV` into the
    // inner `git log`. That outer diff is reached from exactly one place,
    // `patch_diff()`, which `output()` calls only for a *matched* pair
    // (range-diff.c:567-573). So when no pair matched, not one byte of the page
    // can depend on the option, and it is emitted exactly as upstream emits it.
    //
    // For a pair that did match, the question is whether `diff_flush()` writes
    // anything the option could show through. Two ways it does not:
    //
    // * `output_format` asks for nothing this port leaves unrendered — the
    //   `DIFF_FORMAT_PATCH` default, or `DIFF_FORMAT_NO_OUTPUT` from `-s` /
    //   `--quiet`. See [`format_writes`] for the formats that write and the
    //   three that provably never do.
    // * The two patch texts are byte-identical — the `=` pair
    //   `strcmp(a_util->patch, b_util->patch)` reports (range-diff.c:429).
    //   `patch_diff()` still runs, but the filepair it queues has nothing to
    //   report, so the patch itself is empty and so is the stat.
    //
    // Otherwise stop rather than print a diff-of-diffs that ignored the option.
    let observable = b.iter().any(|p| {
        if p.matching < 0 {
            return false;
        }
        let diff_is_empty = a[p.matching as usize].text == p.text;
        // The patch body is this port's own output, so it shows a deferred
        // option only when there is a body to show it in.
        (output_format & FMT_PATCH != 0 && !diff_is_empty)
            || format_writes(output_format, dirstat_by_line, diff_is_empty)
    });
    if let Some(reason) = &opts.deferred {
        if observable {
            crate::git_fatal!("{reason}");
        }
    }

    // `run_diff()` nulls the program unless `--ext-diff` raised `allow_external`
    // (diff.c:5040-5041); `git_diff_ui_config()` is what range-diff reads its
    // configuration through (builtin/range-diff.c:53), so `diff.external` counts.
    // `attr_path` is always `a`, so the driver lookup is the same for every pair.
    let drivers = std::cell::RefCell::new(super::cat_file::Textconv::new(&repo)?);
    let ext_ctx = match opts.allow_external {
        true => Some(super::diff::ext_context(&drivers, super::diff::external_diff_program(&repo)?)),
        false => None,
    };
    let ext_pgm = match &ext_ctx {
        Some(ctx) => diff_pairs::external_for_path(&repo, &drivers, "a".into(), ctx.env.as_ref())
            .map_err(crate::fatal::die)?,
        None => None,
    };
    let ext = match (&ext_ctx, &ext_pgm) {
        (Some(ctx), Some(pgm)) => Some(ExtDiff { repo: &repo, ctx, pgm }),
        _ => None,
    };

    let mut rendered: Vec<u8> = Vec::new();
    // A `die()` inside `patch_diff()` leaves every pair header before it
    // written, so what was rendered goes out ahead of the error.
    let result = output(&mut rendered, &mut a, &b, &opts, ext.as_ref(), &mut OuterWs::new(&repo));

    // Everything upstream writes — the pair headers included — goes to
    // `diffopt.file`, which `--output=<file>` has replaced.
    match opts.output.take() {
        Some(mut file) => {
            file.write_all(&rendered)?;
            file.flush()?;
        }
        None => {
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            out.write_all(&rendered)?;
            out.flush()?;
        }
    }
    result.map(|()| ExitCode::SUCCESS)
}

/// `RANGE_DIFF_CREATION_FACTOR_DEFAULT`'s sibling
/// `CREATION_FACTOR_FOR_THE_SAME_SERIES` (`builtin/log.c`), the factor
/// `format-patch` passes when `--creation-factor` was not given: a rerolled
/// series is expected to be the *same* series, so creations are made expensive
/// enough that almost any pairing is preferred.
pub(super) const CREATION_FACTOR_FOR_THE_SAME_SERIES: i64 = 999;

/// Port of `show_range_diff()` (`range-diff.c`) as `format-patch` calls it:
/// render the diff of the two commit ranges into `out`, with the four-space
/// indent and dual-colour settings `log-tree.c`'s `show_diff_of_diff()` asks for
/// (colour is always off here, which makes dual and simple colouring identical).
///
/// `notes` mirrors `get_notes_args()`: `format-patch` forwards `--no-notes`
/// unless the series itself is rendering notes.
///
/// Both ranges must already be known to resolve; an endpoint that does not is
/// reported the way the inner `git log` reports it and returns the exit code
/// upstream leaves behind.
pub(super) fn show_range_diff(
    repo: &gix::Repository,
    range1: &str,
    range2: &str,
    creation_factor: i64,
    notes_on: bool,
    header_encoding: &str,
    out: &mut Vec<u8>,
) -> Result<std::result::Result<(), ExitCode>> {
    // `get_notes_args()`: `format-patch` forwards a bare `--notes` (the default
    // tree) or `--no-notes`, never an explicit ref.
    let mut notes_opt = super::notes::DisplayOpt::default();
    if notes_on {
        notes_opt.enable_default();
    }
    notes_opt.given = true;
    let opts = Opts {
        creation_factor,
        left_only: false,
        right_only: false,
        notes: notes_opt,
        // `log-tree.c`'s `show_diff_of_diff()` leaves `diffopt.output_format` at
        // zero, which `output()` turns into `DIFF_FORMAT_PATCH`.
        output_format: FMT_PATCH,
        dirstat_by_line: false,
        // `show_range_diff()` is reached from `log-tree.c`, which leaves
        // `range_diff_opts` at its defaults.
        max_memory: MAX_MEMORY_DEFAULT,
        algorithm: Algorithm::Myers,
        indent_heuristic: true,
        ws: diff::Whitespace::Keep,
        func_context: false,
        inter_hunk_ctx: 0,
        ignore_blank_lines: false,
        ignore_lines: Vec::new(),
        context: 3,
        indicators: [b'+', b'-', b' '],
        output: None,
        abbrev: Abbrev::Default,
        deferred: None,
        // `format-patch --range-diff` embeds the range-diff in a patch, which is never
        // colored.
        colors: diff_color::DiffColors::disabled(),
        // `log-tree.c:717` asks for `.dual_color = 1`; with the palette disabled it
        // selects the same (empty) sequences the simple arms would, so the bytes are
        // the same either way.
        dual: true,
        extra: Ok(diff_color::ExtraPaint::default()),
        ws_error_highlight: diff_color::WSEH_NEW,
        pickaxe: None,
        pickaxe_fatal: None,
        orderfile: None,
        nul_terminated: false,
        diff_filter: super::diff_filter::Filter::default(),
        allow_external: false,
        stat_widths: diffstat::StatWidths::plumbing(),
    };
    let ends1 = match endpoints(repo, range1) {
        Ok(e) => walkable(repo, e),
        Err(_) => return Ok(Err(could_not_parse_log(repo, range1))),
    };
    let ends2 = match endpoints(repo, range2) {
        Ok(e) => walkable(repo, e),
        Err(_) => return Ok(Err(could_not_parse_log(repo, range2))),
    };

    let mailmap = crate::mailmap::Mailmap::read(Some(&repo));
    let notes = super::notes::load_display(repo, &opts.notes)?;
    let mut a = match read_patches(repo, ends1, &mailmap, None, &opts.abbrev, &notes, range1)? {
        Ok(p) => p,
        Err(code) => return Ok(Err(code)),
    };
    let mut b = match read_patches(repo, ends2, &mailmap, None, &opts.abbrev, &notes, range2)? {
        Ok(p) => p,
        Err(code) => return Ok(Err(code)),
    };
    // The patches come out of a `git log` child, which takes its output encoding
    // from the configuration alone, but the pair header is `pp_commit_easy()` in
    // format-patch's own process (range-diff.c:463, pretty.c:2315-2316), where
    // `--encoding=` set `get_log_output_encoding()`.
    for patch in a.iter_mut().chain(b.iter_mut()) {
        let mut buffer = repo.find_object(patch.id)?.data.clone();
        super::log::logmsg_reencode(&mut buffer, header_encoding);
        super::log::logmsg_c_string(&mut buffer);
        patch.subject = subject_of(super::log::pp_header_lines(&buffer).1.into());
    }

    find_exact_matches(&mut a, &mut b);
    if let Err(msg) = get_correspondences(&mut a, &mut b, opts.creation_factor, opts.max_memory) {
        crate::git_fatal!("{msg}");
    }
    output(out, &mut a, &b, &opts, None, &mut OuterWs::new(repo))?;
    Ok(Ok(()))
}

/// `prepare_revision_walk()`'s `handle_commit()` pass over a range's pending
/// objects: tags are peeled and trees and blobs are dropped without a word,
/// because the inner `git log` has neither `tree_objects` nor `blob_objects` set.
///
/// It is deliberately not folded into [`endpoints`]: `is_range_diff_range()`
/// counts `revs.pending.nr` *before* this runs, so a `<tree>..<tip>` operand is
/// still a range with one positive and one negative object even though the walk
/// will go on to ignore the tree.
fn walkable(repo: &gix::Repository, ends: (Vec<ObjectId>, Vec<ObjectId>)) -> (Vec<ObjectId>, Vec<ObjectId>) {
    let keep = |ids: Vec<ObjectId>| -> Vec<ObjectId> {
        ids.into_iter().filter_map(|id| crate::objname::walk_pending(repo, id)).collect()
    };
    (keep(ends.0), keep(ends.1))
}

/// Upstream's `usage_msg_opt()`: the reason, a blank line, the synopsis, 129.
fn usage_error(reason: &str) -> ExitCode {
    eprintln!("fatal: {reason}\n");
    eprint!("{USAGE}");
    ExitCode::from(129)
}

/// What `git log <range>` prints when an endpoint names nothing, followed by
/// `builtin/range-diff.c`'s own `error()`. `git log`'s failure is upstream's
/// exit status 255.
///
/// The message is `log`'s own, so it comes from the shared
/// [`super::log::bad_revision_message_in`] rather than being spelled out here:
/// an endpoint that is a full-length hex the repository does not have resolves
/// (see [`crate::objname`]) and reaches `dotdot_missing()`, which names the
/// whole range as `Invalid revision range <a>..<b>` instead of giving the
/// `ambiguous argument` advice.
fn could_not_parse_log(repo: &gix::Repository, range: &str) -> ExitCode {
    eprint!("{}", super::log::bad_revision_message_in(repo, range));
    log_parse_failed(range)
}

/// What the inner `git log` dies with while reading its configuration: `git_log_config()`
/// (builtin/log.c) and then `repo_init_revisions()`'s `grep_config()` pass. `None` when
/// both accept the configuration.
fn inner_log_config_refusal(repo: &gix::Repository, range: &str) -> Option<ExitCode> {
    let refused = crate::log_config::validate_log(repo).and_then(|()| crate::cmd_config::validate_grep_only(repo));
    if let Err(rejection) = refused {
        let fatal = rejection.into_fatal();
        if !fatal.is_empty() {
            eprintln!("fatal: {fatal}");
        }
        return Some(log_parse_failed(range));
    }
    // `cmd_log_init_defaults()` resolves `format.pretty` before the log reads its
    // arguments, so a name that is no format is refused even though the log is given
    // `--pretty=medium` afterwards.
    let snap = repo.config_snapshot();
    if let Some(configured) = snap.string("format.pretty") {
        let spec = gix::bstr::ByteSlice::to_str_lossy(configured.as_ref() as &[u8]);
        if matches!(super::log::get_commit_format(Some(repo), &spec), Ok(None)) {
            eprintln!("fatal: invalid --pretty format: {spec}");
            return Some(log_parse_failed(range));
        }
    }
    // then `log.date`, which `parse_date_format()` refuses by name.
    let configured = snap.string("log.date")?;
    let date = gix::bstr::ByteSlice::to_str_lossy(configured.as_ref() as &[u8]);
    if super::log::parse_date_mode(&date).is_none() {
        eprintln!("fatal: unknown date format {date}");
        return Some(log_parse_failed(range));
    }
    None
}

/// `builtin/range-diff.c`'s own `error()` for a failed inner log, on its own:
/// the caller has already printed whatever that log died with. Upstream's -1
/// return is exit status 255.
/// The words `--end-of-options` lets through to the inner `git log` as options:
/// a range or a forwarded operand that starts with `-` (a branch named `-x`).
///
/// `read_patches()` hands the log `<range> <log_arg>...` (range-diff.c:71-73),
/// and there such a word is an option again. `cmd_log_init_finish()` runs its own
/// table and then `setup_revisions()` (builtin/log.c:309-320), and the first word
/// neither claims is `die(_("unrecognized argument: %s"), argv[1])` — after every
/// revision on the line has resolved — which range-diff reports as
/// `could not parse log` at 255. A word either does claim would change what the
/// log produces, which this port does not reproduce, so it stops on it instead.
///
/// `forwarded` says whether this log is the first to meet the forwarded operands:
/// a word among them that is left over fails range1's log, before range2's runs.
/// `None` when nothing is left over.
fn inner_log_options(
    repo: &gix::Repository,
    range: &str,
    extra: &[String],
    forwarded: bool,
) -> Result<Option<ExitCode>> {
    let is_option = |word: &str| word.len() > 1 && word.starts_with('-');
    let mut words: Vec<String> = vec![range.to_string()];
    if forwarded {
        // `setup_revisions()` reads options only up to the `--` it cut off.
        words.extend(extra.iter().take_while(|w| w.as_str() != "--").cloned());
    }
    // `cmd_log_init_finish()`'s own options (builtin/log.c:280-302).
    const LOG_OWN: [&str; 9] = [
        "quiet",
        "source",
        "use-mailmap",
        "mailmap",
        "i-still-use-this",
        "clear-decorations",
        "decorate-refs",
        "decorate-refs-exclude",
        "decorate",
    ];
    let mut counts = crate::revopt::Counts::default();
    let mut diff = super::diff_opt_parse::DiffOpts::default();
    let mut leftover: Option<String> = None;
    for at in 0..words.len() {
        let word = words[at].as_str();
        if !is_option(word) {
            continue;
        }
        let long = word.strip_prefix("--").map(|l| l.split_once('=').map_or(l, |(n, _)| n));
        let log_own = match long {
            Some(name) => LOG_OWN.contains(&name.strip_prefix("no-").unwrap_or(name)),
            None => matches!(word.as_bytes()[1], b'q' | b'L'),
        };
        if log_own || word == "--end-of-options" {
            bail!(unsupported_flag(word));
        }
        match super::bundle::claim_revision_opt(repo, &words, at, &mut counts, &mut diff) {
            Ok(super::bundle::Claimed::Yes { .. }) => bail!(unsupported_flag(word)),
            // Left over as `diff_opt_parse()` left it in argv: a cluster it stopped
            // part-way through is the rest of the cluster (`-p..x` is `-..x`).
            Ok(super::bundle::Claimed::No) => {
                let left = diff.rewritten_arg.take();
                leftover.get_or_insert_with(|| left.unwrap_or_else(|| word.to_string()));
            }
            Err(_) => return Ok(Some(log_parse_failed(range))),
        }
    }
    let Some(leftover) = leftover else {
        return Ok(None);
    };
    // The revisions on the line still resolve first.
    if !is_option(range) && endpoints(repo, range).is_err() {
        return Ok(Some(could_not_parse_log(repo, range)));
    }
    if forwarded {
        let operands: Vec<String> = extra.iter().enumerate()
            .filter(|(n, w)| !is_option(w) || extra[..*n].iter().any(|s| s == "--"))
            .map(|(_, w)| w.clone())
            .collect();
        if let Err(code) = extra_operands(repo, range, &operands) {
            return Ok(Some(code));
        }
    }
    eprintln!("fatal: unrecognized argument: {leftover}");
    Ok(Some(log_parse_failed(range)))
}

fn log_parse_failed(range: &str) -> ExitCode {
    eprintln!("error: could not parse log for '{range}'");
    ExitCode::from(255)
}

/// A parse-options value error: `error: <reason>` on stderr, exit 129, and —
/// unlike [`usage_error`] — no synopsis, because parse-options reports these
/// value failures with a bare `error()` and no `usage_with_options()` call.
fn option_error(reason: &str) -> ExitCode {
    eprintln!("error: {reason}");
    ExitCode::from(129)
}

/// parse-options' required-value fetch for a long option: the attached
/// `=<value>` if there is one, else the next argv element (consumed), else the
/// 129 ``error: option `<name>' requires a value``.
///
/// `name` arrives spelled with its leading `--`, which the message drops.
fn required_value(
    args: &[String],
    i: &mut usize,
    name: &str,
    inline: Option<&str>,
) -> std::result::Result<String, ExitCode> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    *i += 1;
    match args.get(*i) {
        Some(v) => Ok(v.clone()),
        None => Err(option_error(&format!(
            "option `{}' requires a value",
            name.trim_start_matches('-')
        ))),
    }
}

/// The bare `strerror` text of an I/O failure: Rust appends ` (os error <n>)` to
/// the system message, which git's `%s` of `strerror(errno)` never prints.
fn io_reason(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.find(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

/// The errno `git_parse_unsigned()` sets, which parse-options turns into two
/// different messages: `EINVAL` (malformed) and `ERANGE` (out of bounds).
pub(super) enum MagnitudeError {
    /// `EINVAL`: not a non-negative integer with an optional k/m/g suffix.
    Invalid,
    /// `ERANGE`: parsed, but overflowed `uintmax_t` or exceeded the bound.
    Range,
}

/// Port of `get_unit_factor()` (`parse.c`): the k/m/g suffix multiplier, `1` for
/// no suffix, `None` for anything else. `strcasecmp` compares the whole
/// remainder, so only an exact `k`/`m`/`g` (any case) is a unit.
fn get_unit_factor(end: &[u8]) -> Option<u64> {
    if end.is_empty() {
        Some(1)
    } else if end.eq_ignore_ascii_case(b"k") {
        Some(1024)
    } else if end.eq_ignore_ascii_case(b"m") {
        Some(1024 * 1024)
    } else if end.eq_ignore_ascii_case(b"g") {
        Some(1024 * 1024 * 1024)
    } else {
        None
    }
}

/// Port of `git_parse_unsigned()` (`parse.c`) with `OPTION_UNSIGNED`'s bound
/// applied: `value` is a non-negative integer with an optional k/m/g suffix,
/// capped at `max`. The C reads `strtoumax(value, &end, 0)` — base auto-detect,
/// so `0x…` is hex and a leading `0` is octal — after rejecting any string
/// containing `-` (which `strtoumax` would otherwise accept), then multiplies by
/// the unit factor and range-checks. `errno` maps to [`MagnitudeError`].
fn git_parse_unsigned(value: &str, max: u64) -> Result<u64, MagnitudeError> {
    let bytes = value.as_bytes();
    // `if (strchr(value, '-'))` — a minus sign anywhere is rejected up front.
    if bytes.contains(&b'-') {
        return Err(MagnitudeError::Invalid);
    }

    // `strtoumax(value, &end, 0)`: skip leading isspace, an optional `+`, then
    // pick the base from a `0x`/`0` prefix.
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'+' {
        i += 1;
    }
    let (base, digits_start): (u64, usize) = if i < bytes.len() && bytes[i] == b'0' {
        if bytes.get(i + 1).is_some_and(|&b| b == b'x' || b == b'X')
            && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            (16, i + 2)
        } else {
            // A leading `0` is octal; the `0` itself is a valid octal digit, so
            // a bare `0` parses as zero.
            (8, i)
        }
    } else {
        (10, i)
    };

    let mut end = digits_start;
    let mut val: u128 = 0;
    let mut overflow = false;
    while end < bytes.len() {
        let digit = match bytes[end] {
            b'0'..=b'9' => u64::from(bytes[end] - b'0'),
            b'a'..=b'f' => u64::from(bytes[end] - b'a') + 10,
            b'A'..=b'F' => u64::from(bytes[end] - b'A') + 10,
            _ => break,
        };
        if digit >= base {
            break;
        }
        val = val * u128::from(base) + u128::from(digit);
        if val > u128::from(u64::MAX) {
            overflow = true;
        }
        end += 1;
    }
    // `if (end == value)` — no digits at all is malformed.
    if end == digits_start {
        return Err(MagnitudeError::Invalid);
    }
    // `strtoumax` sets `ERANGE` when the value overflows `uintmax_t`.
    if overflow {
        return Err(MagnitudeError::Range);
    }

    let factor = get_unit_factor(&bytes[end..]).ok_or(MagnitudeError::Invalid)?;
    // `unsigned_mult_overflows(factor, val) || factor * val > max`.
    match (val as u64).checked_mul(factor) {
        Some(product) if product <= max => Ok(product),
        _ => Err(MagnitudeError::Range),
    }
}

/// Port of `git_parse_signed()` (`parse.c`) as `OPTION_INTEGER` reaches it: a
/// signed integer with an optional k/m/g suffix, range-checked against
/// `[min, max]`.
///
/// The C is `strtoimax(value, &end, 0)` — leading whitespace skipped, an
/// optional sign, then base 16 for a `0x` prefix, base 8 for a leading `0` and
/// base 10 otherwise — followed by `parse_unit_factor(end, &factor)` on whatever
/// is left, so a trailing space is malformed while a leading one is not, and
/// `0x10` is 16 while `09` is not a number at all. An overflow of `intmax_t`, an
/// overflowing multiply by the unit factor, and a product outside the option's
/// own bounds are all `ERANGE`, which parse-options reports as the same
/// `value <v> for option … not in range [<min>,<max>]`.
///
/// Unlike [`git_parse_unsigned`] a `-` is not rejected up front: it is the sign
/// `strtoimax` accepts, so `--creation-factor=-1k` is -1024.
pub(super) fn git_parse_signed(value: &str, min: i64, max: i64) -> Result<i64, MagnitudeError> {
    let bytes = value.as_bytes();

    // `strtoimax(value, &end, 0)`: skip leading isspace, take an optional sign,
    // then pick the base from a `0x`/`0` prefix.
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let negative = match bytes.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let (base, digits_start): (i128, usize) = if bytes.get(i) == Some(&b'0') {
        if bytes.get(i + 1).is_some_and(|&b| b == b'x' || b == b'X')
            && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            (16, i + 2)
        } else {
            // A leading `0` is octal; the `0` itself is a valid octal digit, so
            // a bare `0` parses as zero.
            (8, i)
        }
    } else {
        (10, i)
    };

    let mut end = digits_start;
    // Accumulated as a magnitude so that `i64::MIN` is representable, and in
    // `i128` so the `ERANGE` test is a comparison rather than a wrapping add.
    let mut magnitude: i128 = 0;
    let mut overflow = false;
    while end < bytes.len() {
        let digit = i128::from(match bytes[end] {
            b'0'..=b'9' => bytes[end] - b'0',
            b'a'..=b'f' => bytes[end] - b'a' + 10,
            b'A'..=b'F' => bytes[end] - b'A' + 10,
            _ => break,
        });
        if digit >= base {
            break;
        }
        magnitude = magnitude * base + digit;
        if magnitude > i128::from(i64::MAX) + 1 {
            overflow = true;
            magnitude = i128::from(i64::MAX) + 1;
        }
        end += 1;
    }
    // `if (end == value)` — no digits at all is malformed.
    if end == digits_start {
        return Err(MagnitudeError::Invalid);
    }
    // `strtoimax` sets `ERANGE` outside `[INTMAX_MIN, INTMAX_MAX]`.
    let signed = if negative { -magnitude } else { magnitude };
    if overflow || signed > i128::from(i64::MAX) || signed < i128::from(i64::MIN) {
        return Err(MagnitudeError::Range);
    }

    let factor = i128::from(get_unit_factor(&bytes[end..]).ok_or(MagnitudeError::Invalid)?);
    let product = signed * factor;
    if product < i128::from(min) || product > i128::from(max) {
        return Err(MagnitudeError::Range);
    }
    Ok(product as i64)
}


/// `find_unique_abbrev()`: the abbreviated id printed in a pair header. With no
/// `--abbrev`/`--no-abbrev`, gitoxide's `shorten()` applies `core.abbrev` (the 7
/// default). Otherwise probe from the requested minimum length upward for the
/// shortest hex prefix that resolves unambiguously to this commit — the value
/// git's `find_unique_abbrev(oid, len)` returns — falling back to the full id.
fn abbrev_id(repo: &gix::Repository, id: ObjectId, abbrev: &Abbrev) -> Result<String> {
    match abbrev {
        Abbrev::Default => Ok(id.attach(repo).shorten()?.to_string()),
        Abbrev::Len(min) => {
            let hex = id.to_hex().to_string();
            let min = (*min).clamp(4, hex.len());
            for len in min..hex.len() {
                if let Ok(found) = repo.rev_parse_single(&hex[..len]) {
                    if found.detach() == id {
                        return Ok(hex[..len].to_string());
                    }
                }
            }
            Ok(hex)
        }
    }
}

// ---------------------------------------------------------------------------
// Argument dispatch (builtin/range-diff.c)
// ---------------------------------------------------------------------------

/// A resolved argument shape: the two ranges to compare and the trailing
/// operands (from the form's consumed count on, including any `--`) that
/// upstream forwards to the inner `git log`.
struct Classified {
    range1: String,
    range2: String,
    extra: Vec<String>,
}

/// The three answers `is_range_diff_range()` can give, distinguishing "resolves
/// but is not a range" from "does not resolve at all", because upstream turns
/// the latter into a fatal `bad revision` (exit 128) rather than a fall-through.
pub(super) enum RangeKind {
    /// Both a positive and a negative endpoint: a range.
    Range,
    /// Resolves, but not to a range (a plain committish such as `main`).
    NotRange,
    /// `setup_revisions()` could not resolve a token — upstream dies here.
    Bad,
}

/// Upstream's argument classification (`cmd_range_diff`), transcribed with its
/// exact precedence: three committishes, then two commit ranges, then one
/// symmetric range, then the `need two commit ranges` usage error. `Err(code)`
/// carries an already-reported exit status — a usage error (129) or, when a
/// two-range operand fails to resolve, `is_range_diff_range()`'s fatal 128.
///
/// `dash_dash` is the index of the first `--` in `pos` (or `None`). When it is
/// present it *forces* one of the three forms by position exactly as upstream
/// does, validating the operands and reporting the matching message.
fn classify(
    repo: &gix::Repository,
    pos: &[String],
    dash_dash: Option<usize>,
) -> Result<Classified, ExitCode> {
    let argc = pos.len();

    // Three committishes: `<base> <old-tip> <new-tip>`.
    if dash_dash == Some(3)
        || (dash_dash.is_none()
            && argc > 2
            && committish(repo, &pos[0])
            && committish(repo, &pos[1])
            && committish(repo, &pos[2]))
    {
        if dash_dash.is_some() {
            for token in &pos[..3] {
                if !committish(repo, token) {
                    return Err(usage_error(&format!("not a revision: '{token}'")));
                }
            }
        }
        let offset = dash_dash.unwrap_or(3);
        return Ok(Classified {
            range1: format!("{}..{}", pos[0], pos[1]),
            range2: format!("{}..{}", pos[0], pos[2]),
            extra: pos[offset..].to_vec(),
        });
    }

    // Two commit ranges. Auto-detection resolves each operand up front; a token
    // `setup_revisions()` cannot parse is fatal (`bad revision`, 128) rather
    // than a fall-through, and the second operand is only consulted when the
    // first is a range (upstream's `&&` short-circuit).
    let two_ranges = if dash_dash == Some(2) {
        true
    } else if dash_dash.is_none() && argc > 1 {
        match is_range_diff_range(repo, &pos[0]) {
            RangeKind::Bad => return Err(bad_revision(repo, &pos[0])),
            RangeKind::NotRange => false,
            RangeKind::Range => match is_range_diff_range(repo, &pos[1]) {
                RangeKind::Bad => return Err(bad_revision(repo, &pos[1])),
                RangeKind::NotRange => false,
                RangeKind::Range => true,
            },
        }
    } else {
        false
    };
    if two_ranges {
        if dash_dash.is_some() {
            for token in &pos[..2] {
                match is_range_diff_range(repo, token) {
                    RangeKind::Bad => return Err(bad_revision(repo, token)),
                    RangeKind::NotRange => {
                        return Err(usage_error(&format!("not a commit range: '{token}'")))
                    }
                    RangeKind::Range => {}
                }
            }
        }
        let offset = dash_dash.unwrap_or(2);
        return Ok(Classified {
            range1: pos[0].clone(),
            range2: pos[1].clone(),
            extra: pos[offset..].to_vec(),
        });
    }

    // One symmetric range: `<old-tip>...<new-tip>`, either side defaulting to
    // `HEAD`. Upstream detects this with a raw `strstr(argv[0], "...")`, so the
    // endpoints are validated later by the range resolution, not here.
    if dash_dash == Some(1) || (dash_dash.is_none() && argc > 0 && pos[0].contains("...")) {
        if dash_dash.is_some() && !pos[0].contains("...") {
            return Err(usage_error(&format!("not a symmetric range: '{}'", pos[0])));
        }
        let spec = &pos[0];
        let dots = spec.find("...").expect("symmetric form has ...");
        let a = if dots == 0 { "HEAD" } else { &spec[..dots] };
        let b = if spec.len() > dots + 3 {
            &spec[dots + 3..]
        } else {
            "HEAD"
        };
        let offset = dash_dash.unwrap_or(1);
        return Ok(Classified {
            range1: format!("{b}..{a}"),
            range2: format!("{a}..{b}"),
            extra: pos[offset..].to_vec(),
        });
    }

    Err(usage_error("need two commit ranges"))
}

/// `repo_get_oid_committish()`: does `spec` name an object at all?
///
/// Never fatal — a miss is reported as `false`, matching upstream's use of the
/// return value as a mere predicate in the three-committish test.
///
/// The name is resolved, never peeled. `repo_get_oid_committish()` is
/// `repo_get_oid_with_context(…, GET_OID_COMMITTISH, …)`, and that flag steers
/// how a *short* or `@{…}` name is disambiguated; it does not reject a name that
/// resolves to a tree or a blob. So stock 2.55.0 reads `range-diff <tree> <a>
/// <b>` as the three-committish form and renders it, while peeling here refused
/// the same command line as `need two commit ranges`. Resolution — and the
/// `get_oid_basic()` ambiguity warning that comes with it — is
/// [`crate::objname::resolve`]'s, shared with every other command that takes an
/// object name from argv.
///
/// The operand reaches that call **as typed**, and that is the one place this
/// differs from every *revision* operand in the file. The `^` exclusion mark
/// belongs to `revision.c`:
///
/// ```c
/// if (*arg == '^') {
///         local_flags = UNINTERESTING | BOTTOM;
///         arg++;
/// }
/// ```
///
/// `cmd_range_diff()` calls `repo_get_oid_committish()` directly, so no such
/// strip happens and `object-name.c` sees the leading `^`. Nothing there has a
/// form for it: `get_oid_basic()` measures one character too many for its
/// full-hex branch — taking the `warning: refname … is ambiguous.` with it —
/// `peel_onion()` and the `~<n>`/`^<n>` suffix rule both look at the *tail*, and
/// `repo_dwim_ref()` cannot match because `check_refname_format()` bans `^` in a
/// ref name. The answer is a silent `false`, which is why stock says nothing for
/// `range-diff ^<40-hex> <a> <b>` while handing the same operand to `git log` —
/// where the mark *is* stripped first — warns once.
fn committish(repo: &gix::Repository, spec: &str) -> bool {
    if spec.starts_with('^') {
        return false;
    }
    crate::objname::resolve(repo, spec).is_some()
}

/// `is_range_diff_range()`: run `spec` through the same resolution `git log`
/// uses and classify the result. An unresolvable token is [`RangeKind::Bad`],
/// which the caller turns into upstream's fatal `bad revision` (exit 128); a
/// resolved spec is a [`RangeKind::Range`] when it carries both a positive tip
/// and a hidden negative endpoint, and [`RangeKind::NotRange`] otherwise. This
/// recognises every spelling gitoxide's rev-parse does, so `<rev>^!` and
/// `<rev>^@` are handled alongside `<a>..<b>` and `<a>...<b>`.
///
/// ```c
/// if (setup_revisions(3, argv, &revs, NULL) == 1) {
///         for (i = 0; i < revs.pending.nr; i++)
///                 if (revs.pending.objects[i].item->flags & UNINTERESTING)
///                         negative++;
///                 else
///                         positive++;
/// }
/// …
/// return negative > 0 && positive > 0;
/// ```
///
/// The count walks the *pending list*, but `UNINTERESTING` is a bit on the
/// `struct object` each entry points at — not on the entry. So when both
/// endpoints name the same object the two entries are the same object, and
/// `handle_dotdot_1()`'s
///
/// ```c
/// a_obj->flags |= a_flags;
/// b_obj->flags |= flags;
/// ```
///
/// leaves that one object `UNINTERESTING` (`b_obj->flags |= 0` cannot clear what
/// the line above set). `<x>..<x>` is therefore `negative == 2, positive == 0` —
/// **not** a range — and stock answers `fatal: need two commit ranges` for
/// `range-diff HEAD..HEAD <a>..<b>`. The symmetric spelling reaches the same
/// place by a different route: `repo_get_merge_bases(a, a)` is `a` itself, and
/// `add_pending_commit_list(revs, exclude, flags_exclude)` marks it before
/// `a_flags`/`flags` are applied.
///
/// Modelled here by treating an id that appears on both sides as the single
/// object it is: the tips that are also hidden count as negative.
fn is_range_diff_range(repo: &gix::Repository, spec: &str) -> RangeKind {
    is_range_diff_range_flagged(repo, spec, &std::collections::HashSet::new())
}

/// [`is_range_diff_range`] in a process whose objects already carry flags: `UNINTERESTING`
/// is a bit on the `struct object`, so a commit an earlier walk in the same process
/// painted (`flagged`) counts as negative whichever side of `spec` names it.
/// `format-patch --range-diff` asks after its own walk (builtin/log.c:2395-2400), so
/// a `<prev>` whose tip that walk excluded is no range.
pub(super) fn is_range_diff_range_flagged(
    repo: &gix::Repository,
    spec: &str,
    flagged: &std::collections::HashSet<ObjectId>,
) -> RangeKind {
    // A word only `--end-of-options` lets through: `setup_revisions()` reads it
    // as an option, so it pends nothing whether `handle_revision_opt()` claims it
    // or leaves it over.
    if spec.len() > 1 && spec.starts_with('-') {
        return RangeKind::NotRange;
    }
    match endpoints(repo, spec) {
        Ok((tips, hidden)) => {
            let positive = tips.iter().filter(|id| !hidden.contains(id) && !flagged.contains(*id)).count();
            let negative = tips.len() + hidden.len() - positive;
            if positive > 0 && negative > 0 {
                RangeKind::Range
            } else {
                RangeKind::NotRange
            }
        }
        Err(_) => RangeKind::Bad,
    }
}

/// Upstream's fatal, exit 128, for a token `is_range_diff_range()` could not
/// turn into a range.
///
/// `is_range_diff_range()` hands `setup_revisions()` an argument vector that
/// ends in a literal `--` (range-diff.c), and `setup_revisions()` scans the
/// whole vector for one before it resolves anything — so `seen_dashdash` is
/// already set when a token fails, and the ending is
/// `die(_("bad revision '%s'"), arg)` rather than `verify_filename()`'s
/// `ambiguous argument` advice.
///
/// The exception is a token `handle_revision_arg()` dies *inside* — a range
/// whose endpoints resolve but whose objects are not in the database
/// (`dotdot_missing()`), or a single name `get_reference()` reports as
/// `bad object`. Both are reached because `get_oid_basic()` decodes a
/// full-length hex without consulting the object database, and both are asked of
/// [`super::log::early_revision_fatal`], which is where that pair of endings
/// lives for every command with a filename fallback. `cant_be_filename` is true
/// here: `is_range_diff_range()` hands `setup_revisions()` a `--` of its own, so
/// the operand can never be re-read as a path.
pub(super) fn bad_revision(repo: &gix::Repository, spec: &str) -> ExitCode {
    if let Some(fatal) = super::log::early_revision_fatal(repo, spec, true) {
        eprint!("{fatal}");
        return ExitCode::from(128);
    }
    eprintln!("fatal: bad revision '{spec}'");
    ExitCode::from(128)
}

/// What the operands trailing the chosen argument form contribute to the walk.
///
/// They are not range-diff's own: upstream collects them into `log_arg` and hands
/// them to the inner `git log` of *each* range, so they read as ordinary `git log`
/// operands — more revisions, or a pathspec.
struct ExtraOperands {
    /// Positive endpoints, added to the tips of both ranges.
    tips: Vec<ObjectId>,
    /// Negative endpoints, added to the hidden set of both ranges.
    hidden: Vec<ObjectId>,
    /// The pathspec limiting both ranges.
    pathspec: Vec<String>,
}

/// Resolve the trailing operands the way `setup_revisions()` resolves them, and
/// report a rejection the way the inner `git log` for `range` would: the message
/// that log dies with, then `range-diff`'s own `could not parse log`, at 255.
///
/// The three outcomes, in `setup_revisions()`'s own order:
///
/// * `--` ends the revisions; everything after it is a pathspec, and none of it
///   is checked against the worktree.
/// * A token that resolves is another revision — but `verify_non_filename()`
///   refuses it when a file by that name also exists, because git will not guess
///   which was meant.
/// * The first token that does not resolve turns itself and every token after it
///   into the pathspec, provided each of them can be a path
///   (`for (j = i; j < argc; j++) verify_filename(…)`). A token starting with `^`
///   is exempt: it was explicitly negative, so it has no path reading to fall
///   back on and is a fatal `bad revision` instead.
fn extra_operands(
    repo: &gix::Repository,
    range: &str,
    extra: &[String],
) -> std::result::Result<ExtraOperands, ExitCode> {
    let mut out = ExtraOperands {
        tips: Vec::new(),
        hidden: Vec::new(),
        pathspec: Vec::new(),
    };
    for (n, arg) in extra.iter().enumerate() {
        if arg == "--" {
            out.pathspec = extra[n + 1..].to_vec();
            return Ok(out);
        }
        match endpoints(repo, arg) {
            Ok((tips, hidden)) => {
                if let Some(msg) = crate::setup::verify_non_filename(repo, arg) {
                    eprintln!("fatal: {msg}");
                    return Err(log_parse_failed(range));
                }
                out.tips.extend(tips);
                out.hidden.extend(hidden);
            }
            Err(_) => {
                // `handle_revision_arg()` has two endings that die *inside* it,
                // so the token never reaches either fallback below:
                // `dotdot_missing()` and `get_reference()`'s `bad object`.
                // `cant_be_filename` is false — these operands trail the ranges on
                // the inner `git log`, with no `--` in front of them — so a name
                // that is also a working-tree path is reported as "both revision
                // and filename" instead. Asked once and kept: the helper resolves
                // the name to answer, and git resolves an operand once.
                if let Some(message) = super::log::early_revision_fatal(repo, arg, false) {
                    eprint!("{message}");
                    return Err(log_parse_failed(range));
                }
                if arg.starts_with('^') {
                    eprintln!("fatal: bad revision '{arg}'");
                    return Err(log_parse_failed(range));
                }
                for (j, rest) in extra[n..].iter().enumerate() {
                    if let Some(msg) = crate::setup::verify_filename(rest, j == 0) {
                        eprintln!("fatal: {msg}");
                        return Err(log_parse_failed(range));
                    }
                }
                out.pathspec = extra[n..].to_vec();
                return Ok(out);
            }
        }
    }
    Ok(out)
}

/// The pathspec limiter, shared with every other verb.
type PathMatcher = super::log::PathspecMatcher;

/// Build the pathspec limiter, or `None` when there is nothing to limit — an
/// empty spec, or no spec at all, means every commit and every file section.
fn build_matcher(repo: &gix::Repository, pathspec: &[String]) -> Result<Option<PathMatcher>> {
    if pathspec.is_empty() || pathspec.iter().any(String::is_empty) {
        return Ok(None);
    }
    // The inner `git log` starts where `setup_git_directory()` left range-diff:
    // discovery walks up to the top of the work tree and stays there
    // (setup.c:1268-1272), so `-- <path>` names a path from the top, not from
    // the directory the command was run in. The matcher is built there, from a
    // handle opened there.
    if let (Some(top), Ok(Some(prefix))) = (repo.workdir(), repo.prefix()) {
        if !prefix.as_os_str().is_empty() {
            let cwd = std::env::current_dir()?;
            std::env::set_current_dir(top)?;
            let matcher = crate::setup::discover()
                .map_err(anyhow::Error::from)
                .and_then(|at_top| PathMatcher::new(&at_top, pathspec));
            std::env::set_current_dir(cwd)?;
            return Ok(Some(matcher?));
        }
    }
    Ok(Some(PathMatcher::new(repo, pathspec)?))
}

/// Split a range into the tips it includes and the commits it hides.
///
/// `<a>..<b>` hides `a` and includes `b`; `<a>...<b>` includes both and hides
/// their merge bases, matching how `git log` resolves the same spelling. Any
/// other spelling gitoxide's rev-parse understands — `<rev>^!` (the commit with
/// its parents hidden), `<rev>^@` (only the parents), a bare committish, or
/// `^<rev>` — is mapped to the same tip/hidden split so the classifier can see
/// it as a range and the walk can traverse it. An unresolvable spec is an
/// error, which upstream reports as a `git log` failure.
fn endpoints(repo: &gix::Repository, spec: &str) -> Result<(Vec<ObjectId>, Vec<ObjectId>)> {
    // The two `..` spellings are `handle_dotdot_1()`'s, so ask
    // [`crate::objname`] rather than re-deriving them. What comes back is the
    // *pending* object of each endpoint, of whatever type — only the symmetric
    // form type-checks — because `is_range_diff_range()` counts
    // `revs.pending.nr` before `prepare_revision_walk()` has dropped anything,
    // and [`walkable`] is what applies the drop for the callers that walk.
    // `handle_dotdot_1()` resolves both endpoints through
    // `get_oid_with_context()` before it looks either of them up, so that pair of
    // calls is where an endpoint that is a full-length hex *and* a ref name earns
    // its `warning: refname … is ambiguous.`. [`crate::objname::dotdot`] itself is
    // quiet: it is a classifier, asked again by every caller that then wants to
    // diagnose what it classified.
    crate::objname::warn_dotdot_endpoints(repo, spec);
    match crate::objname::dotdot(repo, spec) {
        crate::objname::Dotdot::Ok { a, b } => {
            let symmetric = crate::objname::split_range(spec)
                .expect("a resolved range has a separator")
                .symmetric;
            if !symmetric {
                return Ok((vec![b], vec![a]));
            }
            let bases: Vec<ObjectId> =
                repo.merge_bases_many(a, &[b])?.into_iter().map(|id| id.detach()).collect();
            return Ok((vec![a, b], bases));
        }
        // `dotdot_missing()`. Deliberately *not* rendered here: every one of this
        // function's four callers discards the `Err` and re-reports through
        // `could_not_parse_log()` → [`super::log::bad_revision_message_in`],
        // which is the only path that also emits the `error: object … is a …`
        // notes `lookup_commit_reference()` prints ahead of the fatal. A second
        // copy of the wording built here would be a string nothing prints and no
        // test can pin — and the copy that used to stand in this spot proved the
        // point by drifting: it passed `symmetric: false` unconditionally, so it
        // called an `<a>...<b>` an `Invalid revision range` where git says
        // `Invalid symmetric difference expression`, for years, invisibly. What
        // the `Err` carries is only what a `Result` must carry.
        crate::objname::Dotdot::Missing { .. } => {
            return Err(anyhow!("{spec}: endpoints resolve but their objects are missing"));
        }
        // `handle_dotdot()` returned non-zero, so the token is not a range at
        // all and the spellings below get their turn — exactly as
        // `handle_revision_arg_1()` falls through.
        crate::objname::Dotdot::NotARange => {}
    }

    // No range: `handle_revision_arg_1()` (revision.c:2186-2216) tries its
    // parent marks next and then resolves what is left as a single name. The
    // marks are its own grammar, not the revision parser's, so a range that
    // `handle_dotdot()` refused stays refused: `main..v1^@` hands
    // `add_parents_only()` the name `main..v1`, which `repo_get_oid_committish()`
    // cannot resolve, and `get_oid_with_context()` then fails on the whole word —
    // `bad revision 'main..v1^@'`, where gitoxide's rev-parse read a range.
    //
    // The single `get_oid_basic()` call this operand reaches is the other
    // place the ambiguity warning is due. It is asked of [`crate::objname`]
    // rather than of the resolution below, which runs quiet: the helper peels
    // the `~<n>`/`^<n>`/`^{…}`/`:<path>` suffixes the way `get_oid_1()` does
    // before deciding, and git resolves an operand once.
    // The mark comes off first: `handle_revision_arg_1()` advances past a leading
    // `^` before `get_oid_with_context()` sees the name, so `get_oid_basic()`
    // measures `<40-hex>` rather than `^<40-hex>` and takes its full-hex branch.
    // `repo_get_oid()` performs no such strip, which is why
    // [`crate::objname::ambiguity_base`] does not either.
    crate::objname::warn_ambiguous_refname(repo, crate::objname::uninteresting_mark(spec).0);
    let _quiet = crate::objname::AmbiguityWarnings::off();
    let mut tips = Vec::new();
    let mut hidden = Vec::new();
    // `<rev>^@` pends the parents alone and claims the operand, while `<rev>^!`
    // and `<rev>^-<n>` pend the selected parents with
    // `flags ^ (UNINTERESTING | BOTTOM)` and put the truncated name back into
    // `arg` for the single-name path below. See [`crate::objname::parents_only`]
    // for the C.
    let spec: &str = match crate::objname::parents_only(spec) {
        crate::objname::ParentsOnly::Absent => spec,
        // `strtol_i()` refused the `<n>` before `add_parents_only()` was
        // reached: `ret = -1`, nothing resolved and nothing pended.
        crate::objname::ParentsOnly::BadParent => return Err(anyhow!("bad revision '{spec}'")),
        crate::objname::ParentsOnly::Mark { base, nth, replaces } => {
            let mut queued: Vec<(ObjectId, bool)> = Vec::new();
            let mut queue = |_name: &str, id: ObjectId, not: bool| queued.push((id, not));
            match crate::objname::add_parents_only(repo, base, !replaces, nth, &mut queue) {
                // `get_reference()`'s `die(_("bad object %s"), name)`; the
                // callers render it through [`super::log::early_revision_fatal`].
                crate::objname::Parents::BadObject => {
                    return Err(anyhow!("bad object {}", crate::objname::uninteresting_mark(base).0));
                }
                // `return 0` leaves `arg` alone, so the operand keeps its mark
                // and cannot resolve below.
                crate::objname::Parents::None => spec,
                crate::objname::Parents::Queued => {
                    for (id, not) in queued {
                        if not {
                            hidden.push(id);
                        } else {
                            tips.push(id);
                        }
                    }
                    // `^@` returned 0 the moment its parents were pended.
                    if replaces {
                        return Ok((tips, hidden));
                    }
                    base
                }
            }
        }
    };
    // `if (*arg == '^') { local_flags = UNINTERESTING | BOTTOM; arg++; }`, then
    // `get_oid_with_context()` on what is left. A name of exactly `hexsz` hex
    // digits **is** the object id, decoded by `get_oid_basic()` without the
    // object database or the ref store being consulted, and `get_reference()`
    // then dies `bad object` for an id the repository lacks — where a fallback
    // to a ref of the same name would walk that ref's history.
    let (bare, negative) = crate::objname::uninteresting_mark(spec);
    let id = match crate::objname::full_hex(repo, bare) {
        Some(id) => {
            // `get_reference()`: `parse_object()` or `die("bad object %s", name)`.
            // The caller renders that fatal through
            // [`super::log::early_revision_fatal`], so only the failure matters here.
            repo.find_object(id).map_err(|_| anyhow!("bad object {bare}"))?;
            id
        }
        None => crate::objname::resolve(repo, bare).ok_or_else(|| anyhow!("bad revision '{spec}'"))?,
    };
    if negative {
        hidden.push(id);
    } else {
        tips.push(id);
    }
    Ok((tips, hidden))
}

// ---------------------------------------------------------------------------
// read_patches()
// ---------------------------------------------------------------------------

/// Render every non-merge commit of a range into its canonical patch text.
///
/// The range is taken already split into its endpoints, because upstream
/// resolves both ranges up front and reports an unresolvable one as a `git log`
/// failure rather than as a patch-rendering failure.
fn read_patches(
    repo: &gix::Repository,
    (tips, hidden): (Vec<ObjectId>, Vec<ObjectId>),
    mailmap: &crate::mailmap::Mailmap,
    matcher: Option<&PathMatcher>,
    abbrev: &Abbrev,
    notes: &[super::notes::Tree],
    range: &str,
) -> Result<std::result::Result<Vec<Patch>, ExitCode>> {
    // The inner `git log` reads `diff.orderFile` through `git_diff_ui_config()`
    // (diff.c:442-445) and its `diffcore_std()` runs `diffcore_order()` on every
    // commit's queue (diff.c:7519-7520), so the sections come out in the order
    // file's order. A file that cannot be read kills that log at the first
    // non-empty queue (`prepare_order()`, diffcore-order.c:24-26), which
    // `range-diff` reports as `could not parse log` (range-diff.c:77-81).
    let report = |e: anyhow::Error| match e.downcast::<crate::fatal::Fatal>() {
        Ok(fatal) => {
            eprintln!("fatal: {fatal}");
            Ok(Err(log_parse_failed(range)))
        }
        Err(e) => Err(e),
    };
    let orderfile = match super::status::configured_orderfile(repo) {
        Ok(o) => o,
        Err(e) => return report(e),
    };
    let mut order = OrderFile {
        path: orderfile.as_deref(),
        patterns: None,
    };
    let ids = ordered_commits(repo, tips, hidden)?;
    let mut out = Vec::with_capacity(ids.len());
    // With a pathspec, a commit that touches no matching path is dropped
    // entirely (`git log -- <path>` never lists it), so the position numbers
    // upstream prints — `util->i` — count only surviving commits. Assign the
    // index as patches are kept, not from the pre-filter walk position.
    let mut index = 0usize;
    // The `git log` child's own `whitespace` check (ws.c:84-90): one per range, since
    // each range is read by a process of its own, built by its first lookup.
    // And its `diff` check (userdiff.c:538-547), likewise.
    let _child = crate::unpack_sparse::ChildProcess::new();
    let mut checks = PatchChecks { ws: None, diff: super::cat_file::Textconv::new(repo)? };
    for id in ids {
        match build_patch(repo, id, index, mailmap, matcher, abbrev, notes, &mut order, &mut checks) {
            Ok(Some(patch)) => {
                out.push(patch);
                index += 1;
            }
            Ok(None) => {}
            Err(e) => return report(e),
        }
    }
    Ok(Ok(out))
}

/// `read_patches()` (range-diff.c:41-237) as upstream runs it for a range-diff
/// that includes merges: a `git log` child over `range` and `log_arg`, its
/// output folded into one patch text per `commit` line.
///
/// Every `--diff-merges` spelling sets `include_merges` (builtin/range-diff.c:
/// 93-97), so a merge reaches the patch list in whatever form the log renders
/// it: `separate` gives one `commit <id> (from <parent>)` record per parent,
/// each its own patch; a combined diff has no `diff --git` line, so its lines
/// stay in the header and only a four-space-indented one survives; a remerge
/// diff's `remerge CONFLICT` line ends `parse_git_diff_header()`'s table and
/// becomes context along with the header lines after it. Reading the child's
/// output rather than re-deriving each style keeps all of that exact.
fn read_patches_log(
    repo: &gix::Repository,
    range: &str,
    log_arg: &[String],
    abbrev: &Abbrev,
) -> Result<std::result::Result<Vec<Patch>, ExitCode>> {
    // range-diff.c:54-75; `--no-merges` is pushed only without `include_merges`.
    let mut cmd = std::process::Command::new(crate::hosted::git_exe()?);
    cmd.args([
        "log",
        "--no-color",
        "-p",
        "--reverse",
        "--date-order",
        "--decorate=no",
        "--no-prefix",
        "--submodule=short",
        "--output-indicator-new=>",
        "--output-indicator-old=<",
        "--output-indicator-context=#",
        "--no-abbrev-commit",
        "--pretty=medium",
        "--show-notes-by-default",
    ])
    .arg(range)
    .args(log_arg)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::inherit());
    // `setup_git_directory()` has moved the parent to the top of the work tree,
    // and the child inherits that directory.
    if let Some(dir) = repo.workdir() {
        cmd.current_dir(dir);
    }
    let output = match cmd.output() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: could not start `log`: {}", io_reason(&e));
            return Ok(Err(log_parse_failed(range)));
        }
    };
    // `if (finish_command(&cp)) goto cleanup;` — the child has said why.
    if !output.status.success() {
        return Ok(Err(log_parse_failed(range)));
    }
    let contents = output.stdout;

    // `util->oid`, `util->diff_offset` and `util->diffsize` of the record being
    // read; its text accumulates in `buf`.
    struct Util {
        id: ObjectId,
        diff_offset: usize,
        diffsize: i64,
    }
    let mut records: Vec<(Vec<u8>, Util)> = Vec::new();
    let mut util: Option<Util> = None;
    let mut buf: Vec<u8> = Vec::new();
    let mut in_header = true;
    let mut current_filename: Option<Vec<u8>> = None;
    let hexsz = repo.object_hash().len_in_hex();

    let mut at = 0usize;
    while at < contents.len() {
        let rest = &contents[at..];
        // `eol = memchr(line, '\n', size)`; the line is then read as a C string.
        let (raw, mut len) = match rest.iter().position(|&b| b == b'\n') {
            Some(eol) => (&rest[..eol], eol + 1),
            None => (rest, rest.len()),
        };
        let line = c_str(raw);

        if let Some(p) = line.strip_prefix(b"commit ") {
            if let Some(u) = util.take() {
                records.push((std::mem::take(&mut buf), u));
            }
            // `include_merges` is always set on this path.
            let p = match find_bytes(p, b" (from ") {
                Some(q) => &p[..q],
                None => p,
            };
            let id = std::str::from_utf8(p)
                .ok()
                .and_then(|s| repo.rev_parse_single(s).ok())
                .map(|id| id.detach());
            let Some(id) = id else {
                eprintln!("error: could not parse commit '{}'", String::from_utf8_lossy(p));
                return Ok(Err(log_parse_failed(range)));
            };
            util = Some(Util {
                id,
                diff_offset: 0,
                diffsize: 0,
            });
            in_header = true;
            at += len;
            continue;
        }

        let Some(u) = util.as_mut() else {
            eprintln!(
                "error: could not parse first line of `log` output: did not start with 'commit ': '{}'",
                String::from_utf8_lossy(line)
            );
            return Ok(Err(log_parse_failed(range)));
        };

        if line.starts_with(b"diff --git") {
            in_header = false;
            buf.push(b'\n');
            if u.diff_offset == 0 {
                u.diff_offset = buf.len();
            }
            let Some((patch, consumed)) = parse_git_diff_header(rest, len, hexsz) else {
                eprintln!("error: could not parse git header '{}'", String::from_utf8_lossy(&rest[..len]));
                return Ok(Err(log_parse_failed(range)));
            };
            len = consumed;
            buf.extend_from_slice(b" ## ");
            if patch.is_new {
                buf.extend_from_slice(patch.new_name.as_deref().unwrap_or_default());
                buf.extend_from_slice(b" (new)");
            } else if patch.is_delete {
                buf.extend_from_slice(patch.old_name.as_deref().unwrap_or_default());
                buf.extend_from_slice(b" (deleted)");
            } else if patch.is_rename {
                buf.extend_from_slice(patch.old_name.as_deref().unwrap_or_default());
                buf.extend_from_slice(b" => ");
                buf.extend_from_slice(patch.new_name.as_deref().unwrap_or_default());
            } else {
                buf.extend_from_slice(patch.new_name.as_deref().unwrap_or_default());
            }
            current_filename = match patch.is_delete {
                true => patch.old_name.clone(),
                false => patch.new_name.clone(),
            };
            if patch.new_mode != 0 && patch.old_mode != 0 && patch.old_mode != patch.new_mode {
                buf.extend_from_slice(
                    format!(" (mode change {:06o} => {:06o})", patch.old_mode, patch.new_mode).as_bytes(),
                );
            }
            buf.extend_from_slice(b" ##");
        } else if in_header {
            if line.starts_with(b"Author: ") {
                buf.extend_from_slice(b" ## Metadata ##\n");
                buf.extend_from_slice(line);
                buf.extend_from_slice(b"\n\n ## Commit message ##\n");
            } else if line.starts_with(b"Notes") && line.last() == Some(&b':') {
                // "strip the trailing colon"
                buf.extend_from_slice(b"\n\n ## ");
                buf.extend_from_slice(&line[..line.len() - 1]);
                buf.extend_from_slice(b" ##\n");
            } else if line.starts_with(b"    ") {
                // `p = line + len - 2; while (isspace(*p) && p >= line) p--;`:
                // `len` counts the newline, so the scan starts on the last byte
                // of the line — or, on a final line with none, one before it.
                let mut p = len as isize - 2;
                while p >= 0 && matches!(raw[p as usize], b' ' | b'\t' | b'\n' | b'\r') {
                    p -= 1;
                }
                buf.extend_from_slice(&raw[..(p + 1) as usize]);
                buf.push(b'\n');
            }
            at += len;
            continue;
        } else if let Some(p) = line.strip_prefix(b"@@ ") {
            let hunk = find_bytes(p, b"@@").map(|i| &p[i + 2..]);
            buf.extend_from_slice(b"@@");
            if let (Some(name), Some(tail)) = (&current_filename, hunk) {
                if !tail.is_empty() {
                    buf.push(b' ');
                    buf.extend_from_slice(name);
                    buf.push(b':');
                }
            }
            if let Some(tail) = hunk {
                buf.extend_from_slice(tail);
            }
        } else if line.is_empty() {
            // "A completely blank (not ' \n', which is context) line is not
            // valid in a diff. We skip it silently, because this neatly handles
            // the blank separator line between commits in git-log output."
            at += len;
            continue;
        } else if let Some(body) = line.strip_prefix(b">") {
            buf.push(b'+');
            buf.extend_from_slice(body);
        } else if let Some(body) = line.strip_prefix(b"<") {
            buf.push(b'-');
            buf.extend_from_slice(body);
        } else if let Some(body) = line.strip_prefix(b"#") {
            buf.push(b' ');
            buf.extend_from_slice(body);
        } else {
            buf.push(b' ');
            buf.extend_from_slice(line);
        }

        buf.push(b'\n');
        u.diffsize += 1;
        at += len;
    }
    if let Some(u) = util {
        records.push((buf, u));
    }

    let mut patches = Vec::with_capacity(records.len());
    for (index, (text, u)) in records.into_iter().enumerate() {
        patches.push(Patch {
            id: u.id,
            index,
            abbrev: abbrev_id(repo, u.id, abbrev)?,
            subject: commit_subject(repo, u.id)?,
            text,
            diff_offset: u.diff_offset,
            diffsize: u.diffsize,
            matching: -1,
            shown: false,
        });
    }
    Ok(Ok(patches))
}

/// The pair header's `pp_commit_easy(CMIT_FMT_ONELINE)` subject, from the same
/// re-coded buffer [`build_patch`] reads.
fn commit_subject(repo: &gix::Repository, id: ObjectId) -> Result<Vec<u8>> {
    let commit = repo.find_object(id)?.try_into_commit()?;
    let output_encoding = crate::revfilter::log_output_encoding(repo, None);
    let mut buffer = commit.data.clone();
    super::log::logmsg_reencode(&mut buffer, &output_encoding);
    super::log::logmsg_c_string(&mut buffer);
    let (_, raw) = super::log::pp_header_lines(&buffer);
    Ok(subject_of(raw.into()))
}

/// A byte string read as C reads it: up to its first NUL.
fn c_str(s: &[u8]) -> &[u8] {
    match s.iter().position(|&b| b == 0) {
        Some(nul) => &s[..nul],
        None => s,
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The fields of `struct patch` that `read_patches()` reads back from
/// `parse_git_diff_header()`.
#[derive(Default)]
struct DiffHeader {
    old_name: Option<Vec<u8>>,
    new_name: Option<Vec<u8>>,
    old_mode: u32,
    new_mode: u32,
    is_new: bool,
    is_delete: bool,
    is_rename: bool,
    is_copy: bool,
    /// `patch->extension_linenr`, for `check_header_line()`.
    extension_linenr: usize,
}

/// git's `isspace()`: the four `GIT_SPACE` bytes of `sane_ctype[]` (ctype.c).
fn git_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// `parse_git_diff_header()` (apply.c:1354-1446) as `read_patches()` calls it:
/// no root, no input file name, `p_value` 0. `input` runs from the `diff
/// --git` line to the end of the log output and `len` is that line's length
/// with its newline. The answer is the header and the bytes it consumed; `None`
/// is the negative return, after the handler's `error()` has been printed.
fn parse_git_diff_header(input: &[u8], len: usize, hexsz: usize) -> Option<(DiffHeader, usize)> {
    // Reads past the end of `input` see the NUL that ends git's strbuf.
    let byte = |i: usize| input.get(i).copied().unwrap_or(0);
    let mut patch = DiffHeader::default();
    let def_name = git_header_name(input, len);

    let mut linenr = 1usize;
    let mut offset = len;
    while offset < input.len() {
        let rest = &input[offset..];
        // `linelen()`: through the newline, or to the end of the buffer.
        let len = rest.iter().position(|&b| b == b'\n').map_or(rest.len(), |i| i + 1);
        if len == 0 || rest[len - 1] != b'\n' {
            break;
        }
        // The handler's argument is the rest of the buffer, not just this line:
        // `find_name()` and `gitdiff_index()` scan it as a C string.
        let arg = |oplen: usize| offset + oplen;
        const OPTABLE: [&[u8]; 17] = [
            b"@@ -",
            b"--- ",
            b"+++ ",
            b"old mode ",
            b"new mode ",
            b"deleted file mode ",
            b"new file mode ",
            b"copy from ",
            b"copy to ",
            b"rename old ",
            b"rename new ",
            b"rename from ",
            b"rename to ",
            b"similarity index ",
            b"dissimilarity index ",
            b"index ",
            b"",
        ];
        let Some(op) = OPTABLE.iter().position(|p| rest[..len].starts_with(p)) else {
            unreachable!("the empty prefix matches every line")
        };
        let at = arg(OPTABLE[op].len());
        // `res`: negative is an error, positive ends the header.
        let res: i32 = match OPTABLE[op] {
            b"@@ -" | b"" => 1,
            b"--- " => verify_name(input, at, patch.is_new, &mut patch.old_name, false, linenr),
            b"+++ " => verify_name(input, at, patch.is_delete, &mut patch.new_name, true, linenr),
            b"old mode " => parse_mode_line(input, at, linenr, &mut patch.old_mode),
            b"new mode " => parse_mode_line(input, at, linenr, &mut patch.new_mode),
            b"deleted file mode " => {
                patch.is_delete = true;
                patch.old_name = def_name.clone();
                parse_mode_line(input, at, linenr, &mut patch.old_mode)
            }
            b"new file mode " => {
                patch.is_new = true;
                patch.new_name = def_name.clone();
                parse_mode_line(input, at, linenr, &mut patch.new_mode)
            }
            b"copy from " => {
                patch.is_copy = true;
                patch.old_name = find_name(input, at, 0);
                0
            }
            b"copy to " => {
                patch.is_copy = true;
                patch.new_name = find_name(input, at, 0);
                0
            }
            b"rename old " | b"rename from " => {
                patch.is_rename = true;
                patch.old_name = find_name(input, at, 0);
                0
            }
            b"rename new " | b"rename to " => {
                patch.is_rename = true;
                patch.new_name = find_name(input, at, 0);
                0
            }
            // `gitdiff_similarity()`/`gitdiff_dissimilarity()` set only the
            // score, which `read_patches()` never reads.
            b"similarity index " | b"dissimilarity index " => 0,
            // `gitdiff_index()` (apply.c:1112-1145): only its optional mode
            // reaches `struct patch` fields read here. Its `strchr()` calls
            // scan the C string, past this line if need be.
            _ => {
                let dot = (at..input.len()).take_while(|&i| input[i] != 0).find(|&i| input[i] == b'.');
                match dot {
                    Some(dot) if byte(dot + 1) == b'.' && dot - at <= hexsz => {
                        let new = dot + 2;
                        let space = (new..input.len()).take_while(|&i| input[i] != 0).find(|&i| input[i] == b' ');
                        let eol = (new..input.len())
                            .find(|&i| input[i] == b'\n' || input[i] == 0)
                            .unwrap_or(input.len());
                        let end = match space {
                            Some(sp) if sp <= eol => sp,
                            _ => eol,
                        };
                        if end - new > hexsz {
                            0
                        } else if byte(end) == b' ' {
                            parse_mode_line(input, end + 1, linenr, &mut patch.old_mode)
                        } else {
                            0
                        }
                    }
                    _ => 0,
                }
            }
        };
        if res < 0 {
            return None;
        }
        // `check_header_line()` (apply.c:1340-1352).
        let extensions = [patch.is_delete, patch.is_new, patch.is_rename, patch.is_copy]
            .iter()
            .filter(|&&b| b)
            .count();
        if extensions > 1 {
            eprintln!("error: inconsistent header lines {} and {}", patch.extension_linenr, linenr);
            return None;
        }
        if extensions > 0 && patch.extension_linenr == 0 {
            patch.extension_linenr = linenr;
        }
        if res > 0 {
            break;
        }
        offset += len;
        linenr += 1;
    }

    if patch.old_name.is_none() && patch.new_name.is_none() {
        let Some(def) = def_name else {
            eprintln!(
                "error: git diff header lacks filename information when removing \
                 0 leading pathname components (line {linenr})"
            );
            return None;
        };
        patch.old_name = Some(def.clone());
        patch.new_name = Some(def);
    }
    if (patch.new_name.is_none() && !patch.is_delete) || (patch.old_name.is_none() && !patch.is_new) {
        eprintln!("error: git diff header lacks filename information (line {linenr})");
        return None;
    }
    Some((patch, offset))
}

/// `gitdiff_verify_name()` (apply.c:941-983) with no input file name.
fn verify_name(
    input: &[u8],
    at: usize,
    isnull: bool,
    name: &mut Option<Vec<u8>>,
    new_side: bool,
    linenr: usize,
) -> i32 {
    match name {
        None if !isnull => {
            *name = find_name(input, at, TERM_TAB);
            0
        }
        Some(existing) => {
            if isnull {
                eprintln!(
                    "error: git apply: bad git-diff - expected /dev/null, got {} on line {linenr}",
                    String::from_utf8_lossy(existing)
                );
                return -1;
            }
            if find_name(input, at, TERM_TAB).as_deref() != Some(existing.as_slice()) {
                let side = if new_side { "new" } else { "old" };
                eprintln!("error: git apply: bad git-diff - inconsistent {side} filename on line {linenr}");
                return -1;
            }
            0
        }
        None => {
            // `is_dev_null()`: `/dev/null` followed by an `isspace()` byte.
            let rest = &input[at..];
            if !(rest.starts_with(b"/dev/null") && rest.get(9).is_some_and(|&b| git_space(b))) {
                eprintln!("error: git apply: bad git-diff - expected /dev/null on line {linenr}");
                return -1;
            }
            0
        }
    }
}

/// `parse_mode_line()` (apply.c:996-1011): `strtoul(line, &end, 8)`, which must
/// stop on an `isspace()` byte, then `canon_mode()` (object.h:145-154).
fn parse_mode_line(input: &[u8], at: usize, linenr: usize, mode: &mut u32) -> i32 {
    let byte = |i: usize| input.get(i).copied().unwrap_or(0);
    let mut i = at;
    // `strtoul()` skips the C locale's white space and takes one sign.
    while matches!(byte(i), b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    let negative = byte(i) == b'-';
    if matches!(byte(i), b'+' | b'-') {
        i += 1;
    }
    let digits = i;
    let mut value: u64 = 0;
    while (b'0'..=b'7').contains(&byte(i)) {
        value = value.saturating_mul(8).saturating_add(u64::from(byte(i) - b'0'));
        i += 1;
    }
    if i == digits || !git_space(byte(i)) {
        eprintln!(
            "error: invalid mode on line {linenr}: {}",
            String::from_utf8_lossy(c_str(&input[at..]))
        );
        return -1;
    }
    let raw = match negative {
        true => (value as u32).wrapping_neg(),
        false => value as u32,
    };
    *mode = match raw & 0o170000 {
        0o100000 => 0o100000 | if raw & 0o100 != 0 { 0o755 } else { 0o644 },
        0o120000 => 0o120000,
        0o040000 => 0o040000,
        _ => 0o160000,
    };
    0
}

/// `TERM_TAB` (apply.c:440): a tab ends a name; without it only a newline or
/// another non-blank `isspace()` byte does.
const TERM_TAB: u8 = 2;

/// `find_name()` (apply.c:765-777) with no root, no default and `p_value` 0:
/// a C-quoted name is `find_name_gnu()`, otherwise `find_name_common()`.
fn find_name(input: &[u8], at: usize, terminate: u8) -> Option<Vec<u8>> {
    if input.get(at) == Some(&b'"') {
        if let Some((name, _)) = crate::setup::unquote_c_style_step(input, at) {
            return Some(squash_slash(name));
        }
    }
    // `find_name_common()` (apply.c:687-737): with `p_value` 0 the name starts
    // at the line and runs to the first `isspace()` byte `name_terminate()`
    // accepts — a space never, a tab only under `TERM_TAB`.
    let mut end = at;
    while let Some(&c) = input.get(end) {
        if c == 0 {
            break;
        }
        if git_space(c) {
            let terminates = match c {
                b'\n' => true,
                b' ' => false,
                b'\t' => terminate & TERM_TAB != 0,
                _ => true,
            };
            if terminates {
                break;
            }
        }
        end += 1;
    }
    if end == at {
        return None;
    }
    Some(squash_slash(input[at..end].to_vec()))
}

/// `squash_slash()` (apply.c:458-472).
fn squash_slash(name: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    for b in name {
        if b == b'/' && out.last() == Some(&b'/') {
            continue;
        }
        out.push(b);
    }
    out
}

/// `git_header_name()` (apply.c:1170-1300) with `p_value` 0, over the `diff
/// --git` line (`llen` bytes, newline included) and the buffer after it.
fn git_header_name(input: &[u8], llen: usize) -> Option<Vec<u8>> {
    let byte = |i: usize| input.get(i).copied().unwrap_or(0);
    let prefix = b"diff --git ".len();
    let line = prefix;
    let llen = llen.checked_sub(prefix)?;
    let end = line + llen;
    // `skip_tree_prefix()` with `p_value` 0: an absolute path has no prefix
    // to skip, so it is refused.
    let skip_tree_prefix = |s: &[u8]| -> bool { s.first() != Some(&b'/') };

    if byte(line) == b'"' {
        let (first, second) = crate::setup::unquote_c_style_step(input, line)?;
        if !skip_tree_prefix(&first) {
            return None;
        }
        let mut second = second;
        while second < end && git_space(byte(second)) {
            second += 1;
        }
        if end <= second {
            return None;
        }
        if byte(second) == b'"' {
            let (sp, _) = crate::setup::unquote_c_style_step(input, second)?;
            if !skip_tree_prefix(&sp) || sp != first {
                return None;
            }
            return Some(first);
        }
        // An unquoted second name runs to `line + llen`, the newline included,
        // so it can never be the same length as the first.
        let cp = &input[second..end];
        if !skip_tree_prefix(cp) || cp != first.as_slice() {
            return None;
        }
        return Some(first);
    }

    // Unquoted first name.
    if llen > 0 && byte(line) == b'/' {
        return None;
    }
    let name = line;
    if let Some(second) = (name..end).find(|&i| byte(i) == b'"') {
        let (sp, _) = crate::setup::unquote_c_style_step(input, second)?;
        if !skip_tree_prefix(&sp) {
            return None;
        }
        let len = sp.len();
        if len < second - name && input[name..name + len] == sp[..] && git_space(byte(name + len)) {
            return Some(sp);
        }
        return None;
    }

    // "Accept a name only if it shows up twice, exactly the same form."
    let nl = (name..input.len()).take_while(|&i| input[i] != 0).find(|&i| input[i] == b'\n')?;
    let line_len = nl - name;
    let mut len = 0usize;
    loop {
        match byte(name + len) {
            b'\n' => return None,
            b'\t' | b' ' => {
                if byte(name + len + 1) == 0 {
                    return None;
                }
                let second = name + len + 1;
                // "If we are at the SP at the end of a directory,
                // skip_tree_prefix() may return NULL as that makes it appears
                // as if we have an absolute path. Keep going to find another SP."
                if line_len - (len + 1) > 0 && byte(second) == b'/' {
                    len += 1;
                    continue;
                }
                if byte(second + len) == b'\n'
                    && (0..len).all(|k| byte(name + k) == byte(second + k))
                {
                    return Some(input[name..name + len].to_vec());
                }
            }
            0 => return None,
            _ => {}
        }
        len += 1;
    }
}

/// `diff.orderFile` for the inner log: the configured name, and its patterns once
/// `prepare_order()` has read them — it reads the file once per process, at the
/// first non-empty queue.
struct OrderFile<'a> {
    path: Option<&'a str>,
    patterns: Option<Vec<Vec<u8>>>,
}

/// `--no-merges --reverse --date-order`: the commits of the range, oldest first,
/// merges dropped.
///
/// `--date-order` is topological order with a newest-commit-date-first
/// tie-break; this is Kahn's algorithm over the in-range child counts, which is
/// what `sort_in_topological_order()` runs.
fn ordered_commits(
    repo: &gix::Repository,
    tips: Vec<ObjectId>,
    hidden: Vec<ObjectId>,
) -> Result<Vec<ObjectId>> {
    // `sort_in_topological_order()` is handed `revs->commits`, which
    // `prepare_revision_walk()` has already sorted newest-commit-date-first, and
    // the list index is what breaks a date tie in the ready set below. So the
    // traversal has to be git's commit-date order, not gitoxide's default
    // breadth-first — otherwise two commits sharing a second come out in graph
    // order instead.
    let mut walk = repo.rev_walk(tips).sorting(gix::revision::walk::Sorting::ByCommitTime(
        gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
    ));
    if !hidden.is_empty() {
        walk = walk.with_hidden(hidden);
    }

    // git's rule that `UNINTERESTING` propagates to every ancestor of a negative
    // endpoint and beats a positive mention of the same commit — which is what makes
    // `<a>..<b> <c>` with `<c>` an ancestor of `<a>` add nothing — is enforced by the
    // traversal itself: `gix-traverse`'s hidden frontier paints those commits and
    // `Simple` drops them, tips included. Nothing is subtracted here.

    // The membership of the range, with parents and commit times.
    let mut order: Vec<ObjectId> = Vec::new();
    let mut parents: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    let mut times: HashMap<ObjectId, i64> = HashMap::new();
    for info in walk.all()? {
        let id = info?.id;
        let commit = repo.find_object(id)?.try_into_commit()?;
        times.insert(id, commit.time()?.seconds);
        parents.insert(id, commit.parent_ids().map(|p| p.detach()).collect());
        order.push(id);
    }

    // Child counts restricted to the range; upstream's `indegree` is 1-based.
    let mut indegree: HashMap<ObjectId, usize> = order.iter().map(|id| (*id, 1usize)).collect();
    for ps in parents.values() {
        for p in ps {
            if let Some(d) = indegree.get_mut(p) {
                *d += 1;
            }
        }
    }
    let seq: HashMap<ObjectId, usize> = order.iter().enumerate().map(|(n, id)| (*id, n)).collect();

    // Ready set: no children left inside the range. Newest commit date wins,
    // ties fall back to the (deterministic) traversal position.
    let mut ready: BinaryHeap<(i64, std::cmp::Reverse<usize>, ObjectId)> = order
        .iter()
        .filter(|id| indegree[*id] == 1)
        .map(|id| (times[id], std::cmp::Reverse(seq[id]), *id))
        .collect();

    let mut newest_first: Vec<ObjectId> = Vec::with_capacity(order.len());
    while let Some((_, _, id)) = ready.pop() {
        newest_first.push(id);
        for p in parents.get(&id).into_iter().flatten() {
            if let Some(d) = indegree.get_mut(p) {
                *d -= 1;
                if *d == 1 {
                    ready.push((times[p], std::cmp::Reverse(seq[p]), *p));
                }
            }
        }
    }

    newest_first.reverse();
    Ok(newest_first
        .into_iter()
        .filter(|id| parents[id].len() < 2)
        .collect())
}

/// Build the canonical patch text of one commit, or `None` when a pathspec is
/// in force and the commit touches no matching path — the case `git log -- …`
/// omits from the range entirely.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn build_patch<'r>(
    repo: &'r gix::Repository,
    id: ObjectId,
    index: usize,
    mailmap: &crate::mailmap::Mailmap,
    matcher: Option<&PathMatcher>,
    abbrev: &Abbrev,
    notes: &[super::notes::Tree],
    order: &mut OrderFile<'_>,
    checks: &mut PatchChecks<'r>,
) -> Result<Option<Patch>> {
    let commit = repo.find_object(id)?.try_into_commit()?;
    // The patches are `git log --pretty=medium` output (range-diff.c:54-70), and
    // the header line is `pp_commit_easy()` (range-diff.c:463): both render the
    // commit re-coded to the log output encoding (pretty.c:2315-2316), and read
    // that buffer as a C string, so a UTF-16 or UTF-32 one ends at its first NUL
    // (see [`super::log::logmsg_c_string`]).
    let output_encoding = crate::revfilter::log_output_encoding(repo, None);
    let mut buffer = commit.data.clone();
    super::log::logmsg_reencode(&mut buffer, &output_encoding);
    super::log::logmsg_c_string(&mut buffer);
    let (header, raw) = super::log::pp_header_lines(&buffer);

    // ` ## Metadata ##` — only the `Author:` line of `--pretty=medium` survives
    // upstream's header filter; `Date:` and `commit` are dropped. `pp_header()`
    // prints one per `author` line that splits (pretty.c:2097-2100, :530-532), and
    // `read_patches()` opens the two sections at each (range-diff.c:176-180), so a
    // buffer cut short before its `author` line has neither.
    let mut text: Vec<u8> = Vec::new();
    for line in header.iter().filter_map(|line| line.strip_prefix(b"author ")) {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let Some(sig) = super::log::split_ident(line) else { continue };
        let (mut name, mut email): (&[u8], &[u8]) = (sig.name.as_ref(), sig.email.as_ref());
        mailmap.map_user(&mut email, &mut name);
        text.extend_from_slice(b" ## Metadata ##\nAuthor: ");
        text.extend_from_slice(name);
        text.extend_from_slice(b" <");
        text.extend_from_slice(email);
        text.extend_from_slice(b">\n\n ## Commit message ##\n");
    }

    let raw: &BStr = raw.into();
    for line in message_lines(raw) {
        // `pp_remainder()` writes a 4-space indent which `read_patches()` keeps,
        // then right-trims — so a blank message line collapses to nothing.
        if !line.is_empty() {
            text.extend_from_slice(b"    ");
            text.extend_from_slice(&line);
        }
        text.push(b'\n');
    }

    // The notes blocks — upstream generates each patch with `git log`'s notes
    // on, so a note becomes part of the compared text. `read_patches()` rewrites
    // the header line of each block (range-diff.c:181-186): any in-header line
    // that starts with `Notes` and ends with `:` becomes `\n\n ## <that line
    // without its colon> ##\n`, which is what turns `Notes (alt):` into
    // ` ## Notes (alt) ##`. Every other in-header line is kept only if it
    // carries `git log`'s four-space indent, right-trimmed (range-diff.c:187-192).
    if !notes.is_empty() {
        // The child's `show_log()` formats them in the log output encoding
        // (log-tree.c:857-863).
        let note = super::notes::format_display_encoded(repo, notes, id, false, &output_encoding)?;
        for line in note.split(|&b| b == b'\n') {
            if line.starts_with(b"Notes") && line.last() == Some(&b':') {
                text.extend_from_slice(b"\n\n ## ");
                text.extend_from_slice(&line[..line.len() - 1]);
                text.extend_from_slice(b" ##\n");
            } else if line.starts_with(b"    ") {
                text.extend_from_slice(trim_end_ws(line));
                text.push(b'\n');
            }
        }
    }

    // One ` ## <path> ##` section per changed file, in path order — the order
    // `diff_tree()` walks both trees in.
    let new_tree = commit.tree()?;
    let old_tree = match commit.parent_ids().next() {
        Some(pid) => Some(pid.object()?.try_into_commit()?.tree()?),
        None => None,
    };
    let mut changes = repo.diff_tree_to_tree(
        old_tree.as_ref(),
        Some(&new_tree),
        gix::diff::Options::default(),
    )?;
    // gix reports each containing directory alongside the files inside it; the
    // recursive tree walk `git log -p` runs (`DIFF_OPT_RECURSIVE`) reports only
    // the files, so a commit that adds or drops a whole directory would grow a
    // ` ## <dir> (new|deleted) ##` section — with the tree object's own bytes
    // as its content — that upstream never writes. Dropped before the pathspec
    // is applied, because every pathspec test in git is file-granular.
    changes.retain(|c| !super::log::change_is_tree(c));
    changes.sort_by(|x, y| change_path(x).cmp(change_path(y)));

    // A pathspec keeps only the sections it matches, and a commit left with no
    // section is not part of the limited history at all.
    if let Some(matcher) = matcher {
        changes.retain(|c| matcher.matches(change_path(c)));
        if changes.is_empty() {
            return Ok(None);
        }
    }

    let mut sections = detect_renames(repo, &changes)?;

    // `diffcore_order()` (diffcore-order.c:112-127): a stable sort on the first
    // pattern matching `pair->two->path`, skipped for an empty queue.
    if let (Some(path), false) = (order.path, sections.is_empty()) {
        if order.patterns.is_none() {
            order.patterns = Some(super::status::read_orderfile(repo, path)?);
        }
        let patterns = order.patterns.as_deref().unwrap_or_default();
        sections.sort_by_cached_key(|s| super::diff_files::match_order(patterns, s.path_two()));
    }

    let mut diff_offset = 0usize;
    let mut diffsize = 0i64;
    for section in &sections {
        text.push(b'\n');
        if diff_offset == 0 {
            diff_offset = text.len();
        }
        emit_section(repo, &mut text, section, &mut diffsize, checks)?;
    }

    Ok(Some(Patch {
        id,
        index,
        abbrev: abbrev_id(repo, id, abbrev)?,
        subject: subject_of(raw),
        text,
        diff_offset,
        diffsize,
        matching: -1,
        shown: false,
    }))
}

/// One ` ## <path> ##` section: a `diff_filepair` as `diffcore_std()` leaves it.
enum Section<'a> {
    /// A pair `diffcore_rename()` did not pair up, rendered from the tree change
    /// it came from.
    Plain(&'a ChangeDetached),
    /// A rename (`R`) or a copy (`C`), whose two sides carry different paths.
    Paired {
        old_path: BString,
        old_mode: u32,
        old_id: ObjectId,
        new_path: BString,
        new_mode: u32,
        new_id: ObjectId,
        /// `read_patches()` prints `old => new` for `patch.is_rename` only
        /// (range-diff.c:143-144); `gitdiff_copysrc()` sets `is_copy` instead,
        /// so a copy keeps the bare destination path.
        is_rename: bool,
    },
}

impl Section<'_> {
    /// `pair->two->path`, which `diff_tree_oid()` fills for both sides of an
    /// addition or deletion, so it is the one path every section has.
    fn path_two(&self) -> &[u8] {
        match self {
            Section::Plain(change) => change_path(change),
            Section::Paired { new_path, .. } => new_path,
        }
    }
}

/// The `diffcore_std()` rename pass over one commit's tree diff.
///
/// The inner `git log` carries no `-M` of its own (range-diff.c:44-59), so it
/// detects exactly what `diff.renames` and `diff.renameLimit` ask for — the same
/// port `git diff` and `git log` run, at git's default 50% similarity — over the
/// queue *after* the pathspec has limited it, which is where `diff_tree_oid()`
/// applies a pathspec too.
///
/// The result is the collapsed queue of diffcore-rename.c:1634-1691: the source's
/// deletion is dropped and the rename takes the destination's position, so the
/// section order is the destination path's.
fn detect_renames<'a>(
    repo: &gix::Repository,
    changes: &'a [ChangeDetached],
) -> Result<Vec<Section<'a>>> {
    let plain = || changes.iter().map(Section::Plain).collect::<Vec<_>>();
    let cfg = repo.config_snapshot();
    // `git log` is a porcelain, so an absent `diff.renames` is rename detection
    // on (`git_diff_ui_config()`), which is what a `None` value means here too.
    let renames = cfg.string("diff.renames");
    let detect = super::diffcore_rename::config_rename(renames.as_deref().map(BStr::new));
    // With no destination there is nothing to pair a source with, which is
    // `rename_dst_nr == 0` leaving `diffcore_rename()` with no work.
    let has_add = changes
        .iter()
        .any(|c| matches!(c, ChangeDetached::Addition { .. }));
    if detect == 0 || !has_add {
        return Ok(plain());
    }

    let opts = super::diffcore_rename::Options {
        detect_rename: detect,
        rename_limit: cfg
            .integer("diff.renameLimit")
            .unwrap_or(super::diffcore_rename::DEFAULT_RENAME_LIMIT),
        hash_kind: repo.object_hash(),
        ..Default::default()
    };

    // The queue is built in the order the sections were going to be emitted in,
    // because that is the order `diff_tree_oid()` queued them and the order the
    // write-back loop preserves.
    let null = ObjectId::null(repo.object_hash());
    let mut q = super::diffcore_rename::Queue::default();
    for change in changes {
        let path: BString = change_path(change).into();
        let (old_mode, old_id) = old_side(change).unwrap_or((0, null));
        let (new_mode, new_id) = new_side(change).unwrap_or((0, null));
        let one = q.add_spec(super::diffcore_rename::FileSpec::new(
            path.clone(),
            old_mode,
            old_id,
            old_mode != 0,
        ));
        let two = q.add_spec(super::diffcore_rename::FileSpec::new(
            path, new_mode, new_id, new_mode != 0,
        ));
        q.add_pair(one, two);
    }

    let mut content = super::diffcore_rename::OdbContent { repo };
    let warnings = super::diffcore_rename::run(&mut q, &opts, &mut content);
    super::diffcore_rename::resolve_rename_copy(&mut q);
    // `diff_flush()` warns once per commit whose queue hit the limit, and the
    // inner `git log` runs to completion before a byte of output is written, so
    // both ranges' warnings precede the whole page.
    warnings.emit("diff.renameLimit");

    let by_path: HashMap<&[u8], &ChangeDetached> =
        changes.iter().map(|c| (change_path(c), c)).collect();
    let mut out = Vec::with_capacity(q.pairs.len());
    for pair in &q.pairs {
        let one = &q.specs[pair.one];
        let two = &q.specs[pair.two];
        if matches!(pair.status, b'R' | b'C') {
            out.push(Section::Paired {
                old_path: one.path.clone(),
                old_mode: one.mode,
                old_id: one.oid,
                new_path: two.path.clone(),
                new_mode: two.mode,
                new_id: two.oid,
                is_rename: pair.status == b'R',
            });
            continue;
        }
        // Every surviving pair that is not a rename or a copy still names the
        // path its tree change did, on both of its sides.
        let change = by_path
            .get(two.path.as_slice())
            .ok_or_else(|| anyhow!("rename detection lost the pair for {}", two.path))?;
        out.push(Section::Plain(change));
    }
    Ok(out)
}

/// The pre-image `(mode, id)` of a tree change, or `None` when the path is new —
/// git's `!DIFF_FILE_VALID(p->one)`.
fn old_side(change: &ChangeDetached) -> Option<(u32, ObjectId)> {
    match change {
        ChangeDetached::Addition { .. } => None,
        ChangeDetached::Deletion {
            entry_mode, id, ..
        } => Some((u32::from(entry_mode.value()), *id)),
        ChangeDetached::Modification {
            previous_entry_mode,
            previous_id,
            ..
        } => Some((u32::from(previous_entry_mode.value()), *previous_id)),
        ChangeDetached::Rewrite {
            source_entry_mode,
            source_id,
            ..
        } => Some((u32::from(source_entry_mode.value()), *source_id)),
    }
}

/// The post-image `(mode, id)` of a tree change, or `None` when the path is gone.
fn new_side(change: &ChangeDetached) -> Option<(u32, ObjectId)> {
    match change {
        ChangeDetached::Deletion { .. } => None,
        ChangeDetached::Addition {
            entry_mode, id, ..
        }
        | ChangeDetached::Modification {
            entry_mode, id, ..
        }
        | ChangeDetached::Rewrite {
            entry_mode, id, ..
        } => Some((u32::from(entry_mode.value()), *id)),
    }
}

/// The two attribute checks one `git log` child of `read_patches()` asks per pair.
struct PatchChecks<'r> {
    /// `whitespace_rule()`'s.
    ws: Option<super::diff::WsRules<'r>>,
    /// `userdiff_find_by_path()`'s.
    diff: super::cat_file::Textconv<'r>,
}

/// Emit one ` ## <path> ##` section plus its rewritten hunks, tallying the
/// `diffsize` upstream accumulates one line at a time.
fn emit_section<'r>(
    repo: &'r gix::Repository,
    out: &mut Vec<u8>,
    section: &Section<'_>,
    diffsize: &mut i64,
    checks: &mut PatchChecks<'r>,
) -> Result<()> {
    // The child's `builtin_diff()` asks `whitespace_rule(o->repo->index, name_b)` for a
    // pair it takes into its text arm (diff.c:4009-4013) — every pair but a binary one,
    // since the child runs with neither `-D` nor an external program. Its rule never
    // reaches the `--no-color` text, but its `tabwidth` warning and its `die()`
    // (ws.c:107-109) do, the latter as the child's failure.
    let binary;
    {
        let (name_b, new_mode, old, new) = section_sides(section);
        let side = |side: Option<(ObjectId, u32)>| -> Result<Vec<u8>> {
            side.map_or(Ok(Vec::new()), |(id, mode)| content_of(repo, id, is_gitlink(mode)))
        };
        // `builtin_diff()`'s `diff_filespec_is_binary()` on each side under its own name, which
        // a rename's `hash_chars()` has already answered from the content.
        let (name_a, judged) = match section {
            Section::Paired { old_path, is_rename, .. } => (&old_path[..], *is_rename),
            Section::Plain(_) => (name_b, false),
        };
        let settled = |side: Option<(ObjectId, u32)>| judged || side.is_none_or(|(_, mode)| is_gitlink(mode));
        binary = checks.diff.filespec_is_binary(BStr::new(name_a), &side(old)?, settled(old))?
            || checks.diff.filespec_is_binary(BStr::new(name_b), &side(new)?, settled(new))?;
        if !binary {
            let rules = checks.ws.get_or_insert_with(|| super::diff::WsRules::new(repo));
            super::diff::pair_ws_rule(rules, BStr::new(name_b), new_mode & 0o170000 == 0o120000)
                .map_err(crate::fatal::die)?;
        }
    }
    let mut body: Vec<u8> = Vec::new();

    out.extend_from_slice(b" ## ");
    match section {
        Section::Plain(ChangeDetached::Addition {
            location,
            entry_mode,
            id,
            ..
        }) => {
            let path: &[u8] = location;
            out.extend_from_slice(path);
            out.extend_from_slice(b" (new)");
            let content = content_of(repo, *id, entry_mode.is_commit())?;
            emit_hunks(&mut body, path, None, Some(path), &[], &content, binary)?;
        }
        Section::Plain(ChangeDetached::Deletion {
            location,
            entry_mode,
            id,
            ..
        }) => {
            let path: &[u8] = location;
            out.extend_from_slice(path);
            out.extend_from_slice(b" (deleted)");
            let content = content_of(repo, *id, entry_mode.is_commit())?;
            emit_hunks(&mut body, path, Some(path), None, &content, &[], binary)?;
        }
        Section::Plain(ChangeDetached::Modification {
            location,
            previous_entry_mode,
            previous_id,
            entry_mode,
            id,
        }) => {
            let path: &[u8] = location;
            out.extend_from_slice(path);
            emit_mode_change(
                out,
                u32::from(previous_entry_mode.value()),
                u32::from(entry_mode.value()),
            );
            // A pure mode change (identical content) has no hunks, like git.
            if previous_id != id {
                let old = content_of(repo, *previous_id, previous_entry_mode.is_commit())?;
                let new = content_of(repo, *id, entry_mode.is_commit())?;
                emit_hunks(&mut body, path, Some(path), Some(path), &old, &new, binary)?;
            }
        }
        // Never produced: the tree diff runs with gitoxide's rewrite tracking
        // off, and every rename this port emits comes from [`detect_renames`]
        // as a [`Section::Paired`].
        Section::Plain(ChangeDetached::Rewrite { .. }) => {
            bail!("rename/copy detection is not supported")
        }
        Section::Paired {
            old_path,
            old_mode,
            old_id,
            new_path,
            new_mode,
            new_id,
            is_rename,
        } => {
            if *is_rename {
                out.extend_from_slice(old_path);
                out.extend_from_slice(b" => ");
            }
            out.extend_from_slice(new_path);
            emit_mode_change(out, *old_mode, *new_mode);
            // A 100%-similar rename or copy has no `---`/`+++` and no hunks, so
            // the section is its header alone.
            if old_id != new_id {
                let old = content_of(repo, *old_id, is_gitlink(*old_mode))?;
                let new = content_of(repo, *new_id, is_gitlink(*new_mode))?;
                // `current_filename` is the destination (range-diff.c:146-149),
                // so the `@@ <path>:` headers name it, not the source.
                emit_hunks(
                    &mut body,
                    new_path,
                    Some(old_path),
                    Some(new_path),
                    &old,
                    &new,
                    binary,
                )?;
            }
        }
    }
    out.extend_from_slice(b" ##\n");

    *diffsize += 1 + body.iter().filter(|&&b| b == b'\n').count() as i64;
    out.extend_from_slice(&body);
    Ok(())
}

/// Render the hunks of one file with each header reduced to
/// `@@ <path>: <function>` (or a bare `@@` when there is no function context),
/// and each body line re-signed the way `read_patches()` re-signs the
/// `--output-indicator-*` markers it asked `git log` for.
///
/// `path` is `current_filename`, the name the `@@` headers carry. `old_name` /
/// `new_name` are the two sides' own names, which differ from it and from each
/// other for a rename; `None` is the side that does not exist, which is what the
/// `Binary files ... differ` labels spell `/dev/null`.
fn emit_hunks(
    out: &mut Vec<u8>,
    path: &[u8],
    old_name: Option<&[u8]>,
    new_name: Option<&[u8]>,
    old: &[u8],
    new: &[u8],
    // `builtin_diff()` takes the pair into its binary arm.
    binary: bool,
) -> Result<()> {
    if binary {
        let label = |name: Option<&[u8]>| match name {
            None => "/dev/null".to_string(),
            Some(n) => quote_c_style(n),
        };
        out.extend_from_slice(
            format!(
                " Binary files {} and {} differ\n",
                label(old_name),
                label(new_name)
            )
            .as_bytes(),
        );
        return Ok(());
    }

    let input = InternedInput::new(old, new);
    let diff = diff_with_slider_heuristics(Algorithm::Myers, &input);
    let before: Vec<&[u8]> = input.before.iter().map(|&t| input.interner[t]).collect();
    let writer = InnerHunks {
        out,
        before,
        path: path.to_vec(),
    };
    UnifiedDiff::new(&diff, &input, writer, ContextSize::symmetrical(3)).consume()?;
    Ok(())
}

/// Writes the inner (per-commit) hunks in the canonical patch shape.
struct InnerHunks<'a> {
    out: &'a mut Vec<u8>,
    /// Pre-image lines, for resolving the hunk header's function context.
    before: Vec<&'a [u8]>,
    path: Vec<u8>,
}

impl InnerHunks<'_> {
    /// git's `def_ff()`, the default hunk-header function finder used when no
    /// `diff` attribute selects a userdiff driver: the nearest line above the
    /// hunk whose first byte is a letter, `_` or `$`, capped at 80 bytes and
    /// then right-trimmed — the shared [`super::diff::def_ff`].
    fn func(&self, hunk_start_0based: i64) -> Option<Vec<u8>> {
        let mut idx = hunk_start_0based - 1;
        while idx >= 0 {
            if let Some(text) = super::diff::def_ff(self.before[idx as usize], FUNC_BUF_SIZE) {
                return (!text.is_empty()).then(|| text.to_vec());
            }
            idx -= 1;
        }
        None
    }
}

impl ConsumeHunk for InnerHunks<'_> {
    type Out = ();

    fn consume_hunk(
        &mut self,
        header: HunkHeader,
        lines: &[(DiffLineKind, &[u8])],
    ) -> std::io::Result<()> {
        // Upstream keeps only what follows the closing `@@` of the git hunk
        // header, prefixed with the file name — never the line numbers.
        self.out.extend_from_slice(b"@@");
        if let Some(func) = self.func(header.before_hunk_start as i64 - 1) {
            self.out.push(b' ');
            self.out.extend_from_slice(&self.path);
            self.out.extend_from_slice(b": ");
            self.out.extend_from_slice(&func);
        }
        self.out.push(b'\n');

        for &(kind, content) in lines {
            self.out.push(match kind {
                DiffLineKind::Context => b' ',
                DiffLineKind::Add => b'+',
                DiffLineKind::Remove => b'-',
            });
            self.out
                .extend_from_slice(content.strip_suffix(b"\n").unwrap_or(content));
            self.out.push(b'\n');
            if !content.ends_with(b"\n") {
                // git emits the missing newline itself, then the marker line,
                // which `read_patches()` sees as ordinary content.
                self.out
                    .extend_from_slice(b" \\ No newline at end of file\n");
            }
        }
        Ok(())
    }

    fn finish(self) {}
}

/// The bytes to diff: a blob from the object database, or a submodule rendered
/// the way `--submodule=short` renders it.
/// A section's `p->two->path`, `p->two->mode` and the two sides' blobs, `None` for the
/// side that does not exist.
fn section_sides<'s>(section: &'s Section<'_>) -> (&'s [u8], u32, Option<(ObjectId, u32)>, Option<(ObjectId, u32)>) {
    let mode = |m: &gix::objs::tree::EntryMode| u32::from(m.value());
    match section {
        Section::Plain(ChangeDetached::Addition { location, entry_mode, id, .. }) => {
            (location.as_slice(), mode(entry_mode), None, Some((*id, mode(entry_mode))))
        }
        Section::Plain(ChangeDetached::Deletion { location, entry_mode, id, .. }) => {
            (location.as_slice(), mode(entry_mode), Some((*id, mode(entry_mode))), None)
        }
        Section::Plain(ChangeDetached::Modification { location, previous_entry_mode, previous_id, entry_mode, id }) => (
            location.as_slice(),
            mode(entry_mode),
            Some((*previous_id, mode(previous_entry_mode))),
            Some((*id, mode(entry_mode))),
        ),
        Section::Plain(ChangeDetached::Rewrite { location, source_entry_mode, source_id, entry_mode, id, .. }) => (
            location.as_slice(),
            mode(entry_mode),
            Some((*source_id, mode(source_entry_mode))),
            Some((*id, mode(entry_mode))),
        ),
        Section::Paired { old_mode, old_id, new_path, new_mode, new_id, .. } => {
            (new_path.as_slice(), *new_mode, Some((*old_id, *old_mode)), Some((*new_id, *new_mode)))
        }
    }
}

fn content_of(repo: &gix::Repository, id: ObjectId, is_submodule: bool) -> Result<Vec<u8>> {
    if is_submodule {
        Ok(format!("Subproject commit {}\n", id.to_hex()).into_bytes())
    } else {
        Ok(repo.find_object(id)?.detach().data)
    }
}

/// `read_patches()`'s ` (mode change <old> => <new>)` suffix, which needs both
/// sides to exist and to differ (range-diff.c:156-159).
fn emit_mode_change(out: &mut Vec<u8>, old_mode: u32, new_mode: u32) {
    if old_mode != 0 && new_mode != 0 && old_mode != new_mode {
        out.extend_from_slice(
            format!(" (mode change {old_mode:06o} => {new_mode:06o})").as_bytes(),
        );
    }
}

/// `S_ISGITLINK()`: a submodule entry, whose "content" is the synthetic
/// `Subproject commit <id>` line rather than a blob.
fn is_gitlink(mode: u32) -> bool {
    mode & 0o170000 == 0o160000
}

/// git's `buffer_is_binary()`: a NUL byte within the first 8000 bytes.
fn is_binary(content: &[u8]) -> bool {
    content.iter().take(FIRST_FEW_BYTES).any(|&b| b == 0)
}

/// `quote_c_style()`: the name verbatim unless some byte needs escaping, in which
/// case the whole name double-quoted with C escapes. The table and the
/// `core.quotePath` flag it reads live in [`crate::quote`], shared with every
/// other verb that prints a path.
fn quote_c_style(path: &[u8]) -> String {
    crate::quote::quoted_name_string(path)
}

fn change_path(change: &ChangeDetached) -> &[u8] {
    match change {
        ChangeDetached::Addition { location, .. }
        | ChangeDetached::Deletion { location, .. }
        | ChangeDetached::Modification { location, .. }
        | ChangeDetached::Rewrite { location, .. } => location,
    }
}

// ---------------------------------------------------------------------------
// Commit-message plumbing (pretty.c)
// ---------------------------------------------------------------------------

/// The message lines `pp_remainder()` prints at indent 4, each already
/// right-trimmed by `is_blank_line()`, with leading blank lines skipped by
/// `skip_blank_lines()` and trailing ones removed by the final `strbuf_rtrim()`.
fn message_lines(msg: &BStr) -> Vec<Vec<u8>> {
    let bytes: &[u8] = msg;
    let mut lines: Vec<Vec<u8>> = bytes
        .split(|&b| b == b'\n')
        .map(|l| trim_end_ws(l).to_vec())
        .collect();
    // Splitting a newline-terminated message yields a trailing empty element.
    if bytes.last() == Some(&b'\n') {
        lines.pop();
    }
    let first_content = lines
        .iter()
        .position(|l| !l.is_empty())
        .unwrap_or(lines.len());
    lines.drain(..first_content);
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines
}

/// `pp_commit_easy(CMIT_FMT_ONELINE, ...)`: `format_subject()` with a single
/// space separator, i.e. the first paragraph folded onto one line.
fn subject_of(msg: &BStr) -> Vec<u8> {
    let mut title: Vec<u8> = Vec::new();
    for line in message_lines(msg) {
        if line.is_empty() {
            break;
        }
        if !title.is_empty() {
            title.push(b' ');
        }
        title.extend_from_slice(&line);
    }
    title
}

/// Strip trailing whitespace of git's `isspace` set.
fn trim_end_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&last) = s.last() {
        if last.is_ascii_whitespace() {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

// ---------------------------------------------------------------------------
// find_exact_matches() / get_correspondences() / linear-assignment.c
// ---------------------------------------------------------------------------

/// Pair off byte-identical diffs. Upstream's hashmap chains are LIFO, so when
/// the left range holds duplicates the highest index is matched first.
fn find_exact_matches(a: &mut [Patch], b: &mut [Patch]) {
    let mut map: HashMap<&[u8], Vec<usize>> = HashMap::new();
    for (i, p) in a.iter().enumerate() {
        map.entry(p.diff()).or_default().push(i);
    }
    // Collected first so the shared borrow of `a` ends before it is mutated.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (j, p) in b.iter().enumerate() {
        if let Some(i) = map.get_mut(p.diff()).and_then(Vec::pop) {
            pairs.push((i, j));
        }
    }
    drop(map);
    for (i, j) in pairs {
        a[i].matching = j as i64;
        b[j].matching = i as i64;
    }
}

/// Upstream's `diffsize()`: hunk count plus line count of the diff-of-diffs at
/// three context lines, with plain xdiff settings — note that `xpparam_t pp` is
/// zeroed there, so unlike every other diff in git the indent heuristic is off.
fn diffsize(a: &[u8], b: &[u8]) -> i64 {
    let input = InternedInput::new(a, b);
    let mut diff = Diff::compute(Algorithm::Myers, &input);
    diff.postprocess_no_heuristic(&input);
    let counter = LineCounter { count: 0 };
    UnifiedDiff::new(&diff, &input, counter, ContextSize::symmetrical(3))
        .consume()
        .unwrap_or(COST_MAX)
}

/// Counts one per hunk header plus one per emitted line.
struct LineCounter {
    count: i64,
}

impl ConsumeHunk for LineCounter {
    type Out = i64;

    fn consume_hunk(
        &mut self,
        _header: HunkHeader,
        lines: &[(DiffLineKind, &[u8])],
    ) -> std::io::Result<()> {
        self.count += 1 + lines.len() as i64;
        Ok(())
    }

    fn finish(self) -> i64 {
        self.count
    }
}

/// `a_util->diffsize * creation_factor / 100` (range-diff.c:391, 401), the price
/// of leaving a patch unmatched.
///
/// Upstream's `diffsize`, `creation_factor` and the whole `cost` matrix are
/// `int`, so the multiply is a 32-bit one and a large `--creation-factor` wraps
/// — `--creation-factor=2147483647` against a diffsize of 9 does not make
/// creation prohibitively expensive, it makes it *cheap*, and every patch is
/// reported as a deletion plus a creation. This port carries the costs as `i64`
/// (the matrix is a `Vec`, so there is no overflow to fear elsewhere), which is
/// why the truncation has to be reapplied here to keep the pairing identical.
/// `--creation-factor` is range-checked to `int` at parse time, and `diffsize`
/// is capped at `COST_MAX`, so only the product can leave the type.
fn creation_cost(diffsize: i64, creation_factor: i64) -> i64 {
    i64::from((diffsize as i32).wrapping_mul(creation_factor as i32) / 100)
}

/// Build and solve the cost matrix, recording the resulting correspondences.
///
/// `Err` is upstream's `die()` when the matrix would outgrow `max_memory`
/// (range-diff.c:335-344) — raised *before* any pairing is computed, so it
/// precedes the output even when one of the two ranges is empty.
fn get_correspondences(
    a: &mut [Patch],
    b: &mut [Patch],
    creation_factor: i64,
    max_memory: u64,
) -> std::result::Result<(), String> {
    let n = a.len() + b.len();
    // `st_mult(sizeof(int), st_mult(n, n))`, compared with `>=` so a budget
    // equal to the requirement is already too small.
    let cost_bytes = COST_ELEMENT_SIZE * (n as u64) * (n as u64);
    if cost_bytes >= max_memory {
        return Err(format!(
            "range-diff: unable to compute the range-diff, since it exceeds the \
             maximum memory for the cost matrix: {} ({cost_bytes} bytes) needed, \
             limited to {} ({max_memory} bytes)",
            humanise(cost_bytes),
            humanise(max_memory)
        ));
    }
    if n == 0 {
        return Ok(());
    }
    let mut cost = vec![0i64; n * n];

    for i in 0..a.len() {
        for j in 0..b.len() {
            cost[i + n * j] = if a[i].matching == j as i64 {
                0
            } else if a[i].matching < 0 && b[j].matching < 0 {
                diffsize(a[i].diff(), b[j].diff())
            } else {
                COST_MAX
            };
        }
        let c = if a[i].matching < 0 {
            creation_cost(a[i].diffsize, creation_factor)
        } else {
            COST_MAX
        };
        for j in b.len()..n {
            cost[i + n * j] = c;
        }
    }

    for j in 0..b.len() {
        let c = if b[j].matching < 0 {
            creation_cost(b[j].diffsize, creation_factor)
        } else {
            COST_MAX
        };
        for i in a.len()..n {
            cost[i + n * j] = c;
        }
    }

    for i in a.len()..n {
        for j in b.len()..n {
            cost[i + n * j] = 0;
        }
    }

    let mut a2b = vec![-1i64; n];
    let mut b2a = vec![-1i64; n];
    compute_assignment(n, n, &cost, &mut a2b, &mut b2a);

    for i in 0..a.len() {
        let j = a2b[i];
        if j >= 0 && (j as usize) < b.len() {
            a[i].matching = j;
            b[j as usize].matching = i as i64;
        }
    }
    Ok(())
}

/// `strbuf_humanise_bytes()` (`strbuf.c`), the `%s` of the `--max-memory` fatal:
/// git's truncating fraction arithmetic and its `>` (not `>=`) unit boundaries,
/// so `1048576` renders as `1024.00 KiB` and `1` as `1 byte`.
//
// NOTE: `index_pack.rs` carries a byte-identical private copy for its
// `--max-input-size` fatal. Hoisting one of them into a shared module is the
// right cleanup, but that is an edit outside this file.
fn humanise(bytes: u64) -> String {
    if bytes > 1 << 30 {
        format!(
            "{}.{:02} GiB",
            bytes >> 30,
            (bytes & ((1 << 30) - 1)) / 10_737_419
        )
    } else if bytes > 1 << 20 {
        let x = bytes + 5243; // git's rounding nudge
        format!("{}.{:02} MiB", x >> 20, ((x & ((1 << 20) - 1)) * 100) >> 20)
    } else if bytes > 1 << 10 {
        let x = bytes + 5;
        format!("{}.{:02} KiB", x >> 10, ((x & ((1 << 10) - 1)) * 100) >> 10)
    } else if bytes == 1 {
        "1 byte".to_string()
    } else {
        format!("{bytes} bytes")
    }
}

/// A port of `linear-assignment.c` — Jonker & Volgenant's shortest augmenting
/// path algorithm for the dense linear assignment problem.
///
/// `cost[column + column_count * row]` is the cost of assigning `column` to
/// `row`. `column2row` and `row2column` receive the assignment, `-1` where a
/// node stays unassigned. The control flow (including the two-phase augmenting
/// row reduction that re-queues in place, and the `goto update` that leaves `j`
/// holding the column the preceding scan left behind) is transcribed as-is.
fn compute_assignment(
    column_count: usize,
    row_count: usize,
    cost: &[i64],
    column2row: &mut [i64],
    row2column: &mut [i64],
) {
    let at = |column: usize, row: usize| cost[column + column_count * row];

    if column_count < 2 {
        column2row[..column_count].fill(0);
        row2column[..row_count].fill(0);
        return;
    }

    column2row[..column_count].fill(-1);
    row2column[..row_count].fill(-1);
    let mut v = vec![0i64; column_count];

    // Column reduction.
    for j in (0..column_count).rev() {
        let mut i1 = 0usize;
        for i in 1..row_count {
            if at(j, i1) > at(j, i) {
                i1 = i;
            }
        }
        v[j] = at(j, i1);
        if row2column[i1] == -1 {
            row2column[i1] = j as i64;
            column2row[j] = i1 as i64;
        } else {
            if row2column[i1] >= 0 {
                row2column[i1] = -2 - row2column[i1];
            }
            column2row[j] = -1;
        }
    }

    // Reduction transfer. `free_row` doubles as the work queue below, exactly as
    // upstream reuses the one allocation.
    let mut free_row = vec![0usize; row_count];
    let mut free_count = 0usize;
    // `i` is stored into free_row and used to mutate row2column[i]; not a plain slice read.
    #[allow(clippy::needless_range_loop)]
    for i in 0..row_count {
        let j1 = row2column[i];
        if j1 == -1 {
            free_row[free_count] = i;
            free_count += 1;
        } else if j1 < -1 {
            row2column[i] = -2 - j1;
        } else {
            let j1 = j1 as usize;
            // C's `!j1`: column 1 when j1 is 0, column 0 otherwise.
            let other = usize::from(j1 == 0);
            let mut min = at(other, i) - v[other];
            // `j` is passed to at(j, i) and compared to j1; not a plain index.
            #[allow(clippy::needless_range_loop)]
            for j in 1..column_count {
                if j != j1 && min > at(j, i) - v[j] {
                    min = at(j, i) - v[j];
                }
            }
            v[j1] -= min;
        }
    }

    let expected_free = row_count.saturating_sub(column_count);
    if free_count == expected_free {
        return;
    }

    // Augmenting row reduction, two phases.
    for _phase in 0..2 {
        let mut k = 0usize;
        let saved_free_count = free_count;
        free_count = 0;
        while k < saved_free_count {
            let i = free_row[k];
            k += 1;

            let mut j1 = 0usize;
            let mut u1 = at(j1, i) - v[j1];
            let mut j2: i64 = -1;
            let mut u2 = i64::MAX;
            // `j` is passed to at(j, i) and stored into j1/j2; not a plain index.
            #[allow(clippy::needless_range_loop)]
            for j in 1..column_count {
                let c = at(j, i) - v[j];
                if u2 > c {
                    if u1 < c {
                        u2 = c;
                        j2 = j as i64;
                    } else {
                        u2 = u1;
                        u1 = c;
                        j2 = j1 as i64;
                        j1 = j;
                    }
                }
            }
            if j2 < 0 {
                j2 = j1 as i64;
                u2 = u1;
            }

            let mut i0 = column2row[j1];
            if u1 < u2 {
                v[j1] -= u2 - u1;
            } else if i0 >= 0 {
                j1 = j2 as usize;
                i0 = column2row[j1];
            }

            if i0 >= 0 {
                if u1 < u2 {
                    k -= 1;
                    free_row[k] = i0 as usize;
                } else {
                    free_row[free_count] = i0 as usize;
                    free_count += 1;
                }
            }
            row2column[i] = j1 as i64;
            column2row[j1] = i as i64;
        }
    }

    // Augmentation.
    let saved_free_count = free_count;
    let mut d = vec![0i64; column_count];
    let mut pred = vec![0usize; column_count];
    let mut col: Vec<usize> = vec![0; column_count];
    for &i1 in &free_row[..saved_free_count] {
        let mut low = 0usize;
        let mut up = 0usize;
        let mut last;
        let mut min;
        let mut j: i64 = -1;

        for jj in 0..column_count {
            d[jj] = at(jj, i1) - v[jj];
            pred[jj] = i1;
            col[jj] = jj;
        }

        // `do { ... } while (low == up)` with two `goto update` exits.
        loop {
            last = low;
            min = d[col[up]];
            up += 1;
            // `up` is deliberately advanced inside the scan; the range is snapshotted
            // once, mirroring the C `for (k = up; ...)` bookkeeping.
            #[allow(clippy::mut_range_bound)]
            for k in up..column_count {
                j = col[k] as i64;
                let c = d[j as usize];
                if c <= min {
                    if c < min {
                        up = low;
                        min = c;
                    }
                    col[k] = col[up];
                    col[up] = j as usize;
                    up += 1;
                }
            }
            // Upstream jumps to `update` here without touching `j`, so the
            // augmenting path starts from whatever column the scan above left.
            if (low..up).any(|k| column2row[col[k]] == -1) {
                break;
            }

            // Scan a row: `do { ... } while (low != up)`.
            let mut jumped = false;
            loop {
                let j1 = col[low];
                low += 1;
                let i = column2row[j1] as usize;
                let u1 = at(j1, i) - v[j1] - min;
                // `up` is deliberately advanced inside the scan; the range is snapshotted
                // once, mirroring the C `for (k = up; ...)` bookkeeping.
                #[allow(clippy::mut_range_bound)]
                for k in up..column_count {
                    j = col[k] as i64;
                    let c = at(j as usize, i) - v[j as usize] - u1;
                    if c < d[j as usize] {
                        d[j as usize] = c;
                        pred[j as usize] = i;
                        if c == min {
                            if column2row[j as usize] == -1 {
                                jumped = true;
                                break;
                            }
                            col[k] = col[up];
                            col[up] = j as usize;
                            up += 1;
                        }
                    }
                }
                if jumped || low == up {
                    break;
                }
            }
            if jumped || low != up {
                break;
            }
        }

        // Updating of the column pieces.
        for &j1 in &col[..last] {
            v[j1] += d[j1] - min;
        }

        // Augmentation. Upstream `BUG()`s on a negative `j`; there is nothing
        // sensible to do here either, so leave the assignment untouched.
        if j < 0 {
            continue;
        }
        loop {
            let i = pred[j as usize];
            column2row[j as usize] = i as i64;
            std::mem::swap(&mut j, &mut row2column[i]);
            if i1 == i {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// output()
// ---------------------------------------------------------------------------

/// Walk both ranges in the order of the right-hand side, placing each left-hand
/// commit that has no counterpart once all of its predecessors have been shown.
/// The external program `--ext-diff` resolved for the run, with the state its
/// invocations share (`o->diff_path_counter` above all).
struct ExtDiff<'a, 'd, 'repo> {
    repo: &'a gix::Repository,
    ctx: &'a diff_pairs::ExtCtx<'d, 'repo>,
    pgm: &'a diff_pairs::ExternalDiff,
}

fn output(
    out: &mut Vec<u8>,
    a: &mut [Patch],
    b: &[Patch],
    opts: &Opts,
    ext: Option<&ExtDiff<'_, '_, '_>>,
    ws: &mut OuterWs<'_>,
) -> Result<()> {
    let patch_no_width = decimal_width(1 + a.len().max(b.len()) as u64);
    let mut dashes: Option<String> = None;
    let mut i = 0usize;
    let mut j = 0usize;

    while i < a.len() || j < b.len() {
        // Skip all the already-shown commits from the LHS.
        while i < a.len() && a[i].shown {
            i += 1;
        }

        // Show an unmatched LHS commit whose predecessors were shown.
        if i < a.len() && a[i].matching < 0 {
            if !opts.right_only {
                pair_header(out, patch_no_width, &mut dashes, Some(&a[i]), None, &opts.colors)?;
            }
            i += 1;
            continue;
        }

        // Show unmatched RHS commits.
        while j < b.len() && b[j].matching < 0 {
            if !opts.left_only {
                pair_header(out, patch_no_width, &mut dashes, None, Some(&b[j]), &opts.colors)?;
            }
            j += 1;
        }

        // Show a matching LHS/RHS pair. `-s`/`--no-patch` keeps the header but
        // drops the diff-of-diffs body (`DIFF_FORMAT_NO_OUTPUT`).
        if j < b.len() {
            let ai = b[j].matching as usize;
            pair_header(out, patch_no_width, &mut dashes, Some(&a[ai]), Some(&b[j]), &opts.colors)?;
            if opts.output_format & FMT_NO_OUTPUT == 0 {
                // `patch_diff()` → `diffcore_std()`: `diffcore_pickaxe()`'s
                // `regcomp_or_die()`, then `diffcore_order()`'s `prepare_order()`
                // (diff.c:7515-7521), each a `die()` with this header already out.
                if let Some(msg) = &opts.pickaxe_fatal {
                    return Err(crate::fatal::die(msg.clone()));
                }
                // `diffcore_order()` returns before `prepare_order()` when the
                // pickaxe emptied the queue (diffcore-order.c:118-119).
                if let Some(path) = &opts.orderfile {
                    let queued = opts
                        .pickaxe
                        .as_ref()
                        .is_none_or(|k| pickaxe_keeps(k, &a[ai].text, &b[j].text));
                    if queued {
                        super::diff_files::read_order_file(path)?;
                    }
                }
                // `dashes` is `find_unique_abbrev()`'s width, which is also the
                // width `--raw`'s null-id columns print to.
                let abbrev_len = dashes.as_deref().map_or(0, str::len);
                flush_pair(out, &a[ai].text, &b[j].text, abbrev_len, opts, ext, ws)?;
            }
            a[ai].shown = true;
            j += 1;
        }
    }
    Ok(())
}

/// `output_pair_header()` (range-diff.c:399): the two index/abbreviation columns, the
/// status character and the one-line subject.
///
/// The whole line is wrapped in one color — red for a dropped commit, green for a new
/// one, commit-yellow for a matched pair. A `!` pair is the exception: it opens in red
/// (the left side), and resets to re-open in yellow, green and yellow again so the
/// status character, the right-hand column and the subject each carry their own. With
/// color off every one of those strings is empty and the line reduces to plain text.
fn pair_header(
    out: &mut Vec<u8>,
    width: usize,
    dashes: &mut Option<String>,
    a: Option<&Patch>,
    b: Option<&Patch>,
    colors: &diff_color::DiffColors,
) -> Result<()> {
    let anchor = a.or(b).expect("at least one side is present");
    if dashes.is_none() {
        *dashes = Some("-".repeat(anchor.abbrev.len()));
    }
    let dashes: &str = dashes.as_deref().expect("set just above");

    let status = match (a, b) {
        (Some(_), None) => b'<',
        (None, Some(_)) => b'>',
        (Some(x), Some(y)) if x.text != y.text => b'!',
        _ => b'=',
    };
    let reset = colors.reset();
    let color_old = colors.get(diff_color::DiffSlot::Old);
    let color_new = colors.get(diff_color::DiffSlot::New);
    let color = match status {
        b'<' => color_old,
        b'>' => color_new,
        _ => colors.get(diff_color::DiffSlot::Commit),
    };
    let split = status == b'!';

    let mut line: Vec<u8> = Vec::new();
    line.extend_from_slice(if split { color_old } else { color }.as_bytes());
    match a {
        Some(p) => line.extend_from_slice(
            format!("{:>width$}:  {} ", p.index + 1, p.abbrev, width = width).as_bytes(),
        ),
        None => {
            line.extend_from_slice(format!("{:>width$}:  {dashes} ", "-", width = width).as_bytes())
        }
    }
    if split {
        line.extend_from_slice(reset.as_bytes());
        line.extend_from_slice(color.as_bytes());
    }
    line.push(status);
    if split {
        line.extend_from_slice(reset.as_bytes());
        line.extend_from_slice(color_new.as_bytes());
    }
    match b {
        Some(p) => line.extend_from_slice(
            format!(" {:>width$}:  {}", p.index + 1, p.abbrev, width = width).as_bytes(),
        ),
        None => {
            line.extend_from_slice(format!(" {:>width$}:  {dashes}", "-", width = width).as_bytes())
        }
    }
    if split {
        line.extend_from_slice(reset.as_bytes());
        line.extend_from_slice(color.as_bytes());
    }
    line.push(b' ');
    line.extend_from_slice(&anchor.subject);
    // `pp_commit_easy()` ends in `strbuf_rtrim(sb)` over the whole header buffer
    // (pretty.c:2363), so an empty subject — a wide encoding's, cut at its first
    // NUL — takes the separating space with it.
    while line.last().is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r')) {
        line.pop();
    }
    line.extend_from_slice(reset.as_bytes());
    line.push(b'\n');
    out.extend_from_slice(&line);
    Ok(())
}

/// `decimal_width()` from pager.c.
fn decimal_width(mut number: u64) -> usize {
    let mut width = 1;
    while number >= 10 {
        number /= 10;
        width += 1;
    }
    width
}

/// The diff-of-diffs: four-space indented, no file headers, and a hunk header
/// of `@@` plus the section name the `section_headers` driver finds.
///
/// Unlike [`diffsize`], this is the diff the user's `diff_options` configure —
/// `--diff-algorithm`, `--no-indent-heuristic`, `-U<n>`, the three
/// `--output-indicator-*` markers and the whole colour palette all land here and
/// nowhere else.
/// Write `body` with [`INDENT`] — the four-space `output_prefix`
/// `output_prefix_cb()` (range-diff.c:493-496) hands the outer diff — ahead of
/// each of its lines, the way `diff_line_prefix()` does for every emitter. The
/// pair headers are the one exception: `output_pair_header()` `fwrite`s its line
/// straight to `diffopt->file`.
fn indented(out: &mut Vec<u8>, body: &[u8]) {
    for line in body.split_inclusive(|b| *b == b'\n') {
        out.extend_from_slice(INDENT);
        out.extend_from_slice(line);
    }
}

/// `pprint_rename("a", "b")` (`diff.c`) for range-diff's filepair: the two
/// filespecs share no directory and no basename, so the general
/// `pfx{old => new}sfx` form collapses to the whole of both names.
const RENAME_NAME: &[u8] = b"a => b";

/// `diff_flush()` (diff.c:6519) for the one filepair `patch_diff()` queues:
/// raw/name/name-status/checkdiff first, then the stat group, then the patch —
/// with `separator` carried between them exactly as upstream carries it.
///
/// Three of those groups are gated on `diff_unmodified_pair()`
/// (`diff_flush_stat`, `diff_flush_checkdiff` and `diff_flush_patch` each open
/// with it) while the raw/name group is gated on `check_pair_status()` alone.
/// For this filepair the two answers differ only by content — the filespecs are
/// fixed at `a`/`b`, mode `0100644`, both valid — so the `=` pair whose two
/// patch texts are byte-identical lists in `--raw` and prints nothing anywhere
/// else, while still bumping the separator the stat group bumps unconditionally.
///
/// `abbrev_len` is `diff_aligned_abbrev(&p->one->oid, opt->abbrev)`'s width for
/// `--raw`'s two id columns. Both filespecs carry the null id
/// (`fill_filespec(spec, null_oid(), 0, 0100644)`, range-diff.c:481), which no
/// object matches, so `find_unique_abbrev()` leaves it at the requested length
/// and both columns are the same run of zeroes — the same length the pair
/// headers' `dashes` run to.
fn flush_pair(
    out: &mut Vec<u8>,
    a: &[u8],
    b: &[u8],
    abbrev_len: usize,
    opts: &Opts,
    ext: Option<&ExtDiff<'_, '_, '_>>,
    ws: &mut OuterWs<'_>,
) -> Result<()> {
    // `diffcore_std()` runs the pickaxe before `diff_flush()` (diff.c:7517-7518),
    // and `diff_flush()` returns at once on the empty queue it can leave
    // (diff.c:7197), so a dropped pair writes nothing in any format.
    if let Some(kind) = &opts.pickaxe {
        if !pickaxe_keeps(kind, a, b) {
            return Ok(());
        }
    }
    // `diffcore_apply_filter()` closes `diffcore_std()` (diff.c:7526): the pair is
    // a plain modification — `M`, with no `-B` score.
    if !super::diff_filter::apply(opts.diff_filter, &[(b'M', None)])[0] {
        return Ok(());
    }
    let fmt = opts.output_format;
    let unmodified = a == b;
    let mut separator = false;

    if fmt & (FMT_RAW | FMT_NAME | FMT_NAME_STATUS | FMT_CHECKDIFF) != 0 {
        // `flush_one_pair()` (diff.c:6079): checkdiff wins, then raw/name-status
        // share `diff_flush_raw()`, then name.
        if fmt & FMT_CHECKDIFF != 0 {
            if !unmodified {
                // `builtin_checkdiff()` asks both for `attr_path`, which is `b` (diff.c:4276-4277).
                let rules = ws.rules();
                let rule = super::diff::pair_ws_rule(rules, BStr::new("b"), false).map_err(crate::fatal::die)?;
                let marker_size = rules.marker_size(BStr::new("b"));
                check_pair(out, a, b, opts, rule, marker_size);
            }
        } else if fmt & (FMT_RAW | FMT_NAME_STATUS) != 0 {
            out.extend_from_slice(INDENT);
            // `diff_flush_raw()`: the mode/id columns are skipped under
            // `--name-status`, and a plain `M` prints only `p->one->path`.
            if fmt & FMT_NAME_STATUS == 0 {
                let zeroes = "0".repeat(abbrev_len);
                out.extend_from_slice(
                    format!(":100644 100644 {zeroes} {zeroes} ").as_bytes(),
                );
            }
            // `diff_flush_raw()` (diff.c:6471-6501): `inter_name_termination` is
            // a tab, or NUL under `-z`, and the name ends with
            // `line_termination`.
            out.extend_from_slice(match opts.nul_terminated {
                true => b"M\0a\0",
                false => b"M\ta\n",
            });
        } else {
            // `DIFF_FORMAT_NAME` writes `p->two->path`, the only place the `b`
            // side's name is ever printed.
            out.extend_from_slice(INDENT);
            out.extend_from_slice(match opts.nul_terminated {
                true => b"b\0",
                false => b"b\n",
            });
        }
        separator = true;
    }

    // `--dirstat=lines` reports directories and both paths sit at the root, so
    // it writes nothing — but it rides inside this block and so bumps the
    // separator (diff.c:6549-6566).
    let dirstat_by_line = fmt & FMT_DIRSTAT != 0 && opts.dirstat_by_line;
    if fmt & FMT_STAT_GROUP != 0 || dirstat_by_line {
        // `builtin_diffstat()` drops a modified pair whose xdiff emitted no `+`/`-`
        // record at all — "Even if may_differ, this might be the case due to
        // ignoring whitespace changes, etc." (diff.c:4256-4273) — which leaves
        // `data->nr == 0`, and every stat renderer then returns without a byte. An
        // identical pair and one that `-w` or `--ignore-blank-lines` reduced to
        // nothing both end there.
        let (added, deleted) = match unmodified {
            true => (0, 0),
            false => outer_diff_counts(a, b, opts),
        };
        if added + deleted != 0 {
            let files = [diffstat::StatFile::text(RENAME_NAME.to_vec(), added, deleted)];
            if fmt & FMT_NUMSTAT != 0 {
                // `show_numstat()` (diff.c:2892): a renamed row prints
                // `print_name` rather than the quoted `name`.
                // Under `-z` the renamed row is `\0<from>\0<to>\0` instead.
                let names: &[u8] = match opts.nul_terminated {
                    true => b"\0a\0b\0",
                    false => b"a => b\n",
                };
                indented(out, &[format!("{added}\t{deleted}\t").as_bytes(), names].concat());
            }
            if fmt & FMT_DIFFSTAT != 0 {
                let mut rendered = Vec::new();
                // `builtin/range-diff.c` never calls `init_diffstat_widths()`, so
                // what the options did not set reaches `show_stats()` as the
                // zeroes `repo_diff_setup()` left: a flat 80 columns, no
                // `$COLUMNS` and no `diff.stat*Width`.
                diffstat::show_stats(&mut rendered, &files, &opts.stat_widths, &opts.colors);
                indented(out, &rendered);
            }
            if fmt & FMT_SHORTSTAT != 0 {
                let mut rendered = Vec::new();
                diffstat::show_shortstats(&mut rendered, &files);
                indented(out, &rendered);
            }
        }
        separator = true;
    }

    // `--summary` never writes and never bumps the separator: `is_summary_empty()`
    // is true for a pair with no creation, deletion, rename, copy or mode change,
    // and this pair can have none of them.

    if fmt & FMT_PATCH != 0 {
        if separator {
            // `DIFF_SYMBOL_SEPARATOR`: the line prefix, then `line_termination`
            // (diff.c:1436-1440) — a NUL under `-z`.
            out.extend_from_slice(INDENT);
            out.push(if opts.nul_terminated { 0 } else { b'\n' });
        }
        // `run_diff_cmd()` (diff.c:4969-4972) hands the pair to the program and
        // returns before `builtin_diff()`. `diff_flush_patch()`'s
        // `diff_unmodified_pair()` test compares the two *paths*, `a` and `b`, so
        // an `=` pair reaches the program too. Neither side has an object id
        // (`get_filespec()`, range-diff.c:477-489), so `prepare_temp_file()` hands
        // over the worktree's `a` and `b` when they exist and `/dev/null`
        // otherwise, and both ids being the null id leaves `fill_metainfo()` no
        // `index` line to pass. The program's stdout is not indented: git gives
        // the child its own output descriptor.
        if let Some(ext) = ext {
            let pair = diff_pairs::ExtPair {
                old_path: "a".into(),
                new_path: "b".into(),
                old_id: ext.repo.object_hash().null(),
                new_id: ext.repo.object_hash().null(),
                old_mode: 0o100644,
                new_mode: 0o100644,
                old_oid_valid: false,
                new_oid_valid: false,
                kind: b'M',
                score: 0,
                dirty: [false, false],
                shown: None,
            };
            let naming = diff_pairs::IndexNaming {
                base_abbrev: abbrev_len,
                full_index: false,
                abbrev_explicit: None,
            };
            let run = diff_pairs::run_external_diff(ext.pgm, ext.repo, ext.ctx, &pair, &naming, 1, true)
                .map_err(crate::fatal::die)?;
            out.extend_from_slice(&run.stdout);
            if let Some(msg) = run.died {
                return Err(crate::fatal::die(msg));
            }
        } else {
            // `run_diff_cmd()` asks the `diff` check about `attr_path` and `builtin_diff()` the
            // `whitespace` one about `name_b`, for an `=` pair too (diff.c:4951, :4009).
            crate::unpack_sparse::check_attrs(ws.repo, crate::unpack_sparse::Check::Diff, "a".into());
            let rule = super::diff::pair_ws_rule(ws.rules(), BStr::new("b"), false).map_err(crate::fatal::die)?;
            if !unmodified {
                patch_diff(out, a, b, opts, rule)?;
            }
        }
    }
    Ok(())
}

/// `whitespace_rule()`'s and `ll_merge_marker_size()`'s checks in range-diff's own
/// process, which the outer diff asks for the filespec `get_filespec()` names `b`
/// (range-diff.c:477-495), each built by its first lookup.
struct OuterWs<'r> {
    repo: &'r gix::Repository,
    rules: Option<super::diff::WsRules<'r>>,
}

impl<'r> OuterWs<'r> {
    fn new(repo: &'r gix::Repository) -> Self {
        Self { repo, rules: None }
    }

    fn rules(&mut self) -> &mut super::diff::WsRules<'r> {
        let repo = self.repo;
        self.rules.get_or_insert_with(|| super::diff::WsRules::new(repo))
    }
}

/// `pickaxe_match()` (diffcore-pickaxe.c:130-177) for range-diff's one filepair,
/// through the same [`super::diff_pickaxe::Kind`] test `git diff` uses.
///
/// Both filespecs are valid, carry the null id with `oid_valid` clear, and are
/// named `a` and `b` (range-diff.c:477-489), so `--find-object` keeps the pair
/// only when it names the null id, and `diff_unmodified_pair()` never
/// short-circuits — the paths differ. `-G` gives up on a binary side, since the
/// `section_headers` driver has no textconv.
fn pickaxe_keeps(kind: &super::diff_pickaxe::Kind, a: &[u8], b: &[u8]) -> bool {
    match kind {
        super::diff_pickaxe::Kind::ObjFind(ids) => ids.iter().any(|id| id.is_null()),
        super::diff_pickaxe::Kind::Grep(_) if is_binary(a) || is_binary(b) => false,
        _ => kind.content_hit(Some(a), Some(b)),
    }
}

/// The added/deleted counts `diffstat_consume()` accumulates for the outer diff:
/// every `+` and `-` record xdiff emits. `builtin_diffstat()` runs `xdi_diff_outf()`
/// with the same `xpp.flags` the patch does and `o->context` as its context
/// (diff.c:4241-4250), so the whitespace flags reach the counts too.
fn outer_diff_counts(a: &[u8], b: &[u8], opts: &Opts) -> (u64, u64) {
    let (before, after) = (diff::byte_lines(a), diff::byte_lines(b));
    let changes = outer_changes(&before, &after, opts);
    let geom = diff_pairs::EmitGeometry {
        ctx: opts.context as usize,
        inter_hunk_ctx: opts.inter_hunk_ctx,
        func_context: false,
        funcname: Some(section_headers()),
    };
    let (added, deleted) = diff_pairs::emit_hunks(&before, &after, &changes, &geom, &mut NoSink);
    (added as u64, deleted as u64)
}

/// A sink that discards what [`diff_pairs::emit_hunks`] hands it, for the counts.
struct NoSink;

impl diff_pairs::EmitSink for NoSink {
    fn hunk(&mut self, _: usize, _: usize, _: usize, _: usize, _: &[u8]) {}
    fn record(&mut self, _: u8, _: &[u8]) {}
}

/// `xdl_diff()`'s change script for the outer diff, over the records of the two
/// patch texts. The records are compared under `xpp.flags` — the `-w`/`-b`/
/// `--ignore-space-at-eol`/`--ignore-cr-at-eol` bits `add_diff_options()` sets on
/// `diffopt` (diff.c:6196-6207) — by interning each one's whitespace-normalized
/// form, while [`diff_pairs::compute_compacted`] slides the groups over the
/// original bytes, as `xdl_change_compact()` does. A change whose every record is
/// blank under `--ignore-blank-lines` (`xdl_mark_ignorable_lines()`), or matches an
/// `-I` pattern (`xdl_mark_ignorable_regex()`, which skips a change the first pass
/// already marked, xdiff/xdiffi.c:1070-1074), carries the `ignore` bit
/// `xdl_get_hunk()` weighs. The same path `git diff` takes.
fn outer_changes(before: &[&[u8]], after: &[&[u8]], opts: &Opts) -> Vec<diff_pairs::Change> {
    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
    input.update_before(before.iter().map(|l| diff::normalize_line(l, opts.ws)));
    input.update_after(after.iter().map(|l| diff::normalize_line(l, opts.ws)));
    // `xdi_diff()` (xdiff-interface.c:141-142) trims a diff without context.
    if opts.context == 0 {
        input.trim_common_tail(&before.concat(), &after.concat());
    }
    let diff = diff_pairs::compute_compacted(opts.algorithm, &input, before, after, opts.indent_heuristic);
    diff.hunks()
        .map(|h| {
            let (i1, chg1) = (h.before.start as usize, h.before.len());
            let (i2, chg2) = (h.after.start as usize, h.after.len());
            let all = |pred: &dyn Fn(&[u8]) -> bool| {
                before[i1..i1 + chg1].iter().all(|l| pred(l))
                    && after[i2..i2 + chg2].iter().all(|l| pred(l))
            };
            let ignore = (opts.ignore_blank_lines
                && all(&|l| diff::is_blank_record(l, opts.ws)))
                || (!opts.ignore_lines.is_empty()
                    && all(&|l| opts.ignore_lines.iter().any(|p| p.is_match(l))));
            diff_pairs::Change { i1, chg1, i2, chg2, ignore }
        })
        .collect()
}

/// `section_headers` (range-diff.c:470-475): the userdiff driver `get_filespec()`
/// hangs on both sides of the outer diff, whose funcname patterns name each outer
/// hunk after the nearest ` ## <section> ##` or inner `@@` line above it.
fn section_headers() -> &'static crate::userdiff::FuncName {
    static DRIVER: std::sync::OnceLock<crate::userdiff::FuncName> = std::sync::OnceLock::new();
    DRIVER.get_or_init(|| {
        crate::userdiff::FuncName::compile(&crate::userdiff::FuncPattern {
            pattern: "^ ## (.*) ##$\n^.?@@ (.*)$".to_string(),
            extended: true,
            icase: false,
        })
        .expect("the built-in section_headers patterns compile")
    })
}

/// `builtin_checkdiff()` (diff.c:3808) driving `checkdiff_consume()`
/// (diff.c:3196) over the outer diff.
///
/// Only the new side is examined, and the diff it walks is its own: `xecfg.ctxlen
/// = 1` with `xpp.flags = 0`, so neither `--diff-algorithm` nor the indent
/// heuristic nor any `-w`-family flag reaches it. `data.filename` is
/// `name_b ? name_b : name_a`, and `name_b` is set whenever the two paths differ
/// — always, here — so every report names `b`.
fn check_pair(out: &mut Vec<u8>, a: &[u8], b: &[u8], opts: &Opts, ws_rule: u32, marker_size: usize) {
    let set = opts.colors.get(diff_color::DiffSlot::New);
    let ws_color = opts.colors.get(diff_color::DiffSlot::Whitespace);
    let reset = opts.colors.reset();

    let after: Vec<&[u8]> = b.split_inclusive(|c| *c == b'\n').collect();
    let input = InternedInput::new(a, b);
    let mut diff = Diff::compute(Algorithm::Myers, &input);
    diff.postprocess_no_heuristic(&input);

    for h in diff.hunks() {
        let start = h.after.start as usize;
        for (k, line) in after[start..start + h.after.len()].iter().enumerate() {
            // `checkdiff_consume_hunk()` resets `lineno` to the hunk's `nb - 1`
            // and every `+`/` ` record steps it, which makes it the line's
            // one-based position in the postimage.
            let lineno = start + k + 1;
            // xdiff hands whole lines to the consumer: a final line without a
            // terminator arrives with the newline `xdl_emit_diff()` writes ahead
            // of the `\ No newline at end of file` marker.
            let mut body: Vec<u8> = (*line).to_vec();
            if body.last() != Some(&b'\n') {
                body.push(b'\n');
            }
            if diff_files::is_conflict_marker_sized(&body, marker_size) {
                indented(out, format!("b:{lineno}: leftover conflict marker\n").as_bytes());
            }
            let bad = diff_color::ws_check(&body, ws_rule);
            if bad == 0 {
                continue;
            }
            indented(
                out,
                format!("b:{lineno}: {}.\n", diff_color::whitespace_error_string(bad)).as_bytes(),
            );
            // `emit_line(o, set, reset, line, 1)` prints the `+` marker xdiff
            // prepended, then `ws_check_emit()` repaints the body — which is
            // itself a patch line, so a `+` line of the new series shows as `++`.
            out.extend_from_slice(INDENT);
            out.extend_from_slice(set.as_bytes());
            out.push(b'+');
            out.extend_from_slice(reset.as_bytes());
            diff_color::ws_check_emit(out, &body, ws_rule, set, reset, ws_color);
        }
    }

    // The `WS_BLANK_AT_EOF` tail (diff.c:3853-3869), whose `fprintf` is the one
    // report in this function that does *not* carry the line prefix.
    if ws_rule & diff_color::WS_BLANK_AT_EOF != 0 {
        let (_, post) = diff_color::check_blank_at_eof(a, b);
        if post != 0 {
            out.extend_from_slice(
                format!(
                    "b:{post}: {}.\n",
                    diff_color::whitespace_error_string(diff_color::WS_BLANK_AT_EOF)
                )
                .as_bytes(),
            );
        }
    }
}

/// `patch_diff()` (range-diff.c:491-498) as far as `builtin_diff()`'s patch goes:
/// the outer change script through [`diff_pairs::emit_hunks`] — the `xdl_emit_diff`
/// port `git diff` uses — into [`OuterHunks`], which paints each record the way
/// `fn_out_consume()` does.
fn patch_diff(out: &mut Vec<u8>, a: &[u8], b: &[u8], opts: &Opts, ws_rule: u32) -> Result<()> {
    let (before, after) = (diff::byte_lines(a), diff::byte_lines(b));
    let changes = outer_changes(&before, &after, opts);

    // `builtin_diff()`'s pre-pass (diff.c:1920-1927): the two patch texts are this
    // filepair's pre- and post-images, and the check is skipped outright — leaving
    // both counters at zero, which disables it — unless the rule is on.
    let blank_at_eof = match ws_rule & diff_color::WS_BLANK_AT_EOF != 0 {
        true => diff_color::check_blank_at_eof(a, b),
        false => (0, 0),
    };

    let geom = diff_pairs::EmitGeometry {
        ctx: opts.context as usize,
        inter_hunk_ctx: opts.inter_hunk_ctx,
        func_context: opts.func_context,
        funcname: Some(section_headers()),
    };

    // A word diff, or move detection with color on, needs the whole patch before
    // anything is written: `diff_flush_patch_all_file_pairs()` collects every
    // symbol, marks the moved blocks, and only then emits (diff.c:7102-7130). The
    // outer patch is assembled plain and handed to the same symbol pass `git diff`
    // uses, with range-diff's two flags set on it and `output_prefix`'s indent put
    // in front of every line it writes.
    let extra = match &opts.extra {
        Ok(extra) => extra,
        Err(msg) => return Err(crate::fatal::die(msg.clone())),
    };
    if extra.repaints(opts.colors.enabled()) {
        let mut plain = PlainHunks { buf: Vec::new(), indicators: opts.indicators };
        diff_pairs::emit_hunks(&before, &after, &changes, &geom, &mut plain);
        let paint = diff_color::PaintOptions {
            ws_error_highlight: opts.ws_error_highlight,
            indicators: (opts.indicators[IND_NEW], opts.indicators[IND_OLD], opts.indicators[IND_CONTEXT]),
            suppress_hunk_header_line_count: true,
            dual_color_diffed_diffs: opts.dual,
            // `output_prefix_cb()` hands back the indent as `diff_line_prefix()`
            // (range-diff.c:501-529), which the painter writes itself — only where
            // git does inside a word diff's records.
            line_prefix: INDENT.to_vec(),
            ..Default::default()
        };
        let file = diff_color::FilePaint { blank_at_eof, ..diff_color::FilePaint::new(ws_rule) };
        let painted = diff_color::colorize_patch_ex(&plain.buf, &opts.colors, &paint, &[], file, extra);
        out.extend_from_slice(&painted);
        return Ok(());
    }

    let mut sink = OuterHunks {
        out,
        indicators: opts.indicators,
        colors: &opts.colors,
        dual: opts.dual,
        ws_rule,
        ws_error_highlight: opts.ws_error_highlight,
        blank_at_eof,
        lno_pre: 0,
        lno_post: 0,
    };
    diff_pairs::emit_hunks(&before, &after, &changes, &geom, &mut sink);
    Ok(())
}

/// The outer patch as xdiff's callback would hand it to `fn_out_consume()`: the
/// `@@ -a,b +c,d @@ <section>` header `xdl_emit_hunk_hdr()` writes, and each record
/// behind its `o->output_indicators[]` sign.
struct PlainHunks {
    buf: Vec<u8>,
    /// Indexed by [`IND_NEW`] / [`IND_OLD`] / [`IND_CONTEXT`].
    indicators: [u8; 3],
}

impl diff_pairs::EmitSink for PlainHunks {
    fn hunk(&mut self, s1: usize, len1: usize, s2: usize, len2: usize, func: &[u8]) {
        diff_pairs::write_hunk_header(&mut self.buf, s1, len1, s2, len2, func);
    }

    fn record(&mut self, marker: u8, content: &[u8]) {
        let ind = match marker {
            b'+' => IND_NEW,
            b'-' => IND_OLD,
            _ => IND_CONTEXT,
        };
        self.buf.push(self.indicators[ind]);
        self.buf.extend_from_slice(content);
        // A patch text always ends its lines; see [`OuterHunks::record`].
        if !content.ends_with(b"\n") {
            self.buf.push(b'\n');
        }
    }
}

/// Writes the outer hunks, colouring each line the way `fn_out_consume()` →
/// `emit_diff_symbol()` does.
struct OuterHunks<'a> {
    out: &'a mut Vec<u8>,
    /// `o->output_indicators`, indexed by [`IND_NEW`] / [`IND_OLD`] /
    /// [`IND_CONTEXT`].
    indicators: [u8; 3],
    /// `diff_get_color_opt()`'s table, all empty strings with colour off.
    colors: &'a diff_color::DiffColors,
    /// `o->flags.dual_color_diffed_diffs`.
    dual: bool,
    /// `ecbdata->ws_rule`.
    ws_rule: u32,
    /// `o->ws_error_highlight`.
    ws_error_highlight: u32,
    /// `ecbdata->blank_at_eof_in_preimage` / `_postimage`.
    blank_at_eof: (usize, usize),
    /// `ecbdata->lno_in_preimage` / `_postimage`, reset from each hunk header by
    /// `find_lno()` (diff.c:2424-2437) and stepped per emitted line.
    lno_pre: usize,
    lno_post: usize,
}

impl OuterHunks<'_> {
    /// `new_blank_line_at_eof()` (diff.c:1685-1694), against the line counters as
    /// they stand after this line's increment.
    fn new_blank_line_at_eof(&self, line: &[u8]) -> bool {
        let (pre, post) = self.blank_at_eof;
        if self.ws_rule & diff_color::WS_BLANK_AT_EOF == 0 || pre == 0 || post == 0 {
            return false;
        }
        if pre > self.lno_pre || post > self.lno_post {
            return false;
        }
        diff_color::ws_blank_line(line)
    }
}

impl diff_pairs::EmitSink for OuterHunks<'_> {
    fn hunk(&mut self, s1: usize, len1: usize, s2: usize, len2: usize, func: &[u8]) {
        // `find_lno()` reads the two numbers back out of the header xdiff just
        // wrote, and `xdl_emit_hunk_hdr()` writes `s - 1` for an empty side — the
        // 0-based start — and the 1-based start otherwise.
        let start = |s: usize, len: usize| if len == 0 { s } else { s + 1 };
        self.lno_pre = start(s1, len1);
        self.lno_post = start(s2, len2);

        // `diff_line_prefix()` first, then the header the `fraginfo` palette
        // paints, its line counts dropped by `suppress_hunk_header_line_count`.
        self.out.extend_from_slice(INDENT);
        diff_color::emit_hunk_header_suppressed(self.out, self.colors, self.dual, func);
    }

    fn record(&mut self, marker: u8, content: &[u8]) {
        // `fn_out_consume()`'s three cases, each stepping the line counters
        // before it emits (diff.c:2499-2512).
        let (ck, ind, side) = match marker {
            b'+' => {
                self.lno_post += 1;
                (diff_color::ContentKind::Plus, IND_NEW, diff_color::WSEH_NEW)
            }
            b'-' => {
                self.lno_pre += 1;
                (diff_color::ContentKind::Minus, IND_OLD, diff_color::WSEH_OLD)
            }
            _ => {
                self.lno_pre += 1;
                self.lno_post += 1;
                (diff_color::ContentKind::Context, IND_CONTEXT, diff_color::WSEH_CONTEXT)
            }
        };
        // `emit_line_0()` writes the prefix, then the sign, then the record — with
        // the line terminator held back past the closing reset (diff.c:801-807). A
        // NUL sign (the empty `--output-indicator-*` value) writes no column at
        // all: `if (first) fputc(first, file)` (diff.c:786-787). A patch text
        // always ends its lines, so only a truncated final record can lack the
        // terminator.
        let terminated: Vec<u8>;
        let line: &[u8] = if content.ends_with(b"\n") {
            content
        } else {
            terminated = [content, b"\n"].concat();
            &terminated
        };
        let blank_at_eof = ck == diff_color::ContentKind::Plus && self.new_blank_line_at_eof(line);
        self.out.extend_from_slice(INDENT);
        diff_color::emit_content_symbol(
            self.out,
            self.colors,
            self.dual,
            ck,
            0,
            self.indicators[ind],
            line,
            self.ws_rule,
            self.ws_error_highlight & side != 0,
            blank_at_eof,
        );
    }
}
