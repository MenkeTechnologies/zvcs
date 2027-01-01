use anyhow::{anyhow, bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use gix::bstr::ByteSlice;
use gix::prelude::ObjectIdExt;
use gix::hash::ObjectId;
use gix::object::tree::diff::ChangeDetached;
use gix::objs::tree::EntryKind;

use super::filespec::{content_of, fill_mmfile_again, filespec_is_binary, is_binary, populate};
use super::diff_color;
// `--color=<when>` (and `--color`/`--no-color`): whether `%C`/`%d` emit ANSI.
// One tri-state for the whole port, so the value grammar cannot drift.
use super::diff_color::ColorWhen;
use super::diffstat::{self, StatWidths};
use super::line_log;
use super::pretty_pad::{FlushType, FormatMagic, PadState, WrapState};

/// `usage_with_options()` over `builtin/log.c`'s `builtin_log_usage` and option
/// table. `git show` and `git whatchanged` are the same builtin and print it too.
pub(super) const USAGE: &str = r"usage: git log [<options>] [<revision-range>] [[--] <path>...]
   or: git show [<options>] <object>...

    -q, --[no-]quiet      suppress diff output
    --[no-]source         show source
    --[no-]use-mailmap    use mail map file
    --[no-]mailmap        alias of --use-mailmap
    --clear-decorations   clear all previously-defined decoration filters
    --[no-]decorate-refs <pattern>
                          only decorate refs that match <pattern>
    --[no-]decorate-refs-exclude <pattern>
                          do not decorate refs that match <pattern>
    --[no-]decorate[=...] decorate options
    -L <range:file>       trace the evolution of line range <start>,<end> or function :<funcname> in <file>

";

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. `git show` and `git whatchanged` are the same builtin and print it
/// too. It is [`USAGE`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `--[no-]i-still-use-this`.
/// Captured byte-for-byte from stock git 2.55.0's `git log --help-all`.
pub(super) const USAGE_ALL: &str = r#"usage: git log [<options>] [<revision-range>] [[--] <path>...]
   or: git show [<options>] <object>...

    -q, --[no-]quiet      suppress diff output
    --[no-]source         show source
    --[no-]use-mailmap    use mail map file
    --[no-]i-still-use-this
                          <use this deprecated command>
    --[no-]mailmap        alias of --use-mailmap
    --clear-decorations   clear all previously-defined decoration filters
    --[no-]decorate-refs <pattern>
                          only decorate refs that match <pattern>
    --[no-]decorate-refs-exclude <pattern>
                          do not decorate refs that match <pattern>
    --[no-]decorate[=...] decorate options
    -L <range:file>       trace the evolution of line range <start>,<end> or function :<funcname> in <file>

"#;

/// Every long option `git log` recognises, without its leading `--`, sorted so a
/// binary search resolves it.
///
/// git's `cmd_log_init_finish()` runs `parse_options()` over `builtin_log_options`
/// and then `setup_revisions()` over `revision.c`'s `handle_revision_opt()` and
/// `diff.c`'s `diff_opt_parse()`; whatever those three leave unconsumed is reported
/// by `builtin/log.c:320` as `unrecognized argument`. Membership here is therefore
/// what separates "git has no such option" from "git has it and this port does not
/// implement it" — the two must not answer with the same message, so this list
/// exists to keep the second population out of git's wording.
///
/// Derived from git 2.55.0 and verified against the stock binary: every option-shaped
/// token in the git tree (`--[a-z][a-z0-9-]*` literals plus the `"name"` field of every
/// `OPT_*`/`parse_long_opt` entry) was run through `git log <tok>` and `git log <tok>=x`,
/// and every token that did not answer `unrecognized argument` is listed here.
const GIT_LOG_LONG_OPTS: &[&str] = &[
    "abbrev",
    "abbrev-commit",
    "after",
    "all",
    "all-match",
    "alternate-refs",
    "always",
    "ancestry-path",
    "anchored",
    "author",
    "author-date-order",
    "basic-regexp",
    "before",
    "binary",
    "bisect",
    "boundary",
    "branches",
    "break-rewrites",
    "cc",
    "check",
    "cherry",
    "cherry-mark",
    "cherry-pick",
    "children",
    "clear-decorations",
    "color",
    "color-moved",
    "color-moved-ws",
    "color-words",
    "combined-all-paths",
    "committer",
    "compact-summary",
    "count",
    "cumulative",
    "date",
    "date-order",
    "dd",
    "decorate",
    "decorate-refs",
    "decorate-refs-exclude",
    "default",
    "default-prefix",
    "dense",
    "diff-algorithm",
    "diff-filter",
    "diff-merges",
    "dirstat",
    "dirstat-by-file",
    "do-walk",
    "dst-prefix",
    "encode-email-headers",
    "encoding",
    "end-of-options",
    "exclude",
    "exclude-first-parent-only",
    "exclude-hidden",
    "exit-code",
    "expand-tabs",
    "ext-diff",
    "extended-regexp",
    "filter",
    "find-copies",
    "find-copies-harder",
    "find-object",
    "find-renames",
    "first-parent",
    "fixed-strings",
    "follow",
    "format",
    "full-diff",
    "full-history",
    "full-index",
    "function-context",
    "git-completion-helper",
    "git-completion-helper-all",
    "glob",
    "graph",
    "graph-indent",
    // `graph-lane-limit` is absent here on purpose. git 2.55.0 parses it only
    // through `skip_prefix(arg, "--graph-lane-limit=", …)`, so the bare spelling
    // is `fatal: unrecognized argument: …` — which omission gives — while the
    // `=<n>` form is read by the option loop itself before this table is asked.
    //
    // It is also new since 2.50.1, which rejects it, and absent from 2.39
    // entirely; it appears in neither `-h` nor `--help-all`.
    //
    // (`--max-count-oldest` and `--exclude-hidden` do stay: they fail under
    // stock with `requires a value`, which is the known-but-unimplemented
    // population this list exists for.)
    "grep",
    "grep-reflog",
    "help",
    "help-all",
    "histogram",
    "i-still-use-this",
    "ignore-all-space",
    "ignore-blank-lines",
    "ignore-cr-at-eol",
    "ignore-matching-lines",
    "ignore-missing",
    "ignore-space-at-eol",
    "ignore-space-change",
    "ignore-submodules",
    "in-commit-order",
    "indent-heuristic",
    "indexed-objects",
    "inter-hunk-context",
    "invert-grep",
    "irreversible-delete",
    "ita-invisible-in-index",
    "ita-visible-in-index",
    "left-only",
    "left-right",
    "line-prefix",
    "log-size",
    "mailmap",
    "max-age",
    "max-count",
    "max-count-oldest",
    "max-depth",
    "max-parents",
    "maximal-only",
    "merge",
    "merges",
    "min-age",
    "min-parents",
    "minimal",
    "name-only",
    "name-status",
    "no-abbrev",
    "no-abbrev-commit",
    "no-color",
    "no-color-moved",
    "no-color-moved-ws",
    "no-commit-id",
    "no-compact-summary",
    "no-decorate",
    "no-decorate-refs",
    "no-decorate-refs-exclude",
    "no-diff-merges",
    "no-encode-email-headers",
    "no-exit-code",
    "no-expand-tabs",
    "no-ext-diff",
    "no-filter",
    "no-find-copies-harder",
    "no-follow",
    "no-full-index",
    "no-function-context",
    "no-graph",
    "no-graph-indent",
    "no-i-still-use-this",
    "no-ignore-matching-lines",
    "no-indent-heuristic",
    "no-kept-objects",
    "no-mailmap",
    "no-max-parents",
    "no-merges",
    "no-min-parents",
    "no-notes",
    "no-patch",
    "no-prefix",
    "no-quiet",
    "no-relative",
    "no-rename-empty",
    "no-renames",
    "no-show-signature",
    "no-source",
    "no-standard-notes",
    "no-text",
    "no-textconv",
    "no-use-mailmap",
    "no-walk",
    "not",
    "notes",
    "numstat",
    "objects",
    "objects-edge",
    "objects-edge-aggressive",
    "oneline",
    "output",
    "output-indicator-context",
    "output-indicator-new",
    "output-indicator-old",
    "parents",
    "patch",
    "patch-with-raw",
    "patch-with-stat",
    "patience",
    "perl-regexp",
    "pickaxe-all",
    "pickaxe-regex",
    "pretty",
    "quiet",
    "raw",
    "reflog",
    "regexp-ignore-case",
    "relative",
    "relative-date",
    "remerge-diff",
    "remotes",
    "remove-empty",
    "rename-empty",
    "reverse",
    "right-only",
    "root",
    "rotate-to",
    "shortstat",
    "show-linear-break",
    "show-notes",
    "show-notes-by-default",
    "show-pulls",
    "show-signature",
    "simplify-by-decoration",
    "simplify-merges",
    "since",
    "since-as-filter",
    "single-worktree",
    "skip",
    "skip-to",
    "source",
    "sparse",
    "src-prefix",
    "standard-notes",
    "stat",
    "stat-count",
    "stat-graph-width",
    "stat-name-width",
    "stat-width",
    "stdin",
    "submodule",
    "summary",
    "tags",
    "text",
    "textconv",
    "topo-order",
    "unified",
    "unpacked",
    "until",
    "use-mailmap",
    "verify-objects",
    "walk-reflogs",
    "word-diff",
    "word-diff-regex",
    "ws-error-highlight",
];

/// Every short option `git log` recognises, verified the same way (`-a` through `-Z`
/// against the stock binary). Digits are absent because `-<n>` is `--max-count=<n>`
/// and is consumed before the fallthrough that consults this.
const GIT_LOG_SHORT_OPTS: &str = "abcghilmnpqrstuvwzBCDEFGILMOPRSUWX";

/// Whether `git log`'s own parser would recognise `arg` — the test `builtin/log.c`
/// makes implicitly by having consumed it before its leftover check.
///
/// A long option is matched by name with any `=<value>` cut off, which is git's
/// granularity: `--pretty` and `--pretty=x` are the same table entry, while
/// `--no-pretty` is a distinct one that git does not have. A short option is matched
/// on its first letter only, because that is the one `parse_options` looks up before
/// it either consumes an attached value (`-U5`) or re-emits the rest of the cluster.
fn git_log_knows(arg: &str) -> bool {
    if let Some(rest) = arg.strip_prefix("--") {
        let name = rest.split('=').next().unwrap_or(rest);
        return GIT_LOG_LONG_OPTS.binary_search(&name).is_ok();
    }
    match arg.strip_prefix('-').and_then(|rest| rest.chars().next()) {
        Some(c) => GIT_LOG_SHORT_OPTS.contains(c),
        None => false,
    }
}

/// The terminal width git assumes for `--stat` when stdout is not a terminal.
/// git's `MINIMUM_ABBREV`: no `--abbrev` may cut an id shorter than this.
const MINIMUM_ABBREV: usize = 4;

/// git's `DEFAULT_ABBREV`, the length a valueless `--abbrev` selects.
const DEFAULT_ABBREV: usize = 7;

/// Parse an integer with git's lenient `strtoul`-ish behavior for a `--stat*=<n>`
/// value; a non-numeric value leaves the slot at its "unset" sentinel.
fn parse_stat_i64(s: &str) -> i64 {
    s.parse::<i64>().unwrap_or(-1)
}


/// git's ref-decoration style (`--decorate` / `log.decorate`): whether commit
/// decorations are shown and, when shown, with short (`main`) or full
/// (`refs/heads/main`) ref names.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecorateStyle {
    /// No decorations on the built-in header/oneline formats.
    Off,
    /// `main`, `tag: v1`, `origin/main`.
    Short,
    /// `refs/heads/main`, `tag: refs/tags/v1`, `refs/remotes/origin/main`.
    Full,
}

/// git's `parse_decoration_style`: a maybe-bool (`true`/`false`/`yes`/`no`/
/// `on`/`off`/integer), or the words `short`/`full`/`auto`. `auto` resolves to
/// `Short` when stdout is a terminal and `Off` otherwise, matching git's
/// `auto_decoration_style()` (builtin/log.c):
///
/// ```c
/// return (isatty(1) || pager_in_use()) ? DECORATE_SHORT_REFS : 0;
/// ```
///
/// The second half was missing, and it is the half that fires in practice:
/// when git pages its own output, stdout is a pipe into the pager, so an
/// `isatty(1)`-only test decides "not a terminal" and drops the decorations a
/// user sees every day. `GIT_PAGER_IN_USE` is how the paging parent says so.
fn auto_decoration_style() -> bool {
    std::io::stdout().is_terminal() || crate::pager::in_use()
}

/// `auto_decoration_style`. Returns `None` for a value git rejects — config
/// treats that as `Off`, while `--decorate=<value>` makes it fatal.
pub(crate) fn parse_decoration_style(value: &str) -> Option<DecorateStyle> {
    let lower = value.to_ascii_lowercase();
    match lower.as_str() {
        "true" | "yes" | "on" | "short" => return Some(DecorateStyle::Short),
        "false" | "no" | "off" | "" => return Some(DecorateStyle::Off),
        "full" => return Some(DecorateStyle::Full),
        "auto" => {
            return Some(if auto_decoration_style() {
                DecorateStyle::Short
            } else {
                DecorateStyle::Off
            })
        }
        _ => {}
    }
    // `git_parse_maybe_bool()` reads any integer `git_parse_int()` takes, hex and
    // unit suffixes included: a non-zero value is true (Short).
    crate::optint::maybe_bool(value).map(|on| if on { DecorateStyle::Short } else { DecorateStyle::Off })
}

/// `git log` — commit history reachable from a starting revision (default `HEAD`).
///
/// Ported invocation forms:
///   * `git log [<rev>...]`                      → history from `HEAD`, a revision, or the
///     union of several revisions
///   * `-- <pathspec>...`                        → path-limited traversal: show only commits
///     that touched a matching pathspec, magic (`:(exclude)`, `:(glob)`, …) included
///   * `-n N` / `--max-count=N` / `-N` / `-nN`   → limit the number of commits shown
///   * `--skip=N`                                → drop the first N selected commits
///   * `--all`                                   → start from every ref plus `HEAD`
///   * `--reflog`                                → `add_reflogs_to_pending()`: the old
///     and the new id of every entry of every reflog become pending tips, so a commit
///     no ref points at any more is still walked. It reads no `--exclude` pattern and
///     clears none, unlike the ref selectors it stands beside
///   * `--max-age=<epoch>` / `--min-age=<epoch>`  → the same `revs->max_age`/`min_age`
///     as `--since`/`--until`, read as a raw epoch by `parse_age()` rather than by
///     `approxidate()`
///   * `--merges` / `--no-merges`                → keep only (or drop) multi-parent commits
///   * `--min-parents=N` / `--max-parents=N` and
///     their `--no-` forms                       → parent-count limiting
///   * `--first-parent`                          → follow only the first parent
///   * `--follow`                                 → track one path across renames
///   * `-m` / `-c` / `--cc` / `--diff-merges=<m>` → what a merge's diff shows
///   * `--reverse`                               → emit the selected commits oldest-first
///   * `--date-order` / `--topo-order`           → git's two topological sort orders
///   * `--oneline`, `--pretty=`/`--format=` with
///     `oneline`, `short`, `medium`, `full`, `fuller`, `raw`, `reference`, `email`,
///     `mboxrd`, and
///     `format:`/`tformat:` strings (last flag wins; an invalid value is rejected
///     exactly as git's `get_commit_format` does). The two mail formats are
///     `pretty.c`'s `CMIT_FMT_EMAIL`/`CMIT_FMT_MBOXRD`: the magic
///     `From <oid> Mon Sep 17 00:00:00 2001` line, RFC2047-encoded `From:`, an
///     RFC2822 `Date:`, `Subject: [<prefix>] …` from `format.subjectPrefix`, and the
///     `MIME-Version:`/`Content-Transfer-Encoding: 8bit` block a non-ASCII body
///     forces. `--encode-email-headers`/`--no-encode-email-headers`
///     (`revs->encode_email_headers`, seeded from `format.encodeEmailHeaders`) turn
///     the Q-encoding off; `rev-list` renders the same format from a zeroed
///     `pretty_print_context`, so there it has no `[<prefix>]` and no encoding.
///     User-format placeholders include
///     `%C`/`%C(...)` colors (with `%C(auto)`), `%d`/`%D` ref decorations, and
///     `%cr`/`%ar` relative dates, alongside the hash/tree/parent/author/committer/
///     subject/body set
///   * `--abbrev-commit` / `--no-abbrev-commit`, `--parents`
///   * `--date=<mode>`                           → `default`/`short`/`iso`/`iso-strict`/
///     `rfc`/`unix`/`raw`/`relative` (the remaining zone-dependent modes `human`/`local`
///     are surfaced terse)
///   * `--color[=<when>]` / `--no-color`         → enable/disable the `%C` and
///     `%C(auto)`-gated decoration colors (`always`/`never`/`auto`; auto colors when
///     stdout is a terminal or a pager is in use)
///   * `--name-only`, `--name-status`, `--raw`, `--stat`,
///     `--numstat`, `--shortstat`, `--summary`     → per-commit diff against the first parent.
///     `diff_setup_done()`'s precedence applies: `--name-only`/`--name-status` are mutually
///     exclusive and clear every other format, `--raw` clears nothing (so `--raw --stat -p`
///     prints all three, in git's order), and `--stat --shortstat` prints both summary
///     lines. `-s`/`--no-patch` clears them all. `--patch-with-stat` and
///     `--patch-with-raw` are the `OPT_BITOP` spellings that set their own bit
///     *and* the patch, i.e. exactly `-p --stat` and `-p --raw`
///   * `--dirstat[=<params>]`, `--dirstat-by-file[=<params>]`, `--cumulative`
///                                               → `show_dirstat()`, rendered by the
///     port `git diff` uses. It is the one format writer `diff_flush()` does not
///     count into `separator` (diff.c:7238), so `--dirstat -p` runs the patch
///     straight on where `--stat -p` inserts a blank line; only `--dirstat=lines`,
///     emitted from inside the count-format block, earns the separator
///   * `--compact-summary` / `--no-compact-summary` → `fill_print_name()`'s
///     ` (new|gone|mode ±x|mode ±l)` annotation on each stat row. The positive
///     spelling also turns `--stat` on; the negation clears only the annotation
///   * `--relative[=<path>]` / `--no-relative`   → two separate things:
///     `diff_queue()`'s prefix test narrows *every* format, while `strip_prefix()`
///     (diff.c:5009) shortens only the patch, raw, name and stat writers —
///     `diff_summary()` and `show_dirstat()` never call it, so both keep the
///     repository-root name. Seeded from `diff.relative`
///   * `--diff-filter=<letters>`                 → `diffcore_apply_filter()`, applied
///     after rename detection so a pair is judged by the status it finally carries.
///     It is a queue filter, so `cmd_log_init_finish()` (builtin/log.c:333) clears
///     `always_show_header` for it and `revision.c:3149` raises `revs->diff`: a
///     commit the filter empties prints nothing at all, even under `-s`
///   * `--output-indicator-{new,old,context}=<c>` → `o->output_indicators[]`,
///     substituted by `emit_line_ws_markup()` at emit time, so the `---`/`+++` file
///     headers keep their own characters and an empty value drops the sign entirely
///   * `--word-diff[=<mode>]`, `--word-diff-regex=<re>`, `--color-words[=<re>]`,
///     `--color-moved[=<mode>]`, `--color-moved-ws=<modes>`, `--ws-error-highlight=<kind>`
///                                               → the family that re-emits the
///     assembled patch rather than changing how it is generated, run through the
///     same `fn_out_consume()` chain `git diff` uses. The patch body is painted from
///     the run's own `o->use_color`, so `log -p --color=always` colours it exactly as
///     `git diff` does
///   * `--expand-tabs[=<n>]` / `--no-expand-tabs` → `revs->expand_tabs_in_log`, the
///     width a tab in the commit message is expanded to under the four-space
///     indent the header formats print it with. The default is git's
///     `expand_tabs_in_log_default` of 8 for `medium`/`full`/`fuller` and none for
///     `raw`; an explicit value reaches `raw` too, and `--no-expand-tabs` (or
///     `--expand-tabs=0`) leaves every tab as written
///   * `-z`                                      → `line_termination = 0`: the raw/name
///     records and the per-commit record use NUL separators and the paths go out
///     unquoted
///   * `-q`/`--quiet` / `--no-quiet`               → git's position-independent
///     NO_OUTPUT: with no diff requested it changes nothing (`git log` shows no diff
///     by default), and any explicit `-p`/`--stat` still wins, so its only visible
///     effect is the `--name-only`/`--name-status` + NO_OUTPUT conflict
///   * `--decorate[=short|full|auto|no]` / `--no-decorate` → ref decorations on the
///     built-in header/oneline formats, defaulting to `log.decorate` and then to
///     `auto`. `--decorate-refs=<pattern>` and `--decorate-refs-exclude=<pattern>`
///     (both repeatable, matched with git's `normalize_glob_ref` +
///     `match_ref_pattern` rules) narrow which refs may decorate, and
///     `--clear-decorations` empties both lists and drops the default
///     known-namespace restriction, exposing refs such as `refs/bisect/*`.
///     `log.excludeDecoration` and `log.initialDecorationSet=all` are honored
///   * `--use-mailmap`/`--mailmap` and their `--no-` forms → resolve the
///     `Author:`/`Commit:` identities of the built-in header formats through
///     `.mailmap`, defaulting to `log.mailmap` (true, as in git since 2.24).
///     Like git, this affects only `pp_user_info`'s formats: `oneline`, `raw` and
///     user formats print the identity as the commit recorded it
///   * `--source` / `--no-source`                  → annotate each commit with the
///     ref/argument it was first reached from (`\t<source>` after the hash), on the
///     built-in header formats (not the user or `reference` formats), with git's
///     parent-inheritance during the walk
///   * `-p`/`--patch`/`-u`                        → per-commit `diff --git` patch against the
///     first parent (the empty tree for a root commit), three lines of context; suppressed by
///     `--name-only`/`--name-status`, emitted after the count formats otherwise, and skipped
///     for merge commits (git shows no diff there without `-m`/`-c`/`--cc`). Rendered by the
///     same pipeline as `git diff`, so the two produce byte-identical patches. The root
///     commit's empty-tree diff obeys `log.showRoot` (default true); `--root` forces it on.
///   * `--graph`                                 → git's ASCII commit graph (see below)
///   * `-L<start>,<end>:<file>` and its
///     `<start>,+<n>` / `<start>,-<n>` / `/<regex>/` / `:<funcname>` / `^:<funcname>`
///     spellings, repeatable across files and across ranges of one file → git's
///     line-level traversal (see [`super::line_log`]): only the commits that changed
///     a tracked line are shown, each with a diff clipped to that line range. `-L`
///     implies `--topo-order` and, with no other diff format given, `-p`; it is
///     rejected against a pathspec and against the count formats exactly as git
///     rejects them.
///
/// ### The `--graph` commit graph
///
/// The column state machine is `graph.c`, function for function (see [`Graph`]).
/// Three of its rules are worth naming because they make the graph disagree with
/// the commit's own parent list, which reads like a bug and is not:
///
///   * A lane is drawn per *interesting* parent — `graph_is_interesting()`, which
///     asks `get_commit_action()`. A parent dropped by `--merges`, `--no-merges`,
///     a parent-count limit, a date limit, a `--grep`/`--author`/`--committer` or a
///     `^rev` exclusion gets no lane, so `log --graph --merges` draws a merge as a
///     plain `*` even though its `Merge:` header still names both parents.
///     `--boundary` is the exception: git marks every parent of a returned commit
///     CHILD_SHOWN, and that flag alone makes it interesting.
///   * A commit the walk reached but printed nothing for — a `-S`/`-G` miss, a
///     `whatchanged` record whose diff came out empty — still moves the columns on,
///     because `graph_update()` runs from `get_revision()` while the rows are drawn
///     from `log_tree_commit()`. The gap shows up as the `...` skip row.
///   * The graph's remaining rows (`|\`, `|/`) are drained after the commit
///     *message*, not after the whole record: the diff below them is written
///     through the diff prefix callback, which draws padding rows instead.
///
/// `--graph` forces `--topo-order` unless `--date-order` was asked for, and it is
/// refused against `--reverse` and `--no-walk`.
///
/// ### Rename detection in the per-commit diff
///
/// The per-commit diff runs `diffcore_rename` — the same port `git diff` uses, so the
/// pairing and the similarity indices agree — because `init_diff_ui_defaults()` turns
/// it on for every porcelain. A commit that renamed a file shows `R<score> <old>
/// <new>` in `--name-status`, `<old> => <new>` (compacted to `dir/{a => b}` where the
/// paths share a prefix) in `--stat`/`--numstat`, and a `similarity index` plus
/// `rename from`/`rename to` patch header. `diff.renames=false` turns it off.
///
/// `--follow`'s own rename search runs on the *raw* change list, before that pass, so
/// the commit list it produces is unaffected by it.
///
/// `--follow` itself is ported: `try_to_follow_renames()`'s rewrite of the
/// pathspec, one commit at a time along the first parent, so the log walks back
/// through every name the file has had. It runs at the command's own `-M<n>`
/// threshold, and its exact pass is git's, over every file the parent has — the
/// `find_copies_harder` that `try_to_follow_renames()` sets, which is what lets a
/// copy be followed to a source the commit left in place. The inexact pass uses
/// the same `diffcore_count_changes()` estimator, so it agrees on the score of
/// every pair it forms, but it forms pairs only against the paths the commit
/// changed and may pick a different winner when several of them score alike.
///
/// Output separation follows git's `format:` (separator) versus `tformat:`
/// (terminator) distinction, which is why `--format=%s` and `--pretty=format:%s`
/// lay out differently; `--oneline`/`--pretty=oneline` are terminator formats.
///
/// Deviations, surfaced rather than faked:
///   * `--graph` is a port of `graph.c` covering every parent count, octopus merges
///     included, and `--graph-lane-limit=<n>`'s `graph_needs_truncation()` lane cap.
///   * `--abbrev[=<n>]`/`--no-abbrev` set the width of every abbreviated id, applied as a
///     `core.abbrev` override. `--no-abbrev` is git's zero: the raw columns and `%h` print
///     the whole id while the patch `index` line stays at the configured default.
///   * `--stat` is the shared [`super::diffstat`] port of `show_stats()`: the name
///     column is measured in display columns, the total width comes from
///     `term_columns()` (`$COLUMNS`, else 80 — there is no `TIOCGWINSZ` probe), and
///     the `--stat-width`/`--stat=<w>`, `--stat-name-width`, `--stat-graph-width`
///     and `--stat-count` flags and the `diff.statNameWidth`/`diff.statGraphWidth`
///     config are honored (flag over config over the terminal / uncapped default).
///     The graph is never colorized here, because this module's diff output never is.
///   * Pathspec limiting is git's default history simplification: a commit
///     TREESAME to any parent over the pathspec is simplified away and the
///     history behind that parent alone is followed, so a merge that took one
///     side's change drops out along with the side it did not take. The diff
///     formats (`-p`, `--stat`, `--name-*`) are limited to the same paths.
///     `--full-history` (`revs->simplify_history = 0`) follows every parent
///     instead, `--simplify-merges` rewrites each commit to its simplification
///     on top of that, and `--sparse`/`--dense` (`revs->dense`) decide whether a
///     TREESAME commit is *dropped* at all. `simplify_history` is also cleared
///     without being asked for, by `cmd_whatchanged()` and by every
///     `--diff-merges` value that routes through `set_separate()` (`-m`,
///     `separate`, `m`, `on`, `1`, `first-parent`, `remerge`).
///   * Revision ranges are supported: `A..B` (`^A B`), `A...B` (symmetric
///     difference, excluding the merge-base), and a leading `^A` exclusion.
///   * `-M`/`-C`/`-B` and their long spellings drive `diffcore_rename`'s rename, copy and
///     break-rewrite passes, and reach every format (`--raw`, `--name-status`, `--stat`,
///     `--summary`, the patch).
///   * `%aN`/`%aE`/`%cN`/`%cE` resolve through `.mailmap` whether or not `--use-mailmap`
///     is in effect, and `--author`/`--committer` grep the mailmapped headers while it is.
///   * `--check` is `DIFF_FORMAT_CHECKDIFF`: it clears every other output format
///     (`diff_setup_done()`) and reports through `diff_result_code()`'s `02` bit,
///     while `--exit-code`/`--no-exit-code` is the `01` bit and makes
///     `log_tree_diff()`'s `all_need_diff` true on its own. A merge under a
///     combined mode sets neither, because `diff_tree_combined()` never looks at
///     `DIFF_FORMAT_CHECKDIFF` and has no `has_changes` assignment.
///   * `--line-prefix=<s>` is `diff_line_prefix()`, written in front of every
///     emitted line including the header — refused beside `-z`, where git prefixes
///     each NUL-terminated *record* rather than each NUL.
///   * `--rename-empty` / `--no-rename-empty` is `o->flags.rename_empty`: with it
///     off, an empty file that moved reports as a deletion plus an addition
///     instead of an `R100`.
///   * `--remerge-diff` / `--diff-merges=remerge` parses and is refused where
///     `do_remerge_diff()` (log-tree.c:1029-1090) would run — a walk that reaches
///     no merge is rendered exactly as git renders it.
///   * `<rev>^@`, `<rev>^!` and `<rev>^-<n>` are decoded by
///     [`crate::objname::parents_only`] before the revision parser sees the
///     operand, because they are `handle_revision_arg_1()`'s own grammar
///     (revision.c:2178-2207) rather than the parser's.
///   * Every flag not listed above is rejected.
/// Which builtin is being run. `cmd_whatchanged()` is `cmd_log()` with two settings
/// changed: the raw format is the default when nothing else is asked for
/// (`if (!rev.diffopt.output_format)`, which `-s`/`--no-patch`/`-q` satisfy with
/// `DIFF_FORMAT_NO_OUTPUT` — so those leave it with no listing at all), and
/// `always_show_header` stays off, so a commit whose diff queue came out empty
/// prints nothing at all — and does not spend a `--max-count` slot. That queue is
/// still built under `NO_OUTPUT`, because it is what decides whether the commit is
/// shown; only the rendering is skipped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    Log,
    WhatChanged,
    /// `cmd_log_reflog()` (builtin/log.c:780-813), which `git reflog show` runs:
    /// the reflog walk is on from the start (`init_reflog_walk`, :795), and after
    /// `cmd_log_init_defaults()` has applied `format.pretty` and
    /// `log.abbrevCommit` it forces `abbrev_commit = 1`,
    /// `commit_format = CMIT_FMT_ONELINE` and `use_terminator = 1` (:801-804) —
    /// none of which sets `pretty_given`, so notes still show. It passes a zeroed
    /// `setup_revision_opt` apart from `def`, so no tweak runs: `--first-parent`
    /// selects no merge diff and `log.follow` is never promoted. Headers are
    /// always shown (:805), as under [`Flavor::Log`].
    Reflog,
    /// `cmd_show()` once something cleared its `rev.no_walk = 1`: it hands the
    /// whole pending list to `cmd_log_walk()` (builtin/log.c:696-701). What differs
    /// from `cmd_log()` is `rev.diff = 1` (:686) and `show_setup_revisions_tweak()`
    /// (:651-659) in place of `log_setup_revisions_tweak()`: merges default to the
    /// dense combined diff (or the first-parent one under `--first-parent`), the
    /// patch is the format when none was asked for, `log.follow` is never promoted,
    /// and no `REVARG_COMMITTISH` is set.
    Show,
}

/// `git whatchanged`: `cmd_log()` under [`Flavor::WhatChanged`].
pub(crate) fn whatchanged(args: &[String]) -> Result<ExitCode> {
    log_flavored(args, Flavor::WhatChanged)
}

/// `git reflog show`: `cmd_log_reflog()` under [`Flavor::Reflog`]. `args` is
/// what follows the `show` subcommand (or the whole implicit-`show` argv).
pub(crate) fn reflog_show(args: &[String]) -> Result<ExitCode> {
    log_flavored(args, Flavor::Reflog)
}

/// `git show` whose `no_walk` a range cleared: `cmd_log_walk()` under
/// [`Flavor::Show`] (builtin/log.c:696-701).
pub(crate) fn show_walk(args: &[String]) -> Result<ExitCode> {
    log_flavored(args, Flavor::Show)
}

pub fn log(args: &[String]) -> Result<ExitCode> {
    // git.c:474-476 demotes this command's `RUN_SETUP` to `RUN_SETUP_GENTLY`
    // for a lone `-h` — "demote to GENTLY to allow 'git cmd -h' outside repo" —
    // and `parse_options()` then answers the request before the builtin has
    // looked at a repository. Answering it only after `discover()` made
    // `git log -h` outside one die `fatal: not a git repository` at 128, where
    // stock prints the usage block on stdout at exit 0.
    //
    // `cmd_log()` still reads the configuration before `cmd_log_init()` parses
    // anything (builtin/log.c:837, :847), so a bad `log.diffMerges` dies even then.
    if matches!(args, [a] if a == "-h" || a == "--help-all") {
        diff_merges_config_gently();
    }
    if let Some(code) = super::show_usage_if_asked_full(args, USAGE, USAGE_ALL) {
        return Ok(code);
    }
    log_flavored(args, Flavor::Log)
}

/// [`log_flavored_records`], and the record a read inside `diff_flush()` died in: by then
/// `log_tree_diff_flush()` has run `show_log()` and written the separator after it
/// (log-tree.c:939-967), and `diff_flush()` the pairs ahead of the one it died on, all of which
/// `exit()` flushes from stdio. This port renders a record only once its diff is done, so what git
/// had written is held for the record until then, and written here when it does not get there.
fn log_flavored(args: &[String], flavor: Flavor) -> Result<ExitCode> {
    let mut shown = None;
    let res = log_flavored_records(args, flavor, &mut shown).map_err(UnreadableCommit::raise);
    if let (Err(e), Some(head)) = (&res, shown) {
        if let Some(died) = e.downcast_ref::<super::diff::DiedInFlush>() {
            let mut stdout = crate::cstdio::block();
            let _ = stdout.write_all(&head).and_then(|()| stdout.write_all(&died.written));
        }
    }
    res
}

fn log_flavored_records(args: &[String], flavor: Flavor, shown: &mut Option<Vec<u8>>) -> Result<ExitCode> {
    // Repeated object reads (one per rendered commit) re-inflate from the pack
    // without a cache; gix ships one and simply does not enable it by default.
    // A few MB turns `log` on a deep history from thousands of decompressions
    // into a warm-cache walk.
    let mut repo = crate::setup::discover()?;
    // Rendering re-reads every walked commit for its message; without gix's
    // object cache each read re-inflates from the pack. Enabling it is the
    // difference between one decompression per commit and one per cache miss.
    repo.object_cache_size_if_unset(8 * 1024 * 1024);
    // gix's DEFAULT pack cache is a 64-entry linked list; git ships a 96MB
    // delta-base cache (core.deltaBaseCacheLimit). On a deep history every
    // rendered commit re-resolves its delta chain against those 64 slots, which
    // is where `log` spent its time. Size it like git.
    repo.objects.set_pack_cache(|| {
        Box::new(gix::odb::pack::cache::lru::MemoryCappedHashmap::new(96 * 1024 * 1024))
    });

    // `log.diffMerges` is refused inside the `git_log_config()` callback itself,
    // ahead of everything the configuration then decides.
    let merges_default = diff_merges_default(&repo);
    // Config supplies the defaults; the flags below override them. git reads
    // these in `git_log_config` before parsing args, and validates `log.date`
    // there — an invalid value is fatal even when `--date` later overrides it.
    let (
        cfg_abbrev_commit,
        cfg_date_mode,
        cfg_show_root,
        cfg_decorate,
        cfg_mailmap,
        cfg_follow,
        cfg_pretty,
    ) = {
        let snap = repo.config_snapshot();
        let abbrev = snap.boolean("log.abbrevCommit").unwrap_or(false);
        // `log.follow` (`default_follow` in builtin/log.c:588) is NOT `--follow`:
        // it sets `default_follow_renames`, which `log_setup_revisions_tweak()`
        // promotes to real following only when there is exactly one pathspec
        // (builtin/log.c:857-859). With none or several it is silently dropped —
        // where the explicit flag dies — and `cmd_whatchanged()` installs no tweak
        // at all, so the key does not reach it.
        let follow = snap.boolean("log.follow").unwrap_or(false) && flavor == Flavor::Log;
        // `log.mailmap` has defaulted to true since git 2.24, so the built-in
        // formats route identities through `.mailmap` unless `--no-use-mailmap`
        // or `log.mailmap=false` turns it off.
        let mailmap = snap.boolean("log.mailmap").unwrap_or(true);
        // `log.decorate` sets the default decoration style for the built-in
        // header/oneline formats. It reuses git's `parse_decoration_style`, so it
        // accepts a maybe-bool plus `short`/`full`/`auto`; an invalid value is
        // treated as `Off` (git's `decoration_style = 0`), never fatal. `None`
        // here means the key is absent, so the built-in default (`auto`) applies.
        let decorate: Option<DecorateStyle> = match snap.boolean("log.decorate") {
            Some(true) => Some(DecorateStyle::Short),
            Some(false) => Some(DecorateStyle::Off),
            None => snap.string("log.decorate").map(|v| {
                parse_decoration_style(&v.to_str_lossy()).unwrap_or(DecorateStyle::Off)
            }),
        };
        // `log.showRoot` defaults to true: the root commit is shown as a big
        // creation event (a diff against the empty tree). `--root` on the command
        // line forces it on but there is no `--no-root`, so config is the only way
        // to suppress the root diff.
        let show_root = snap.boolean("log.showRoot").unwrap_or(true);
        let date = match snap.string("log.date") {
            Some(v) => {
                let v = v.to_str_lossy();
                match parse_date_mode(&v) {
                    Some(m) => m,
                    None => {
                        eprintln!("fatal: unknown date format {v}");
                        return Ok(ExitCode::from(128));
                    }
                }
            }
            None => DateMode::Default,
        };
        (abbrev, date, show_root, decorate, mailmap, follow, snap.string("format.pretty").map(|v| v.to_string()))
    };
    // `git_log_config()` also reads the two keys behind `--pretty=email`'s
    // headers (builtin/log.c:560-561 and 566-569), so `git log --pretty=email`
    // honours both even though the options that set them belong to
    // `format-patch`:
    //
    // ```c
    // if (!strcmp(var, "format.subjectprefix"))
    //         return git_config_string(&fmt_patch_subject_prefix, var, value);
    // …
    // if (!strcmp(var, "format.encodeemailheaders")) {
    //         default_encode_email_headers = git_config_bool(var, value);
    //         return 0;
    // }
    // ```
    //
    // `fmt_patch_subject_prefix` starts at `"PATCH"`, which is the bracketed word
    // an unconfigured repository prints; an empty value drops the brackets
    // entirely, as `fmt_output_email_subject()`'s `*opt->subject_prefix` test does.
    let (cfg_subject_prefix, cfg_encode_email_headers) = email_config(&repo);
    let mut encode_email_headers = cfg_encode_email_headers;

    // `--stat` width geometry, seeded from `diff.statNameWidth`/`diff.statGraphWidth`
    // (`git_diff_ui_config()`); a later `--stat*` flag overrides the corresponding slot.
    // git loads config before parsing args, so the flag always wins.
    // ```c
    // if (!strcmp(var, "grep.patterntype")) {
    //         opt->pattern_type_option = parse_pattern_type_arg(var, value);
    //         return 0;
    // }
    // ```
    //
    // (`grep_config()`, grep.c:73-76, reached from `git_log_config()` through
    // `grep_config(var, value, ctx, &cfg->grep_config)`.) It seeds the *same*
    // `pattern_type_option` field `--basic-regexp`/`-E`/`-F`/`-P` assign
    // (revision.c:2596-2611), so config is simply what that field starts as and any
    // dialect flag on the command line overwrites it. `default` — and an unset key —
    // fall back to the legacy `grep.extendedRegexp` boolean, which
    // `compile_regexp()` resolves to ERE or BRE (grep.c:497-500).
    //
    // `git log`, `git show`, `git whatchanged`, `git format-patch` and `git reflog
    // show` all reach `setup_revisions()` through this module, so reading it here
    // is what gives every one of them the key.
    let cfg_grep_dialect = {
        let snap = repo.config_snapshot();
        match snap.string("grep.patternType").map(|v| v.to_string()).as_deref() {
            Some("basic") => Some(crate::revfilter::Dialect::Basic),
            Some("extended") => Some(crate::revfilter::Dialect::Extended),
            Some("fixed") => Some(crate::revfilter::Dialect::Fixed),
            Some("perl") => Some(crate::revfilter::Dialect::Perl),
            _ => match snap.boolean("grep.extendedRegexp") {
                Some(true) => Some(crate::revfilter::Dialect::Extended),
                _ => None,
            },
        }
    };

    let mut stat_widths = StatWidths::default();
    {
        let snap = repo.config_snapshot();
        if let Some(n) = snap.integer("diff.statNameWidth") {
            if n > 0 {
                stat_widths.name_width = n;
            }
        }
        if let Some(n) = snap.integer("diff.statGraphWidth") {
            if n > 0 {
                stat_widths.graph_width = n;
            }
        }
    }

    let mut max_count: Option<usize> = None;
    let mut skip: usize = 0;
    // `handle_revision_opt()`'s count-and-age state, shared with every other
    // walking verb; the locals above are refreshed from it as each option lands.
    let mut counts = crate::revopt::Counts::default();
    // ```c
    // static void cmd_log_init_defaults(struct rev_info *rev, struct log_config *cfg)
    // {
    //         if (cfg->fmt_pretty)
    //                 get_commit_format(cfg->fmt_pretty, rev);
    // ```
    //
    // (`builtin/log.c:201-205`.) `format.pretty` is applied *before* the command
    // line is parsed, so a `--pretty` overrides it — and it goes through
    // `get_commit_format()`, which does not set `rev->pretty_given`. That flag is
    // `handle_revision_opt()`'s alone, so a format from config still lets the
    // built-in note display through where the same format on the command line
    // would not.
    let (mut pretty, mut terminator) = (Pretty::Medium, false);
    // pretty.c's `static char *user_format`: `save_user_format()` overwrites it for
    // every `CMIT_FMT_USERFORMAT` selection (a format string, a `pretty.<name>`
    // holding one, or `reference`), and nothing clears it when a later option picks
    // a built-in. `userformat_find_requirements(NULL, &w)` reads it
    // (pretty.c:1966-1998), so `--format=%N --oneline` still asks for notes. Only
    // its `w.notes` answer is consumed here, so that is what is kept.
    let mut user_format_wants_notes = false;
    if let Some(spec) = cfg_pretty.as_deref() {
        match get_commit_format(Some(&repo), spec)? {
            Some((p, t)) => {
                if saves_user_format(&p) {
                    user_format_wants_notes = userformat_wants(&p, &['N']);
                }
                pretty = p;
                terminator = t;
            }
            None => {
                eprintln!("fatal: invalid --pretty format: {spec}");
                return Ok(ExitCode::from(128));
            }
        }
    }
    // `rev.commit_format = CMIT_FMT_ONELINE; rev.use_terminator = 1;`
    // (builtin/log.c:803-804), after `cmd_log_init_defaults()` read `format.pretty`.
    if flavor == Flavor::Reflog {
        pretty = Pretty::Oneline;
        terminator = true;
    }
    // `-z`: `line_termination = 0` — the raw/name records use NUL field and record
    // separators and stop C-quoting, and the per-commit record terminator/separator
    // becomes NUL too.
    let mut z = false;
    // `--abbrev[=<n>]`, applied as a `core.abbrev` override so every abbreviation
    // in the run — `%h`, oneline ids, diff index lines — reads the same length.
    let mut abbrev_len: Option<usize> = None;
    // `rev->pretty_given`: the built-in formats show notes only when the caller
    // did not pick a format, so the flag has to be tracked, not inferred from
    // `pretty` (which starts at the same `medium` a `--pretty=medium` selects).
    let mut pretty_given = false;
    let mut notes_opt = super::notes::DisplayOpt::default();
    // `rev.abbrev_commit = 1` (builtin/log.c:802) overrides `log.abbrevCommit`
    // for `reflog show`; `--no-abbrev-commit` on the command line still wins.
    let mut abbrev_commit = cfg_abbrev_commit || flavor == Flavor::Reflog;
    // `revs->abbrev_commit_given`, which only `--abbrev-commit` sets
    // (revision.c:2649-2653); `--no-abbrev-commit` clears the flag without claiming
    // the option was given.
    let mut abbrev_commit_given = false;
    // `--show-signature` / `--no-show-signature` (`rev_info.show_signature`), which
    // `show_log()` consults at log-tree.c:851. Off unless asked for; `log.showSignature`
    // is not read here (see the module header).
    let mut show_signature = false;
    let mut name_only = false;
    let mut name_status = false;
    // `--raw`: the `:<old mode> <new mode> <old sha> <new sha> <status>\t<path>` listing.
    let mut raw = false;
    // `--check`: `DIFF_FORMAT_CHECKDIFF`, which `diff_setup_done()` lets clear every
    // other output format — so a commit under it prints its header and the
    // whitespace report and nothing else. Declared `PARSE_OPT_NONEG`, so there is
    // no `--no-check`.
    // `--remerge-diff` / `--diff-merges=remerge` (`revs->remerge_diff`): the mode
    // is tracked beside [`DiffMerges`] because this port refuses it only where a
    // merge would actually need the re-merge.
    let mut remerge = false;
    // `--line-prefix=<s>` (`diff_line_prefix()`): the string `emit_line_0()` writes
    // in front of every emitted line, the header `show_log()` wrote included.
    let mut line_prefix: Vec<u8> = Vec::new();
    let mut check = false;
    // `--exit-code` (`o->flags.exit_with_status`), an `OPT_BOOL` (diff.c:6256).
    // `log_tree_diff()`'s `all_need_diff` is `opt->diff || exit_with_status`, so it
    // builds the queue on its own even with no format asking for one.
    let mut exit_code = false;
    let mut stat = false;
    let mut numstat = false;
    let mut shortstat = false;
    // `--summary`: the creation/deletion/rename/mode-change lines.
    let mut summary = false;
    // `--relative[=<path>]` / `--no-relative` (`diff_opt_relative()`): the prefix
    // every reported name is narrowed to and then shortened by. Seeded from
    // `diff.relative` once the repository is open.
    let mut relative: Option<String> = None;
    /// Whether `--no-relative` was seen, which beats `diff.relative`.
    let mut no_relative_given = false;
    // `--compact-summary` (`diff_opt_compact_summary()`, diff.c): the stat rows gain
    // a ` (new|gone|mode +x|…)` annotation, and the flag also turns `--stat` on.
    // `--no-compact-summary` only clears the annotation; it never touches the format.
    let mut compact_summary = false;
    // `--dirstat[=<params>]` / `--dirstat-by-file[=<params>]` / `--cumulative`
    // (`diff_opt_dirstat()`, diff.c), and the `diff.dirstat` config behind them.
    let mut dirstat_on = false;
    let mut dirstat = {
        let mut ds = super::diff_files::DirStat::default();
        super::diff_files::config_dirstat(&repo, &mut ds);
        ds
    };
    let mut patch = false;
    // `-q`/`--quiet`: git pre-sets DIFF_FORMAT_NO_OUTPUT before the other diff-format
    // flags parse, so it is position-independent. On `git log` (which shows no diff by
    // default) its only observable effect is the name-only/name-status conflict below.
    let mut quiet = false;
    // `--source`: annotate each commit with the ref/argument it was first reached
    // from (`\t<source>` after the hash), for the built-in header formats.
    let mut source_mode = false;
    let mut graph = false;
    // `revs->graph_max_lanes` (`--graph-lane-limit=<n>`, revision.c:2627-2628).
    let mut graph_max_lanes: i64 = 0;
    // `revs->no_graph_indent` and `revs->graph_indent_set`: `--[no-]graph-indent`
    // (revision.c:2661-2666), with `log.graphIndent` read when `--graph` is.
    let mut no_graph_indent = false;
    let mut graph_indent_set = false;
    // `revs->show_merge` (`--merge`, revision.c:2434-2435).
    let mut show_merge = false;
    // `revs->def` from `--default <rev>` (revision.c:2429-2433), standing in for
    // `HEAD` when nothing was named.
    let mut default_rev: Option<String> = None;
    // git's built-in default is `auto` (short refs when interactive, none when
    // piped); `log.decorate` overrides it, and the `--decorate` flags override
    // that in turn.
    let builtin_decorate =
        if auto_decoration_style() { DecorateStyle::Short } else { DecorateStyle::Off };
    let mut decorate = cfg_decorate.unwrap_or(builtin_decorate);
    // `cfg->decoration_given`, set by `decorate_callback()` (builtin/log.c:181) for
    // every spelling of the option including `--no-decorate`, and read only by the
    // `--pretty=raw` rule below.
    let mut decoration_given = false;
    // `--decorate-refs=<pattern>` / `--decorate-refs-exclude=<pattern>` (both
    // repeatable) and `--clear-decorations`, which empties them again and drops
    // git's default "known namespaces" include list.
    let mut decorate_refs: Vec<String> = Vec::new();
    let mut decorate_refs_exclude: Vec<String> = Vec::new();
    let mut default_decoration_filter = true;
    // `--use-mailmap`/`--mailmap`: route the author/committer identity of the
    // built-in header formats through `.mailmap`. Seeded from `log.mailmap`.
    let mut use_mailmap = cfg_mailmap;
    let mut all = false;
    // `--all`, `--branches`/`--tags`/`--remotes` (each optionally `=<glob>`) and
    // `--glob=<glob>`, kept in command-line order because that is the order
    // `handle_refs()` appends their tips in.
    let mut ref_selections: Vec<RefSelection> = Vec::new();
    // `--alternate-refs`, recorded by argv position like `--reflog` is: the ids an
    // alternate's ref walk reports, pended where the flag stood.
    let mut alternate_selections: Vec<(usize, bool)> = Vec::new();
    // `--bisect`, likewise: `refs/bisect/<term_bad>*` are pended as tips and
    // `refs/bisect/<term_good>*` with `*flags ^ (UNINTERESTING | BOTTOM)`.
    let mut bisect_selections: Vec<(usize, bool)> = Vec::new();
    // `revs->ref_excludes.hidden_refs` / `.hidden_refs_configured`, installed by
    // `--exclude-hidden=<section>` and read by every later ref walk.
    let mut hidden_refs: Vec<String> = Vec::new();
    let mut hidden_configured = false;
    // `--exclude=<glob>`, accumulated until the next ref-selecting option consumes
    // and clears it (`clear_ref_exclusions`, revision.c).
    let mut ref_excludes: Vec<String> = Vec::new();
    // `--reflog`: where each occurrence stood, and whether `--not` was in force
    // when it did. `add_reflogs_to_pending()` appends to the same pending list the
    // ref selectors above do, so its position among them is what orders the tips.
    // Parallel to [`ref_selections`] rather than part of it because the two share
    // no state at all: `--reflog` reads no glob and — unlike every selector beside
    // it — neither consumes nor clears the `--exclude` patterns (revision.c:2766).
    let mut reflog_selections: Vec<(usize, bool)> = Vec::new();
    // `--stdin`: read further revisions (then, after a bare `--`, pathspecs) from
    // standard input. It is how a caller asks about a set of commits too large or
    // too dynamic for a command line — the JetBrains client loads every commit's
    // details with `log --no-walk --stdin`, feeding the hashes it wants.
    let mut read_stdin = false;
    // `--not`: reverses the sense of every revision that follows, and toggles
    // again at the next `--not` (`handle_revision_pseudo_opt()`). It applies to
    // the arguments after it, so the flip is recorded per revision as it is read.
    let mut negate_revs = false;
    // `--no-walk[=(sorted|unsorted)]` / `--do-walk`: show the named commits
    // themselves and traverse no further. `sorted` (the default) orders them by
    // commit date, newest first; `unsorted` keeps the order they were named in.
    let mut no_walk: Option<NoWalk> = None;
    // How many revision arguments stood ahead of the last `--no-walk`.
    let mut no_walk_from = 0;
    // `--expand-tabs[=<n>]` / `--no-expand-tabs`; `None` leaves each pretty format
    // on its own default.
    let mut expand_tabs: Option<usize> = None;
    // `-g`/`--walk-reflogs` (`revs->reflog_info`): walk each named ref's reflog,
    // newest entry first, instead of the history reachable from its tip.
    // `cmd_log_reflog()` calls `init_reflog_walk()` before any argument is read.
    let mut walk_reflogs = flavor == Flavor::Reflog;
    // Where `-g` stood: how many revisions and ref-set options of each kind had
    // been read by then. `add_pending_object_with_path()` hands an object to
    // `add_reflog_for_walk()` only once `revs->reflog_info` exists
    // (revision.c:305-318), so what came earlier is pended as an ordinary commit:
    // excluded if negated, and otherwise never walked, since `get_revision_1()`
    // takes nothing but reflog entries (revision.c:4386-4388).
    let mut reflog_walk_from: Option<[usize; 5]> = walk_reflogs.then_some([0; 5]);
    // `revs->date_mode_explicit`: whether `--date=` was given on the command line,
    // which is what the `-g` selector consults (`log.date` alone does not).
    let mut date_explicit = false;
    let mut reverse = false;
    let mut only_merges = false;
    let mut no_merges = false;
    let mut first_parent = false;
    let mut show_parents = false;
    let mut show_children = false;
    let mut boundary = false;
    // `--simplify-by-decoration`, plus somewhere to keep the decoration map when
    // the format itself did not ask for one.
    let mut simplify_by_decoration = false;
    // `revs->show_pulls`: keep the merges that are "diversions" — not TREESAME to
    // their first parent but TREESAME to a later one, i.e. the merge that brought
    // the change in rather than making it.
    let mut show_pulls = false;
    // `revs->remove_empty_trees`: when a commit adds *all* the pathspec's paths
    // relative to a parent that has none of them, that parent is treated as a root
    // and the history behind it is never walked.
    let mut remove_empty = false;
    // `revs->unpacked`: `get_commit_action()` ignores a commit that any pack
    // holds, so a fully packed repository logs nothing under it.
    let mut unpacked = false;
    // `revs->no_kept_objects` with `KEPT_PACK_ON_DISK` (revision.c:2541-2550):
    // commits held in a `.keep` pack are ignored the same way.
    let mut no_kept_on_disk = false;
    // `revs->maximal_only` (revision.c:2400-2401).
    let mut maximal_only = false;
    // `revs->break_bar` with `track_linear` (`--show-linear-break[=<barrier>]`,
    // revision.c:2591-2598).
    let mut break_bar: Option<String> = None;
    // `--full-history` (git's `revs->simplify_history = 0`): follow every parent
    // of a merge even when the merge is TREESAME to one of them, so a change that
    // arrived on a side branch keeps both the merge and that side in the history.
    //
    // The flag has three other sources, and each is a plain `= 0` that nothing
    // ever puts back:
    //
    //   * `cmd_whatchanged()`: `rev.simplify_history = 0;` (builtin/log.c:620),
    //     which is why `git whatchanged --parents -- <path>` keeps a merge that
    //     `git log --parents -- <path>` collapses;
    //   * `set_separate()` — so `-m`, `--diff-merges=separate|m|on|1|first-parent`
    //     and `--diff-merges=remerge` all carry it (diff-merges.c:38, 65). A later
    //     `--diff-merges=off` selects a different mode but runs only `suppress()`,
    //     which does not touch `simplify_history`, so the history stays unsimplified;
    //   * `--simplify-merges` (revision.c:2424), handled with the option below.
    let mut full_history = flavor == Flavor::WhatChanged;
    // `--simplify-merges`: build the `--full-history` graph, then replace each
    // commit with its simplification (see [`simplify_merges`]). revision.c:2424
    // sets, in order: simplify_merges, topo_order, rewrite_parents,
    // simplify_history = 0, limited.
    let mut simplify_merges_opt = false;
    // `revs->dense` (`--dense`/`--sparse`, revision.c:2462-2465), which
    // `repo_init_revisions()` starts at 1. It only matters where `revs->prune`
    // is on — a pathspec — and it turns off two things at once: the
    // `!revs->dense && !commit->parents->next` early return in
    // `try_to_simplify_commit()` (revision.c:996), which keeps every non-merge
    // out of TREESAME, and the `if (revs->prune && revs->dense)` gates in
    // `get_commit_action()` (revision.c:4221) and `simplify_commit()`
    // (revision.c:4318), which are what actually *drop* a TREESAME commit and
    // rewrite its ancestry. What survives `--sparse` is the parent pruning
    // `try_to_simplify_commit()` does in place, so a merge that is TREESAME to
    // one parent is still shown but the sides it did not take are not walked.
    let mut dense = true;
    let mut min_parents: Option<usize> = None;
    let mut max_parents: Option<usize> = None;
    /// `revs->left_right` / `cherry_mark` / `cherry_pick` / `left_only` / `right_only`: the
    /// symmetric-difference marking `cherry_pick_list()` feeds.
    let mut left_right = false;
    // `revs->ancestry_path`: keep only the commits that descend from a BOTTOM
    // commit — an explicitly excluded tip — plus `ancestry_path_bottoms` when the
    // `=<commit>` spelling named them itself.
    let mut ancestry_path = false;
    let mut ancestry_bottoms: Vec<ObjectId> = Vec::new();
    // `revs->exclude_first_parent_only`: `mark_parents_uninteresting()` stops at
    // each excluded commit's first parent instead of painting every parent.
    let mut exclude_first_parent_only = false;
    let mut cherry_mark = false;
    let mut cherry_pick = false;
    let mut left_only = false;
    let mut right_only = false;
    let mut date_mode = cfg_date_mode;
    let mut show_root = cfg_show_root;
    // `OPT_COLOR_FLAG(&rev.diffopt.use_color, …)`. `None` is "no switch given",
    // which is not the same state as `--color=auto`: only the former lets the
    // config decide (diff.c:5161 vs color.c:432-439).
    let mut color: Option<ColorWhen> = None;
    let mut order = Order::Default;
    // `git_log_output_encoding` (environment.c:51), set by `--encoding=<enc>`.
    let mut log_encoding: Option<String> = None;
    // `diff_options.anchors` — the repeatable `--anchored=<text>` list.
    let mut anchors: Vec<String> = Vec::new();
    // The first diff-option value check that failed after a revision had been read, with
    // the number of revisions before it. `setup_revisions()` takes its arguments in order,
    // so a revision before the option that fails to resolve dies first.
    let mut deferred_opt_error: Option<(usize, String)> = None;
    let mut revs: Vec<String> = Vec::new();
    // Parallel to `revs`: whether a `--not` was in force when it was read, which
    // reverses the sense the `^` prefix would otherwise give it.
    let mut rev_negated: Vec<bool> = Vec::new();
    // Parallel to `revs`: whether the revision was a `--stdin` line, which
    // `read_revisions_from_stdin()` hands to `handle_revision_arg()` with
    // `REVARG_CANNOT_BE_FILENAME` — never a pathspec, and `bad revision` when it
    // does not resolve.
    let mut rev_from_stdin: Vec<bool> = Vec::new();
    let mut pathspecs: Vec<String> = Vec::new();
    // History filtering (`--grep`/`--author`/`--committer` + dialect flags),
    // matched through the shared `revfilter` so log and shortlog agree.
    let mut grep_pats: Vec<String> = Vec::new();
    let mut author_pats: Vec<String> = Vec::new();
    // `--grep-reflog=<pat>`: `add_header_grep(revs, GREP_HEADER_REFLOG, optarg)`
    // (revision.c:2680-2681), matched against the fake `reflog <message>` header
    // `commit_match()` prepends under `-g` (revision.c:4105-4109).
    let mut reflog_pats: Vec<String> = Vec::new();
    let mut committer_pats: Vec<String> = Vec::new();
    let mut grep_dialect = cfg_grep_dialect.unwrap_or(crate::revfilter::Dialect::Basic);
    let mut grep_ignore_case = false;
    let mut grep_all_match = false;
    let mut grep_invert = false;
    // `revs->max_age`, `revs->min_age` and `revs->max_age_as_filter`: the
    // `--since`/`--until`/`--since-as-filter` spellings, read off `counts`.
    let mut ages = crate::revopt::Ages::default();
    // Pickaxe: `-S<string>` (net occurrence count changed) / `-G<regex>` (a
    // changed line matches). Both diff each commit against its first parent.
    let mut pickaxe_s: Option<String> = None;
    let mut pickaxe_g: Option<String> = None;
    // `--pickaxe-regex` promotes `-S`'s literal to a regex whose *match count* is
    // compared; `--pickaxe-all` keeps the whole changeset when any pair matches;
    // `--find-object=<id>` selects pairs that touch a named object instead of
    // searching content. All three are read before the needle they modify is
    // finalised, because git accepts them on either side of `-S`.
    let mut pickaxe_regex = false;
    let mut pickaxe_all = false;
    let mut find_object: Vec<String> = Vec::new();
    // The diff options the per-commit patch is rendered with; `-U3` and no whitespace
    // folding until a flag says otherwise.
    let mut patch_opts = super::diff::PatchOpts::default();
    let mut submodules = super::diff::SubmoduleIgnore::from_config(&repo);
    // `diff_setup()` installs the configured prefixes ahead of every option, so
    // `--no-prefix`, `--src-prefix` and friends below simply overwrite them.
    (patch_opts.src_prefix, patch_opts.dst_prefix) =
        super::diff::ui_config_prefixes(&repo.config_snapshot(), true);
    // `--color-moved*` / `--word-diff*` / `--color-words`, layered over
    // `diff.colorMoved` / `diff.colorMovedWS` / `diff.wordRegex` once the repository
    // is readable.
    let mut move_word = diff_color::MoveWordOpts::default();
    // The `options->use_color = GIT_COLOR_ALWAYS` the two color spellings of the
    // word-diff family set; folded into `color` as soon as it is seen.
    let mut move_word_color: Option<diff_color::ColorWhen> = None;
    // `--ws-error-highlight=<kind>`. `None` leaves `diff.wsErrorHighlight` (and then
    // git's `WSEH_NEW` default) in charge.
    let mut ws_error_highlight: Option<u32> = None;
    // `--diff-merges=<mode>`: what a *merge* commit's patch shows. git's default is
    // `off`, which is why `git log -p` prints no diff for a merge at all.
    let mut diff_merges = DiffMerges::Off;
    // `revs->explicit_diff_merges` (`diff_merges_parse_opts()` sets it after every
    // branch it took, diff-merges.c:149). It is what
    // `diff_merges_default_to_first_parent()` consults, so `--no-diff-merges
    // --first-parent` keeps a merge diffless while `--first-parent` alone does not.
    let mut explicit_diff_merges = false;
    // `revs->combined_all_paths` (`--combined-all-paths`, diff-merges.c:145-146):
    // every mode spelling runs `suppress()` first (diff-merges.c:13-23), which
    // clears it, so only one written after the last of them survives.
    let mut combined_all_paths = false;
    // `revs->merges_need_diff` / `revs->merges_imply_patch`. `common_setup()`
    // raises `merges_need_diff` for every mode but `off`, and `-m` clears it again
    // (diff-merges.c:125-127) — which is why `git log -m` alone still prints no
    // diff while `--diff-merges=separate` prints one. `diff_merges_setup_revs()`
    // then promotes either flag to the patch format, but only when no other format
    // claimed it (diff-merges.c:186-191):
    //
    // ```c
    // if (revs->merges_imply_patch || revs->merges_need_diff) {
    //         if (!revs->diffopt.output_format)
    //                 revs->diffopt.output_format = DIFF_FORMAT_PATCH;
    // }
    // ```
    //
    // That `if` is also what `cmd_whatchanged()`'s raw default tests, so an
    // explicit `--diff-merges=<mode>` takes `whatchanged` off raw and onto patches.
    let mut merges_need_diff = false;
    // `revs->merges_imply_patch`, which only the short spellings raise
    // (diff-merges.c:130-140). It differs from `merges_need_diff` in one way that
    // shows: `diff_merges_setup_revs()` also does `revs->diff = 1` for it
    // (diff-merges.c:186-187), so `git log -c` diffs *every* commit while
    // `git log --diff-merges=combined` diffs only the merges. `-c`, `--cc`, `--dd`
    // and `--remerge-diff` all raise it; `-m` is the one that does not
    // (diff-merges.c:125-127).
    let mut merges_imply_patch = false;
    // `--follow`: keep following the one pathspec across renames.
    let mut follow = false;
    // `log.follow`'s separate flag, mirroring git's `default_follow_renames`:
    // `--no-follow` clears BOTH (diff.c:5192-5194), so an explicit negation beats
    // the config, while `--follow` leaves this one alone.
    let mut default_follow = cfg_follow;
    // `-L<range>:<file>`, repeatable: line-level traversal (see `line_log`).
    let mut line_ranges: Vec<String> = Vec::new();
    // `-s`/`--no-patch` resets the diff output format to git's NO_OUTPUT. That is a
    // non-empty format, so `-L` does not fall back to its `DIFF_FORMAT_PATCH`
    // default after one — even though every individual format flag is off again.
    let mut saw_no_patch = false;

    // `setup_revisions()`'s `seen_dashdash`, which it sets in a scan of its own
    // *before* it resolves anything — so it is in force for the arguments
    // standing in front of the separator too, as `REVARG_CANNOT_BE_FILENAME`.
    let mut seen_dashdash = false;
    // `setup_revisions()`'s own `seen_end_of_options` (revision.c:3011): once
    // `--end-of-options` has been read, `if (!seen_end_of_options && *arg == '-')`
    // (revision.c:3040) stops being true and every remaining token is an operand
    // whatever it looks like. That is how `git log --end-of-options --source`
    // walks a branch called `--source` instead of turning on `--source`.
    let mut seen_end_of_options = false;
    // `revs->ignore_missing` (revision.c:2714): an operand `get_oid_with_context()`
    // cannot read is `ret = revs->ignore_missing ? 0 : -1` (revision.c:2223-2226),
    // so it pends nothing and is not an error. `handle_revision_arg()` still sets
    // `revs->rev_input_given` for it, which is why `git log --ignore-missing
    // <zero-oid>` walks nothing rather than falling back to `HEAD`.
    let mut ignore_missing = false;
    // The first argument neither `parse_options()` nor `setup_revisions()`
    // claimed. `cmd_log_init_finish()` dies on it only after the whole command
    // line has been through `setup_revisions()` (builtin/log.c:316-320).
    let mut unrecognized: Option<String> = None;
    // The options `setup_revisions()` itself is handed, each with the number of
    // operands read before it. Its filename fallback breaks out of the option loop
    // at the first path, so an option standing after that path is never parsed:
    // `verify_filename()` dies on it instead (revision.c:3127-3129, setup.c:285-286).
    // `cmd_log_init_finish()`'s own `parse_options()` pass has already removed
    // its options wherever they stood (builtin/log.c:280-312), so those are not
    // recorded — see [`log_parse_options_word`].
    let mut setup_opts: Vec<(usize, String)> = Vec::new();
    // `--log-size` (`revs->show_log_size`, revision.c:2668-2669).
    let mut log_size = false;
    let mut show_notes_by_default = false;
    // `--no-commit-id` (`revs->no_commit_id`) and `--always`
    // (`revs->always_show_header = 1`), revision.c:2635-2638.
    let mut no_commit_id = false;
    // `--full-diff` (`revs->diff = 1; revs->full_diff = 1`, revision.c): the
    // pathspec limits the walk but is not copied into `diffopt.pathspec`
    // (`if (!revs->full_diff) copy_pathspec(...)` in `setup_revisions()`), so
    // each commit's diff shows every path it touched.
    let mut full_diff = false;
    // `-O<file>` (`OPT_FILENAME('O', …, &options->orderfile)`), over the
    // `diff.orderFile` default `repo_diff_setup()` seeded.
    let mut order_cli: Option<String> = None;
    // Whether a `-O` assigned the slot: `-O ''` stores NULL over the configured
    // file, while a missing `:(optional)<file>` leaves it (parse-options.c:223-233).
    let mut order_assigned = false;
    // `save_parents()`: under `--full-diff`, `simplify_commit()` keeps each
    // commit's parent list as `try_to_simplify_commit()` left it, before
    // `rewrite_parents()` replaces it (revision.c:4325-4326), and
    // `log_tree_diff()` diffs against that saved list (`get_saved_parents()`).
    let mut saved_parents: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    let mut always_opt = false;

    // `--stdin` splices its lines in where it stood; `origin` tells them apart
    // from argv. See [`super::rev_list::Origin`].
    let mut args: Vec<String> = args.to_vec();
    let mut origin: Vec<super::rev_list::Origin> = vec![super::rev_list::Origin::Argv; args.len()];
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        // ```c
        // if (!seen_end_of_options && sb.buf[0] == '-') {
        //         ...
        //         if (handle_revision_pseudo_opt(revs, argv, &flags) > 0)
        //                 continue;
        //         die(_("invalid option '%s' in --stdin mode"), sb.buf);
        // }
        // if (handle_revision_arg(sb.buf, revs, flags, REVARG_CANNOT_BE_FILENAME))
        //         die("bad revision '%s'", sb.buf);
        // ```
        //
        // (revision.c:2960-2976.) A pseudo-option line goes through the arms
        // below like its argv spelling; any other line is a revision.
        match origin[i] {
            super::rev_list::Origin::Argv => {}
            super::rev_list::Origin::StdinEnd(saved) => {
                negate_revs = saved;
                i += 1;
                continue;
            }
            kind => {
                let is_option =
                    kind == super::rev_list::Origin::Stdin && a.starts_with('-');
                if is_option && !super::rev_list::is_revision_pseudo_opt(a) {
                    eprintln!("fatal: invalid option '{a}' in --stdin mode");
                    return Ok(ExitCode::from(128));
                }
                if !is_option {
                    // `read_revisions_from_stdin()` handles each line as it reads
                    // it, dying on the first that does not resolve — before the
                    // scan resumes, so ahead of a second `--stdin`'s own refusal.
                    // The later resolution pass repeats the lookup on a line that
                    // passed, which reports nothing further.
                    if let Some(text) =
                        super::rev_list::stdin_revision_error(&repo, a, negate_revs, ignore_missing)
                    {
                        eprint!("{text}");
                        return Ok(ExitCode::from(128));
                    }
                    if argument_surely_excludes(a, negate_revs) {
                        no_walk = None;
                    }
                    revs.push(a.clone());
                    rev_negated.push(negate_revs);
                    rev_from_stdin.push(true);
                    i += 1;
                    continue;
                }
            }
        }
        if a == "--" {
            // Everything after `--` is a pathspec, even tokens that look like
            // flags — git stops option parsing at the separator.
            seen_dashdash = true;
            pathspecs.extend(args[i + 1..].iter().cloned());
            break;
        }
        if seen_end_of_options {
            if argument_surely_excludes(a, negate_revs) {
                no_walk = None;
            }
            revs.push(a.clone());
            rev_negated.push(negate_revs);
            rev_from_stdin.push(false);
            i += 1;
            continue;
        }
        if origin[i] == super::rev_list::Origin::Argv
            && a.starts_with('-')
            && !log_parse_options_word(a)
        {
            setup_opts.push((revs.len(), a.clone()));
        }
        // `if (!strcmp(arg, "--end-of-options")) { seen_end_of_options = 1; continue; }`
        // (revision.c:3062-3065), read after the pseudo-options and `--stdin` but
        // ahead of every ordinary revision option.
        if a == "--end-of-options" {
            seen_end_of_options = true;
            i += 1;
            continue;
        }
        // parse_options_step()'s `internal_help`, which `cmd_log_init` runs
        // before `setup_revisions`: the block on stdout at exit 0, no `error:` line.
        if a == "-h" {
            return Ok(super::show_usage(USAGE));
        }
        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1122), one exact `strcmp` after the `--` break above:
        // the same block with the hidden `--i-still-use-this` left in.
        if a == "--help-all" {
            return Ok(super::show_usage(USAGE_ALL));
        }
        // A short option that spends the *next* argv slot on its value, standing
        // last on the line: `get_arg()` (parse-options.c:59-60) — or, for `-n`,
        // `handle_revision_opt()`'s own `argc <= 1` check (revision.c) — refuses it
        // before the option's arm ever runs, so this has to come ahead of every
        // other decision about the argument.
        //
        // Each arm below reads its value as `args.get(i).unwrap_or_default()`,
        // which turns "you forgot the pattern" into "the pattern is the empty
        // string": `git log -S` searched for `""`, matched every commit and exited
        // 0 where git exits 129. The two tables that decide *which* refusal and
        // *which* status live in [`super::blame::trailing_option_missing_value`],
        // which is asked here rather than restated — `-S`, `-G`, `-I`, `-O` and
        // `-l` are parse-options' ``switch `<c>' requires a value`` at 129 while
        // `-n` is `revision.c`'s `error: -n requires an argument` at 128.
        //
        // Only short options are routed here. A long one is spelled `--name=<v>`
        // or takes the next slot too, and its arms are answered elsewhere; a
        // cluster (`-Sfoo`) already carries its value and the table declines it.
        //
        // A `--` in the value slot is not a value. `setup_revisions()` cuts the
        // option region at the separator before it parses a single option:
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
        // (`revision.c`.) So `git log -S --` is a missing value, not a search for
        // the string `--`. That cut is also exactly what separates these options
        // from `-L`: `-L` is `builtin_log_options`' own entry and is read in stage
        // 1, where the separator is still an ordinary argv slot — `git log -L --`
        // really does hand `--` to the range parser, and dies at 128 for a
        // malformed range rather than 129 for a missing value.
        let value_slot_empty = i + 1 == args.len() || args[i + 1] == "--";
        if value_slot_empty && a.starts_with('-') && !a.starts_with("--") {
            if let Some(code) = super::blame::trailing_option_missing_value(a)? {
                return Ok(code);
            }
        }
        // The value checks `diff_opt_parse`'s callbacks run as each option is seen.
        // `cmd_log` hands the whole argument list to `setup_revisions`, so a diff
        // option's value is validated here whether or not this command renders it.
        if let Some(line) = super::diff_optval::reject(a) {
            if revs.is_empty() {
                eprintln!("{line}");
                return Ok(ExitCode::from(129));
            }
            deferred_opt_error.get_or_insert((revs.len(), line));
            i += 1;
            continue;
        }
        // `handle_revision_opt()`'s count-and-age arm (revision.c:2341-2399):
        // `--max-count`, `--max-count-oldest`, `--skip`, `-<digits>`, `-n`, and
        // the six date spellings, each of which takes its value attached or in
        // the next argv slot. The spellings, the argv arithmetic and the two
        // `die_for_incompatible_opt2()` conflicts are [`crate::revopt`]'s, so
        // every walking verb answers them the same way.
        match counts.parse(&args, i) {
            Some(Ok(hit)) => {
                max_count = counts.max_count;
                skip = counts.skip;
                ages = counts.ages();
                i += hit.consumed;
                continue;
            }
            Some(Err(message)) => {
                // `-n` with nothing after it is `error()`, not `die()`; every
                // other refusal here is a `die()`. Both leave status 128 because
                // `cmd_log_init()` turns the negative return into one.
                if message.starts_with('-') {
                    eprintln!("error: {message}");
                } else {
                    eprintln!("fatal: {message}");
                }
                return Ok(ExitCode::from(128));
            }
            None => {}
        }
        if a == "--decorate" {
            decorate = DecorateStyle::Short;
            decoration_given = true;
        } else if let Some(m) = a.strip_prefix("--decorate=") {
            match parse_decoration_style(m) {
                Some(s) => decorate = s,
                None => {
                    eprintln!("fatal: invalid --decorate option: {m}");
                    return Ok(ExitCode::from(128));
                }
            }
            decoration_given = true;
        } else if a == "--no-decorate" {
            decorate = DecorateStyle::Off;
            decoration_given = true;
        } else if a == "--decorate-refs" || a == "--decorate-refs-exclude" {
            // git's `OPT_STRING_LIST` also takes its value as the next argv token,
            // and its parse-options layer rejects a missing one with exit 129.
            i += 1;
            let Some(v) = args.get(i) else {
                eprintln!("error: option `{}' requires a value", &a[2..]);
                return Ok(ExitCode::from(129));
            };
            if a == "--decorate-refs" {
                decorate_refs.push(v.clone());
            } else {
                decorate_refs_exclude.push(v.clone());
            }
        } else if let Some(v) = a.strip_prefix("--decorate-refs=") {
            decorate_refs.push(v.to_string());
        } else if let Some(v) = a.strip_prefix("--decorate-refs-exclude=") {
            decorate_refs_exclude.push(v.to_string());
        } else if a == "--clear-decorations" {
            // git's `clear_decorations_callback`: forget every pattern given so
            // far and stop applying the default namespace filter, so refs outside
            // the known namespaces become decoratable.
            decorate_refs.clear();
            decorate_refs_exclude.clear();
            default_decoration_filter = false;
        } else if a == "--use-mailmap" || a == "--mailmap" {
            use_mailmap = true;
        } else if a == "--no-use-mailmap" || a == "--no-mailmap" {
            use_mailmap = false;
        } else if a == "--log-size" {
            log_size = true;
        } else if a == "--full-diff" {
            full_diff = true;
        } else if a == "--no-commit-id" {
            no_commit_id = true;
        } else if a == "--always" {
            always_opt = true;
        } else if a == "--oneline" {
            pretty = Pretty::Oneline;
            terminator = true;
            abbrev_commit = true;
            pretty_given = true;
        // `--notes[=<ref>]` and its `--show-notes` spelling, plus `--no-notes`:
        // git`s `notes_callback`. A later flag overrides an earlier one, and an
        // explicit ref suppresses both the default tree and `notes.displayRef`.
        } else if a == "--notes" || a == "--show-notes" {
            notes_opt.enable_default();
            notes_opt.given = true;
        } else if let Some(v) = a.strip_prefix("--notes=") {
            notes_opt.enable_ref(v);
            notes_opt.given = true;
        } else if let Some(v) = a.strip_prefix("--show-notes=") {
            notes_opt.enable_ref_show(v);
            notes_opt.given = true;
        } else if a == "--standard-notes" {
            notes_opt.standard();
            notes_opt.given = true;
        } else if a == "--no-standard-notes" {
            notes_opt.no_standard();
        // `revs->show_notes_by_default` (revision.c:2599-2600), read once the
        // command line is in.
        } else if a == "--show-notes-by-default" {
            show_notes_by_default = true;
        } else if a == "--no-notes" || a == "--no-show-notes" {
            notes_opt.disable();
            notes_opt.given = true;
        } else if let Some(v) = a.strip_prefix("--pretty=") {
            match get_commit_format(Some(&repo), v)? {
                Some((p, t)) => {
                    if saves_user_format(&p) {
                        user_format_wants_notes = userformat_wants(&p, &['N']);
                    }
                    pretty = p;
                    terminator = t;
                    pretty_given = true;
                }
                None => {
                    eprintln!("fatal: invalid --pretty format: {v}");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if let Some(v) = a.strip_prefix("--format=") {
            // `--format=<s>` is git`s alias for `--pretty=<s>` (same parser, not a
            // blind `tformat:` wrapper — `--format=abc` is rejected just like
            // `--pretty=abc`).
            match get_commit_format(Some(&repo), v)? {
                Some((p, t)) => {
                    if saves_user_format(&p) {
                        user_format_wants_notes = userformat_wants(&p, &['N']);
                    }
                    pretty = p;
                    terminator = t;
                    pretty_given = true;
                }
                None => {
                    eprintln!("fatal: invalid --pretty format: {v}");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if a == "--pretty" {
            // Bare `--pretty` is git`s `--pretty=medium`.
            pretty = Pretty::Medium;
            terminator = false;
            pretty_given = true;
        } else if a == "--format" {
            // Bare `--format` (no `=value`) is left unclaimed, exit 128.
            unrecognized.get_or_insert_with(|| a.clone());
        } else if let Some(v) = a.strip_prefix("--date=") {
            match parse_date_mode(v) {
                Some(m) => date_mode = m,
                None => {
                    eprintln!("fatal: unknown date format {v}");
                    return Ok(ExitCode::from(128));
                }
            }
            // `revs->date_mode_explicit` (revision.c): only the *option* sets it,
            // never `log.date`. It is what switches a `--walk-reflogs` selector
            // from `HEAD@{0}` to `HEAD@{<date>}`.
            date_explicit = true;
        } else if let Some(v) = a.strip_prefix("--min-parents=") {
            // `parse_count()` (`strtol_i`): leading whitespace and a sign are fine; a negative
            // lower bound constrains nothing.
            match crate::revopt::strtol_i(v) {
                Some(n) => min_parents = Some(n.max(0) as usize),
                None => {
                    eprintln!("fatal: '{v}': not an integer");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if let Some(v) = a.strip_prefix("--max-parents=") {
            // A negative upper bound is `-1`, the "no limit" the field starts at.
            match crate::revopt::strtol_i(v) {
                Some(n) => max_parents = (n >= 0).then_some(n as usize),
                None => {
                    eprintln!("fatal: '{v}': not an integer");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if a == "--no-min-parents" {
            min_parents = Some(0);
        } else if a == "--no-max-parents" {
            max_parents = None;
        } else if a == "--first-parent" {
            first_parent = true;
        } else if a == "--parents" {
            show_parents = true;
        } else if a == "--full-history" {
            full_history = true;
        } else if a == "--simplify-merges" {
            simplify_merges_opt = true;
            full_history = true;
            order = Order::Topo;
        } else if a == "--show-pulls" {
            show_pulls = true;
        } else if a == "--remove-empty" {
            remove_empty = true;
        } else if a == "--unpacked" {
            unpacked = true;
        } else if a == "--no-kept-objects" {
            no_kept_on_disk = true;
        } else if let Some(v) = a.strip_prefix("--no-kept-objects=") {
            // `in-core` names packs only `pack-objects` marks in memory.
            if v == "on-disk" {
                no_kept_on_disk = true;
            }
        // `--in-commit-order` orders the object listing, which `log` never
        // prints (builtin/rev-list.c reads `revs->in_commit_order`).
        } else if a == "--in-commit-order" {
        // `revs->date_mode.type = DATE_RELATIVE; revs->date_mode_explicit = 1;`
        // (revision.c:2661-2663).
        } else if a == "--relative-date" {
            date_mode = DateMode::Relative;
            date_explicit = true;
        // `revs->count` and the object-listing switches are `rev-list`'s output
        // modes. `setup_revisions()` accepts them for every command that walks —
        // `builtin/log.c` simply never reads them, so a `git log --count` is the
        // ordinary log. They are inert here for the same reason, not unported.
        } else if a == "--count" || a == "--objects" || a == "--objects-edge"
            || a == "--objects-edge-aggressive" || a == "--indexed-objects"
            || a == "--object-names" || a == "--no-object-names"
        {
        // `--single-worktree` stops `--all` and `--reflog` from reaching the
        // per-worktree refs of the *other* worktrees. This port's ref walk is the
        // current worktree's to begin with, so the flag has nothing to take away;
        // it is accepted rather than refused because refusing it would report a
        // difference that is not there.
        } else if a == "--single-worktree" {
        } else if a == "--alternate-refs" {
            // ```c
            // } else if (!strcmp(arg, "--alternate-refs")) {
            //         add_alternate_refs_to_pending(revs, *flags);
            // ```
            //
            // (revision.c.) The tips an alternate object store's repository
            // reports, pended under the flags `--not` is holding, exactly like
            // `--reflog` (which is why it lands in the same positional list).
            if negate_revs {
                no_walk = None;
            }
            alternate_selections.push((revs.len(), negate_revs));
        } else if a == "--simplify-by-decoration" {
            // ```c
            // } else if (!strcmp(arg, "--simplify-by-decoration")) {
            //         revs->simplify_merges = 1;
            //         revs->topo_order = 1;
            //         revs->rewrite_parents = 1;
            //         revs->simplify_history = 0;
            //         revs->simplify_by_decoration = 1;
            //         revs->limited = 1;
            //         revs->prune = 1;
            // ```
            //
            // (revision.c.) It is `--simplify-merges` with one extra rule in the
            // tree comparison, not a mode of its own.
            simplify_by_decoration = true;
            simplify_merges_opt = true;
            full_history = true;
            order = Order::Topo;
        } else if a == "--boundary" {
            boundary = true;
        } else if a == "--show-linear-break" {
            break_bar = Some("                    ..........".to_string());
        } else if let Some(bar) = a.strip_prefix("--show-linear-break=") {
            break_bar = Some(bar.to_string());
        } else if a == "--maximal-only" {
            maximal_only = true;
        } else if a == "--no-boundary" {
            boundary = false;
        } else if a == "--children" {
            show_children = true;
        } else if a == "--no-children" {
            show_children = false;
        } else if a == "--abbrev-commit" {
            abbrev_commit = true;
            abbrev_commit_given = true;
        } else if a == "--no-abbrev-commit" {
            abbrev_commit = false;
        // `--abbrev[=<n>]` / `--no-abbrev`: the length every abbreviated id in the
        // run is cut to. git clamps below `MINIMUM_ABBREV` (4) and at the hash
        // width, and `--no-abbrev` is the full width. It reaches `%h`, the
        // oneline id and the diff `index` lines — but not the `commit <id>`
        // header, which only `--abbrev-commit` shortens.
        } else if a == "--abbrev" {
            abbrev_len = Some(DEFAULT_ABBREV);
        } else if a == "--no-abbrev" {
            // `--no-abbrev` zeroes `revs->abbrev`, which every id-printing format
            // reads as "the whole thing" — except the `index` line, which falls back
            // to the configured default (pinned below, before `core.abbrev` moves).
            abbrev_len = Some(repo.object_hash().len_in_hex());
            patch_opts.index_abbrev =
                Some(crate::abbrev::configured_abbrev(&repo, repo.object_hash().len_in_hex()));
        } else if let Some(v) = a.strip_prefix("--abbrev=") {
            abbrev_len =
                Some(crate::abbrev::parse_abbrev_arg(v, repo.object_hash().len_in_hex()));
        } else if a == "-p" || a == "--patch" || a == "-u" {
            // `-u` is git's documented synonym for `-p`.
            patch = true;
        } else if a == "-q" || a == "--quiet" {
            // Position-independent NO_OUTPUT (git applies it before `setup_revisions`
            // parses `-p`/`--stat`), so a later or earlier format flag always wins.
            quiet = true;
        } else if a == "--no-quiet" {
            quiet = false;
        } else if a == "--source" {
            source_mode = true;
        } else if a == "--no-source" {
            source_mode = false;
        } else if a == "-L" {
            // git's `OPT_CALLBACK('L', ...)` takes its value as the next argv token
            // and its parse-options layer rejects a missing one with exit 129.
            i += 1;
            let Some(v) = args.get(i) else {
                eprintln!("error: switch `L' requires a value");
                return Ok(ExitCode::from(129));
            };
            line_ranges.push(v.clone());
        } else if let Some(v) = a.strip_prefix("-L") {
            line_ranges.push(v.to_string());
        } else if a == "-s" || a == "--no-patch" {
            // Suppress diff output — git treats `-s` as order-sensitive, so a
            // later `--stat`/`-p` re-enables whichever format follows it.
            saw_no_patch = true;
            check = false;
            stat = false;
            numstat = false;
            shortstat = false;
            summary = false;
            raw = false;
            name_only = false;
            name_status = false;
            patch = false;
        } else if let Some(v) = a.strip_prefix("--line-prefix=") {
            line_prefix = v.as_bytes().to_vec();
        } else if a == "--check" {
            check = true;
        } else if a == "--exit-code" {
            exit_code = true;
        } else if a == "--no-exit-code" {
            exit_code = false;
        } else if a == "--name-only" {
            name_only = true;
        } else if a == "--name-status" {
            name_status = true;
        } else if a == "--summary" {
            summary = true;
        } else if a == "--raw" {
            raw = true;
        } else if a == "--stat" {
            stat = true;
        // `diff_opt_parse`'s two combining spellings: each sets its own format bit
        // *and* `DIFF_FORMAT_PATCH`, so they are exactly `-p --raw` and `-p --stat`
        // (diff.c's `OPT_BITOP` entries for `patch-with-raw`/`patch-with-stat`).
        } else if a == "--patch-with-raw" {
            patch = true;
            raw = true;
        } else if a == "--patch-with-stat" {
            patch = true;
            stat = true;
        } else if let Some(v) = a.strip_prefix("--stat=") {
            // `--stat[=<width>[,<name-width>[,<count>]]]`: sets the total width (and
            // optionally the name column / line cap) and, like every `--stat*` flag,
            // requests the diffstat.
            stat = true;
            diffstat::parse_stat_geometry(&mut stat_widths, v);
        } else if let Some(v) = a.strip_prefix("--stat-width=") {
            stat = true;
            stat_widths.width = parse_stat_i64(v);
        } else if let Some(v) = a.strip_prefix("--stat-name-width=") {
            stat = true;
            stat_widths.name_width = parse_stat_i64(v);
        } else if let Some(v) = a.strip_prefix("--stat-graph-width=") {
            stat = true;
            stat_widths.graph_width = parse_stat_i64(v);
        } else if let Some(v) = a.strip_prefix("--stat-count=") {
            stat = true;
            stat_widths.count = parse_stat_i64(v);
        } else if a == "--numstat" {
            numstat = true;
        } else if a == "--shortstat" {
            shortstat = true;
        } else if a == "--root" {
            // Force the root commit's diff on (a diff against the empty tree),
            // overriding `log.showRoot=false`. git has no `--no-root`.
            show_root = true;
        } else if a == "--graph" {
            graph = true;
            // `graph_init()` → `graph_read_config()` (graph.c:420-443) runs here,
            // as the option is parsed: `log.graphIndent` overrides whatever an
            // earlier `--[no-]graph-indent` said, and a later one overrides it.
            match crate::repo_settings::config_bool_strict(&repo, "log.graphIndent") {
                Ok(Some(v)) => no_graph_indent = !v,
                Ok(None) => {}
                Err(message) => {
                    eprintln!("fatal: {message}");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if a == "--graph-indent" || a == "--no-graph-indent" {
            // revision.c:2661-2666.
            no_graph_indent = a == "--no-graph-indent";
            graph_indent_set = true;
        // ```c
        // } else if (!strcmp(arg, "--no-graph")) {
        //         graph_clear(revs->graph);
        //         revs->graph = NULL;
        // }
        // ```
        //
        // (revision.c.) `--graph`'s implied `--topo-order` and parent rewrite are
        // not set here but in `setup_opts_finish()` (revision.c:2749-2752), which
        // runs once the whole command line has been read and only looks at whether
        // `revs->graph` is still there — so `--graph --no-graph` keeps neither, while
        // an explicit `--topo-order --no-graph` or `--parents --no-graph` keeps its
        // own. This port reads `graph` at each of those decision points rather than
        // copying it into another flag, so clearing it is the whole of `--no-graph`.
        } else if a == "--default" {
            // `if (argc <= 1) return error("bad --default argument");` — the
            // negative return is fatal to `setup_revisions()`'s caller.
            i += 1;
            match args.get(i) {
                Some(v) => default_rev = Some(v.clone()),
                None => {
                    eprintln!("error: bad --default argument");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if a == "--merge" {
            show_merge = true;
        } else if let Some(v) = a.strip_prefix("--graph-lane-limit=") {
            // `skip_prefix(arg, "--graph-lane-limit=", &optarg)`: only the stuck
            // form exists, so a bare `--graph-lane-limit` stays unrecognized.
            match crate::revopt::parse_count(v) {
                Ok(n) => graph_max_lanes = i64::from(n),
                Err(message) => {
                    eprintln!("fatal: {message}");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if a == "--no-graph" {
            graph = false;
        } else if a == "--ignore-missing" {
            ignore_missing = true;
        // The ref-selecting pseudo-options. Each consumes and clears whatever
        // `--exclude` patterns had accumulated (`clear_ref_exclusions`), and each
        // takes the `UNINTERESTING` flag `--not` is holding, so `--not --all`
        // hides every ref instead of walking from it.
        } else if a == "--bisect" {
            if negate_revs {
                no_walk = None;
            }
            bisect_selections.push((revs.len(), negate_revs));
        } else if let Some(section) = a.strip_prefix("--exclude-hidden=") {
            // `if (exclusions->hidden_refs_configured) die(_("--exclude-hidden= passed
            // more than once"));` — the flag is set by the config walk itself, so a
            // second spelling is fatal whatever section it names.
            if hidden_configured {
                eprintln!("fatal: --exclude-hidden= passed more than once");
                return Ok(ExitCode::from(128));
            }
            match super::rev_list::hidden_ref_patterns(&repo, section) {
                Ok(patterns) => {
                    hidden_configured = true;
                    hidden_refs = patterns;
                }
                Err(message) => {
                    eprintln!("fatal: {message}");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if let Some((sel, pattern)) = ref_selector(a) {
            // `--branches`/`--tags`/`--remotes` refuse to run once
            // `--exclude-hidden=` has been seen, and they do it with `error()`
            // rather than `die()`: `handle_revision_pseudo_opt()` returns the
            // failure, the argument is left in argv, and `cmd_log_init_finish()`
            // then reports it as unrecognized. Both lines, then exit 128.
            let conflicting = match sel {
                RefSelector::Branches => Some("--branches"),
                RefSelector::Tags => Some("--tags"),
                RefSelector::Remotes => Some("--remotes"),
                RefSelector::All | RefSelector::Glob => None,
            };
            if let (true, Some(name)) = (hidden_configured, conflicting) {
                eprintln!(
                    "error: options '--exclude-hidden' and '{name}' cannot be used together"
                );
                unrecognized.get_or_insert_with(|| a.clone());
                i += 1;
                continue;
            }
            // `--glob` is a `parse_long_opt()` option, so its value may stand as
            // the next argv element; the fixed spellings never take one.
            let detached = if sel == RefSelector::Glob && pattern.is_none() {
                i += 1;
                match args.get(i) {
                    Some(v) => Some(v.clone()),
                    None => {
                        eprintln!("error: option 'glob' requires a value");
                        return Ok(ExitCode::from(128));
                    }
                }
            } else {
                None
            };
            if sel == RefSelector::All {
                all = true;
            }
            // Under `--not` these refs are pended UNINTERESTING, which clears
            // `revs->no_walk` exactly as a `^<rev>` does.
            if negate_revs {
                no_walk = None;
            }
            ref_selections.push(RefSelection::new(
                revs.len(),
                sel,
                pattern.or(detached.as_deref()),
                std::mem::take(&mut ref_excludes),
                negate_revs,
            ));
        // ```c
        // } else if (!strcmp(arg, "--reflog")) {
        //         add_reflogs_to_pending(revs, *flags);
        // ```
        //
        // (revision.c:2766-2767.) It is a pseudo-option like the ref selectors
        // above, and it lands in the same pending list at the same argv position —
        // but it reads no pattern, and the `--exclude` patterns standing beside it
        // are neither applied nor cleared. `*flags` is what `--not` is holding, so
        // `--not --reflog` pends every reflog id UNINTERESTING, and that (through
        // `add_pending_object_with_path()`) is what clears `revs->no_walk`.
        } else if a == "--reflog" {
            if negate_revs {
                no_walk = None;
            }
            reflog_selections.push((revs.len(), negate_revs));
        // `revs->encode_email_headers` (revision.c:2526-2529). Only the mail
        // pretty formats read it, and the last spelling on the line wins.
        } else if a == "--encode-email-headers" {
            encode_email_headers = true;
        } else if a == "--no-encode-email-headers" {
            encode_email_headers = false;
        // `--exclude=<glob>` only accumulates; the next ref-selecting option
        // applies and clears it, and anything else leaves it alone.
        } else if a == "--exclude" || a.starts_with("--exclude=") {
            let v = match a.strip_prefix("--exclude=") {
                Some(v) => v.to_string(),
                None => {
                    i += 1;
                    match args.get(i) {
                        Some(v) => v.clone(),
                        None => {
                            eprintln!("error: option 'exclude' requires a value");
                            return Ok(ExitCode::from(128));
                        }
                    }
                }
            };
            ref_excludes.push(v);
        // Options `git log` does not have, and whose owners are elsewhere:
        // `--timestamp` belongs to `rev-list`, `--no-stat` to `merge`/`pull`. git's
        // `setup_revisions()` leaves them unconsumed and `cmd_log_walk()` dies on the
        // first one, so this is git's own refusal rather than an unported feature.
        } else if a == "--timestamp" || a == "--no-stat" {
            unrecognized.get_or_insert_with(|| a.clone());
        } else if a == "--stdin" {
            // `if (revs->read_from_stdin++) die("--stdin given twice?");` then
            // `read_revisions_from_stdin()`, right here in the scan (revision.c:
            // 3047-3057): the lines are spliced in at this position. The reader
            // keeps its own `int flags = 0`, so the block starts with `--not`
            // cleared and the argv scan gets its state back at the sentinel.
            if read_stdin {
                eprintln!("fatal: --stdin given twice?");
                return Ok(ExitCode::from(128));
            }
            read_stdin = true;
            let (read, paths) = super::rev_list::read_revisions_from_stdin()?;
            pathspecs.extend(paths.iter().map(|p| String::from_utf8_lossy(p).into_owned()));
            let mut lines: Vec<String> = Vec::with_capacity(read.len() + 1);
            let mut kinds: Vec<super::rev_list::Origin> = Vec::with_capacity(read.len() + 1);
            for (line, after_end_of_options) in read {
                lines.push(line);
                kinds.push(match after_end_of_options {
                    true => super::rev_list::Origin::StdinAfterEndOfOptions,
                    false => super::rev_list::Origin::Stdin,
                });
            }
            lines.push(String::new());
            kinds.push(super::rev_list::Origin::StdinEnd(negate_revs));
            negate_revs = false;
            args.splice(i + 1..i + 1, lines);
            origin.splice(i + 1..i + 1, kinds);
        } else if a == "--not" {
            negate_revs = !negate_revs;
        } else if a == "--no-walk" {
            no_walk = Some(NoWalk::Sorted);
            no_walk_from = revs.len();
        } else if let Some(v) = a.strip_prefix("--no-walk=") {
            no_walk_from = revs.len();
            match v {
                "sorted" => no_walk = Some(NoWalk::Sorted),
                "unsorted" => no_walk = Some(NoWalk::Unsorted),
                _ => {
                    eprintln!("fatal: invalid argument to --no-walk");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if a == "--do-walk" {
            no_walk = None;
        } else if a == "-g" || a == "--walk-reflogs" {
            // `init_reflog_walk(&revs->reflog_info)` (revision.c:2459-2460): the walk
            // stops being a traversal of ancestry and becomes one of each named
            // ref's reflog. `init_reflog_walk()` is a bare `CALLOC_ARRAY(*info, 1)`
            // (reflog-walk.c:132-136), so every `-g` — including a repeat, or the
            // one `cmd_log_reflog()` already ran — throws away the reflogs queued so
            // far: only what follows the last one is walked, and `git reflog --all
            // -g` prints nothing.
            walk_reflogs = true;
            reflog_walk_from = Some([
                revs.len(),
                ref_selections.len(),
                reflog_selections.len(),
                alternate_selections.len(),
                bisect_selections.len(),
            ]);
        } else if a == "--reverse" {
            // `revs->reverse ^= 1` (revision.c): a toggle, so an even number of
            // `--reverse`s leaves the walk in its original order.
            reverse = !reverse;
        } else if a == "--merges" {
            only_merges = true;
        } else if a == "--no-merges" {
            no_merges = true;
        } else if a == "--color" {
            // Bare `--color` is git's `--color=always`.
            color = Some(ColorWhen::Always);
        } else if a == "--no-color" {
            color = Some(ColorWhen::Never);
        } else if let Some(v) = a.strip_prefix("--color=") {
            // `OPT_COLOR_FLAG`'s `parse_opt_color_flag_cb` (parse-options-cb.c:50)
            // hands the value to `git_config_colorbool(NULL, arg)`, which compares
            // with `strcasecmp` (color.c:386-391) — so `--color=ALWAYS` is
            // `always`. Anything it does not know is the callback's
            // `error()` at exit 129, which the pre-scan already reports.
            match diff_color::parse_color_when(v) {
                Some(when) => color = Some(when),
                None => {
                    eprintln!("error: option `color' expects \"always\", \"auto\", or \"never\"");
                    return Ok(ExitCode::from(129));
                }
            }
        // `revs->expand_tabs_in_log`: how wide a tab is when the message is
        // reprinted under a four-space indent, which shifts every tab stop the
        // author lined up against. A bare `--expand-tabs` is
        // `expand_tabs_in_log_default` (8) — the value the indenting formats
        // already use — `--no-expand-tabs` is zero, and an explicit value reaches
        // `raw` too, which indents without expanding by default.
        } else if a == "--expand-tabs" {
            expand_tabs = Some(8);
        } else if a == "--no-expand-tabs" {
            expand_tabs = Some(0);
        } else if let Some(v) = a.strip_prefix("--expand-tabs=") {
            // `git_parse_ulong` behind `OPT_INTEGER`, whose failure `cmd_log_init`
            // reports as a fatal rather than a usage error.
            match v.parse::<usize>() {
                Ok(n) => expand_tabs = Some(n),
                Err(_) => {
                    eprintln!("fatal: '{v}': not a non-negative integer");
                    return Ok(ExitCode::from(128));
                }
            }
        // `--color-moved[=<mode>]`, `--color-moved-ws=<modes>`, `--word-diff[=<mode>]`,
        // `--word-diff-regex=<re>` and `--color-words[=<re>]`. These do not change how
        // the patch is generated; they re-emit the assembled one, so they ride along on
        // [`super::diff::PatchOpts`] and are resolved once the repository is in hand.
        } else if let Some(res) = {
            // The two that are `OPT_STRING`/`OPT_CALLBACK` without `PARSE_OPT_OPTARG`
            // take the next argv entry when nothing is glued on.
            let glued = match diff_color::needs_separate_value(a) {
                true => {
                    i += 1;
                    match args.get(i) {
                        Some(v) => format!("{a}={v}"),
                        None => {
                            eprintln!("error: {}", diff_color::missing_value(a));
                            return Ok(ExitCode::from(129));
                        }
                    }
                }
                false => a.clone(),
            };
            move_word.parse_flag(&glued, &mut move_word_color)
        } {
            if let Err(msg) = res {
                eprintln!("{msg}");
                return Ok(ExitCode::from(129));
            }
            // `diff_opt_word_diff()` sets `options->use_color = GIT_COLOR_ALWAYS` for
            // the two color spellings, so a `--color-words` anywhere on the line turns
            // the whole of `git log`'s output — header included — colored.
            if move_word_color == Some(diff_color::ColorWhen::Always) {
                color = Some(ColorWhen::Always);
                move_word_color = None;
            }
        // `--output-indicator-new`/`-old`/`-context=<char>` (`diff_opt_char()`,
        // diff.c:5593): one byte replaces the sign this side of a hunk line carries.
        } else if let Some(name) = indicator_name(a) {
            let val = match a.split_once('=') {
                Some((_, v)) => v.to_string(),
                None => {
                    i += 1;
                    match args.get(i) {
                        Some(v) => v.clone(),
                        None => {
                            eprintln!("error: {}", diff_color::missing_value(name));
                            return Ok(ExitCode::from(129));
                        }
                    }
                }
            };
            if val.len() > 1 {
                eprintln!("error: {} expects a character, got '{val}'", &name[2..]);
                return Ok(ExitCode::from(129));
            }
            let c = val.as_bytes().first().copied().unwrap_or(0);
            match name {
                "--output-indicator-new" => patch_opts.indicators.0 = c,
                "--output-indicator-old" => patch_opts.indicators.1 = c,
                _ => patch_opts.indicators.2 = c,
            }
        // `--ws-error-highlight=<kind>` (`diff_opt_ws_error_highlight()`), which
        // `emit_line_ws_markup()` reads when it decides whether a line's whitespace
        // errors are painted.
        } else if a == "--ws-error-highlight" || a.starts_with("--ws-error-highlight=") {
            let raw = match a.split_once('=') {
                Some((_, v)) => v.to_string(),
                None => {
                    i += 1;
                    match args.get(i) {
                        Some(v) => v.clone(),
                        None => {
                            eprintln!("error: {}", diff_color::missing_value(a));
                            return Ok(ExitCode::from(129));
                        }
                    }
                }
            };
            match diff_color::parse_ws_error_highlight(&raw) {
                Ok(v) => ws_error_highlight = Some(v),
                Err(accepted) => {
                    eprintln!("error: unknown value after ws-error-highlight={}", &raw[..accepted]);
                    return Ok(ExitCode::from(129));
                }
            }
        // `--dirstat[=<params>]` / `--dirstat-by-file[=<params>]` / `--cumulative`
        // (`diff_opt_dirstat()`, diff.c): each turns the format on, and the parameter
        // list is folded into the same `struct dirstat_opts` `git diff` fills.
        } else if let Some(v) = a.strip_prefix("--diff-filter=") {
            // `diff_opt_diff_filter()`: the letters accumulate across repeats, and
            // `diffcore_apply_filter()` drops every pair whose final status is not
            // selected.
            if let Err(bad) = super::diff_filter::Filter::default().accumulate(v) {
                eprintln!("error: unknown change class '{bad}' in --diff-filter={v}");
                return Ok(ExitCode::from(129));
            }
            patch_opts.diff_filter.get_or_insert_with(Vec::new).extend_from_slice(v.as_bytes());
        } else if a == "--relative" {
            relative = Some(super::diff::cwd_prefix(&repo));
            no_relative_given = false;
        } else if a == "--no-relative" {
            relative = None;
            no_relative_given = true;
        } else if let Some(v) = a.strip_prefix("--relative=") {
            // git stores the prefix with a trailing slash so a plain prefix match
            // cannot cross a name boundary.
            let mut p = v.to_string();
            if !p.is_empty() && !p.ends_with('/') {
                p.push('/');
            }
            relative = Some(p);
            no_relative_given = false;
        } else if a == "--compact-summary" {
            compact_summary = true;
            stat = true;
        } else if a == "--no-compact-summary" {
            compact_summary = false;
        } else if a == "--dirstat" {
            dirstat_on = true;
        } else if a == "--dirstat-by-file" {
            dirstat_on = true;
            dirstat.by_file = true;
        } else if a == "--cumulative" {
            dirstat_on = true;
            dirstat.cumulative = true;
        } else if a.starts_with("--dirstat=") || a.starts_with("--dirstat-by-file=") {
            let by_file = a.starts_with("--dirstat-by-file=");
            let params = a.split_once('=').map(|(_, v)| v).unwrap_or_default();
            let errors = super::diff_files::parse_dirstat_params(params, &mut dirstat);
            if !errors.is_empty() {
                // `parse_dirstat_opt()`'s `die()`, carrying the accumulated text.
                eprint!("fatal: Failed to parse --dirstat/-X option parameter:\n{errors}\n");
                return Ok(ExitCode::from(128));
            }
            if by_file {
                dirstat.by_file = true;
            }
            dirstat_on = true;
        // `revision.c:2462-2465`. `--dense` restores the `repo_init_revisions()`
        // default, so it is only ever an undo of an earlier `--sparse`.
        } else if a == "--dense" {
            dense = true;
        } else if a == "--sparse" {
            dense = false;
        } else if a == "--date-order" {
            order = Order::Date;
        } else if a == "--topo-order" {
            order = Order::Topo;
        // ```c
        // } else if (!strcmp(arg, "--author-date-order")) {
        //         revs->sort_order = REV_SORT_BY_AUTHOR_DATE;
        //         revs->topo_order = 1;
        // ```
        // (`revision.c:2456-2458`.) Like `--date-order` it turns the topological
        // sort on; only the tie-break differs.
        } else if a == "--author-date-order" {
            order = Order::AuthorDate;
        } else if let Some(v) = a.strip_prefix("--grep=") {
            grep_pats.push(v.to_string());
        } else if a == "--grep" {
            i += 1;
            grep_pats.push(args.get(i).cloned().unwrap_or_default());
        } else if let Some(v) = a.strip_prefix("--author=") {
            author_pats.push(v.to_string());
        } else if a == "--author" {
            i += 1;
            author_pats.push(args.get(i).cloned().unwrap_or_default());
        } else if let Some(v) = a.strip_prefix("--committer=") {
            committer_pats.push(v.to_string());
        } else if a == "--committer" {
            i += 1;
            committer_pats.push(args.get(i).cloned().unwrap_or_default());
        } else if a == "-i" || a == "--regexp-ignore-case" {
            grep_ignore_case = true;
        } else if a == "-E" || a == "--extended-regexp" {
            grep_dialect = crate::revfilter::Dialect::Extended;
        } else if a == "-F" || a == "--fixed-strings" {
            grep_dialect = crate::revfilter::Dialect::Fixed;
        } else if a == "-P" || a == "--perl-regexp" {
            grep_dialect = crate::revfilter::Dialect::Perl;
        } else if a == "--basic-regexp" {
            grep_dialect = crate::revfilter::Dialect::Basic;
        } else if a == "--all-match" {
            grep_all_match = true;
        } else if a == "--invert-grep" {
            grep_invert = true;
        // `parse_long_opt("grep-reflog", argv, &optarg)`: the value attached or in
        // the next argv slot, and a missing one is `die("Option '--%s' requires a
        // value")` (diff.c:5380-5399).
        } else if a == "--grep-reflog" || a.starts_with("--grep-reflog=") {
            match a.split_once('=') {
                Some((_, v)) => reflog_pats.push(v.to_string()),
                None => {
                    i += 1;
                    let Some(v) = args.get(i) else {
                        eprintln!("fatal: Option '--grep-reflog' requires a value");
                        return Ok(ExitCode::from(128));
                    };
                    reflog_pats.push(v.clone());
                }
            }
        // `OPT_INTEGER('l', NULL, &options->rename_limit, …)` (diff.c:6167), glued
        // or separated.
        } else if a == "-l" || (a.len() > 2 && a.starts_with("-l")) {
            let v = match a.len() {
                2 => {
                    i += 1;
                    let Some(v) = args.get(i) else {
                        eprintln!("error: switch `l' requires a value");
                        return Ok(ExitCode::from(129));
                    };
                    v.as_str()
                }
                _ => &a[2..],
            };
            match super::diff::parse_rename_limit(v) {
                Ok(n) => patch_opts.rename_limit = n,
                Err(code) => return Ok(code),
            }
        } else if a == "-O" {
            i += 1;
            let Some(v) = args.get(i) else {
                eprintln!("error: switch `O' requires a value");
                return Ok(ExitCode::from(129));
            };
            order_assigned |= crate::parseopt::opt_filename(&mut order_cli, v, crate::parseopt::discovered_prefix)?;
        } else if let Some(v) = a.strip_prefix("-O") {
            order_assigned |= crate::parseopt::opt_filename(&mut order_cli, v, crate::parseopt::discovered_prefix)?;
        } else if a == "-S" {
            i += 1;
            let v = args.get(i).cloned().unwrap_or_default();
            if let Some(code) = pickaxe_non_empty('S', &v)? {
                return Ok(code);
            }
            pickaxe_s = Some(v);
        } else if let Some(v) = a.strip_prefix("-S") {
            pickaxe_s = Some(v.to_string());
        } else if a == "-G" {
            i += 1;
            let v = args.get(i).cloned().unwrap_or_default();
            if let Some(code) = pickaxe_non_empty('G', &v)? {
                return Ok(code);
            }
            pickaxe_g = Some(v);
        } else if a == "--pickaxe-all" {
            pickaxe_all = true;
        } else if a == "--pickaxe-regex" {
            pickaxe_regex = true;
        } else if a == "--find-object" {
            i += 1;
            find_object.push(args.get(i).cloned().unwrap_or_default());
        } else if let Some(v) = a.strip_prefix("--find-object=") {
            find_object.push(v.to_string());
        } else if a == "--follow" {
            follow = true;
        } else if a == "--no-follow" {
            follow = false;
            default_follow = false;
        } else if a == "-m"
            || matches!(
                a.as_str(),
                "-c" | "--cc" | "--dd" | "--remerge-diff" | "--no-diff-merges"
            )
            || a.starts_with("--diff-merges=")
        {
            // `diff_merges_parse_opts()` (diff-merges.c:119-151): each spelling
            // runs one of `func_by_opt()`'s setters, and the last one wins.
            let (setup, imply_patch) = match a.as_str() {
                // `-m` runs `set_to_default()` — `set_separate` unless
                // `log.diffMerges` moved it — and then clears `merges_need_diff`
                // again, so it selects the mode without asking for a patch format.
                "-m" => (merges_default, false),
                "-c" => (MergesSetup::Combined, true),
                "--cc" => (MergesSetup::DenseCombined, true),
                "--dd" => (MergesSetup::FirstParent, true),
                "--remerge-diff" => (MergesSetup::Remerge, true),
                "--no-diff-merges" => (MergesSetup::None, false),
                // `set_diff_merges()` (diff-merges.c:89-97).
                _ => {
                    let v = &a["--diff-merges=".len()..];
                    match MergesSetup::by_opt(v, merges_default) {
                        Some(setup) => (setup, false),
                        None => {
                            eprintln!("fatal: invalid value for '--diff-merges': '{v}'");
                            return Ok(ExitCode::from(128));
                        }
                    }
                }
            };
            // `suppress()` (diff-merges.c:13-23) clears every flag, and
            // `common_setup()` raises `merges_need_diff` for every setter but
            // `set_none()` (diff-merges.c:25-34).
            (diff_merges, remerge) = setup.mode();
            merges_need_diff = setup != MergesSetup::None && a != "-m";
            merges_imply_patch = imply_patch;
            combined_all_paths = false;
            explicit_diff_merges = true;
            // `revs->simplify_history = 0`, which is not about the diff at all.
            // It is why `git log -m -- <path>` shows a merge that
            // `git log -- <path>` collapses onto the side it took.
            if setup.clears_simplify_history() {
                full_history = true;
            }
        } else if a == "--combined-all-paths" {
            combined_all_paths = true;
            explicit_diff_merges = true;
        } else if let Some(v) = a.strip_prefix("-G") {
            pickaxe_g = Some(v.to_string());
        // The patch-shaping options `setup_revisions()` takes from `diff_opt_parse()`.
        } else if a == "--no-renames" {
            patch_opts.renames = Some(0);
        } else if a == "--renames" || a == "-M" || a == "--find-renames" {
            patch_opts.renames = Some(super::diffcore_rename::DETECT_RENAME);
        } else if let Some(v) = a
            .strip_prefix("-M")
            .filter(|v| !v.is_empty())
            .or_else(|| a.strip_prefix("--find-renames="))
        {
            let (score, rest) = super::diffcore_rename::parse_rename_score(v);
            if !rest.is_empty() {
                eprintln!("fatal: invalid argument to -M: {v}");
                return Ok(ExitCode::from(128));
            }
            patch_opts.renames = Some(super::diffcore_rename::DETECT_RENAME);
            patch_opts.rename_score = score;
        // `diff_opt_find_copies()`: a second `-C` is `--find-copies-harder`.
        } else if a == "-C" || a == "--find-copies" {
            patch_opts.rename_score = 0;
            if patch_opts.renames == Some(super::diffcore_rename::DETECT_COPY) {
                patch_opts.find_copies_harder = true;
            } else {
                patch_opts.renames = Some(super::diffcore_rename::DETECT_COPY);
            }
        } else if let Some(v) = a
            .strip_prefix("-C")
            .filter(|v| !v.is_empty())
            .or_else(|| a.strip_prefix("--find-copies="))
        {
            let (score, rest) = super::diffcore_rename::parse_rename_score(v);
            if !rest.is_empty() {
                eprintln!("fatal: invalid argument to -C: {v}");
                return Ok(ExitCode::from(128));
            }
            patch_opts.rename_score = score;
            if patch_opts.renames == Some(super::diffcore_rename::DETECT_COPY) {
                patch_opts.find_copies_harder = true;
            } else {
                patch_opts.renames = Some(super::diffcore_rename::DETECT_COPY);
            }
        // `--rename-empty` / `--no-rename-empty` (`o->flags.rename_empty`,
        // `diff_setup()`'s default 1): whether `record_if_better()` may pair an
        // empty blob, i.e. whether an empty file that moved reports as `R100` or as
        // a deletion plus an addition.
        } else if a == "--rename-empty" {
            patch_opts.rename_empty = true;
        } else if a == "--no-rename-empty" {
            patch_opts.rename_empty = false;
        } else if a == "--find-copies-harder" {
            patch_opts.find_copies_harder = true;
        } else if a == "--no-find-copies-harder" {
            patch_opts.find_copies_harder = false;
        // `diff_opt_break_rewrites()`: `-B[<n>][/<m>]`, packed as `n | (m << 16)`.
        } else if a == "-B" || a == "--break-rewrites" {
            patch_opts.break_opt = 0;
        } else if let Some(v) = a
            .strip_prefix("-B")
            .filter(|v| !v.is_empty())
            .or_else(|| a.strip_prefix("--break-rewrites="))
        {
            match super::diffcore_rename::parse_break_opt(v) {
                Ok(n) => patch_opts.break_opt = n,
                Err(()) => {
                    eprintln!("fatal: invalid argument to -B: {v}");
                    return Ok(ExitCode::from(128));
                }
            }
        // ```c
        // } else if ((argcount = parse_long_opt("encoding", argv, &optarg))) {
        //         free(git_log_output_encoding);
        //         if (strcmp(optarg, "none"))
        //                 git_log_output_encoding = xstrdup(optarg);
        //         else
        //                 git_log_output_encoding = xstrdup("");
        //         return argcount;
        // ```
        //
        // (`revision.c:2701-2707`.) `none` is stored as the *empty* string, which
        // `repo_logmsg_reencode()` reads as "hand the message back untouched" — it is
        // not the same as asking for UTF-8, which drops the `encoding` header.
        // `parse_long_opt()` takes both the attached and the separated spelling.
        } else if a == "--encoding" {
            i += 1;
            let v = args.get(i).cloned().unwrap_or_default();
            log_encoding = Some(if v == "none" { String::new() } else { v });
        } else if let Some(v) = a.strip_prefix("--encoding=") {
            log_encoding = Some(if v == "none" { String::new() } else { v.to_string() });
        } else if a == "-z" {
            z = true;
        } else if a == "-w" || a == "--ignore-all-space" {
            patch_opts.ws = patch_opts.ws.with(super::diff::Whitespace::IgnoreAll);
        } else if a == "-b" || a == "--ignore-space-change" {
            patch_opts.ws = patch_opts.ws.with(super::diff::Whitespace::IgnoreChange);
        } else if a == "--ignore-space-at-eol" {
            patch_opts.ws = patch_opts.ws.with(super::diff::Whitespace::IgnoreAtEol);
        } else if a == "--ignore-cr-at-eol" {
            patch_opts.ws = patch_opts.ws.with(super::diff::Whitespace::IgnoreCrAtEol);
        } else if a == "--full-index" {
            patch_opts.full_index = true;
        } else if a == "-a" || a == "--text" {
            patch_opts.text = true;
        // Diff-algorithm selection. `setup_revisions()` hands every unrecognised
        // token to `diff_opt_parse()` (revision.c:2721), so `log`/`show` take the
        // same four spellings `git diff` does; the last one on the line wins.
        } else if a == "--minimal" {
            patch_opts.algorithm = Some(gix::diff::blob::Algorithm::MyersMinimal);
        } else if a == "--patience" {
            patch_opts.algorithm = Some(gix::diff::blob::Algorithm::Patience);
            // `diff_opt_patience()` frees every anchor named before it (`diff.c:5845-5853`).
            anchors.clear();
        // `--anchored=<text>` (`diff_opt_anchored()`, diff.c:5544-5556): repeatable, and
        // each occurrence re-pins the algorithm to patience. `setup_revisions()` hands
        // every unrecognised token to `diff_opt_parse()`, so `git log -p` takes it too.
        } else if let Some(v) = a.strip_prefix("--anchored=") {
            patch_opts.algorithm = Some(gix::diff::blob::Algorithm::Patience);
            anchors.push(v.to_string());
        } else if a == "--anchored" {
            i += 1;
            let Some(v) = args.get(i).cloned() else {
                eprintln!("error: option `anchored' requires a value");
                return Ok(ExitCode::from(129));
            };
            patch_opts.algorithm = Some(gix::diff::blob::Algorithm::Patience);
            anchors.push(v);
        } else if a == "--histogram" {
            patch_opts.algorithm = Some(gix::diff::blob::Algorithm::Histogram);
        } else if let Some(v) = a.strip_prefix("--diff-algorithm=") {
            // `diff_opt_diff_algorithm()`: an unknown name is a usage error (129).
            match super::diff_optval::parse_algorithm_value(v) {
                Some(alg) => patch_opts.algorithm = Some(alg),
                None => {
                    eprintln!("fatal: option diff-algorithm accepts \"myers\", \"minimal\", \"patience\" and \"histogram\"");
                    return Ok(ExitCode::from(129));
                }
            }
        } else if a == "--indent-heuristic" {
            patch_opts.indent_heuristic = true;
        } else if a == "--no-indent-heuristic" {
            patch_opts.indent_heuristic = false;
        } else if a == "--ignore-blank-lines" {
            patch_opts.blank_lines = true;
        // `-I<re>` / `--ignore-matching-lines=<re>` (`diff_opt_ignore_regex()`,
        // diff.c:5859): each pattern is `regcomp`ed with `REG_EXTENDED | REG_NEWLINE`
        // and appended to `options->ignore_regex`, so repeats accumulate. Its value is
        // required, which is why a separated `-I` eats the next argv slot even when that
        // slot looks like a revision.
        } else if a == "-I" || a == "--ignore-matching-lines" {
            i += 1;
            let pat = args.get(i).cloned().unwrap_or_default();
            match super::diff_pickaxe::compile_regex(pat.as_bytes()) {
                Ok(re) => patch_opts.ignore_lines.push(super::diff_pickaxe::Needle::Regex(re)),
                Err(_) => {
                    eprintln!("error: invalid regex given to -I: '{pat}'");
                    return Ok(ExitCode::from(129));
                }
            }
        } else if let Some(v) = a
            .strip_prefix("--ignore-matching-lines=")
            .or_else(|| if a.len() > 2 { a.strip_prefix("-I") } else { None })
        {
            match super::diff_pickaxe::compile_regex(v.as_bytes()) {
                Ok(re) => patch_opts.ignore_lines.push(super::diff_pickaxe::Needle::Regex(re)),
                Err(_) => {
                    eprintln!("error: invalid regex given to -I: '{v}'");
                    return Ok(ExitCode::from(129));
                }
            }
        } else if let Some(v) = a.strip_prefix("--inter-hunk-context=") {
            match v.parse::<usize>() {
                Ok(n) => patch_opts.inter_hunk_ctx = n,
                Err(_) => {
                    eprintln!("fatal: invalid argument to --inter-hunk-context: {v}");
                    return Ok(ExitCode::from(128));
                }
            }
        } else if a == "--binary" {
            patch_opts.binary = true;
            // `diff_opt_binary()` (diff.c:5564) ends in `enable_patch_output()`, which
            // sets `DIFF_FORMAT_PATCH`. That is invisible to `log`, but decides
            // `whatchanged`: its raw listing is only the fallback for
            // `!rev.diffopt.output_format` (builtin/log.c:559-560), so `--binary`
            // replaces the raw records with a patch rather than adding to them.
            patch = true;
        // `--submodule[=<format>]`. A bare `--submodule` is `DIFF_SUBMODULE_LOG`
        // (diff.c:6269, whose `PARSE_OPT_OPTARG` default is "log"); an unknown value
        // is `parse_submodule_params()`'s usage error (129).
        } else if a == "--ignore-submodules" || a.starts_with("--ignore-submodules=") {
            if let Err(message) = submodules.set_option(a.strip_prefix("--ignore-submodules=")) {
                eprintln!("fatal: {message}");
                return Ok(ExitCode::from(128));
            }
        } else if a == "--submodule" {
            patch_opts.submodule_format = super::diff::SubmoduleFormat::Log;
        } else if let Some(v) = a.strip_prefix("--submodule=") {
            match super::diff::parse_submodule_params(v) {
                Some(f) => patch_opts.submodule_format = f,
                None => {
                    eprintln!("fatal: bad --submodule argument: {v}");
                    return Ok(ExitCode::from(129));
                }
            }
        } else if a == "-R" {
            patch_opts.reverse = true;
        } else if a == "-D" || a == "--irreversible-delete" {
            patch_opts.irreversible_delete = true;
        } else if a == "--textconv" {
            // `cmd_log_init_defaults()` raises `flags.allow_textconv`, so this only
            // restores the default; `--no-textconv` is the spelling that matters.
            patch_opts.allow_textconv = true;
        } else if a == "--no-textconv" {
            patch_opts.allow_textconv = false;
        } else if a == "--ext-diff" {
            // `cmd_log_init_defaults()` leaves `flags.allow_external` down, so a
            // history command reaches `GIT_EXTERNAL_DIFF`, `diff.external` and a
            // driver's `diff.<name>.command` only through this flag.
            patch_opts.allow_external = true;
        } else if a == "--no-ext-diff" {
            patch_opts.allow_external = false;
        } else if a == "-W" || a == "--function-context" {
            patch_opts.func_context = true;
        } else if a == "--no-function-context" {
            patch_opts.func_context = false;
        } else if a == "--no-prefix" {
            patch_opts.src_prefix.clear();
            patch_opts.dst_prefix.clear();
        } else if a == "--default-prefix" {
            patch_opts.src_prefix = b"a/".to_vec();
            patch_opts.dst_prefix = b"b/".to_vec();
        } else if let Some(v) = a.strip_prefix("--src-prefix=") {
            patch_opts.src_prefix = v.as_bytes().to_vec();
        } else if let Some(v) = a.strip_prefix("--dst-prefix=") {
            patch_opts.dst_prefix = v.as_bytes().to_vec();
        } else if let Some(v) = a.strip_prefix("-U").filter(|v| !v.is_empty()) {
            match v.parse::<u32>() {
                Ok(n) => patch_opts.ctx = n,
                Err(_) => {
                    eprintln!("fatal: invalid argument to -U: {v}");
                    return Ok(ExitCode::from(128));
                }
            }
            // `diff_opt_unified()` (diff.c:5961) ends in `enable_patch_output()`,
            // same as `--binary` above.
            patch = true;
        } else if let Some(v) = a.strip_prefix("--unified=") {
            match v.parse::<u32>() {
                Ok(n) => patch_opts.ctx = n,
                Err(_) => {
                    eprintln!("fatal: invalid argument to --unified: {v}");
                    return Ok(ExitCode::from(128));
                }
            }
            // `diff_opt_unified()` (diff.c:5961) ends in `enable_patch_output()`.
            patch = true;
        } else if a.starts_with('-') {
            // `-n<n>` and `-<digits>` were claimed by [`crate::revopt`] above.
            if a == "--show-signature" {
                show_signature = true;
            } else if a == "--no-show-signature" {
                show_signature = false;
            } else if super::diff::history_noop_diff_option(a) {
                // Accepted and inert: each of these sets a `diff_options` field to the
                // value this port already runs at, so there is nothing to plumb and
                // nothing that could come out wrong. See the list's own documentation.
            } else if a == "--ancestry-path" {
                // ```c
                // } else if (!strcmp(arg, "--ancestry-path")) {
                //         revs->ancestry_path = 1;
                //         revs->simplify_history = 0;
                //         revs->limited = 1;
                // ```
                //
                // (revision.c.) `simplify_history = 0` is exactly what
                // `--full-history` sets, so an ancestry-path walk keeps the merges
                // a plain path limit would have simplified away.
                ancestry_path = true;
                full_history = true;
            } else if let Some(spec) = a.strip_prefix("--ancestry-path=") {
                // ```c
                // } else if (skip_prefix(arg, "--ancestry-path=", &optarg)) {
                //         struct commit *c;
                //         struct object_id oid;
                //         const char *msg = _("could not get commit for --ancestry-path argument %s");
                //
                //         revs->ancestry_path = 1;
                //         revs->simplify_history = 0;
                //         revs->limited = 1;
                //
                //         if (repo_get_oid_committish(revs->repo, optarg, &oid))
                //                 return error(msg, optarg);
                // ```
                //
                // (revision.c.) `error()` rather than `die()`, so the exit is
                // parse-options' 128 with the `error:` wording.
                ancestry_path = true;
                full_history = true;
                match repo.rev_parse_single(spec).ok().and_then(|id| {
                    repo.find_object(id).ok()?.peel_to_kind(gix::object::Kind::Commit).ok()
                }) {
                    Some(obj) => ancestry_bottoms.push(obj.id),
                    None => {
                        eprintln!(
                            "error: could not get commit for --ancestry-path argument {spec}"
                        );
                        return Ok(ExitCode::from(128));
                    }
                }
            } else if a == "--exclude-first-parent-only" {
                // `revs->exclude_first_parent_only`: only the *exclusion* walk is
                // narrowed to first parents; the positive side still follows every
                // parent unless `--first-parent` says otherwise.
                exclude_first_parent_only = true;
            } else if a == "--left-right" {
                left_right = true;
            } else if let Some(message) = super::rev_list::side_option_conflict(
                a,
                left_only,
                right_only,
                cherry_mark,
                cherry_pick,
            ) {
                eprintln!("fatal: {message}");
                return Ok(ExitCode::from(128));
            } else if a == "--cherry-mark" {
                cherry_mark = true;
            } else if a == "--cherry-pick" {
                cherry_pick = true;
            } else if a == "--left-only" {
                left_only = true;
            } else if a == "--right-only" {
                right_only = true;
            } else if a == "--cherry" {
                // `--cherry` is the shorthand `--right-only --cherry-mark --no-merges`.
                right_only = true;
                cherry_mark = true;
                max_parents = Some(1);
            } else if !git_log_knows(a) {
                // git has no such option, so this is git's own refusal rather than
                // an unported feature: `parse_options()` and `setup_revisions()`
                // both leave the token behind and `cmd_log_init_finish()` reports
                // the first survivor (`builtin/log.c:320`). Options git *does* have
                // fall through to the gap message below, which is the truthful
                // answer for them — borrowing git's wording there would claim git
                // rejects an option it accepts.
                unrecognized.get_or_insert_with(|| a.clone());
            } else {
                bail!("unsupported flag {a:?}");
            }
        } else {
            // A non-flag token before `--` is a revision; git accepts several and
            // walks the union of their histories.
            if argument_surely_excludes(a, negate_revs) {
                no_walk = None;
            }
            revs.push(a.clone());
            rev_negated.push(negate_revs);
            rev_from_stdin.push(false);
        }
        i += 1;
    }

    // ```c
    // if (rev->pretty_given && rev->commit_format == CMIT_FMT_RAW) {
    //         /*
    //          * "log --pretty=raw" is special; ignore UI oriented
    //          * configuration variables such as decoration.
    //          */
    //         if (!cfg->decoration_given)
    //                 cfg->decoration_style = 0;
    //         if (!rev->abbrev_commit_given)
    //                 rev->abbrev_commit = 0;
    // }
    // ```
    //
    // (`cmd_log_init_finish()`, builtin/log.c:348-357.) `--pretty=raw` reproduces
    // the object as it is stored, so the two keys that would dress it up —
    // `log.decorate` and `log.abbrevCommit` — are dropped unless the command line
    // asked for them itself. `pretty_given` is the command line's alone:
    // `format.pretty` goes through `get_commit_format()`, which does not set it
    // (builtin/log.c:201-205), so a raw format from config keeps both.
    if pretty_given && matches!(pretty, Pretty::Raw) {
        if !decoration_given {
            decorate = DecorateStyle::Off;
        }
        if !abbrev_commit_given {
            abbrev_commit = false;
        }
    }

    // `setup_revisions()` runs `opt->tweak(revs)` (revision.c:3121-3122) once the
    // whole command line has been read, and `cmd_log` is the only caller here that
    // installs one:
    //
    // ```c
    // static void log_setup_revisions_tweak(struct rev_info *rev)
    // {
    //         ...
    //         if (rev->first_parent_only)
    //                 diff_merges_default_to_first_parent(rev);
    // }
    // ```
    //
    // (builtin/log.c:815-823, installed at builtin/log.c:846.) `cmd_whatchanged`
    // reaches `cmd_log_init` with a zeroed `setup_revision_opt` (builtin/log.c:545)
    // and therefore has no tweak at all — which is the whole reason
    // `git whatchanged --first-parent` prints no record for a merge while
    // `git log --raw --first-parent` prints one.
    //
    // ```c
    // void diff_merges_default_to_first_parent(struct rev_info *revs)
    // {
    //         if (!revs->explicit_diff_merges)
    //                 revs->separate_merges = 1;
    //         if (revs->separate_merges)
    //                 revs->first_parent_merges = 1;
    // }
    // ```
    //
    // It never touches `merges_need_diff`, so `--first-parent` alone still asks for
    // no output format: it decides only what a merge's diff *is*, once something
    // else has asked for one.
    // `show_setup_revisions_tweak()` (builtin/log.c:651-659):
    //
    // ```c
    // if (rev->first_parent_only)
    //         diff_merges_default_to_first_parent(rev);
    // else
    //         diff_merges_default_to_dense_combined(rev);
    // ```
    //
    // `diff_merges_default_to_dense_combined()` is `set_dense_combined()` unless a
    // `--diff-merges` spelling was given (diff-merges.c:166-170), and its
    // `common_setup()` raises `merges_need_diff` (diff-merges.c:56-61).
    if flavor == Flavor::Show && !first_parent && !explicit_diff_merges {
        diff_merges = DiffMerges::DenseCombined;
        merges_need_diff = true;
        remerge = false;
    }
    if matches!(flavor, Flavor::Log | Flavor::Show) && first_parent {
        if !explicit_diff_merges {
            diff_merges = DiffMerges::Separate;
        }
        if diff_merges == DiffMerges::Separate {
            diff_merges = DiffMerges::FirstParent;
        }
    }
    // `diff_merges_setup_revs()` (diff-merges.c:184-185):
    //
    // ```c
    // if (revs->combined_all_paths && !revs->combine_merges)
    //         die("--combined-all-paths makes no sense without -c or --cc");
    // ```
    if combined_all_paths && !matches!(diff_merges, DiffMerges::Combined | DiffMerges::DenseCombined) {
        eprintln!("fatal: --combined-all-paths makes no sense without -c or --cc");
        return Ok(ExitCode::from(128));
    }

    // `-L` (`rev->line_level_traverse`). git rejects the combinations it cannot
    // render in `setup_revisions`, before the pathspec check in `cmd_log_init_finish`.
    let line_level = !line_ranges.is_empty();
    if line_level {
        // git's allowed set is PATCH / NO_OUTPUT / RAW / NAME / NAME_STATUS /
        // SUMMARY; the count formats are not in it.
        if stat || numstat || shortstat {
            eprintln!("fatal: -L does not yet support the requested diff format");
            return Ok(ExitCode::from(128));
        }
        if !pathspecs.is_empty() {
            eprintln!("fatal: -L<range>:<file> cannot be used with pathspec");
            return Ok(ExitCode::from(128));
        }
        // `if (!revs->diffopt.output_format) output_format = DIFF_FORMAT_PATCH;`
        //
        // `--raw` is one of the formats that satisfies that `if`, so it *replaces*
        // the implied patch instead of stacking with it: `git log -L … --raw`
        // prints raw records alone, and only an explicit `-p` beside it brings the
        // patch back (both verified against git 2.55.0).
        if !patch && !raw && !name_only && !name_status && !saw_no_patch && !quiet {
            patch = true;
        }
    }

    patch_opts.exit_with_status = exit_code;
    patch_opts.submodules = Some(std::sync::Arc::new(submodules));

    // git's `diff_setup_done` rejects using more than one of `--name-only`,
    // `--name-status`, `--check`, and `-s` (NO_OUTPUT) together. `--quiet` pre-sets
    // NO_OUTPUT, but the stat/patch output formats clear it again, so `--quiet`
    // counts toward this conflict only when none of them are present (matching
    // `git log --name-only --stat --quiet`, which git accepts).
    // `-s`/`--no-patch` and `-q`/`--quiet` both *assign* `DIFF_FORMAT_NO_OUTPUT`,
    // and only the `OPT_BITOP` formats clear it again — `-p`, `--numstat`,
    // `--shortstat`, `--summary`, `--patch-with-*` and `--stat`. `--raw`,
    // `--name-only`, `--name-status` and `--check` are plain `OPT_BIT`s, so they
    // leave the bit standing and land in this count beside it. That is why
    // `-s --check` and `-s --name-only` are the fatal while `--check -s` and
    // `--name-only --stat --quiet` are fine.
    let no_output_bit =
        (quiet || saw_no_patch) && !patch && !stat && !numstat && !shortstat && !summary;
    // The `-z` formats are the one shape the whole-record `--line-prefix` pass
    // cannot reproduce: git prefixes each NUL-terminated *record*, not each NUL, so
    // a `--numstat -z` rename (`<counts>\0<from>\0<to>\0`) carries one prefix where
    // splitting on NUL would write three. Refused rather than approximated.
    if !line_prefix.is_empty() && z {
        bail!("unsupported option --line-prefix with -z");
    }
    // `builtin_diff()` hands a pair's two names their prefixes the other way
    // round under `-R`, so the pre-image is written `b/` and the post-image `a/`.
    if patch_opts.reverse {
        std::mem::swap(&mut patch_opts.src_prefix, &mut patch_opts.dst_prefix);
    }
    // The two-way patch takes the prefix from the shared painter, which places it
    // inside a word diff only where `fn_out_diff_words_write_helper()` does. Under
    // `--graph` the prefix is `graph_padding_line()` as well, drawn per line by
    // [`render_graph`] over the finished record, so the painter is left out there.
    if !graph {
        patch_opts.line_prefix = line_prefix.clone();
    }
    if name_only as u8 + name_status as u8 + no_output_bit as u8 + check as u8 > 1 {
        eprintln!(
            "fatal: options '--name-only', '--name-status', '--check', and '-s' cannot be used together"
        );
        return Ok(ExitCode::from(128));
    }

    // Collect the starting tips in git's order: the named revision (or HEAD),
    // then every ref sorted by full name, then HEAD again for `--all`.
    let mut tips: Vec<ObjectId> = Vec::new();
    // Parallel to `tips` and populated only under `--source`: the name each tip was
    // reached from (a rev argument, a full refname for `--all`, or `HEAD`). A commit
    // inherits the source of the tip that first reaches it during the walk.
    let mut tip_sources: Vec<String> = Vec::new();
    // Parallel to `tips`: the argument or refname each was named by, which is what
    // `check_single_commit`'s "More than one commit to dig from" reports under `-L`.
    let mut tip_names: Vec<String> = Vec::new();
    // Parallel to `tips`: whether each was pended with `SYMMETRIC_LEFT`.
    let mut tip_left: Vec<bool> = Vec::new();
    // Split each revision arg into positive tips and negative (excluded) tips to
    // support git's range forms: `A..B` (= `^A B`), `A...B` (symmetric difference —
    // exclude the merge-base), and a leading `^A`. An empty endpoint means `HEAD`
    // (`A..`, `..B`). Anything without `..`/`^` is a single positive tip, as before.
    // Each positive spec carries the index of the revision argument it came from, so
    // the ref-naming pseudo-options can be slotted back in at the position they were
    // written at: `setup_revisions()` appends to one `pending` list as it reads the
    // command line, and a tie in commit date is broken by that order.
    // The fourth field is git's `SYMMETRIC_LEFT`: the left endpoint of an `A...B` carries it,
    // every other pended tip does not. It is what `--left-right` prints and what
    // `cherry_pick_list()` splits the difference on.
    let mut pos_specs: Vec<(usize, String, String, bool)> = Vec::new();
    let mut neg_ids: Vec<ObjectId> = Vec::new();
    // Commits whose parent list the command line has already caused to be read.
    // Only `--no-walk` cares (see [`no_walk_uninteresting`]); it is collected
    // here because that is where the revision arguments are navigated.
    let mut parsed: HashSet<ObjectId> = HashSet::new();
    // Resolve one endpoint onto the excluded side, reporting git's fatal if it is
    // not a revision. Ranges and `^`-prefixed arguments both land here. `token` is
    // the argument as written, which is what `setup_revisions()` names in the
    // message even when only one endpoint of a range failed.
    // git's `revs->rev_input_given`, for the arguments that resolve and then
    // leave nothing behind: a pending tree or blob is dropped by
    // `handle_commit()` but the flag was already set, so `revs->def` stays out.
    let mut rev_input_given = false;
    // `REVARG_COMMITTISH`, which `cmd_log()` and `cmd_whatchanged()` set and
    // `cmd_log_reflog()`'s zeroed `setup_revision_opt` does not (builtin/log.c:546,
    // :844, :799-800). `cmd_show()` leaves `revarg_opt` zero too (:691-693).
    let committish = flavor != Flavor::Reflog && flavor != Flavor::Show;
    let mut resolve_neg = |spec: &str, token: &str, gated: bool, neg_ids: &mut Vec<ObjectId>| -> Option<ExitCode> {
        // `get_oid_basic()`'s `@{-…}` gates (see [`crate::objname::nth_prior_refused`]).
        let resolved = if crate::objname::nth_prior_refused(&repo, spec) {
            None
        } else {
            resolve_rev(&repo, crate::objname::canonical_spec(&repo, spec).as_ref()).ok()
        };
        match resolved {
            Some(id) => {
                // `get_reference()`'s `die(_("bad object %s"), name)`
                // (revision.c:389-400): the excluded side is pended through the
                // same function, so a name that resolved onto an absent object
                // ends the command here too.
                if repo.find_object(id).is_err() {
                    eprintln!("fatal: bad object {spec}");
                    return Some(ExitCode::from(128));
                }
                // `handle_commit()` drops an UNINTERESTING tree or blob rather
                // than excluding anything by it, so `<tree>..HEAD` walks the
                // whole history instead of failing.
                neg_ids.extend(crate::objname::walk_pending(&repo, id));
                None
            }
            None => {
                // `setup_revisions()`'s `if (seen_dashdash || *arg == '^') die(_("bad
                // revision '%s'"), arg);` (revision.c:3035-3036): once a `--` has
                // been seen anywhere on the line the operand can no longer be a
                // pathspec, so the three-line `ambiguous argument` advice is not
                // printed.
                eprint!("{}", crate::objname::revision_arg_report(&repo, token, committish, gated, false));
                eprint!("{}", bad_revision_message_in_gated(&repo, token, gated));
                Some(ExitCode::from(128))
            }
        }
    };
    // The object table `setup_revisions()` reads the operands through, and what it
    // settles itself: see [`super::revarg::Answer`].
    let mut operands = super::revarg::Operands::new(&repo);
    operands.ignore_missing = ignore_missing;
    let mut pended: HashMap<usize, Vec<super::revarg::Pend>> = HashMap::new();
    // How many excluded commits stood ahead of each argument.
    let mut excluded_before: Vec<usize> = Vec::with_capacity(revs.len() + 1);
    for (at, (spec, negated)) in revs.iter().zip(rev_negated.iter().copied()).enumerate() {
        // The lines `--stdin` supplied are exempt from the ambiguity half, which
        // is what `read_revisions_from_stdin()` clears the switch for.
        warn_operand(&repo, spec, !rev_from_stdin[at]);
        // `REVARG_CANNOT_BE_FILENAME`: a `--stdin` line is never a pathspec, so it
        // takes the diagnostics `seen_dashdash` gates.
        let gated = seen_dashdash || rev_from_stdin[at];
        excluded_before.push(neg_ids.len());
        // `handle_revision_arg_1()`'s guard ahead of `handle_dotdot()`: a bare
        // `..` is the pathspec for the parent directory, not `HEAD..HEAD`. It
        // falls through to the plain branch, fails to resolve, and is taken as a
        // path — which the pathspec layer then rejects for leaving the
        // repository. See [`crate::objname::is_parent_directory_pathspec`].
        if crate::objname::is_parent_directory_pathspec(spec, gated) {
            pos_specs.push((at, spec.to_string(), spec.to_string(), false));
            continue;
        }
        match operands.revision_arg(spec, super::revarg::Flags { not: negated, cant_be_filename: gated, committish }) {
            Err(died) => return Ok(died.exit()),
            Ok(super::revarg::Answer::Unresolved) if gated || !spec_is_path(&repo, spec) => {
                eprint!("{}", crate::objname::revision_arg_report(&repo, spec, committish, gated, false));
                eprint!("{}", bad_revision_message_in_gated(&repo, spec, gated));
                return Ok(ExitCode::from(128));
            }
            Ok(super::revarg::Answer::Pended(pends)) => {
                parsed.extend(operands.parsed_commits());
                neg_ids.extend(pends.iter().filter(|p| p.uninteresting).filter_map(|p| p.commit));
                rev_input_given = true;
                pended.insert(at, pends);
                continue;
            }
            Ok(_) => {}
        }
        if let Some((a, b)) = spec.split_once("...") {
            let a = if a.is_empty() { "HEAD" } else { a };
            let b = if b.is_empty() { "HEAD" } else { b };
            parsed.extend(navigation_path(&repo, a));
            parsed.extend(navigation_path(&repo, b));
            pos_specs.push((at, a.to_string(), a.to_string(), true));
            pos_specs.push((at, b.to_string(), b.to_string(), false));
            // `A...B` hides what both endpoints can reach: *every* merge base, not just one.
            // `get_merge_bases()` returns the whole set and `handle_dotdot_1()` pends each of
            // them `UNINTERESTING`, which is what keeps a criss-cross history's second base — and
            // its ancestry — out of the symmetric difference.
            let endpoint = |name: &str| resolve_rev(&repo, crate::objname::canonical_spec(&repo, name).as_ref());
            if let (Ok(ia), Ok(ib)) = (endpoint(a), endpoint(b)) {
                let bases = repo.merge_bases_many(ia, &[ib]);
                // `repo_get_merge_bases()` failing makes `handle_dotdot_1()` return -1
                // (revision.c:2105-2108): `paint_down_to_common()` has printed the
                // parse's own line and `could not parse commit %s`
                // (commit-reach.c:252-266), and the operand is then diagnosed as one
                // that names no revision.
                if let Err(gix::repository::merge_bases_many::Error::MergeBase(
                    gix::revision::plumbing::merge_base::Simple::UnparsableCommit(id),
                )) = &bases
                {
                    report_parse_failure(&repo, *id);
                    eprintln!("error: could not parse commit {id}");
                    eprint!("{}", crate::objname::revision_arg_report(&repo, spec, committish, gated, false));
                    eprint!("{}", bad_revision_message_in_gated(&repo, spec, gated));
                    return Ok(ExitCode::from(128));
                }
                if let Ok(bases) = bases {
                    // `get_merge_bases()` parses what its paint reaches, and those are the
                    // parent lists `mark_parents_uninteresting()` can follow afterwards.
                    let painted = merge_base_parsed(&repo, ia, &[ib]);
                    for base in bases {
                        let base = base.detach();
                        neg_ids.push(base);
                        // With a commit-graph the paint is not modelled; the base's whole
                        // ancestry stands in for what it parsed.
                        if painted.is_none() {
                            parsed.extend(ancestor_closure(&repo, &[base])?);
                        }
                    }
                    parsed.extend(painted.into_iter().flatten());
                }
            }
        } else if let Some((a, b)) = spec.split_once("..") {
            let a = if a.is_empty() { "HEAD" } else { a };
            let b = if b.is_empty() { "HEAD" } else { b };
            parsed.extend(navigation_path(&repo, a));
            parsed.extend(navigation_path(&repo, b));
            // `A..B` is `^A B`; under `--not` each endpoint takes the other side.
            let (kept, excluded) = if negated { (a, b) } else { (b, a) };
            if let Some(code) = resolve_neg(excluded, spec, gated, &mut neg_ids) {
                return Ok(code);
            }
            pos_specs.push((at, kept.to_string(), kept.to_string(), false));
        } else {
            // `handle_revision_arg_1()`'s parent-mark block (revision.c:2178-2207),
            // decoded once for every verb by [`crate::objname::parents_only`]:
            // `<rev>^@` pends the parents alone and claims the operand, while
            // `<rev>^!` and `<rev>^-<n>` pend the selected parents with
            // `flags ^ (UNINTERESTING | BOTTOM)` and then put the truncated name
            // back in `arg`, so the commit itself is pended after them.
            //
            // The mark is found with `strstr`'s first-match rule rather than by
            // stripping a suffix, which is why `main^!^!` carries no mark at all
            // and fails as an ordinary revision.
            let mut spec: &str = spec.as_str();
            match crate::objname::parents_only(spec) {
                crate::objname::ParentsOnly::Absent => {}
                // `strtol_i()` refused the `<n>`, so `add_parents_only()` is never
                // reached: `ret = -1` and the operand is diagnosed as written.
                crate::objname::ParentsOnly::BadParent => {
                    eprint!("{}", crate::objname::revision_arg_report(&repo, spec, committish, gated, false));
                    eprint!("{}", bad_revision_message_in_gated(&repo, spec, gated));
                    return Ok(ExitCode::from(128));
                }
                crate::objname::ParentsOnly::Mark { base, nth, replaces } => {
                    // `^@` keeps `flags`; `^!` and `^-<n>` pass
                    // `flags ^ (UNINTERESTING | BOTTOM)`.
                    let sense = if replaces { negated } else { !negated };
                    let mut queued: Vec<(String, ObjectId, bool)> = Vec::new();
                    let mut queue = |name: &str, id: ObjectId, not: bool| {
                        queued.push((name.to_string(), id, not));
                    };
                    let answer =
                        crate::objname::add_parents_only(&repo, base, sense, nth, &mut queue);
                    match answer {
                        // `get_reference()`'s `die(_("bad object %s"), name)`,
                        // naming the base with its leading `^` already stripped.
                        crate::objname::Parents::BadObject => {
                            let name = crate::objname::uninteresting_mark(base).0;
                            eprintln!("fatal: bad object {name}");
                            return Ok(ExitCode::from(128));
                        }
                        // `return 0` leaves `arg` alone, and an operand that still
                        // carries a mark cannot resolve — `get_oid_1()` has no case
                        // for `^@`, `^!` or `^-<n>` — so this is the bad-revision
                        // fatal rather than a fall-through.
                        crate::objname::Parents::None => {
                            eprint!("{}", crate::objname::revision_arg_report(&repo, spec, committish, gated, false));
                            eprint!(
                                "{}",
                                bad_revision_message_in_gated(&repo, spec, gated)
                            );
                            return Ok(ExitCode::from(128));
                        }
                        crate::objname::Parents::Queued => {
                            // `handle_revision_arg()` returned 0, parents or none.
                            rev_input_given = true;
                            parsed.extend(navigation_path(&repo, base));
                            for (name, id, not) in queued {
                                if not {
                                    neg_ids.push(id);
                                } else {
                                    pos_specs.push((at, id.to_string(), name, false));
                                }
                            }
                            // `if (add_parents_only(…)) { ret = 0; goto out; }` —
                            // `^@` claimed the operand and never pends the commit.
                            if replaces {
                                continue;
                            }
                            // `arg = arg_minus_excl;` / `arg = arg_minus_dash;`.
                            // The base may still carry its own leading `^`, which
                            // the exclusion step below strips a *second* time.
                            spec = base;
                        }
                    }
                }
            }
            // A plain revision is a tip and `^rev` excludes one; `--not` reverses
            // both readings, which is all `handle_revision_arg()` does with its
            // `UNINTERESTING` flip.
            let bare = spec.strip_prefix('^').unwrap_or(spec);
            parsed.extend(navigation_path(&repo, bare));
            if spec.starts_with('^') != negated {
                if let Some(code) = resolve_neg(bare, spec, gated, &mut neg_ids) {
                    return Ok(code);
                }
                // `handle_revision_arg_1()` runs `verify_non_filename()` between
                // the name resolving and `get_reference()` (revision.c:2156-2157),
                // on the operand with its leading `^` already stripped — so
                // `git log ^dual` and `git log --not dual` are as ambiguous as
                // `git log dual` when a file named `dual` is sitting there.
                if let Some(code) = non_filename_fatal(&repo, bare, gated) {
                    return Ok(code);
                }
                // `revs->rev_input_given` is set by `handle_revision_arg()` as
                // soon as the operand resolves, whichever side it lands on. An
                // excluded *tree* leaves nothing behind — `handle_commit()` drops
                // it — but the flag stands, so `git log ^main^{tree}` walks
                // nothing rather than falling back to `revs->def`.
                rev_input_given = true;
            } else {
                pos_specs.push((at, bare.to_string(), bare.to_string(), false));
            }
        }
    }
    // `add_pending_object_with_path()` clears `revs->no_walk` for each UNINTERESTING
    // object it pends (revision.c:303-304): what the scan could not tell from the
    // argument alone, for those after the last `--no-walk`.
    excluded_before.push(neg_ids.len());
    if excluded_before.last() > excluded_before.get(no_walk_from) {
        no_walk = None;
    }
    // Whether the `nth` pending object of kind `kind` (the slots of
    // `reflog_walk_from`) was read after `-g`. Arguments are appended in the order
    // they were read, so the count at `-g` is the dividing line.
    let after_reflog_walk = |kind: usize, nth: usize| reflog_walk_from.is_some_and(|g| nth >= g[kind]);
    // The `tip_names` indices pended before `-g`: ordinary commits that no reflog
    // is walked for.
    let mut tips_before_reflog_walk: HashSet<usize> = HashSet::new();
    // git resolves each positional token as a revision; the first that is *not* a
    // revision but names an existing path switches to pathspec mode — that token and
    // every one after it become pathspecs, exactly as if a `--` had preceded them
    // (so `git log .` == `git log -- .`). A token that is neither a revision nor a
    // path is the "ambiguous argument" fatal.
    // Every ref, sorted by full name: git walks `refs/` in that order, which decides
    // the tie-break between tips that share a commit date. Materialised once, and only
    // when a ref-naming option asked for it — the iterator holds the packed-refs
    // buffer, which would block the per-ref object lookups.
    // A loose ref whose file will not parse is yielded too, with a null id (`REF_ISBROKEN`);
    // `handle_one_ref()` then dies `bad object <name>` when a pseudo-option selects it.
    let mut broken_refs: HashSet<String> = HashSet::new();
    let ref_names: Vec<String> = if !ref_selections.is_empty() {
        let mut names: Vec<Vec<u8>> = Vec::new();
        for r in repo.references()?.all()? {
            match crate::fatal::ref_walk_entry(r)? {
                crate::fatal::RefWalkEntry::Ref(r) => names.push(r.name().as_bstr().to_vec()),
                crate::fatal::RefWalkEntry::Broken(name) => {
                    broken_refs.insert(name.clone());
                    names.push(name.into_bytes());
                }
                crate::fatal::RefWalkEntry::Omitted => {}
            }
        }
        names.sort();
        names.iter().filter_map(|n| n.to_str().ok().map(str::to_owned)).collect()
    } else {
        Vec::new()
    };
    // `add_reflogs_to_pending()`'s ids, read once and replayed at each `--reflog`.
    // git re-walks `$GIT_DIR/logs` per occurrence, which only shows in the
    // pruned-commit warning a second `--reflog` would repeat; the ids themselves
    // are the same list either way.
    let reflog_tips: Vec<ObjectId> = if reflog_selections.is_empty() {
        Vec::new()
    } else {
        super::shortlog::reflog_pending(&repo)?
    };
    // `odb_for_each_alternate_ref()` runs a command *in the lender* and reads ids
    // off its stdout, so it is only paid for when `--alternate-refs` was given.
    //
    // The lender reports `%(objectname)`, so an annotated tag arrives as the tag:
    // `prepare_revision_walk()`'s `handle_commit()` peels it to its commit and
    // drops a tag of a tree or blob, and a tree or blob tip, without a word
    // (revision.c:382-475), which the walk below cannot do for a non-commit tip.
    let alternate_tips: Vec<ObjectId> = if alternate_selections.is_empty() {
        Vec::new()
    } else {
        crate::alternate_refs::tips(&repo)
            .into_iter()
            .map(|id| peel_to_commit(&repo, id))
            .filter(|id| {
                repo.find_header(*id).is_ok_and(|h| h.kind() == gix::object::Kind::Commit)
            })
            .collect()
    };
    // `--bisect`: the ids under `refs/bisect/`, each with the flag it is pended
    // under — `<term_good>*` takes `*flags ^ (UNINTERESTING | BOTTOM)`, so it
    // excludes rather than seeds.
    let bisect_tips: Vec<(ObjectId, bool)> = if bisect_selections.is_empty() {
        Vec::new()
    } else {
        super::rev_list::bisect_ref_tips(&repo)?
    };
    // Append the tips of the ref-selecting pseudo-options that stood at argument
    // index `at`. Each yields its refs in refname order — the ref iterator's own
    // order, which is what breaks a commit-date tie between two of them.
    // `get_reference()`'s `die()` cannot unwind out of the closure below, so the offending name is
    // carried out and reported by the caller.
    //
    // Under `-g`, `add_pending_object_with_path()` hands each commit a ref-set option
    // pends to `add_reflog_for_walk()` (revision.c:305-318), which refuses an
    // UNINTERESTING one — `-g --not --all` — by the name `handle_one_ref()` gave it:
    // `die("cannot walk reflogs for %s", name)` (reflog-walk.c:165-166).
    let refuse_reflog_walk = |after: bool, negated: bool, name: &str| {
        (after && negated).then(|| format!("cannot walk reflogs for {name}"))
    };
    let mut push_ref_tips = |at: usize,
                             tips: &mut Vec<ObjectId>,
                             tip_left: &mut Vec<bool>,
                             tip_names: &mut Vec<String>,
                             tip_sources: &mut Vec<String>,
                             neg_ids: &mut Vec<ObjectId>,
                             before_walk: &mut HashSet<usize>,
                             fatal: &mut Option<String>| {
        for (nth, sel) in ref_selections.iter().enumerate().filter(|(_, s)| s.at == at) {
            let after = after_reflog_walk(1, nth);
            // `handle_one_ref()` names each pending object by the name the
            // iterator handed it: trimmed for `--branches`/`--tags`/`--remotes`,
            // the full refname for `--all`/`--glob`. That is what `--source`
            // prints.
            let mut pend = |oid: ObjectId,
                            name: &str,
                            tips: &mut Vec<ObjectId>,
                            tip_left: &mut Vec<bool>,
                            tip_names: &mut Vec<String>,
                            tip_sources: &mut Vec<String>,
                            neg_ids: &mut Vec<ObjectId>,
                            before_walk: &mut HashSet<usize>| {
                if sel.negated {
                    neg_ids.push(oid);
                    return;
                }
                if !after {
                    before_walk.insert(tip_names.len());
                }
                tips.push(oid);
                // A ref-selecting pseudo-option never pends `SYMMETRIC_LEFT`.
                tip_left.push(false);
                tip_names.push(name.to_string());
                tip_sources.push(name.to_string());
            };
            for full in &ref_names {
                let Some(name) = sel.selects(full) else {
                    continue;
                };
                if broken_refs.contains(full) {
                    *fatal = Some(format!("bad object {name}"));
                    return;
                }
                let Ok(reference) = repo.find_reference(full.as_str()) else {
                    continue;
                };
                // A *direct* ref whose object is absent cannot be peeled, and that is the `bad
                // object` case below rather than a ref to skip; a dangling *symbolic* ref is
                // dropped by `do_for_each_ref()` before `handle_one_ref()` ever sees it.
                let recorded = reference.target().try_id().map(ToOwned::to_owned);
                match recorded.map(|id| operands.one_ref(name, id, sel.negated)) {
                    Some(Err(died)) => {
                        *fatal = Some(died.0);
                        return;
                    }
                    Some(Ok(super::revarg::Answer::Pended(pends))) => {
                        for pend_ in &pends {
                            let Some(commit) = pend_.commit else { continue };
                            if let Some(msg) = refuse_reflog_walk(after, sel.negated, name) {
                                *fatal = Some(msg);
                                return;
                            }
                            pend(commit, name, tips, tip_left, tip_names, tip_sources, neg_ids, before_walk);
                        }
                        continue;
                    }
                    _ => {}
                }
                let oid = match reference.into_fully_peeled_id() {
                    Ok(id) => id.detach(),
                    Err(_) => match recorded {
                        Some(id) => id,
                        None => continue,
                    },
                };
                // `handle_one_ref()` pends through `get_reference()`, whose `die(_("bad object
                // %s"), name)` fires when the object is not in the repository — with the *name the
                // iterator handed it*, so `--all` reports `refs/heads/dangling` and `--branches`
                // reports `dangling`. Skipping such a ref instead logged the healthy history and
                // reported success, hiding a corrupt repository.
                let Ok(object) = repo.find_object(oid) else {
                    *fatal = Some(format!("bad object {name}"));
                    return;
                };
                // A tag pointing at a tree or blob is not a history tip.
                if object.kind != gix::objs::Kind::Commit {
                    continue;
                }
                if let Some(msg) = refuse_reflog_walk(after, sel.negated, name) {
                    *fatal = Some(msg);
                    return;
                }
                pend(oid, name, tips, tip_left, tip_names, tip_sources, neg_ids, before_walk);
            }
            // `handle_refs(refs, revs, flags, refs_head_ref)`: `--all` pends
            // `HEAD` too, after the ref list and under that literal name — which
            // is why a `refs/…` exclusion pattern never removes it.
            if sel.head && !sel.excluded("HEAD") {
                if let Some(id) = repo.head().ok().and_then(|mut h| h.try_peel_to_id().ok().flatten())
                {
                    if let Some(msg) = refuse_reflog_walk(after, sel.negated, "HEAD") {
                        *fatal = Some(msg);
                        return;
                    }
                    pend(id.detach(), "HEAD", tips, tip_left, tip_names, tip_sources, neg_ids, before_walk);
                }
            }
        }
        // `handle_one_reflog_commit()` pends each id under the empty name
        // (`add_pending_object(cb->all_revs, o, "")`), so `--source` reports
        // nothing for a commit reached this way — unlike `--all`, which names the
        // ref.
        for (nth, negated) in reflog_selections.iter().enumerate().filter(|(_, (i, _))| *i == at).map(|(k, (_, n))| (k, *n)) {
            for oid in &reflog_tips {
                if negated {
                    neg_ids.push(*oid);
                    continue;
                }
                if !after_reflog_walk(2, nth) {
                    before_walk.insert(tip_names.len());
                }
                tips.push(*oid);
                tip_names.push(String::new());
                tip_sources.push(String::new());
            }
        }
        // `add_one_alternate_ref()` pends each id under the literal name
        // ".alternate" (revision.c:1873-1883), which is what `--source` prints.
        for (nth, negated) in alternate_selections.iter().enumerate().filter(|(_, (i, _))| *i == at).map(|(k, (_, n))| (k, *n)) {
            for oid in &alternate_tips {
                if negated {
                    neg_ids.push(*oid);
                    continue;
                }
                if !after_reflog_walk(3, nth) {
                    before_walk.insert(tip_names.len());
                }
                tips.push(*oid);
                tip_names.push(".alternate".to_string());
                tip_sources.push(".alternate".to_string());
            }
        }
        for (nth, negated) in bisect_selections.iter().enumerate().filter(|(_, (i, _))| *i == at).map(|(k, (_, n))| (k, *n)) {
            for (oid, uninteresting) in &bisect_tips {
                if *uninteresting != negated {
                    neg_ids.push(*oid);
                    continue;
                }
                if !after_reflog_walk(4, nth) {
                    before_walk.insert(tip_names.len());
                }
                tips.push(*oid);
                tip_names.push(String::new());
                tip_sources.push(String::new());
            }
        }
    };

    // git resolves each positional token as a revision; the first that is *not* a
    // revision but names an existing path switches to pathspec mode — that token and
    // every one after it become pathspecs, exactly as if a `--` had preceded them
    // (so `git log .` == `git log -- .`). A token that is neither a revision nor a
    // path is the "ambiguous argument" fatal.
    let mut in_paths = false;
    let mut reflog_refusal_done = false;
    let mut specs = pos_specs.iter().peekable();
    for at in 0..=revs.len() {
        // `REVARG_CANNOT_BE_FILENAME` for a `--stdin` line (see the scan above).
        let gated = seen_dashdash || rev_from_stdin.get(at).copied().unwrap_or(false);
        // One `verify_non_filename()` per operand, not per endpoint: a range is
        // split into two specs here and git checks the token once.
        let mut token_checked = false;
        // One `handle_revision_arg_1()` per operand too, so its ambiguity reports
        // are given once however many of the token's endpoints failed.
        let mut token_reported = false;
        let mut fatal_msg: Option<String> = None;
        push_ref_tips(
            at,
            &mut tips,
            &mut tip_left,
            &mut tip_names,
            &mut tip_sources,
            &mut neg_ids,
            &mut tips_before_reflog_walk,
            &mut fatal_msg,
        );
        if let Some(msg) = fatal_msg.take() {
            eprintln!("fatal: {msg}");
            return Ok(ExitCode::from(128));
        }
        if let Some((_, line)) = deferred_opt_error.as_ref().filter(|(pos, _)| *pos <= at) {
            eprintln!("{line}");
            return Ok(ExitCode::from(129));
        }
        // `handle_dotdot()` is the first thing `handle_revision_arg_1()` tries, so a
        // range whose endpoints resolve as names but not as usable objects dies here
        // — before this token is read as a tip and long before the walk finds out.
        // Checked per argument, in argument order, which is the order git dies in.
        if !in_paths && !pended.contains_key(&at) {
            if let Some(msg) = revs.get(at).and_then(|t| crate::objname::dotdot_fatal(&repo, t)) {
                eprint!("{msg}");
                return Ok(ExitCode::from(128));
            }
        }
        // `add_reflog_for_walk()`: `if (commit->object.flags & UNINTERESTING)
        // die("cannot walk reflogs for %s", name)` (reflog-walk.c:165-166), raised
        // the moment the argument is pended — after whatever ref-set option stood
        // before it, and only for one read after `-g`.
        if at < revs.len() && after_reflog_walk(0, at) && !reflog_refusal_done {
            if crate::objname::is_parent_directory_pathspec(&revs[at], seen_dashdash) {
                // A bare `..` ends the revisions: see [`reflog_excluded_tip`].
                reflog_refusal_done = true;
            } else if let Some(name) = reflog_excluded_tip(
                &repo,
                &revs[at..=at],
                &rev_negated[at..=at],
                seen_dashdash,
            ) {
                eprintln!("fatal: cannot walk reflogs for {name}");
                return Ok(ExitCode::from(128));
            }
        }
        // `append_prune_data(&prune_data, argv + i)` prunes with the *arguments*,
        // not with the endpoints a range split produced — so a token that failed
        // as a revision becomes the pathspec it was written as. `../..` splits
        // into `HEAD` and `/..`, and it is `../..` that git names when the
        // pathspec layer rejects it.
        let mut prune = |pathspecs: &mut Vec<String>, fallback: &String| {
            let token = revs.get(at).unwrap_or(fallback);
            if pathspecs.last() != Some(token) {
                pathspecs.push(token.clone());
            }
        };
        for pend in pended.remove(&at).into_iter().flatten().filter(|p| !p.uninteresting) {
            let Some(commit) = pend.commit else { continue };
            if !after_reflog_walk(0, at) {
                tips_before_reflog_walk.insert(tip_names.len());
            }
            tips.push(commit);
            tip_left.push(pend.left);
            tip_names.push(pend.name.clone());
            tip_sources.push(pend.name);
        }
        while let Some((_, spec, name, sym_left)) = specs.next_if(|(i, _, _, _)| *i == at) {
            if in_paths {
                prune(&mut pathspecs, spec);
                continue;
            }
            // `get_oid_with_context()` rewrites a `./`/`../` path arm against the
            // prefix and folds the `@{u}` family before anything is looked up;
            // gitoxide's parser does neither, so `git log main:./f` and
            // `git log main@{u}` under `branch.<n>.remote = .` were refused here.
            // `get_oid_basic()` resolves `<ref>@{<n>}` / `<ref>@{<date>}` itself —
            // `repo_dwim_log()` and then `read_ref_at()` (`object-name.c:742-789`)
            // — and gitoxide's revspec grammar does not agree with it. gitoxide
            // hands back the selected entry's raw *new* id, where `read_ref_at()`
            // answers with the ref's current value whenever the entry one newer is
            // a creation; after a `git branch -m` round trip that raw id is the
            // null id, so `git log HEAD@{1}` walked nothing at all.
            // The test is on the *reduced* name: `HEAD@{<n>}~1` reaches
            // `get_oid_basic()` as `HEAD@{<n>}` and walks from what came back.
            // See [`crate::objname::reflog_spec_oid`].
            let resolved = if crate::objname::nth_prior_refused(&repo, spec) {
                Err(())
            } else if crate::objname::resolves_through_reflog(spec) {
                crate::objname::reflog_spec_oid(&repo, spec).ok_or(())
            } else {
                // A hex prefix in it is `get_short_oid()`'s to decide under the hint
                // its frame carries, not gitoxide's (see [`crate::objname::hinted_spec`]).
                let want = if committish { Some("committish") } else { crate::objname::disambiguate_filter(&repo) };
                crate::objname::hinted_spec(&repo, spec, want)
                    .ok_or(())
                    .and_then(|spec| {
                        repo.rev_parse_single(crate::objname::canonical_spec(&repo, &spec).as_ref())
                            .map(|id| id.detach())
                            .map_err(drop)
                    })
                    // `GET_OID_COMMITTISH`, which `cmd_log_init()` asks for and
                    // gitoxide's parser has no equivalent of — see
                    // [`committish_short_oid`].
                    .or_else(|_| committish_short_oid(&repo, spec).ok_or(()))
                    .map_err(|_| ())
            };
            // A prefix that names more than one object and that the
            // `GET_OID_COMMITTISH` hint leaves ambiguous is reported by
            // `get_short_oid()` itself, ahead of whatever `setup_revisions()` then
            // makes of the operand (object-name.c:507-543), for each resolution
            // `handle_revision_arg_1()` makes of the token as written.
            if resolved.is_err() && !token_reported {
                token_reported = true;
                let token = revs.get(at).map(String::as_str).unwrap_or(spec.as_str());
                eprint!("{}", crate::objname::revision_arg_report(&repo, token, committish, gated, false));
            }
            match resolved {
                Ok(id) => {
                    // `prepare_revision_walk()`'s `handle_commit()` peels a tag
                    // and drops a tree or a blob without a word — the pending
                    // entry disappears, name and all, and the command still
                    // exits 0. `git log <tree>`, `git log <blob>` and
                    // `git log HEAD..<tag-of-a-tree>` all print nothing in stock
                    // 2.55.0 rather than failing.
                    //
                    // The argument still counts as revision input: git sets
                    // `revs->rev_input_given` in `handle_revision_arg()` as soon
                    // as `handle_revision_arg_1()` returns 0, which is long
                    // before the walk drops the entry. So `git log <tree>` walks
                    // nothing at all rather than falling back to `revs->def`.
                    // `verify_non_filename()` again (revision.c:2156-2157), for the
                    // side that pends rather than excludes. The name git hands it
                    // is the operand as written — `handle_dotdot_1()` puts the
                    // `..` back before its own call (revision.c:2024-2028) — so
                    // the check is on the whole token, once, and not on the
                    // endpoints a range was split into.
                    if !token_checked {
                        token_checked = true;
                        let token = revs.get(at).map(String::as_str).unwrap_or(spec.as_str());
                        if let Some(code) =
                            non_filename_fatal(&repo, non_filename_name(token), gated)
                        {
                            return Ok(code);
                        }
                    }
                    // `get_reference()` (revision.c:389-400) `parse_object()`s the
                    // id straight after and `die(_("bad object %s"), name)`s when
                    // the database does not have it, naming the operand rather
                    // than the id. A ref file written by hand can point anywhere,
                    // so this is reachable from a name that resolved perfectly.
                    if repo.find_object(id).is_err() {
                        // A range whose other endpoint names nothing never got to
                        // read this one (`handle_dotdot_1()`, revision.c:2075-2077).
                        match revs.get(at).filter(|token| crate::objname::split_range(token).is_some()) {
                            Some(token) => eprint!("{}", bad_revision_message_in_gated(&repo, token, gated)),
                            None => eprintln!("fatal: bad object {name}"),
                        }
                        return Ok(ExitCode::from(128));
                    }
                    rev_input_given = true;
                    let Some(commit) = crate::objname::walk_pending(&repo, id) else {
                        continue;
                    };
                    if !after_reflog_walk(0, at) {
                        tips_before_reflog_walk.insert(tip_names.len());
                    }
                    tips.push(commit);
                    tip_left.push(*sym_left);
                    tip_names.push(name.clone());
                    tip_sources.push(name.clone());
                }
                // ```c
                // if (get_oid_with_context(revs->repo, arg, get_sha1_flags, &oid, &oc)) {
                //         ret = revs->ignore_missing ? 0 : -1;
                //         goto out;
                // }
                // ```
                //
                // (revision.c:2223-2226.) A `0` here is `handle_revision_arg()`
                // *succeeding* with nothing pended, so it sets
                // `revs->rev_input_given` and `setup_revisions()` never reaches its
                // filename fallback — which is why this arm stands ahead of the one
                // below, and why `git log --ignore-missing <missing>` walks nothing
                // instead of defaulting to `HEAD`.
                Err(_) if ignore_missing => {
                    rev_input_given = true;
                }
                // `verify_filename()` runs on the failed operand as well as on the
                // tail, and `die_verify_filename()` has its own words for a token
                // that starts with `-`: `option '%s' must come before non-option
                // arguments` (setup.c:264-291). Only an operand that got this far
                // *looking* like an option can reach it, which after
                // `--end-of-options` is exactly what `--grep merge` is.
                Err(_)
                    if !gated
                        && !in_paths
                        && spec.starts_with('-')
                        && crate::setup::verify_filename(spec, true).is_some() =>
                {
                    let msg = crate::setup::verify_filename(spec, true).unwrap_or_default();
                    eprintln!("fatal: {msg}");
                    return Ok(ExitCode::from(128));
                }
                // `if (seen_dashdash || *arg == '^') die("bad revision '%s'", arg);`
                // (revision.c:3081-3082) stands ahead of the fallback: once a `--`
                // is on the line, an operand in front of it is a revision or an
                // error, never the start of the pathspec, even when a file of that
                // name exists.
                Err(_) if !gated && spec_is_path(&repo, spec) => {
                    // `setup_revisions()`'s filename fallback checks the whole
                    // tail before it prunes with any of it:
                    //
                    // ```c
                    // for (j = i; j < argc; j++)
                    //         verify_filename(revs->prefix, argv[j], j == i);
                    // strvec_pushv(&prune_data, argv + i);
                    // ```
                    //
                    // (revision.c:2907-2911). The operand that triggered the
                    // fallback is a path by definition -- that is what got the
                    // arm -- so only the ones after it can fail, and they fail
                    // with `no such path in the working tree` rather than
                    // `ambiguous argument`: `j == i` is what picks the wording,
                    // and it is false for every one of them. They are named
                    // ahead of anything the pathspec layer would say about the
                    // first, which is the difference between `git reflog show ..`
                    // ending at `'..' is outside repository` and `git reflog show
                    // .. nosuchfile` ending at `nosuchfile`.
                    // The tail is argv's, so the options `setup_revisions()` would
                    // have parsed after this operand are in it, in place, and
                    // `verify_filename()` refuses each of them as an option.
                    if !in_paths {
                        for k in at + 1..=revs.len() {
                            let opts = setup_opts.iter().filter(|(before, _)| *before == k);
                            for (_, opt) in opts {
                                if let Some(msg) = crate::setup::verify_filename(opt, false) {
                                    eprintln!("fatal: {msg}");
                                    return Ok(ExitCode::from(128));
                                }
                            }
                            let Some(tail) = revs.get(k) else { break };
                            if spec_is_path(&repo, tail) {
                                continue;
                            }
                            if let Some(msg) = crate::setup::verify_filename(tail, false) {
                                eprintln!("fatal: {msg}");
                                return Ok(ExitCode::from(128));
                            }
                        }
                    }
                    in_paths = true;
                    prune(&mut pathspecs, spec);
                }
                Err(_) => {
                    // `setup_revisions()` names the argument as written, so a range
                    // whose endpoint failed is reported whole.
                    let token = revs.get(at).map(String::as_str).unwrap_or(spec.as_str());
                    eprint!("{}", bad_revision_message_in_gated(&repo, token, gated));
                    return Ok(ExitCode::from(128));
                }
            }
        }
    }
    // git's `rev_input_given`: `setup_revisions()` falls back to `HEAD` only when the
    // command line named no revision at all. An argument that named one and excluded
    // it (`^rev`, `--not rev`) still counts, so `git log ^feature` walks nothing
    // rather than quietly walking `HEAD`. So does a namespace option that selected
    // nothing: `--remotes` in a repository with no remotes is still an input.
    // A token that turned out to be a pathspec is not — `git log .` walks `HEAD`.
    // `init_all_refs_cb()` sets `revs->rev_input_given = 1`, so a ref-walking
    // pseudo-option that selected nothing still counts as input and still keeps
    // `HEAD` out of the walk — `--bisect` in a repository with no bisect refs
    // prints nothing. `--alternate-refs` and `--reflog` are the exceptions: both
    // fill their callback data by hand rather than through `init_all_refs_cb()`,
    // so with no alternates (or no reflogs) the walk falls back to `HEAD`.
    // `if (revs->show_merge) prepare_show_merge(revs);` (revision.c:3123-3124),
    // once every argument is in and ahead of the `revs->def` fallback: `HEAD`
    // with `SYMMETRIC_LEFT`, the other head, their merge bases excluded, and the
    // conflicted paths — as root-relative literal paths — in place of the
    // pathspec that selected them.
    // `setup_opts_finish()` (revision.c:2744-2747), run once the arguments —
    // revisions included — have been read.
    if graph && break_bar.is_some() {
        eprintln!("fatal: options '--show-linear-break' and '--graph' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    if show_merge {
        let user: Vec<Vec<u8>> = pathspecs.iter().map(|p| p.as_bytes().to_vec()).collect();
        let merge = match prepare_show_merge(&repo, &user)? {
            Ok(merge) => merge,
            Err(message) => {
                eprintln!("fatal: {message}");
                return Ok(ExitCode::from(128));
            }
        };
        // Under `-g` each pended commit names a reflog, and an excluded one is
        // refused by its name — the hex `add_pending_commit_list()` gives a base.
        if walk_reflogs {
            if let Some(base) = merge.bases.first() {
                eprintln!("fatal: cannot walk reflogs for {base}");
                return Ok(ExitCode::from(128));
            }
        }
        for (id, name, left) in [(merge.head, "HEAD", true), (merge.other, merge.other_name, false)] {
            tips.push(id);
            tip_left.push(left);
            tip_names.push(name.to_string());
            tip_sources.push(name.to_string());
        }
        neg_ids.extend(merge.bases);
        pathspecs = merge
            .paths
            .iter()
            .map(|p| format!(":(top,literal){}", String::from_utf8_lossy(p)))
            .collect();
        rev_input_given = true;
    }
    let positive_from_args = rev_input_given
        || !tips.is_empty()
        || !neg_ids.is_empty()
        || !ref_selections.is_empty()
        || !bisect_selections.is_empty();
    if !positive_from_args && default_rev.as_deref().is_some_and(|def| def != "HEAD") {
        // `get_oid_with_context(revs->def)`, `diagnose_missing_default()` when it
        // fails, then `get_reference()` and `add_pending_object_with_mode()` under
        // the default's own name (revision.c:3125-3133).
        let def = default_rev.clone().expect("checked above");
        let id = match resolve_default(&repo, &def) {
            Ok(id) => id,
            Err(message) => {
                eprintln!("fatal: {message}");
                return Ok(ExitCode::from(128));
            }
        };
        if let Some(commit) = crate::objname::walk_pending(&repo, id) {
            tips.push(commit);
            tip_left.push(false);
            tip_names.push(def.clone());
            tip_sources.push(def);
        }
    } else if !positive_from_args {
        // `if (get_oid_with_context(revs->repo, revs->def, 0, &oid, &oc))
        //         diagnose_missing_default(revs->def);` (revision.c:3125-3130): the
        // default goes through `get_oid_basic()` like any operand, which is where
        // `core.warnAmbiguousRefs` is read and where a `refs/heads/HEAD` next to
        // `HEAD` is warned about — ahead of the unborn-branch fatal below.
        let resolved = crate::objname::resolve(&repo, "HEAD");
        // A `HEAD` that does not read at all is `diagnose_missing_default()`'s "broken".
        let head = match repo.head() {
            Ok(head) => head,
            Err(_) if resolved.is_none() => {
                let message = resolve_default(&repo, "HEAD").err().unwrap_or_default();
                eprintln!("fatal: {message}");
                return Ok(ExitCode::from(128));
            }
            Err(err) => return Err(err.into()),
        };
        if head.is_unborn() && !all {
            let branch = head
                .referent_name()
                .map(|n| n.shorten().to_str_lossy().into_owned())
                .unwrap_or_else(|| "master".to_owned());
            eprintln!("fatal: your current branch '{branch}' does not have any commits yet");
            return Ok(ExitCode::from(128));
        }
        // `object = get_reference(revs, revs->def, &oid, 0)` (revision.c:3169), whose
        // `parse_object()` dies with `bad object HEAD` (revision.c:369) when the id
        // `HEAD` resolved to is not in the object database.
        if resolved.is_some_and(|id| repo.find_object(id).is_err()) {
            eprintln!("fatal: bad object HEAD");
            return Ok(ExitCode::from(128));
        }
        if let Some(id) = repo.head()?.try_peel_to_id()? {
            tips.push(id.detach());
            tip_names.push("HEAD".to_string());
            tip_sources.push("HEAD".to_string());
        }
    }

    // The option combinations `setup_revisions()` refuses once it has finished
    // reading the command line, in its order. They come after the revisions are
    // resolved because git resolves them first, in the argument loop: an
    // unreadable revision and an unborn `HEAD` both report themselves before any
    // of these, and `--graph --reverse <bogus-rev>` names the revision.
    //
    // `revision.c` guards the ancestry decorations with
    // `revs->rewrite_parents && revs->children.name` rather than with `--parents`
    // itself: `--simplify-merges` and `--simplify-by-decoration` set
    // `rewrite_parents` where they are parsed and `setup_opts_finish()` sets it
    // for `--graph`, so each of those conflicts with `--children` exactly as
    // `--parents` does. The two decorations share one slot in the header and git
    // refuses to print both rather than pick an order.
    // `if (revs->reflog_info && revs->limited) die(...)` — a reflog walk hands its
    // entries out in reflog order, so anything that makes git build a *limited*
    // (topologically ordered) revision list first has nothing to hand it. The
    // limiting options are the three sort orders, `--graph`, `--children`,
    // `--simplify-merges`/`--simplify-by-decoration`, `--ancestry-path`,
    // `--left-only`/`--right-only`/`--cherry` and `--cherry-mark`/`--cherry-pick`
    // (each sets `revs->limited` where it is parsed, revision.c:2405-2517);
    // `--reverse` has its own message and comes next. Both are refused ahead of the `--parents`/`--children` check
    // below, which is where `setup_revisions()` puts them.
    if walk_reflogs {
        if order != Order::Default
            || graph
            || show_children
            || simplify_merges_opt
            || show_merge
            || simplify_by_decoration
            || ancestry_path
            || left_only
            || right_only
            || cherry_mark
            || cherry_pick
        {
            eprintln!("fatal: cannot combine --walk-reflogs with history-limiting options");
            return Ok(ExitCode::from(128));
        }
        if reverse {
            eprintln!("fatal: options '--reverse' and '--walk-reflogs' cannot be used together");
            return Ok(ExitCode::from(128));
        }
    }
    let rewrite_parents = show_parents || graph || simplify_merges_opt || simplify_by_decoration;
    if rewrite_parents && show_children {
        eprintln!("fatal: options '--parents' and '--children' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    // "Limitations on the graph functionality", which `setup_revisions()` reaches
    // only after the check above.
    if graph && reverse {
        eprintln!("fatal: options '--graph' and '--reverse' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    // `die_for_incompatible_opt2(!!revs->boundary, "--boundary",
    // !!revs->maximal_only, "--maximal-only")` (revision.c:3194-3195).
    if boundary && maximal_only {
        eprintln!("fatal: options '--boundary' and '--maximal-only' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    // What `--maximal-only` marks is each processed commit's parents *after*
    // `try_to_simplify_commit()` pruned them, which the path-limited walk below
    // hands back. A reflog walk simplifies entry by entry instead, so that
    // combination stays refused.
    let maximal_after_prune = maximal_only
        && (!pathspecs.is_empty() || simplify_by_decoration)
        && !follow
        && no_walk.is_none();
    if maximal_after_prune && walk_reflogs {
        bail!("--maximal-only with a pathspec and -g is not ported");
    }
    // `revision.c:3197`: the graph lays its columns out by following each commit's
    // parents into the walk, and `--no-walk` yields the named commits alone — so
    // there is no history for it to draw.
    if graph && no_walk.is_some() {
        eprintln!("fatal: options '--no-walk' and '--graph' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    // `if (revs->graph_max_lanes > 0 && !revs->graph) die(…)` (revision.c:3200-3201).
    if graph_max_lanes > 0 && !graph {
        eprintln!("fatal: the option '--graph-lane-limit' requires '--graph'");
        return Ok(ExitCode::from(128));
    }
    // revision.c:3241-3242.
    if graph_indent_set && !graph {
        eprintln!("fatal: the option '--[no-]graph-indent' requires '--graph'");
        return Ok(ExitCode::from(128));
    }
    // `if (argc > 1) die(_("unrecognized argument: %s"), argv[1]);`
    // (builtin/log.c:319-320), the first thing `cmd_log_init_finish()` does once
    // `setup_revisions()` returns. By then every revision has been resolved —
    // an unresolvable one was reported instead — and parsing the first commit
    // read `info/grafts` and printed its deprecation advice (commit.c:287-314).
    if let Some(a) = unrecognized {
        if !tips.is_empty() || !neg_ids.is_empty() {
            repo.commit_grafts();
        }
        eprintln!("fatal: unrecognized argument: {a}");
        return Ok(ExitCode::from(128));
    }

    // `prepare_revision_walk()` starts with `handle_commit()` over the pending list.
    if let Err(died) = operands.prepare() {
        return Ok(died.exit());
    }

    // Walk in git's default commit-date order, then re-sort if a topological
    // order was asked for. `--graph` implies `--topo-order` unless `--date-order`
    // was given explicitly.
    // An UNINTERESTING pending commit makes the walk limited unless a topological
    // order can use generation numbers (revision.c:431-436), and so do
    // `topo_order` without them and the options that set `revs->limited` where
    // they are parsed (revision.c:2441-2547, :3195-3196). A limited walk is
    // `limit_list()`, whose paint stops `SLOP` commits after the uninteresting side
    // falls behind the last interesting date ([`limit_list_paint`]). `-L`, `-g`
    // and `--no-walk` take their own paths.
    let topo = order != Order::Default || graph || line_level;
    let generation_numbers = repo.commit_graph().ok().is_some_and(|g| {
        g.num_commits() > 0 && g.commit_at(gix::commitgraph::Position(0)).generation() != 0
    });
    let limited = (!neg_ids.is_empty() && !(topo && generation_numbers))
        || (topo && !generation_numbers)
        || ancestry_path
        || cherry_mark
        || cherry_pick
        || left_only
        || right_only
        || show_children
        || simplify_merges_opt
        || simplify_by_decoration
        || show_merge;
    // `try_to_simplify_commit()`'s merge pruning (revision.c:1038-1054), which
    // `process_parents()` runs on every interesting commit, in `limit_list()` and in
    // the streaming walk alike: with a pathspec and `simplify_history` (no
    // `--full-history`), a merge TREESAME to a relevant parent keeps that parent
    // alone, so the parents after it are never read. `--follow` turns pruning off
    // (revision.c:3164-3165). Under `--show-pulls` the passes below still need the
    // parents a merge was not TREESAME to, to see `PULL_MERGE` (revision.c:1062-1067,
    // 1094-1095), so those merges keep their whole list here.
    let prunes = !pathspecs.is_empty()
        && !full_history
        && !show_pulls
        && !remove_empty
        && !(follow || (default_follow && pathspecs.len() == 1))
        && !line_level
        && !walk_reflogs
        && no_walk.is_none();
    let mut prune_specs = match prunes {
        true => Some(PathspecMatcher::new(&repo, &pathspecs)?),
        false => None,
    };
    let limit_paint = (limited && !neg_ids.is_empty() && no_walk.is_none() && !walk_reflogs && !line_level)
        .then(|| {
            let tips_left: Vec<(ObjectId, bool)> =
                tips.iter().copied().zip(tip_left.iter().copied()).collect();
            let mut treesame = prune_specs.as_mut().map(|specs| {
                let mut diff = super::rev_list::PathDiff { repo: &repo, specs, decorations: None, pathspec: true };
                move |commit: ObjectId, parent: ObjectId| -> Result<bool> {
                    use super::simplify::TreeDiff;
                    Ok(!diff.differs(commit, Some(parent))?)
                }
            });
            limit_list_paint_simplified(
                &repo,
                &LimitInput {
                    tips: &tips_left,
                    negatives: &neg_ids,
                    parsed: &parsed,
                    first_parent,
                    exclude_first_parent_only,
                    ages: &ages,
                },
                treesame.as_mut().map(|f| f as &mut dyn FnMut(ObjectId, ObjectId) -> Result<bool>),
            )
        });
    // Commits reachable from the negative tips are hidden from the walk (the `..`
    // range exclusion). Empty when no `A..B`/`^A` was given.
    let hidden = if neg_ids.is_empty() {
        HashSet::new()
    } else if let Some(paint) = &limit_paint {
        paint.uninteresting.clone()
    } else if exclude_first_parent_only {
        ancestor_closure_opt(&repo, &neg_ids, true)?
    } else if no_walk.is_some() {
        // Nothing paints UNINTERESTING under `--no-walk`; only what
        // `mark_parents_uninteresting()` already reached is excluded.
        no_walk_uninteresting(&repo, &neg_ids, &parsed)
    } else {
        ancestor_closure(&repo, &neg_ids)?
    };
    // The walk may stop early only when every commit it yields is guaranteed to
    // be shown: no pathspec, parent-count, date, grep or pickaxe filter can drop
    // one, no topological re-sort needs the whole set, and `--reverse` does not
    // need the tail. Anything else walks the full history as before.
    let unfiltered = pathspecs.is_empty()
        && !maximal_only
        && !line_level
        && !only_merges
        && !no_merges
        && min_parents.is_none()
        && max_parents.is_none()
        && !ages.any()
        && author_pats.is_empty()
        && reflog_pats.is_empty()
        && committer_pats.is_empty()
        && grep_pats.is_empty()
        && pickaxe_s.is_none()
        && pickaxe_g.is_none()
        && !reverse
        && !graph
        && order == Order::Default;
    // A suppressed `whatchanged` or `--diff-filter` record does not consume its `--max-count`, so the
    // walk cannot stop at `skip + max_count` commits there.
    let budget = (unfiltered
        && max_count.is_some()
        && !counts.max_count_oldest
        && patch_opts.diff_filter.is_none()
        && flavor != Flavor::WhatChanged)
        .then(|| skip.saturating_add(max_count.unwrap_or(0)));
    // `-g`: `get_revision_1()` calls `next_reflog_entry()` in place of popping the
    // frontier, so the list is the reflog entries themselves rather than anything
    // reachable from a tip. Each entry keeps the commit's *real* parents, which is
    // what the pruning and the diffs below then use.
    // `get_revision_1()` streams, so a parent it cannot read ends the command
    // *after* everything already popped has been printed. `abort` carries that
    // ending; which of git's three messages it becomes is decided below, once the
    // effective order is known, and it is raised at the point in this function
    // where git's own `die()` would have fired.
    // `walk->last_commit_reflog`: the entry `next_reflog_entry()` handed out last
    // (reflog-walk.c:378-381). It is left alone once the reflogs run dry, so
    // it is what `show_log()` reports for the `--boundary` commits printed
    // after the walk. Until `--max-count` cuts the walk short, that is the
    // final entry, whether or not it was shown.
    let mut reflog_last_popped: Option<ReflogEntry> = None;
    let (mut nodes, mut abort) = if walk_reflogs {
        let names: Vec<String> = tip_names
            .iter()
            .enumerate()
            .filter(|(i, _)| !tips_before_reflog_walk.contains(i))
            .map(|(_, n)| n.clone())
            .collect();
        let mut nodes = reflog_walk(&repo, &names)?;
        reflog_last_popped = nodes.last().and_then(|n| n.reflog.clone());
        // A commit excluded before `-g` was read makes the walk limited
        // (revision.c:431-435): `limit_list()` paints its ancestry
        // UNINTERESTING, and `get_commit_action()` ignores those entries.
        nodes.retain(|n| !hidden.contains(&n.id));
        (nodes, None)
    } else {
        // The walk prunes a merge's parents as `try_to_simplify_commit()` did: where
        // `limit_list()` ran, the parent it kept (which also weighed whether the
        // parent was UNINTERESTING by then, `relevant_commit()`), and otherwise the
        // first parent the merge is TREESAME to, every parent being relevant when
        // nothing is UNINTERESTING.
        let paint_pruned = limit_paint.as_ref().map(|paint| &paint.pruned);
        let mut treesame = prune_specs.as_mut().map(|specs| {
            let mut diff = super::rev_list::PathDiff { repo: &repo, specs, decorations: None, pathspec: true };
            move |commit: ObjectId, parent: ObjectId| -> Result<bool> {
                use super::simplify::TreeDiff;
                match paint_pruned {
                    Some(pruned) => Ok(pruned.get(&commit) == Some(&parent)),
                    None => Ok(!diff.differs(commit, Some(parent))?),
                }
            }
        });
        walk_reporting(
            &repo,
            &tips,
            &tip_sources,
            first_parent,
            &hidden,
            budget,
            no_walk,
            treesame.as_mut().map(|f| f as &mut dyn FnMut(ObjectId, ObjectId) -> Result<bool>),
        )?
    };
    // A limited walk reads every commit inside `prepare_revision_walk()`'s
    // `limit_list()` (revision.c:4033-4036), so a parent it cannot read fails the
    // setup before `cmd_log_walk()` prints anything: `process_parents()` returns -1
    // and `cmd_log()` dies with `revision walk setup failed`, unless a pathspec put
    // `try_to_simplify_commit()`'s `cannot simplify commit` die ahead of it
    // (revision.c:1034-1037, 1182). What `limit_list()` itself stopped on comes
    // first: it is the earlier read.
    if limited && no_walk.is_none() && !walk_reflogs && !line_level {
        let paint_abort = limit_paint.as_ref().and_then(|paint| paint.abort.clone());
        if let Some(abort) = paint_abort.or_else(|| abort.clone()) {
            return Ok(match pathspecs.is_empty() {
                true => abort.die_setup(),
                false => abort.die_simplify(),
            });
        }
    }
    // `revs->max_age` outside a reflog walk (that one is tested entry by entry
    // below). The walk is limited by an UNINTERESTING pending commit
    // (revision.c:431-436), by `topo_order` without generation numbers
    // (revision.c:3195-3196) — `--topo-order`, `--date-order`,
    // `--author-date-order`, `--graph` and `-L` set it — and by the options that
    // set `revs->limited` where they are parsed (revision.c:2049, 2438-2547,
    // 2750). See [`crate::revopt::Ages::cut_max_age`]. `--no-walk` pops the
    // pending list and drops what the test fails, with no parents to follow.
    if ages.max_age.is_some() && !walk_reflogs {
        let limited = !hidden.is_empty()
            || order != Order::Default
            || graph
            || line_level
            || ancestry_path
            || cherry_mark
            || cherry_pick
            || left_only
            || right_only
            || show_children
            || simplify_merges_opt
            || simplify_by_decoration
            || show_merge;
        let mut dates: HashMap<ObjectId, i64> = HashMap::with_capacity(nodes.len());
        for node in &nodes {
            dates.insert(node.id, commit_date(&repo.find_commit(node.id)?));
        }
        let date = |id: &ObjectId| dates.get(id).copied().unwrap_or(0);
        if no_walk.is_some() && !limited {
            nodes.retain(|n| !ages.below_max_age(date(&n.id)));
        } else {
            let shallow: HashSet<ObjectId> = repo
                .shallow_commits()
                .ok()
                .flatten()
                .map(|c| c.iter().copied().collect())
                .unwrap_or_default();
            let parents_of: HashMap<ObjectId, Vec<ObjectId>> = nodes
                .iter()
                .map(|n| {
                    let followed = match (shallow.contains(&n.id), first_parent) {
                        (true, _) => &n.parents[..0],
                        (false, true) => &n.parents[..n.parents.len().min(1)],
                        (false, false) => &n.parents[..],
                    };
                    (n.id, followed.to_vec())
                })
                .collect();
            let walked: Vec<ObjectId> = nodes.iter().map(|n| n.id).collect();
            let kept = ages.cut_max_age(
                &walked,
                &tips,
                limited,
                |id| parents_of.get(id).cloned().unwrap_or_default(),
                date,
            );
            let mut by_id: HashMap<ObjectId, Node> = nodes.into_iter().map(|n| (n.id, n)).collect();
            nodes = kept.iter().filter_map(|id| by_id.remove(id)).collect();
        }
    }
    // `--maximal-only`: every commit the walk handed to `process_parents()`, in
    // that order, with the parents it went on to — captured before any later
    // filter drops a commit, since the marks are made either way. `--no-walk`
    // returns from `process_parents()` before the marking loop.
    let maximal_processed: Vec<(ObjectId, Vec<ObjectId>)> = match maximal_only && no_walk.is_none() {
        true => nodes.iter().map(|n| (n.id, n.parents.clone())).collect(),
        false => Vec::new(),
    };
    // `cherry_pick_list()` (revision.c) and the flags that read what it marks. The left side of
    // an `A...B` is everything reachable from the endpoints pended with `SYMMETRIC_LEFT`; git
    // paints the flag down the ancestry, and the merge-base exclusion has already removed the
    // commits both sides share, so membership is unambiguous.
    //
    // The flag is there whether or not anything asked to see it: `%m` reads it
    // through `get_revision_mark(NULL, commit)`, whose `!revs` arm reports the side
    // without `--left-right` (revision.c:4716-4734).
    let any_left = tip_left.iter().any(|left| *left);
    if any_left || left_right || cherry_mark || cherry_pick || left_only || right_only {
        let left_tips: Vec<ObjectId> = tips
            .iter()
            .zip(tip_left.iter())
            .filter(|(_, is_left)| **is_left)
            .map(|(id, _)| *id)
            .collect();
        // A limited walk passes `SYMMETRIC_LEFT` only through the commits
        // `limit_list()` popped (revision.c:1182-1219).
        let left: HashSet<ObjectId> = match &limit_paint {
            Some(paint) => paint.left.clone(),
            None => {
                let mut left: HashSet<ObjectId> = left_tips.iter().copied().collect();
                left.extend(ancestor_closure(&repo, &left_tips)?);
                left
            }
        };
        for node in &mut nodes {
            node.symmetric_left = left.contains(&node.id);
        }

        if (cherry_mark || cherry_pick) && no_walk.is_none() {
            // git computes patch ids for the smaller side and probes with the larger one, which
            // is the side whose diffs it would otherwise have to hold all at once.
            let (mut lefts, mut rights): (Vec<ObjectId>, Vec<ObjectId>) = (Vec::new(), Vec::new());
            for node in &nodes {
                match node.symmetric_left {
                    true => lefts.push(node.id),
                    false => rights.push(node.id),
                }
            }
            if !lefts.is_empty() && !rights.is_empty() {
                let (table, probe) = match lefts.len() < rights.len() {
                    true => (&lefts, &rights),
                    false => (&rights, &lefts),
                };
                // `ids.diffopts.pathspec = revs->diffopt.pathspec;`
                // (revision.c:1242): the ids are of the change *within the
                // limited view*, so a pathspec in force here narrows what
                // "the same patch" means.
                let cherry_paths = match pathspecs.is_empty() {
                    true => None,
                    false => Some(PathspecMatcher::new(&repo, &pathspecs)?),
                };
                let cherry_paths = cherry_paths.as_ref();
                let mut ids: HashMap<ObjectId, ObjectId> = HashMap::new();
                for id in table {
                    if let Some(pid) =
                        super::cherry::commit_patch_id_within(&repo, *id, cherry_paths)?
                    {
                        ids.entry(pid).or_insert(*id);
                    }
                }
                let mut same: HashSet<ObjectId> = HashSet::new();
                for id in probe {
                    let Some(pid) =
                        super::cherry::commit_patch_id_within(&repo, *id, cherry_paths)?
                    else {
                        continue;
                    };
                    // git flags both commits of the pair.
                    if let Some(other) = ids.get(&pid) {
                        same.insert(*id);
                        same.insert(*other);
                    }
                }
                for node in &mut nodes {
                    node.patch_same = same.contains(&node.id);
                }
            }
        }

        // `if (revs->cherry_pick && (commit->object.flags & PATCHSAME)) continue;` — without
        // `--cherry-mark` the equivalent commits are dropped rather than marked.
        // These three filters are `limit_list()`'s (revision.c:1497-1503), which
        // `prepare_revision_walk()` never reaches while `revs->no_walk` survived.
        let limited = no_walk.is_none();
        if cherry_pick && !cherry_mark && limited {
            nodes.retain(|n| !n.patch_same);
        }
        if left_only && limited {
            nodes.retain(|n| n.symmetric_left);
        }
        if right_only && limited {
            nodes.retain(|n| !n.symmetric_left);
        }
    }

    // The options that set `revs->limited` where they are parsed (revision.c:2049,
    // 2438-2547, 2750) make `prepare_revision_walk()` run `limit_list()` too
    // (revision.c:4033-4036), so a read that fails there fails during setup, before
    // `cmd_log_walk()` prints anything, as it does for the orders below.
    let limited_by_option = show_children
        || ancestry_path
        || cherry_mark
        || cherry_pick
        || left_only
        || right_only
        || simplify_merges_opt
        || simplify_by_decoration
        || show_merge;
    if limited_by_option && no_walk.is_none() {
        if let Some(abort) = &abort {
            return Ok(abort.clone().die_setup());
        }
    }
    // `-L` sets `revs->topo_order = 1` without touching `sort_order`, so it walks
    // topologically unless `--date-order` asked for the date-ordered variant.
    let effective_order = match (order, graph || line_level) {
        (Order::Default, true) => Order::Topo,
        (o, _) => o,
    };
    // `prepare_revision_walk()` returns as soon as `revs->no_walk` survived
    // (revision.c:4009), which is *before* both `sort_in_topological_order()` and
    // `init_topo_walk()` — so `--topo-order`/`--date-order` are silently inert
    // there, and the pending order (or its date sort) stands.
    if effective_order != Order::Default && no_walk.is_none() {
        // `prepare_revision_walk()` runs `limit_list()` before it returns whenever
        // the order needs the whole history first (revision.c:4033-4039), so the
        // read failure happens during setup and `cmd_log()` never reaches
        // `cmd_log_walk()`: nothing is printed and the message is the generic one.
        if let Some(abort) = abort {
            return Ok(abort.die_setup());
        }
        // `prepare_revision_walk()` picks `init_topo_walk()` — the only sort that
        // knows `--first-parent` — only when a commit-graph with generation
        // numbers is there; without one it is `sort_in_topological_order()`, which
        // counts every parent. See [`topo_sort_keyed`].
        let fp_sort = first_parent && repo.commit_graph().is_ok();
        nodes = topo_sort_ordered(&repo, nodes, effective_order, fp_sort);
    }
    // `--reverse` makes `cmd_log_walk()` buffer every commit and print them only
    // after `get_revision()` runs dry (`revision.c`'s `revs->reverse` handling in
    // `get_revision()`), so a walk that dies never prints its prefix.
    if reverse {
        if let Some(abort) = abort {
            return Ok(abort.die_traverse());
        }
    }

    // `-L`: carry the tracked ranges backward through the history, keeping only the
    // commits that took blame for one. The file pairs a kept commit is responsible
    // for are held for the output pass below.
    let mut line_log_pairs: HashMap<ObjectId, Vec<(line_log::Pair, Vec<line_log::Range>)>> =
        HashMap::new();
    if line_level {
        // A positional token that turned out to name a path only becomes a pathspec
        // during the loop above, which is why this repeats the earlier check.
        if !pathspecs.is_empty() {
            eprintln!("fatal: -L<range>:<file> cannot be used with pathspec");
            return Ok(ExitCode::from(128));
        }
        // `check_single_commit`: the ranges are resolved against exactly one commit,
        // so several positive tips leave the starting blob undefined.
        if tips.len() > 1 {
            eprintln!(
                "fatal: More than one commit to dig from: {} and {}?",
                tip_names.get(1).map(String::as_str).unwrap_or_default(),
                tip_names.first().map(String::as_str).unwrap_or_default()
            );
            return Ok(ExitCode::from(128));
        }
        let Some(start) = tips.first().copied() else {
            eprintln!("fatal: No commit specified?");
            return Ok(ExitCode::from(128));
        };
        let tracked = match line_log::parse_lines(&repo, start, &line_ranges) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("fatal: {}", e.0);
                return Ok(ExitCode::from(128));
            }
        };
        let mut tracker = line_log::Tracker::new(&repo, start, tracked, first_parent);
        let mut kept = Vec::with_capacity(nodes.len());
        // Every walked commit's post-line-log parent list plus whether it survived,
        // which is what `line_log_rewrite_one` reads (a dropped commit is git's
        // TREESAME).
        let mut seen: HashMap<ObjectId, (Vec<ObjectId>, bool)> = HashMap::new();
        for mut node in nodes.into_iter() {
            let (range, parents) = tracker.process(node.id, &node.parents)?;
            node.parents = parents;
            seen.insert(node.id, (node.parents.clone(), range.is_some()));
            if let Some(range) = range {
                line_log_pairs.insert(node.id, line_log::queue_pairs(&range));
                kept.push(node);
            }
        }
        // `line_log_filter` finishes with `rewrite_parents()`, which git runs only
        // when the caller wants ancestry:
        //
        // ```c
        // static inline int want_ancestry(const struct rev_info *revs)
        // {
        //         return (revs->rewrite_parents || revs->children.name);
        // }
        // ```
        //
        // (revision.c:3914-3917, read at revision.c:3765.) `--graph` and
        // `--parents` set `rewrite_parents`; `--children` sets `children.name`,
        // and it reads the rewritten list too — `set_children()` walks the same
        // `commit->parents`. Leaving it out lost every child link a `-L` history
        // had: `git log -L 1,3:<file> --children` named no children at all where
        // stock names the rewritten one.
        if graph || show_parents || show_children {
            for node in &mut kept {
                let mut rewritten: Vec<ObjectId> = Vec::with_capacity(node.parents.len());
                for p in &node.parents {
                    if let Some(id) = line_log_rewrite_one(*p, &seen, &hidden) {
                        if !rewritten.contains(&id) {
                            rewritten.push(id);
                        }
                    }
                }
                node.parents = rewritten;
            }
        }
        nodes = kept;
    }

    // git's UNINTERESTING set as the simplification below has to read it: the
    // exclusion closure, plus whatever `--ancestry-path` takes off the path. A
    // commit in here is *irrelevant* (`relevant_commit()`) unless it is also a
    // BOTTOM — an explicitly excluded tip, which stays relevant.
    let mut uninteresting: HashSet<ObjectId> = hidden.clone();
    let bottoms_set: HashSet<ObjectId> = neg_ids.iter().copied().collect();

    // `if (revs->unpacked && has_object_pack(revs->repo, &commit->object.oid))
    // return commit_ignore;` (`get_commit_action()`): a display-time filter, so it
    // runs over the walked list rather than pruning the walk.
    if unpacked {
        let packed = super::rev_list::packed_objects(&repo);
        nodes.retain(|n| !packed.contains(&n.id));
    }
    // `if (revs->no_kept_objects && has_object_kept_pack(…)) return commit_ignore;`
    // (revision.c:4183-4187), right behind the `--unpacked` test.
    if no_kept_on_disk {
        let kept = super::rev_list::kept_pack_objects(&repo);
        nodes.retain(|n| !kept.contains(&n.id));
    }
    // `if (revs->maximal_only && (commit->object.flags & CHILD_VISITED))
    // return commit_ignore;` (revision.c:4180). `git log` always sets
    // `verbose_header`, so `prepare_maximal_independent()`'s short cut never
    // applies to it. See [`super::rev_list::maximal_passes`].
    if maximal_only && no_walk.is_none() && !maximal_after_prune {
        let limited = !neg_ids.is_empty()
            || order != Order::Default
            || graph
            || ancestry_path
            || cherry_mark
            || cherry_pick
            || left_only
            || right_only
            || show_children
            || simplify_merges_opt
            || show_merge
            || line_level;
        let order_ids: Vec<ObjectId> = maximal_processed.iter().map(|(id, _)| *id).collect();
        let parents: HashMap<ObjectId, Vec<ObjectId>> = maximal_processed.iter().cloned().collect();
        let passes = super::rev_list::maximal_passes(
            &order_ids,
            |id| parents.get(id).cloned().unwrap_or_default(),
            first_parent,
            limited,
        );
        nodes.retain(|n| passes.contains(&n.id));
    }

    // `--ancestry-path`: `limit_list()` keeps only the commits that descend from a
    // BOTTOM commit, which is what an explicit `^<rev>` (and so the left side of a
    // range, and the merge bases of a symmetric one) marks. It runs after the walk
    // and before the TREESAME recheck, so the path limit below sees the reduced
    // list.
    if ancestry_path && no_walk.is_none() {
        // `collect_bottom_commits()` reads the flag off the commits the walk
        // started from, so a range that excluded nothing — two unrelated tips,
        // whose symmetric difference has no merge base — has no bottoms at all.
        let bottoms: Vec<ObjectId> = match ancestry_bottoms.is_empty() {
            false => ancestry_bottoms.clone(),
            true => neg_ids.clone(),
        };
        if bottoms.is_empty() {
            eprintln!("fatal: --ancestry-path given but there are no bottom commits");
            return Ok(ExitCode::from(128));
        }
        let ids: Vec<ObjectId> = nodes.iter().map(|n| n.id).collect();
        let parents_of: HashMap<ObjectId, Vec<ObjectId>> =
            nodes.iter().map(|n| (n.id, n.parents.clone())).collect();
        let kept: HashSet<ObjectId> =
            super::rev_list::limit_to_ancestry(&bottoms, &ids, &parents_of)
                .into_iter()
                .collect();
        // `limit_to_ancestry()` marks what is off the path UNINTERESTING rather
        // than deleting it, and that is load-bearing below: a parent that has just
        // become uninteresting is *irrelevant*, and an irrelevant parent cannot
        // keep a merge !TREESAME. Dropping the commits here and remembering them
        // as uninteresting is the same thing said twice.
        uninteresting.extend(ids.iter().copied().filter(|id| !kept.contains(id)));
        nodes.retain(|n| kept.contains(&n.id));
    }

    // Path-limited traversal, a port of `try_to_simplify_commit()` followed by
    // `rewrite_parents()` (revision.c).
    //
    // The test is TREESAME *per parent*, not against the first one: a commit that
    // matches any parent over the pathspec is "simplified away" — it is not
    // shown, and the history it stands for is the one behind that parent alone.
    // For a merge that is what removes both the merge itself and the entire side
    // whose changes it did not take; comparing only against the first parent
    // leaves the merge in the log and lists the other side's commits as well.
    // `log_setup_revisions_tweak()`: the config default becomes real following
    // only with exactly one pathspec. It deliberately cannot reach the die below —
    // that belongs to the explicit flag.
    if default_follow && pathspecs.len() == 1 {
        follow = true;
    }
    if follow {
        // `cmd_log_init_finish()`: `--follow` rewrites the pathspec as the walk
        // goes back, so it can only track one path.
        // `diff_setup_done()` counts `diffopt.pathspec` (diff.c:5224-5225), which
        // `--full-diff` leaves empty.
        if pathspecs.len() != 1 || full_diff {
            eprintln!("fatal: --follow requires exactly one pathspec");
            return Ok(ExitCode::from(128));
        }
        // `cmd_log_init_finish()` again: the followed path is rewritten as the
        // walk goes back, so only the magic that survives a rename — `top` and
        // `exclude` — is accepted. Anything else, `:(glob)` included, is fatal.
        for spec in &pathspecs {
            if let Some(magic) = super::whatchanged::unsupported_follow_magic(spec) {
                eprintln!("fatal: pathspec magic not supported by --follow: '{magic}'");
                return Ok(ExitCode::from(128));
            }
        }
        // `try_to_follow_renames()` (tree-diff.c): walk newest first along the
        // first parent, and when the followed path turns out to have arrived by a
        // rename, switch to the name it came from. A commit is shown exactly when
        // the followed path changed in it.
        let mut current: gix::bstr::BString = pathspecs[0].clone().into();
        // The followed path is the whole pathspec set here, so the matcher is
        // rebuilt only when a rename moves it — not once per commit.
        let mut matcher = PathspecMatcher::new(&repo, std::slice::from_ref(&pathspecs[0]))?;
        // `rev_info::follow_pathspec_slab` (log-tree.c:1093-1150): the path each
        // commit is to be followed under, recorded by the child that reached it.
        // Without it the one global path a side branch renamed to would be
        // carried over to the unrelated commits of the other side.
        let mut follow_slab: HashMap<ObjectId, gix::bstr::BString> = HashMap::new();
        let mut shown: Vec<Node> = Vec::new();
        for node in std::mem::take(&mut nodes) {
            let commit = repo.find_object(node.id)?.try_into_commit()?;
            let parents = node.parents.clone();
            let parent = parents.first().copied();
            // "Any recorded path for this commit? If so, restore it"
            // (log-tree.c:1279-1287).
            if let Some(stored) = follow_slab.get(&node.id) {
                if *stored != current {
                    current = stored.clone();
                    matcher = PathspecMatcher::new(&repo, &[current.to_string()])?;
                }
            }
            // `--follow` turns pruning off entirely — "Can't prune commits with
            // rename following: the paths change" (revision.c) — and sets
            // `revs->diff`, so what a commit is judged by is whether it *renders a
            // diff*. A merge renders none by default, which is why `--follow` drops
            // a merge that the same pathspec keeps without it. `--first-parent` (or
            // an explicit `-m`/`-c`/`--cc`) gives the merge a diff, and then it is
            // shown like any other commit.
            let merge_without_diff = node.parents.len() > 1 && diff_merges == DiffMerges::Off;
            let changed =
                !merge_without_diff && changes_match(&repo, &commit, parent, &mut matcher)?;
            if changed {
                let mut node = node;
                node.follow_path = Some(current.clone());
                shown.push(node);
            }
            // The switch happens after the commit is judged: the rename *is* the
            // change that makes the commit interesting. A merge that renders no
            // diff never reaches `diff_tree_oid()` (log-tree.c:1242-1243), so it
            // cannot switch the path either.
            if let Some(parent) = parent.filter(|_| !merge_without_diff) {
                // `diff_opts.rename_score = opt->rename_score`: `--follow` runs its
                // rename search at the threshold the command line set, so
                // `--follow -M90%` declines a rename the default 50% would take.
                if let Some(src) = follow_source(&repo, &commit, parent, &current, &patch_opts)? {
                    current = src;
                    matcher = PathspecMatcher::new(&repo, &[current.to_string()])?;
                }
            }
            // "Record what path each parent of this commit should use"
            // (log-tree.c:1302-1314): a merge works the path out per parent with
            // `propagate_follow_pathspec_to_parent()`, a follow-renames diff of
            // that parent against the merge, so each side of the history is
            // followed under the name it had there; a single parent inherits the
            // path as it stands.
            if parents.len() > 1 {
                for &p in &parents {
                    let path = follow_source(&repo, &commit, p, &current, &patch_opts)?
                        .unwrap_or_else(|| current.clone());
                    follow_slab.insert(p, path);
                }
            } else if let Some(p) = parent {
                follow_slab.insert(p, current.clone());
            }
        }
        nodes = shown;
    }
    // `--children`: `set_children()` builds this, and where it is built is the
    // whole of its behaviour — see the two sites that fill it below.
    let mut children_map: Option<HashMap<ObjectId, Vec<ObjectId>>> = None;
    // ```c
    // static inline int want_ancestry(const struct rev_info *revs)
    // {
    //         return (revs->rewrite_parents || revs->children.name);
    // }
    // ```
    //
    // (revision.c:3914-3917.) `--parents` (revision.c:2459-2461), `--graph`
    // (revision.c:2749-2752), `--simplify-merges` and `--simplify-by-decoration`
    // (revision.c:2439-2452) set `rewrite_parents`; `--children` sets
    // `children.name`. `get_commit_action()` reads it to decide whether a TREESAME
    // merge is still worth printing.
    let want_ancestry = graph || show_parents || show_children || simplify_merges_opt;
    // `--simplify-by-decoration` sets `revs->prune` (revision.c:2445-2452), so
    // `try_to_simplify_commit()` runs with no pathspec at all, and
    // `rev_compare_tree()` then answers before looking at a tree:
    //
    // ```c
    // if (get_name_decoration(&commit->object))
    //         return REV_TREE_DIFFERENT;
    // if (!revs->prune_data.nr)
    //         return REV_TREE_SAME;
    // ```
    //
    // (revision.c:789-805.) The rest — the TREESAME bookkeeping and
    // `--simplify-merges`' parent reduction — is the same pass a pathspec gets.
    //
    // `--no-walk` never gets there: `prepare_revision_walk()` returns before
    // `limit_list()` (`if (revs->no_walk) return 0;`). Since 2.56 its
    // `REV_WALK_NO_WALK` arm simplifies each named commit the way the reflog arm
    // does (revision.c:4478-4482), so a pathspec drops the TREESAME ones again.
    // That arm is only taken when nothing made the walk limited or topological
    // (`get_walk_mode()`, revision.c:4423-4434): a topo/date order, and every
    // option that sets `revs->limited` (revision.c:2437-2547, 2747-2750,
    // 3174-3177), leave the named commits unsimplified.
    // `-g` simplifies each entry as `next_reflog_entry()` hands it out, and
    // `rewrite_parents()` walks the real history behind it rather than a limited
    // list: see [`super::simplify::ReflogWalk`]. `setup_revisions()` has already
    // refused every option that would need the list (`--graph`,
    // `--simplify-merges`, `--simplify-by-decoration`, `--children`), so only
    // `--parents` asks for ancestry here.
    let no_walk_mode = no_walk.is_some()
        && !walk_reflogs
        && effective_order == Order::Default
        && !(ancestry_path
            || simplify_merges_opt
            || simplify_by_decoration
            || left_only
            || right_only
            || cherry_mark
            || cherry_pick
            || show_children
            || line_level);
    let reflog_prune = ((walk_reflogs && no_walk.is_none()) || no_walk_mode)
        && !pathspecs.is_empty()
        && !follow;
    if reflog_prune {
        let mode = super::simplify::Mode {
            dense,
            simplify_history: !full_history,
            first_parent,
        };
        // `revs->limited`: an UNINTERESTING commit pended before `-g`
        // (revision.c:431-435).
        let limited = !neg_ids.is_empty();
        let mut sim =
            super::simplify::ReflogWalk::new(&repo, mode, limited, &uninteresting, &bottoms_set);
        let mut specs = PathspecMatcher::new(&repo, &pathspecs)?;
        let mut diff = super::rev_list::PathDiff {
            repo: &repo,
            specs: &mut specs,
            decorations: None,
            pathspec: true,
        };
        // `get_commit_action()` counts `commit->parents` as
        // `try_to_simplify_commit()` left them, before `rewrite_parents()`.
        let parent_count_ok = |n: usize| {
            (!only_merges || n >= 2)
                && (!no_merges || n < 2)
                && min_parents.is_none_or(|min| n >= min)
                && max_parents.is_none_or(|max| n <= max)
        };
        let mut shown: Vec<Node> = Vec::with_capacity(nodes.len());
        for mut node in std::mem::take(&mut nodes) {
            sim.pop(node.id, &mut diff)?;
            if !parent_count_ok(sim.parents(node.id).len()) {
                continue;
            }
            if dense {
                if !sim.shows(node.id, show_parents) {
                    continue;
                }
                if show_parents {
                    if full_diff {
                        // "We want to keep only the first set of parents"
                        // (`save_parents()`, revision.c): a reflog names a
                        // commit again after its list was rewritten.
                        let parents = sim.parents(node.id).to_vec();
                        saved_parents.entry(node.id).or_insert(parents);
                    }
                    sim.rewrite(node.id, &mut diff)?;
                }
            }
            node.parents = sim.parents(node.id).to_vec();
            shown.push(node);
        }
        nodes = shown;
    }
    if (!pathspecs.is_empty() || simplify_by_decoration)
        && !follow
        && no_walk.is_none()
        && !reflog_prune
    {
        // `if (!revs->prune_data.nr) return REV_TREE_SAME;` for every parent
        // comparison. A root is compared by `rev_same_tree_as_empty()`, which
        // never consults decorations or this shortcut.
        let undecorated_same = pathspecs.is_empty();
        // `rev_compare_tree()` answers `REV_TREE_DIFFERENT` for a decorated commit
        // before it looks at any tree, so under `--simplify-by-decoration` a tagged
        // commit is "changed" against every parent. The map is needed here, ahead
        // of the one the *output* uses, whenever a pathspec and that flag meet.
        let deco_simplify = if simplify_by_decoration {
            let filter = DecorationFilter::build(
                &repo,
                &decorate_refs,
                &decorate_refs_exclude,
                default_decoration_filter,
            );
            Some(build_decorations(&repo, &filter)?)
        } else {
            None
        };
        let decorated = |id: &ObjectId| deco_simplify.as_ref().is_some_and(|d| d.decorates(id));
        let mut matcher = PathspecMatcher::new(&repo, &pathspecs)?;
        // id → (parents the simplified history follows, whether it is shown).
        let mut simplified: HashMap<ObjectId, (Vec<ObjectId>, bool)> =
            HashMap::with_capacity(nodes.len());
        // Only `--simplify-merges` needs the per-parent detail.
        let mut merge_simp: HashMap<ObjectId, super::simplify::Classified> = HashMap::new();
        // `commit->parents` as `try_to_simplify_commit()` rewrote it in place
        // (revision.c:1050-1054): the single parent a commit turned out to be
        // TREESAME to, with every other parent freed. That mutation is part of the
        // walk, not of the display, so `--parents`, `--graph` and `%p`/`%P` all see
        // it whatever `revs->dense` is — only `rewrite_parents()` further down is
        // gated on dense. Absent means the commit kept the parents it was walked
        // with.
        let mut pruned: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
        // ```c
        // case REV_TREE_NEW:
        //         if (revs->remove_empty_trees &&
        //             rev_same_tree_as_empty(revs, p, nth_parent)) {
        //                 /* We are adding all the specified paths from this
        //                  * parent, so the history beyond this parent is not
        //                  * interesting. … we pretend this parent is a "root"
        //                  * commit. */
        //                 commit_list_free(p->parents);
        //                 p->parents = NULL;
        //         }
        // ```
        //
        // (revision.c.) The parent keeps its place in the history; what it loses is
        // everything behind it, which the reachability pass below then drops.
        let mut forced_roots: HashSet<ObjectId> = HashSet::new();
        // A commit only the commit-graph has is compared by the tree it records.
        let changed_in = |id: ObjectId, parent: Option<ObjectId>, matcher: &mut PathspecMatcher| -> Result<bool> {
            let commit = repo.find_object(id).ok().and_then(|object| object.try_into_commit().ok());
            let read = commit.map(|commit| changes_match(&repo, &commit, parent, matcher));
            match read {
                Some(Ok(changed)) => Ok(changed),
                failed if graph_only_tree(&repo, id).or_else(|| graph_only_tree(&repo, parent?)).is_none() => {
                    failed.unwrap_or_else(|| Err(anyhow!("An object with id {id} could not be found")))
                }
                _ => {
                    use super::simplify::TreeDiff;
                    super::rev_list::PathDiff { repo: &repo, specs: matcher, decorations: None, pathspec: true }
                        .differs(id, parent)
                }
            }
        };
        for node in &nodes {
            // `--first-parent` limits the comparison the same way it limits the
            // walk: git never looks at the parents it is not following.
            let parents: &[ObjectId] = if first_parent {
                &node.parents[..node.parents.len().min(1)]
            } else {
                &node.parents
            };
            if parents.is_empty() {
                // A root commit is compared against the empty tree, so it shows
                // exactly when it introduced a matching path. That comparison runs
                // ahead of the `--sparse` early return (revision.c:979-997), so a
                // root is still marked TREESAME under `--sparse`; what `--sparse`
                // removes is the `revs->prune && revs->dense` gate that would have
                // dropped it (revision.c:4221). `rev_same_tree_as_empty()` diffs the
                // trees alone: unlike `rev_compare_tree()` it never asks whether the
                // commit is decorated, so under `--simplify-by-decoration` a tagged
                // root that adds nothing the pathspec selects is TREESAME all the
                // same.
                let changed = changed_in(node.id, None, &mut matcher)?;
                if simplify_merges_opt {
                    merge_simp.insert(
                        node.id,
                        super::simplify::Classified {
                            parents: Vec::new(),
                            treesame_with: Vec::new(),
                            treesame: !changed,
                        },
                    );
                }
                simplified.insert(node.id, (Vec::new(), changed || !dense));
                continue;
            }
            // `if (!revs->dense && !commit->parents->next) return;`
            // (revision.c:996): under `--sparse` a non-merge is never compared at
            // all, so it is never TREESAME, is always shown, and keeps its parent.
            if !dense && parents.len() == 1 {
                if simplify_merges_opt {
                    merge_simp.insert(
                        node.id,
                        super::simplify::Classified {
                            parents: node.parents.clone(),
                            treesame_with: vec![false],
                            treesame: false,
                        },
                    );
                }
                simplified.insert(node.id, (parents.to_vec(), true));
                continue;
            }
            if full_history {
                // `--full-history` clears `revs->simplify_history`, and the
                // `REV_TREE_SAME` arm then records the parent and *continues*
                // instead of pruning to it and returning. Every parent is walked,
                // and the verdict is the one at the end of the loop:
                //     if (relevant_parents ? !relevant_change : !irrelevant_change)
                //             commit->object.flags |= TREESAME;
                // With no uninteresting commits in play every parent is relevant,
                // so a commit is shown exactly when some parent differs over the
                // pathspec. That is what keeps a merge whose side branch carried
                // the change, and the side itself, in the history.
                // ```c
                // if (relevant_commit(p))
                //         relevant_change = 1;
                // else
                //         irrelevant_change = 1;
                // …
                // if (relevant_parents ? !relevant_change : !irrelevant_change)
                //         commit->object.flags |= TREESAME;
                // ```
                //
                // `relevant_commit()` is `(flags & (UNINTERESTING | BOTTOM)) !=
                // UNINTERESTING`, so an excluded tip still counts while everything
                // *behind* it does not. With relevant parents in play only those
                // decide TREESAME, which is how a merge whose only relevant parent
                // it matches is simplified away even though the other side
                // differs — what `--ancestry-path` produces once it has marked the
                // off-path parents uninteresting.
                let mut relevant_parents = 0usize;
                let mut relevant_change = false;
                let mut irrelevant_change = false;
                let mut treesame_with: Vec<bool> = Vec::with_capacity(parents.len());
                for p in parents {
                    let relevant = !uninteresting.contains(p) || bottoms_set.contains(p);
                    let changed = decorated(&node.id)
                        || (!undecorated_same && changed_in(node.id, Some(*p), &mut matcher)?);
                    if remove_empty && changed && pathspec_view_is_empty(&repo, *p, &mut matcher)? {
                        forced_roots.insert(*p);
                    }
                    treesame_with.push(!changed);
                    if relevant {
                        relevant_parents += 1;
                        relevant_change |= changed;
                    } else {
                        irrelevant_change |= changed;
                    }
                }
                let any_change = match relevant_parents {
                    0 => irrelevant_change,
                    _ => relevant_change,
                };
                // `if (!nth_parent) commit->object.flags |= PULL_MERGE;` — set
                // where the *first* parent's comparison came out different, and
                // read back by `get_commit_action()`: `if (revs->show_pulls &&
                // (commit->object.flags & PULL_MERGE)) return commit_show;`, which
                // overrides the TREESAME drop.
                let pull_merge = show_pulls && treesame_with.first() == Some(&false);
                // `get_commit_action()` on a TREESAME commit (revision.c:4221-4245):
                //
                // ```c
                // if (commit->object.flags & TREESAME) {
                //         /* drop merges unless we want parenthood */
                //         if (!want_ancestry(revs))
                //                 return commit_ignore;
                //         if (revs->show_pulls && (commit->object.flags & PULL_MERGE))
                //                 return commit_show;
                //         /*
                //          * If we want ancestry, then need to keep any merges
                //          * between relevant commits to tie together topology.
                //          */
                //         for (n = 0, p = commit->parents; p; p = p->next)
                //                 if (relevant_commit(p->item))
                //                         if (++n >= 2)
                //                                 return commit_show;
                //         return commit_ignore;
                // }
                // ```
                //
                // Under `--full-history` the TREESAME arm of
                // `try_to_simplify_commit()` never prunes the parent list, so a
                // merge reaches here with every parent it had — and a merge whose
                // two sides are both relevant is printed even though it changed
                // nothing over the pathspec. That is what keeps `H` and `E` in
                // `log --full-history --parents -- file`; without it the merges
                // that tie the two sides together vanished and the history read as
                // two disconnected strands. The count is over `commit->parents`,
                // which `--first-parent` narrows the *comparison* over but leaves
                // intact.
                let relevant_ancestors = node
                    .parents
                    .iter()
                    .filter(|p| !uninteresting.contains(*p) || bottoms_set.contains(*p))
                    .count();
                let shown = any_change
                    || !dense
                    || (want_ancestry && (pull_merge || relevant_ancestors >= 2));
                if simplify_merges_opt {
                    // The parent list `simplify_one()` rewrites is the *whole*
                    // one: `--first-parent` stops the comparison at parent 1 but
                    // leaves the later parents in place, and `%p`/`--parents`
                    // still print them.
                    merge_simp.insert(
                        node.id,
                        super::simplify::Classified {
                            parents: node.parents.clone(),
                            treesame_with,
                            treesame: !any_change,
                        },
                    );
                }
                simplified.insert(node.id, (parents.to_vec(), shown));
                continue;
            }
            // `nth_parent` of the parent this commit turned out to be TREESAME to,
            // which is what decides both the parent prune and — under
            // `--show-pulls` — whether the merge is still shown.
            let mut treesame: Option<(usize, ObjectId)> = None;
            for (nth, p) in parents.iter().enumerate() {
                if !decorated(&node.id) && (undecorated_same || !changed_in(node.id, Some(*p), &mut matcher)?) {
                    treesame = Some((nth, *p));
                    break;
                }
                if remove_empty && pathspec_view_is_empty(&repo, *p, &mut matcher)? {
                    forced_roots.insert(*p);
                }
            }
            match treesame {
                // The parent pruning `try_to_simplify_commit()` performs in place
                // (revision.c:1050-1054) happens whatever `revs->dense` is; only
                // the `revs->prune && revs->dense` display gate below it does not,
                // so under `--sparse` the merge itself is still printed while the
                // side it did not take stays unwalked.
                //
                // `if (!revs->show_pulls || !nth_parent) commit->object.flags |=
                // TREESAME;`: a merge that matched a *later* parent is a diversion,
                // and `--show-pulls` keeps it by never marking it TREESAME.
                Some((nth, p)) => {
                    pruned.insert(node.id, vec![p]);
                    simplified.insert(node.id, (vec![p], !dense || (show_pulls && nth > 0)))
                }
                None => simplified.insert(node.id, (parents.to_vec(), true)),
            };
        }
        for root in &forced_roots {
            if let Some((parents, _)) = simplified.get_mut(root) {
                parents.clear();
            }
        }
        // Whatever the simplified parent lists no longer reach was never walked
        // by git in the first place, so it cannot appear in the output.
        //
        // A reflog walk is the exception: `get_revision_1()` takes each commit
        // from `next_reflog_entry()` and only runs `try_to_simplify_commit()` on
        // it (revision.c:4385-4420), never following a parent. Every entry is
        // walked, so reachability over the simplified parents — which a merge's
        // side parents outside the reflog would cut short — does not apply.
        let mut reachable: HashSet<ObjectId> = HashSet::with_capacity(nodes.len());
        let mut stack: Vec<ObjectId> = match walk_reflogs {
            true => nodes.iter().map(|n| n.id).collect(),
            false => tips.clone(),
        };
        while let Some(id) = stack.pop() {
            if !reachable.insert(id) {
                continue;
            }
            if let Some((parents, _)) = simplified.get(&id) {
                stack.extend(parents.iter().copied());
            }
        }
        // `--maximal-only` under a pathspec: `process_parents()` marks
        // CHILD_VISITED on the parents `try_to_simplify_commit()` left
        // (revision.c:1174, 1205), and only the commits those reach were ever
        // processed. `get_commit_action()` tests the mark before TREESAME
        // (revision.c:4180 vs 4221), so both filters apply — and the marks are
        // made in `limit_list()` before `simplify_merges()` rewrites anything, so
        // they are taken here and applied once the simplification below is done.
        // `--simplify-merges` and `--simplify-by-decoration` set `revs->limited`
        // (revision.c:2439-2452).
        let mut maximal_keep: Option<HashSet<ObjectId>> = None;
        if maximal_after_prune {
            let processed: Vec<ObjectId> = maximal_processed
                .iter()
                .map(|(id, _)| *id)
                .filter(|id| reachable.contains(id))
                .collect();
            let limited = !neg_ids.is_empty()
                || order != Order::Default
                || graph
                || ancestry_path
                || cherry_mark
                || cherry_pick
                || left_only
                || right_only
                || show_children
                || simplify_merges_opt
                || show_merge
                || line_level;
            maximal_keep = Some(super::rev_list::maximal_passes(
                &processed,
                |id| simplified.get(id).map(|(p, _)| p.clone()).unwrap_or_default(),
                first_parent,
                limited,
            ));
        }
        if simplify_merges_opt {
            // `simplify_merges()` prunes `revs->commits` to the commits that
            // simplify to themselves; `get_commit_action()` then applies its own
            // TREESAME filter to what is left. Both apply.
            let order: Vec<ObjectId> =
                nodes.iter().map(|n| n.id).filter(|id| reachable.contains(id)).collect();
            let walked: HashSet<ObjectId> = order.iter().copied().collect();
            let sm = super::simplify::merge_simplify(&repo, &order, &merge_simp, first_parent)?;
            // `--simplify-merges` sets `revs->rewrite_parents`, so `want_ancestry`
            // holds and a TREESAME merge between two relevant commits stays in the
            // output to tie the topology together.
            nodes.retain(|n| {
                sm.kept(&n.id)
                    && super::simplify::shows(
                        sm.treesame.get(&n.id).copied().unwrap_or(false),
                        sm.parents.get(&n.id).map(Vec::as_slice).unwrap_or(&[]),
                        &walked,
                        true,
                        true,
                        true,
                    )
            });
            // The rewritten ancestry is what `%p`/`%P` report as well, not only
            // `--parents`/`--graph`: git rewrites `commit->parents` in place, so
            // every consumer sees the simplified list. `simplify_commit()` then
            // runs the ordinary `rewrite_parents()` on top of it, which is what
            // drops a TREESAME root parent from the list.
            let ancestry = super::simplify::Ancestry {
                walked: &walked,
                treesame: &sm.treesame,
                parents: &sm.parents,
                first_parent,
            };
            for node in &mut nodes {
                if let Some(parents) = sm.parents.get(&node.id) {
                    node.parents = ancestry.rewrite(parents);
                }
            }
        } else {
            // `set_children()` (revision.c:4038-4040) is the last thing
            // `prepare_revision_walk()` does, so it runs over the *limited* list —
            // every commit `limit_list()` kept, including the ones
            // `get_commit_action()` is about to drop for being TREESAME. Building
            // the map from the printed nodes instead lost exactly those: `git log
            // --children -- <path>` left off the merge that a pathspec had
            // simplified away, even though git names it as a child.
            //
            // The parent list it reads is the one `try_to_simplify_commit()`
            // rewrote *in place* (`pruned` here), not `rewrite_parents()`'s
            // display list, so a merge collapsed onto one parent contributes a
            // child to that parent alone.
            if show_children {
                let mut map: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
                for node in &nodes {
                    if !reachable.contains(&node.id) {
                        continue;
                    }
                    let parents = pruned
                        .get(&node.id)
                        .or_else(|| simplified.get(&node.id).map(|(p, _)| p))
                        .map_or(&node.parents[..], Vec::as_slice);
                    for parent in parents {
                        // `push_children()` splices each child onto the front.
                        map.entry(*parent).or_default().insert(0, node.id);
                    }
                }
                children_map = Some(map);
            }
            nodes.retain(|n| {
                reachable.contains(&n.id) && simplified.get(&n.id).is_some_and(|(_, shown)| *shown)
            });
        }

        if let Some(keep) = &maximal_keep {
            nodes.retain(|n| keep.contains(&n.id));
        }

        // The in-place prune belongs to the walk, so it lands on every commit that
        // survived it — `--sparse --parents` shows `385d3ba c6e564c`, not the two
        // parents the merge object records. Under `--dense` no *shown* commit can
        // carry one (a TREESAME commit is dropped by `get_commit_action()` unless
        // `--simplify-merges` handled it separately, and both cases are covered
        // above), so it is applied only where it can still matter.
        if !dense && !simplify_merges_opt {
            for node in &mut nodes {
                if let Some(parents) = pruned.get(&node.id) {
                    node.parents = parents.clone();
                }
            }
        }

        // `rewrite_parents()`: the ancestry the output shows is the simplified
        // one, and a parent reachable from another parent drops out of it. Only
        // the ancestry-printing formats take it: the per-commit diff stays
        // against the real first parent, which is what `log --name-status --
        // <path>` reports. `--simplify-merges` has already written its own.
        // `simplify_commit()` reaches `rewrite_parents()` only under
        // `revs->prune && revs->dense && want_ancestry(revs)` (revision.c:4317-4318),
        // so `--sparse --parents` prints the ancestry the commits really have.
        if (graph || show_parents) && !simplify_merges_opt && dense {
            // A streamed walk rewrites each commit's parents as it shows it
            // (revision.c:4479-4490), reading ahead of the walk.
            if abort.is_some() {
                let mut diff =
                    super::rev_list::PathDiff { repo: &repo, specs: &mut matcher, decorations: None, pathspec: true };
                let walked = |id: &ObjectId| {
                    let (parents, shown) = simplified.get(id)?;
                    Some(match shown {
                        true => None,
                        false => parents.first().copied(),
                    })
                };
                for at in 0..nodes.len() {
                    if let Some(ahead) =
                        rewrite_abort(&repo, &nodes[at].parents, &walked, &mut diff, full_history, first_parent)?
                    {
                        abort = Some(ahead);
                        nodes.truncate(at);
                        break;
                    }
                }
            }
            for node in &mut nodes {
                if full_diff {
                    saved_parents.entry(node.id).or_insert_with(|| node.parents.clone());
                }
                let mut rewritten: Vec<ObjectId> = Vec::with_capacity(node.parents.len());
                for p in &node.parents {
                    if let Some(id) = simplify_rewrite_one(*p, &simplified) {
                        if !rewritten.contains(&id) {
                            rewritten.push(id);
                        }
                    }
                }
                // Dropping a parent that is reachable from another is
                // `mark_redundant_parents()`, which belongs to
                // `--simplify-merges`. Plain `rewrite_parents()` keeps both, so
                // `--full-history --parents` shows the merge with the ancestry it
                // actually had.
                if !full_history {
                    prune_redundant_parents(&repo, &mut rewritten);
                }
                node.parents = rewritten;
            }
        }
    }

    // `set_children()` runs before every output-time filter, so when the
    // simplification pass above did not already build the map, it is built here —
    // ahead of the parent-count bounds, the header greps, `--skip` and
    // `--max-count`, all of which git applies afterwards and none of which may
    // remove a child from the map. Reading it off the printed nodes dropped the
    // merge from `git log --children --no-merges`, which stock still names.
    if show_children && children_map.is_none() {
        let mut map: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
        for node in &nodes {
            for parent in &node.parents {
                map.entry(*parent).or_default().insert(0, node.id);
            }
        }
        children_map = Some(map);
    }

    // `revs->diffopt.pathspec`: the walk's pathspec, copied only without
    // `--full-diff` (revision.c:3166-3167). Every diff, stat, name list and
    // pickaxe below is limited by this one.
    let diff_pathspecs: Vec<String> = match full_diff {
        true => Vec::new(),
        false => pathspecs.clone(),
    };
    // `--merges`/`--no-merges` are git's aliases for `--min-parents=2` /
    // `--max-parents=1`; parent-count limiting happens before commit limiting.
    if only_merges && !reflog_prune {
        nodes.retain(|n| n.parents.len() >= 2);
    }
    if no_merges && !reflog_prune {
        nodes.retain(|n| n.parents.len() < 2);
    }
    if let Some(min) = min_parents.filter(|_| !reflog_prune) {
        nodes.retain(|n| n.parents.len() >= min);
    }
    if let Some(max) = max_parents.filter(|_| !reflog_prune) {
        nodes.retain(|n| n.parents.len() <= max);
    }

    // `--use-mailmap` / `log.mailmap`: `rev->mailmap`, read once (builtin/log.c:342-346)
    // and shared by every rendered record. `%aN`/`%aE` read their own copy.
    let mailmap = use_mailmap
        .then(|| std::sync::Arc::new(Mailmap::read(Some(&repo))));

    // `--grep`/`--author`/`--committer` header/message filtering, applied during
    // selection — before `--skip`/`--max-count`, exactly as git does.
    let commit_filter = crate::revfilter::CommitFilter {
        // `commit_match()` greps the mailmapped headers when a mailmap is in effect,
        // which is what makes `--author=<canonical>` find an aliased commit. The
        // format-only load above does not enable it: git ties this to `revs->mailmap`.
        mailmap: mailmap.clone(),
        author_res: crate::revfilter::compile_patterns(
            &author_pats,
            grep_dialect,
            grep_ignore_case,
            crate::revfilter::Origin::Header,
        )?,
        committer_res: crate::revfilter::compile_patterns(
            &committer_pats,
            grep_dialect,
            grep_ignore_case,
            crate::revfilter::Origin::Header,
        )?,
        grep_res: crate::revfilter::compile_patterns(
            &grep_pats,
            grep_dialect,
            grep_ignore_case,
            crate::revfilter::Origin::CommandLine,
        )?,
        // `--grep-reflog`: the `reflog` header field, matched against the
        // `reflog <message>` line `commit_match()` prepends under `-g`.
        reflog_res: crate::revfilter::compile_patterns(
            &reflog_pats,
            grep_dialect,
            grep_ignore_case,
            crate::revfilter::Origin::Header,
        )?,
        all_match: grep_all_match,
        invert_grep: grep_invert,
        output_encoding: crate::revfilter::log_output_encoding(&repo, log_encoding.as_deref()),
    };
    // revision.c:3203-3204, after `compile_grep_patterns()` (:3178) has had its
    // chance to reject the pattern itself.
    if !walk_reflogs && !commit_filter.reflog_res.is_empty() {
        eprintln!("fatal: the option '--grep-reflog' requires '--walk-reflogs'");
        return Ok(ExitCode::from(128));
    }
    // Pickaxe `-G<regex>` (and `-S` under `--pickaxe-regex`, below) is not a
    // `grep_pat`: `diffcore_pickaxe()` compiles it itself with
    // `REG_EXTENDED | REG_NEWLINE`, plus `REG_ICASE` when `-i` /
    // `--regexp-ignore-case` set `DIFF_PICKAXE_IGNORE_CASE` (diffcore-pickaxe.c:242-246,
    // revision.c:2690-2692). `-E`/`-F`/`-P`/`--basic-regexp` only choose the dialect of
    // `--grep`/`--author`/`--committer`, so they never reach it.
    //
    // A pattern that does not compile is `regcomp_or_die()`'s `die()`, raised from
    // `diffcore_std()` — i.e. when the walk diffs its first commit, not while the
    // options are parsed — so a walk that diffs nothing exits 0. The failure is kept
    // here and raised at that point below.
    let mut pickaxe_regex_error: Option<String> = None;
    let pickaxe_g_re = match &pickaxe_g {
        Some(p) => match super::diff_pickaxe::compile_regex_icase(p.as_bytes(), grep_ignore_case) {
            Ok(re) => Some(re),
            Err(msg) => {
                pickaxe_regex_error = Some(msg);
                None
            }
        },
        None => None,
    };
    // `diff_setup_done()` (diff.c:5262-5273) rejects two pickaxe combinations outright,
    // both `die()`s and so both exit 128. They are checked here, after the revisions have
    // been resolved, because `setup_revisions()` reaches `diff_setup_done()` only once it
    // has finished walking argv — a bad revision is reported first.
    if usize::from(pickaxe_s.is_some())
        + usize::from(pickaxe_g.is_some())
        + usize::from(!find_object.is_empty())
        > 1
    {
        eprintln!("fatal: options '-G', '-S', and '--find-object' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    // `diff_setup_done()` (diff.c): `DIFF_PICKAXE_REGEX` is `-S`'s modifier, and git
    // names the pairing explicitly rather than ignoring it.
    if pickaxe_regex && pickaxe_g.is_some() {
        eprintln!(
            "fatal: options '-G' and '--pickaxe-regex' cannot be used together, \
             use '--pickaxe-regex' with '-S'"
        );
        return Ok(ExitCode::from(128));
    }
    if pickaxe_all && !find_object.is_empty() {
        eprintln!(
            "fatal: options '--pickaxe-all' and '--find-object' cannot be used together, \
             use '--pickaxe-all' with '-G' and '-S'"
        );
        return Ok(ExitCode::from(128));
    }
    // `diffcore_pickaxe()`'s needle, for the two kinds that are decided from the blobs
    // alone: `-S` (`has_changes`, a literal unless `--pickaxe-regex` promotes it) and
    // `--find-object` (`o->objfind`, a plain id-set test). `-G` needs the patch text and
    // keeps its own path below.
    let pickaxe = match (&find_object, &pickaxe_s) {
        (ids, _) if !ids.is_empty() => {
            let mut oids = Vec::with_capacity(ids.len());
            for spec in ids {
                // `--find-object` resolves through the usual revision machinery, so an
                // abbreviated id or any other object-ish spelling works.
                match repo.rev_parse_single(spec.as_bytes()) {
                    Ok(id) => oids.push(id.detach()),
                    // `diff_opt_find_object()` (diff.c:5532) returns `error()` from the
                    // option callback, which parse-options turns into 129 rather than the
                    // 128 a `die()` would give.
                    Err(_) => {
                        eprintln!("error: unable to resolve '{spec}'");
                        return Ok(ExitCode::from(129));
                    }
                }
            }
            Some(super::diff_pairs::Pickaxe {
                kind: super::diff_pairs::PickaxeKind::ObjFind(oids),
                all: pickaxe_all,
            })
        }
        (_, Some(needle)) => {
            // `-i` is `DIFF_PICKAXE_IGNORE_CASE` for `-S` too.
            let kind = match super::diff_pickaxe::compile_needle(
                needle.as_bytes().to_vec(),
                pickaxe_regex,
                grep_ignore_case,
            ) {
                Ok(needle) => Some(super::diff_pairs::PickaxeKind::Occurrences(needle)),
                Err(msg) => {
                    pickaxe_regex_error = Some(msg);
                    None
                }
            };
            kind.map(|kind| super::diff_pairs::Pickaxe { kind, all: pickaxe_all })
        }
        _ => None,
    };
    let has_pickaxe =
        pickaxe.is_some() || pickaxe_g_re.is_some() || pickaxe_regex_error.is_some();
    // A merge's combined diff under `-c`/`--cc`: `show_combined_header()`'s view of
    // the options (combine-diff.c:931-933), and whether `-R` reached its path set,
    // which only `find_paths_generic()` lets it do. `-S`/`-G` and `--follow` select
    // that scan, `--find-object` does not (combine-diff.c:1542-1548).
    let combined_hdr = super::diff::CombinedHeaderOpts::from_patch_opts(
        &repo,
        &patch_opts,
        combined_all_paths,
        follow
            || pickaxe_g_re.is_some()
            || pickaxe_regex_error.is_some()
            || matches!(
                pickaxe.as_ref().map(|p| &p.kind),
                Some(super::diff_pairs::PickaxeKind::Occurrences(_))
            ),
    );

    // `--graph`: the commits `get_commit_action()` would show, which is what
    // `graph_is_interesting()` asks about each parent. Taken before `-S`/`-G`,
    // which git applies to the *diff* of a commit it has already walked and
    // graphed, and before `--skip`/`--max-count`, which stop the walk rather than
    // judge a commit.
    let mut interesting: HashSet<ObjectId> = HashSet::new();
    // `--graph` with `-S`/`-G`: the commits the pickaxe kept. `None` when no
    // pickaxe ran, which means every commit prints.
    let mut pickaxe_shown: Option<HashSet<ObjectId>> = None;
    // `-S`/`-G` under `--diff-merges=separate`: which of a merge's per-parent records
    // `diffcore_pickaxe()` kept, as `(merge, parent)` pairs. `log_tree_diff()` flushes
    // the queue once per parent (log-tree.c:1076-1092, git 2.55.0), so the needle is
    // asked about each parent separately and only the ones it answers for are
    // rendered. `None` when no pickaxe ran, or when merges are not shown per parent.
    let mut pickaxe_merge_parents: Option<HashSet<(ObjectId, ObjectId)>> = None;
    // `do_remerge_diff()` (log-tree.c:1029-1090) re-runs each merge into a temporary
    // object directory and diffs its tree against the recorded one.
    //
    // ```c
    //     if (opt->remerge_diff && !opt->remerge_objdir) {
    //             opt->remerge_objdir = tmp_objdir_create(the_repository, "remerge-diff");
    //             if (!opt->remerge_objdir)
    //                     return error(_("unable to create temporary object directory"));
    //             tmp_objdir_replace_primary_odb(opt->remerge_objdir, 1);
    //     }
    // ```
    //
    // (log-tree.c:1044-1049.) git's laziness is "the first merge the walk reaches";
    // here it is "the walk carries a merge at all", which is the same directory for
    // the same runs bar a `-n` that stops short of one — and the difference is a
    // directory nothing reads, created and removed inside `.git/objects`.
    //
    // `tmp_objdir_replace_primary_odb()` makes the scratch store the process's
    // primary object database for the rest of the command, which is what the
    // shadowing below does: everything after it reads and writes through the scratch
    // store, with the real one behind it as an alternate. `remerge_odb` is bound
    // first so that it — and the directory it removes on drop — outlives every
    // reader.
    // `DEFAULT_ABBREV` as `do_remerge_diff()` reads it for its conflict-marker
    // labels (log-tree.c:1057): the configured `core.abbrev`, which `--abbrev=<n>`
    // does not move — and which is read here, before that flag is folded into it, so
    // the pre-pass below and the record loop re-merge to the same trees.
    let remerge_abbrev =
        crate::abbrev::configured_abbrev(&repo, repo.object_hash().len_in_hex());
    let remerge_odb = match remerge && nodes.iter().any(|n| n.parents.len() > 1) {
        true => Some(
            crate::tmp_objdir::TmpObjdir::create(&repo, "remerge-diff")
                .context("unable to create temporary object directory")?,
        ),
        false => None,
    };
    let mut repo = match &remerge_odb {
        Some(odb) => odb.repo().clone(),
        None => repo,
    };

    // `cmd_log_init_finish()` (builtin/log.c:325-331), which runs — and loads the
    // display notes — before the walk, so `commit_match()` can grep them:
    //
    // ```c
    // memset(&w, 0, sizeof(w));
    // userformat_find_requirements(NULL, &w);
    // if (!rev->show_notes_given && (!rev->pretty_given || w.notes))
    //         rev->show_notes = 1;
    // if (rev->show_notes)
    //         load_display_notes(&rev->notes_opt);
    // ```
    //
    // With no `--notes`/`--no-notes` of its own, a run shows notes when the caller
    // picked no format, or when the last saved user format expands `%N` — even if
    // a built-in chosen after it is what renders.
    // `if (!revs->show_notes_given && revs->show_notes_by_default)` at the end of
    // `setup_revisions()` (revision.c:3217-3220): the default notes tree, and it
    // counts as given, so the test below leaves it alone.
    if !notes_opt.given && show_notes_by_default {
        notes_opt.enable_default();
        notes_opt.given = true;
    }
    if !notes_opt.given && (!pretty_given || user_format_wants_notes) {
        notes_opt.show_only();
    }
    let notes_trees = super::notes::load_display(&repo, &notes_opt)?;

    if !commit_filter.is_empty() || ages.any() || has_pickaxe
    {
        let mut kept = Vec::with_capacity(nodes.len());
        for node in nodes.into_iter() {
            let commit = repo.find_commit(node.id)?;
            // `--since`/`--until` gate on committer time (git's default), then
            // the header/message predicates. `comparison_date()` (revision.c):
            // under `--walk-reflogs` the clock the range is measured against is
            // the *reflog entry's*, not the commit's — the same commit can sit
            // under entries from either side of the cutoff.
            let seconds = match &node.reflog {
                Some(rl) => rl.time.seconds,
                None => commit_date(&commit),
            };
            // `revs->max_age` was a walk cut for every walk but this one: the
            // reflog arm of `get_revision_1()` (revision.c:4472-4476) tests each
            // entry as it is handed out. The other two are `get_commit_action()`'s.
            if (node.reflog.is_some() && ages.below_max_age(seconds)) || ages.ignores(seconds) {
                continue;
            }
            // `get_reflog_message()` strips the entry's trailing newline, which is
            // the form [`ReflogEntry::message`] already holds.
            let reflog_message = node.reflog.as_ref().map(|rl| rl.message.as_slice());
            // `if (opt->show_notes) format_display_notes(&commit->object.oid, &buf,
            // encoding, 1);` — the raw note text, no `Notes:` header, no indent.
            let notes = || super::notes::format_display(&repo, &notes_trees, node.id, true);
            let notes: Option<&dyn Fn() -> Result<Vec<u8>>> = notes_opt.show.then_some(&notes);
            if !commit_filter.matches_with(&commit, reflog_message, notes)? {
                continue;
            }
            kept.push(node);
        }
        // Pickaxe: test each surviving commit's changes against `-S`/`-G`. Both
        // scans run across the thread pool — the commits are independent, and git
        // walks the same candidates one at a time on one core.
        //
        // Under `--graph` the ones it drops stay in the list: git walks and graphs
        // them, then prints nothing, so their columns still move (see
        // [`render_graph`]). `pickaxe_shown` records which ones printed.
        if has_pickaxe {
            // What `log_tree_diff()` does with a *merge* is settled before
            // `diffcore_pickaxe()` is ever reached (log-tree.c:1051-1073, git
            // 2.55.0), and the answers are not the same:
            //
            //   * `opt->combine_merges` — `-c`, `--cc`, `--diff-merges=combined`,
            //     `dense-combined` — goes to `do_diff_combined()`, and
            //     `diff_tree_combined()` calls `show_log()` as its first statement
            //     (combine-diff.c:1512-1515) before it looks at a single path. The
            //     merge is already printed by the time the needle is applied, so no
            //     needle can drop it.
            //   * `opt->separate_merges` — `-m`, `--diff-merges=separate|m|on|1`,
            //     and `--diff-merges=first-parent` — runs the `for (;;)` loop's
            //     `diff_tree_oid(parent, commit)` + `log_tree_diff_flush()` once per
            //     parent (log-tree.c:1076-1092). `diffcore_pickaxe()` therefore
            //     judges each parent on its own, and the merge prints one record for
            //     each parent that hits and none for the ones that do not.
            //     `first_parent_merges` breaks after the first (log-tree.c:1088).
            //   * neither reaches `else return 0` (log-tree.c:1071-1072): no queue,
            //     so no hit. That is git's *default* merge mode, and the only shape
            //     "a merge produces no diff" was ever right about.
            //
            // `has_pickaxe` is itself what set `revs->diff = 1` (revision.c:3148-3152),
            // so `all_need_diff` is true here by construction and none of
            // `log_tree_diff()`'s earlier returns apply.
            //
            // `--remerge-diff` is its own branch, tested first (log-tree.c:1054):
            // `do_remerge_diff()` builds a queue for a two-parent merge and
            // `diffcore_std()` — hence `diffcore_pickaxe()` — runs over it
            // (log-tree.c:1075-1077), so such a merge can be reported, tested against
            // the re-merged tree that the record itself will diff against. An octopus
            // under `--remerge-diff` is printed with no queue at all
            // (log-tree.c:1135-1141), so `diffcore_pickaxe()` never gets the chance to
            // reject it: it is shown whatever the needle is.
            let combine_merges =
                !remerge && matches!(diff_merges, DiffMerges::Combined | DiffMerges::DenseCombined);
            // How many parents that `for (;;)` loop reaches, or `None` when a merge
            // never enters it.
            let separate_parents: Option<usize> = match diff_merges {
                _ if remerge || combine_merges => None,
                DiffMerges::Separate => Some(usize::MAX),
                DiffMerges::FirstParent => Some(1),
                _ => None,
            };
            // The merges the scan cannot speak to: printed by `show_log()` ahead of it
            // (combined) or handed no queue to reject (octopus under `--remerge-diff`).
            let always: HashSet<ObjectId> = kept
                .iter()
                .filter(|n| {
                    n.parents.len() > 1 && (combine_merges || (remerge && n.parents.len() > 2))
                })
                .map(|n| n.id)
                .collect();
            let is_candidate = |n: &Node| {
                (n.parents.len() < 2 || (remerge && n.parents.len() == 2))
                    && !always.contains(&n.id)
            };
            // One scan job per (merge, parent) pair the `for (;;)` loop would diff,
            // each shaped as a one-parent `Node` because that is exactly what
            // `diff_tree_oid(parent, commit)` makes of it — the same question the scan
            // already answers for an ordinary commit. Empty in git's default merge
            // mode, so a plain `git log -S<needle>` pays one `matches!` for it.
            // Built before `candidates`, which may take `kept` apart.
            let merge_jobs: Vec<Node> = match separate_parents {
                None => Vec::new(),
                Some(cap) => kept
                    .iter()
                    .filter(|n| n.parents.len() > 1 && !always.contains(&n.id))
                    .flat_map(|n| {
                        n.parents
                            .iter()
                            .take(cap)
                            .map(|p| Node { parents: vec![*p], ..n.clone() })
                            .collect::<Vec<_>>()
                    })
                    .collect(),
            };
            // Whether any merge survives the scan as something other than an ordinary
            // one-parent candidate. When it does not, `kept` and `candidates` are the
            // same list in the same order and the fast path below may move one into
            // the other; when it does, `kept` has to be narrowed by id instead.
            let merge_mode = combine_merges || separate_parents.is_some();
            // Under `--remerge-diff` the merge's re-merged tree stands in for its
            // first parent while the pickaxe reads it, so `candidates` is a doctored
            // copy and `kept` — whose nodes the record loop renders, `Merge:` header
            // and all — is narrowed by id rather than replaced.
            let candidates: Vec<Node> = match (graph, remerge, merge_mode) {
                (false, false, false) => {
                    kept.retain(|n| is_candidate(n));
                    std::mem::take(&mut kept)
                }
                _ => kept
                    .iter()
                    .filter(|n| is_candidate(n))
                    .map(|n| -> Result<Node> {
                        if !remerge || n.parents.len() != 2 {
                            return Ok(n.clone());
                        }
                        let side = super::show::remerge_side(
                            &repo,
                            n.parents[0],
                            n.parents[1],
                            remerge_abbrev,
                        )?;
                        let super::show::Remerge::Diff { tree, .. } = side else {
                            return Ok(n.clone());
                        };
                        Ok(Node { parents: vec![tree], ..n.clone() })
                    })
                    .collect::<Result<_>>()?,
            };
            let scan = |candidates: Vec<Node>| -> Result<Vec<Node>> {
                match (&pickaxe, &pickaxe_g_re) {
                    // `-S` and `--find-object` never need patch text. git's `has_changes`
                    // counts the needle in each side's whole blob and keeps the file when
                    // the two counts differ, and `objfind` only compares ids, so the scan
                    // reads blobs (or nothing at all) and never diffs them.
                    (Some(px), None) => pickaxe_by_count(&repo, candidates, &px.kind, &diff_pathspecs, &patch_opts),
                    _ => {
                        let jobs: Vec<(ObjectId, Option<ObjectId>)> =
                            candidates.iter().map(|n| (n.id, n.parents.first().copied())).collect();
                        let patches = super::diff::commit_patches(&repo, &jobs, &super::diff::PatchOpts { ctx: 0, line_prefix: Vec::new(), ..patch_opts.clone() }, &diff_pathspecs, false)?;
                        Ok(candidates
                            .into_iter()
                            .zip(patches)
                            .filter(|(_, patch)| {
                                pickaxe_hit(patch, pickaxe_s.as_deref(), pickaxe_g_re.as_ref())
                            })
                            .map(|(node, _)| node)
                            .collect())
                    }
                }
            };
            // `regcomp_or_die()` for a pattern that did not compile: the first
            // commit `log_tree_diff()` hands to `diffcore_std()` dies, before
            // anything about it is printed.
            if let Some(msg) = &pickaxe_regex_error {
                if !candidates.is_empty() || !merge_jobs.is_empty() {
                    eprintln!("fatal: invalid regex: {msg}");
                    return Ok(ExitCode::from(128));
                }
            }
            let hits = scan(candidates)?;
            // The pairs that survived, not the commits: a merge can print for one
            // parent and stay silent for another, and the record loop needs to know
            // which. A pair is unique because each job carries a distinct parent.
            let merge_hits: HashSet<(ObjectId, ObjectId)> = match merge_jobs.is_empty() {
                true => HashSet::new(),
                false => scan(merge_jobs)?.into_iter().map(|n| (n.id, n.parents[0])).collect(),
            };
            // The scratch objects the scan wrote have done their job; the record loop
            // re-merges each commit for itself, one at a time, as git does.
            if let Some(odb) = &remerge_odb {
                odb.discard_objects()?;
            }
            let mut shown: HashSet<ObjectId> = hits.iter().map(|n| n.id).collect();
            shown.extend(always.iter().copied());
            shown.extend(merge_hits.iter().map(|(id, _)| *id));
            if separate_parents.is_some() {
                pickaxe_merge_parents = Some(merge_hits);
            }
            match (graph, remerge, merge_mode) {
                (true, _, _) => pickaxe_shown = Some(shown),
                (false, false, false) => kept = hits,
                _ => kept.retain(|n| shown.contains(&n.id)),
            }
        }
        if graph {
            interesting = kept.iter().map(|n| n.id).collect();
        }
        nodes = kept;
    } else if graph {
        interesting = nodes.iter().map(|n| n.id).collect();
    }

    // `track_linear()` (revision.c:4333-4352), which `get_revision_1()` runs on
    // every commit `simplify_commit()` lets through — `--skip`ped ones included,
    // which is why this is decided before the skip: a commit is linear when it
    // is a parent of the one handed out before it, and the first one always is.
    // The flags ride along with `nodes` through the skip, the cap and `--reverse`.
    let mut linear: Vec<bool> = Vec::new();
    if break_bar.is_some() {
        let mut previous: Option<&[ObjectId]> = None;
        for node in &nodes {
            linear.push(previous.is_none_or(|parents| parents.contains(&node.id)));
            previous = Some(&node.parents);
        }
    }
    // `--skip` drops the first N of the selected commits, then `--max-count` caps
    // what remains — git's order in `get_revision`.
    if skip > 0 {
        let drop = skip.min(nodes.len());
        nodes.drain(0..drop);
        linear.drain(0..drop.min(linear.len()));
    }
    // `--max-count-oldest` keeps the *last* `max_count` commits of the walk, still
    // in walk order: `retrieve_oldest_commits()` (revision.c:4596-4657) drains the
    // walk with `revs->max_count` set back to -1 and hands the survivors on, so no
    // cap is in force while they print — which is why `print_limit` stays `None`
    // here for both flavors. `--skip` cannot accompany it (revision.c:2353-2355).
    let print_limit = if counts.max_count_oldest {
        if let Some(limit) = max_count {
            let drop = nodes.len().saturating_sub(limit);
            nodes.drain(0..drop);
            linear.drain(0..drop.min(linear.len()));
        }
        None
    } else {
        // `cmd_log_walk()` restores a `--max-count` slot spent on a commit that printed
        // nothing (`if (!log_tree_commit(...)) rev->max_count++`), which only `whatchanged`
        // and `--diff-filter` can hit — `git log` otherwise always shows the header
        // (`cmd_log_init_finish()`, builtin/log.c:329-333). The cap therefore moves to the
        // render loop there, counting records actually printed. `--reverse` has collected
        // the capped list before the first record (revision.c:4672-4684).
        match flavor {
            Flavor::WhatChanged => max_count,
            _ if patch_opts.diff_filter.is_some() && !reverse => max_count,
            Flavor::Log | Flavor::Reflog | Flavor::Show => {
                if let Some(limit) = max_count {
                    // `get_revision()` stops asking for entries once the cap is
                    // spent, so the last one popped is the last one shown.
                    if nodes.len() > limit && limit > 0 {
                        reflog_last_popped = nodes[limit - 1].reflog.clone();
                    }
                    nodes.truncate(limit);
                    linear.truncate(limit);
                }
                None
            }
        }
    };
    if reverse {
        nodes.reverse();
        linear.reverse();
    }

    // `revs->diffopt.output_format` as the command line itself left it — every bit
    // but the `DIFF_FORMAT_PATCH` that `diff_merges_setup_revs()` may add below, and
    // every bit but `whatchanged`'s raw fallback, which is later still.
    // `DIFF_FORMAT_NO_OUTPUT` (`-s`, `-q`) counts: it is a format, and it is what
    // makes `git log --diff-merges=separate -s` print two headerless merge records
    // instead of two patches.
    //
    // `show_setup_revisions_tweak()`'s `if (!rev->diffopt.output_format)
    // rev->diffopt.output_format = DIFF_FORMAT_PATCH;` (builtin/log.c:657-658) runs
    // inside `setup_revisions()`, so the patch it installs is a format the
    // command line asked for by the time `revs->diff` is decided.
    if flavor == Flavor::Show
        && !(patch
            || check
            || stat
            || numstat
            || shortstat
            || summary
            || name_only
            || name_status
            || raw
            || dirstat_on
            || saw_no_patch
            || quiet)
    {
        patch = true;
    }
    let rendering_format = patch
        || check
        || stat
        || numstat
        || shortstat
        || summary
        || name_only
        || name_status
        || raw
        // `DIFF_FORMAT_DIRSTAT` is an output-format bit like any other, so it
        // satisfies `cmd_whatchanged()`'s `if (!rev.diffopt.output_format)` raw
        // fallback (builtin/log.c): measured against stock 2.55.0,
        // `git whatchanged --i-still-use-this --dirstat` prints the dirstat block
        // alone, with no `:100644 …` records in front of it.
        || dirstat_on;
    let asked_format = rendering_format || saw_no_patch || quiet;
    // `revs->diff` — "Did the user ask for any diff output?" (revision.c:3145-3146),
    // answered *before* `diff_merges_setup_revs()` runs, so the patch format that
    // call installs never reaches it. It is `log_tree_diff()`'s `all_need_diff`
    // (log-tree.c:1103), the flag that decides whether a *non-merge* is diffed at
    // all — which is why `git log --diff-merges=separate` prints a diff for a merge
    // and nothing but the header for every other commit. `cmd_whatchanged` sets it
    // unconditionally (`rev.diff = 1`, builtin/log.c:543), and `merges_imply_patch`
    // sets it too (diff-merges.c:186-187).
    //
    // `--diff-filter` sets it too, and so do `-S`/`-G`/`--find-object` and
    // `--follow`. All three come from one block:
    //
    // ```c
    // /* Pickaxe, diff-filter and rename following need diffs */
    // if ((revs->diffopt.pickaxe_opts & DIFF_PICKAXE_KINDS_MASK) ||
    //     revs->diffopt.filter || revs->diffopt.filter_not ||
    //     revs->diffopt.flags.follow_renames)
    //         revs->diff = 1;
    // ```
    //
    // (revision.c:3148-3152, git 2.55.0.) It is why `git log -s --diff-filter=M`
    // still builds the queue — and why `git log --diff-merges=separate -Sfoo`
    // prints a patch for the *non*-merge commits the pickaxe kept: the long
    // `--diff-merges` spellings raise `merges_need_diff` alone, so the patch format
    // `diff_merges_setup_revs()` installs (diff-merges.c:188-191) would otherwise
    // reach nothing but merges. The pickaxe is what makes every commit diffable.
    let all_need_diff = matches!(flavor, Flavor::WhatChanged | Flavor::Show)
        || merges_imply_patch
        || rendering_format
        // `int all_need_diff = opt->diff || opt->diffopt.flags.exit_with_status;`
        // (log-tree.c:1103): `--exit-code` builds the queue by itself, which is why
        // `git log --exit-code -s` still reports 1.
        || exit_code
        || patch_opts.diff_filter.is_some()
        || has_pickaxe
        || follow;
    // `--name-only`/`--name-status` are git's reported format; they suppress both
    // the count formats and the `-p` patch. The patch is emitted after the count
    // formats otherwise.
    // `diff_merges_setup_revs()` (diff-merges.c:186-191) promotes either merge flag
    // to the patch format, but only when nothing else claimed one — so `-c --stat`
    // stays a stat and `--diff-merges=separate -s` stays silent. `-m` is the one
    // spelling that raises neither flag, which is why `git log -m` on its own still
    // prints no diff.
    let patch = patch || ((merges_imply_patch || merges_need_diff) && !asked_format);
    // `diff_setup_done()`: `DIFF_FORMAT_CHECKDIFF` clears every other format bit, so
    // `--check --stat -p` prints only the whitespace report.
    let emit_patch = patch && !name_only && !name_status && !check;
    // `diff_setup_done()`: `--name-only`/`--name-status` clear every other output
    // format, `--raw` among them; `--raw` itself clears nothing, so it stacks with
    // the count formats and the patch.
    // `cmd_whatchanged()`: `if (!rev.diffopt.output_format) output_format = DIFF_FORMAT_RAW`.
    // `-s`/`--no-patch` and `-q`/`--quiet` *are* an output format
    // (`DIFF_FORMAT_NO_OUTPUT`), so they satisfy that `if` and leave
    // `whatchanged` with no raw listing at all.
    let raw = raw
        || (flavor == Flavor::WhatChanged
            && !(patch
                || stat
                || numstat
                || shortstat
                || summary
                || name_only
                || name_status
                || saw_no_patch
                || quiet
                // `DIFF_FORMAT_DIRSTAT` counts as an output format too, so
                // `whatchanged --dirstat` prints the dirstat block alone (measured
                // against stock 2.55.0) rather than raw records plus a dirstat.
                || dirstat_on));
    let raw = raw && !name_only && !name_status && !check;
    let summary = summary && !name_only && !name_status && !check;
    let (name_only, name_status) = (name_only && !check, name_status && !check);
    let (stat, numstat, shortstat) = (stat && !check, numstat && !check, shortstat && !check);
    let dirstat_on = dirstat_on && !check;
    let want_names =
        name_only || name_status || raw || summary || stat || numstat || shortstat || dirstat_on;
    // `diffcore_std()`'s gate on the promisor prefetch (diff.c:6982-6995):
    //
    // ```c
    // int output_formats_to_prefetch = DIFF_FORMAT_DIFFSTAT |
    //         DIFF_FORMAT_NUMSTAT |
    //         DIFF_FORMAT_PATCH |
    //         DIFF_FORMAT_SHORTSTAT |
    //         DIFF_FORMAT_DIRSTAT;
    // if (options->repo == the_repository && repo_has_promisor_remote(the_repository) &&
    //     (options->output_format & output_formats_to_prefetch ||
    //      options->pickaxe_opts & DIFF_PICKAXE_KINDS_MASK))
    //         diff_queued_diff_prefetch(options->repo);
    // ```
    //
    // Only the formats that have to read blob content are listed, so `--raw`,
    // `--name-only` and `--name-status` never reach it — which is why
    // `git --no-lazy-fetch log --oneline` in a partial clone is silent while
    // `log -p` is fatal. The remote lookup is asked once per command rather than
    // once per commit; see [`prefetch_diff_pairs`] for what the batch does.
    let prefetch_pairs = (emit_patch
        || stat
        || numstat
        || shortstat
        || dirstat_on
        || has_pickaxe)
        && super::rev_list::has_promisor_remote(&repo);
    // `whatchanged` under `DIFF_FORMAT_NO_OUTPUT`: nothing is rendered, but the
    // pair queue still decides whether the commit is shown at all, so it is built
    // and thrown away.
    // `--diff-filter` clears `always_show_header` the same way (builtin/log.c:333),
    // so the queue decides whether the commit prints even under `-s`, where nothing
    // would otherwise build it.
    let probe_queue =
        (flavor == Flavor::WhatChanged || patch_opts.diff_filter.is_some()) && !want_names && !patch;
    // Whether `%C`/`%d` emit ANSI: git's auto rule is "stdout is a terminal, or we
    // are paging to one" — `pager::maybe_setup` records the latter via the env flag.
    // git routes `git log`'s coloring through the diff machinery, so an absent
    // switch is `color.diff` — with its `diff.color` alias — falling back to
    // `color.ui`, and `--color=auto` asks only whether stdout is a terminal or a
    // `color.pager` pager. One helper for both, shared with `git diff`.
    let want_color = diff_color::resolve_color(&repo, color);
    // `--color-moved` / `--word-diff` layered over their config defaults, and the
    // palette the re-emit pass paints with. `log_tree_commit()` hands the diff
    // machinery the same `o->use_color` the header was written under, so a patch body
    // is colored exactly when the header is.
    patch_opts.extra = match move_word.resolve(&repo) {
        Ok(e) => e,
        Err(msg) => {
            eprintln!("{msg}");
            return Ok(ExitCode::from(128));
        }
    };
    patch_opts.colors = diff_color::DiffColors::resolve(&repo, want_color);
    // `diff.relative` seeds the very flag `--relative` sets
    // (`options->flags.relative_name = diff_relative`, diff.c:4639), so the config
    // alone both narrows and shortens; `--no-relative` clears it again, which is why
    // an explicit flag always wins.
    patch_opts.relative = match (&relative, repo.config_snapshot().boolean("diff.relative")) {
        (Some(p), _) => Some(p.clone()),
        (None, Some(true)) if !no_relative_given => Some(super::diff::cwd_prefix(&repo)),
        _ => None,
    };
    // `diff.wsErrorHighlight`, which `--ws-error-highlight` overrides.
    patch_opts.ws_error_highlight = match ws_error_highlight {
        Some(v) => v,
        None => diff_color::ws_error_highlight_default(&repo).unwrap_or(diff_color::WSEH_NEW),
    };
    // `if (w.source) rev->show_source = 1` (builtin/log.c, right after
    // `setup_revisions()`): a `%S` in the user format asks for the source ref, so
    // it turns the tracking on the way `--source` would have.
    source_mode = source_mode || pretty_uses_source(&pretty);
    // `%d`/`%D` need a commit→refs map; build it only when the format asks for one
    // so plain formats pay nothing for the ref scan.
    let decorations = if pretty_uses_decoration(&pretty) || decorate != DecorateStyle::Off {
        let filter = DecorationFilter::build(
            &repo,
            &decorate_refs,
            &decorate_refs_exclude,
            default_decoration_filter,
        );
        Some(build_decorations(&repo, &filter)?)
    } else {
        None
    };
    // git's `color.decorate.<slot>` table, plus the `color.diff.commit` color it
    // paints the decoration punctuation and the commit object name with. Resolved
    // once; the disabled table when this run is not coloring at all.
    let deco_colors = if want_color {
        super::color::DecorateColors::resolve(&repo)
    } else {
        super::color::DecorateColors::disabled()
    };
    // `--boundary`: the commits the shown history hangs off, appended after the
    // walk with a `-` mark. git emits them from `revs->boundary_commits` once the
    // main walk is done, so they come last regardless of their dates and skip the
    // filters above.
    //
    // Membership is *every* parent of a returned commit that was not itself
    // returned (revision.c:4583-4591 marking, revision.c:4494-4497 filtering), not
    // only the ones a `^rev` hid — a parent dropped by history simplification, by
    // `--no-merges` or by a date bound is a boundary just the same. Restricting
    // this to the excluded set printed nothing at all for `git log --boundary --
    // <path>`, where stock prints the TREESAME ancestor the shown history stops
    // at. [`super::rev_list::boundary_list`] is the shared rule, and it also owns
    // the reverse-marking order and the topological sort that follow.
    // The list is only made once `get_revision_1()` returns NULL (revision.c:4620-4632),
    // which a walk that died never does.
    if boundary && abort.is_none() {
        let shown: Vec<ObjectId> = nodes.iter().map(|n| n.id).collect();
        let mut parents_of: HashMap<ObjectId, Vec<ObjectId>> =
            nodes.iter().map(|n| (n.id, n.parents.clone())).collect();
        let edge_ids =
            super::rev_list::boundary_list(&repo, &shown, &mut parents_of, order == Order::Date);
        let reader = NodeReader::new(&repo);
        for id in edge_ids {
            let mut n = reader.read(&repo, id)?;
            n.boundary = true;
            n.reflog = reflog_last_popped.clone();
            nodes.push(n);
        }
    }

    // `--boundary`: every parent of a commit the walk *returned* carries
    // CHILD_SHOWN, which `graph_is_interesting()` accepts on its own. The boundary
    // commits appended above never marked theirs — git hands them out from
    // `create_boundary_commit_list()`, below the loop that does the marking — so
    // they are the ones left out here.
    let interest = GraphInterest {
        child_shown: match graph && boundary {
            true => nodes.iter().filter(|n| !n.boundary).flat_map(|n| n.parents.iter().copied()).collect(),
            false => HashSet::new(),
        },
        shown: interesting,
    };

    // `show_log()` reads `graph_width(opt->graph)` for each commit right after
    // `graph_update()` has laid its row out, and a `%<|(<N>)` column target in the
    // format has to leave room for that prefix. The records are rendered before
    // the graph is drawn here, so the widths are measured up front — the same
    // state machine, run for its column bookkeeping alone.
    if graph {
        measure_graph_widths(&mut nodes, first_parent, &interest, graph_max_lanes, no_graph_indent);
    }

    // `--children`: the map `set_children()` built while the walk was still being
    // limited, which is ahead of every filter that has run since.
    let children = children_map;

    // `--abbrev=<n>` is `revs->abbrev`, which every abbreviation in the run reads.
    // Pushing it into the repository's config as `core.abbrev` puts it in front of
    // the same lookup gitoxide already makes, so `%h`, the oneline id and the diff
    // `index` lines all shorten together rather than each growing a knob.
    if let Some(n) = abbrev_len {
        let mut config = repo.config_snapshot_mut();
        config.append_config(Some(format!("core.abbrev={n}")), gix::config::Source::Cli)?;
        config.commit()?;
    }

    // Relative dates (`%cr`/`%ar`, `--date=relative`) are measured against now.
    let now = now_secs();

    // git emits one terminated record per commit for any non-empty format, even
    // when a given commit expands to nothing (e.g. `%d` on an undecorated commit).
    // Only the genuinely empty user format (`--pretty=`, `tformat:`) emits nothing.
    let empty_user_format = matches!(&pretty, Pretty::User(f) if f.is_empty());

    // `--graph` needs every commit's block up front to lay out the columns, so it
    // buffers; every other format streams commit-by-commit (see the write below).
    let abbrev_cache = std::cell::RefCell::new(AbbrevCache::new(&repo));
    // `opt->diffopt.needed_rename_limit` / `degraded_cc_to_c`: `cmd_log_walk()`
    // reports them once, through `diff_result_code()`, when the whole walk is done
    // (builtin/log.c:443, diff.c:7546-7548). Each commit's rename pass overwrites
    // them, so what is reported is the last diffed commit's.
    let mut rename_warn = super::diffcore_rename::Warnings::default();
    // `userdiff_find_by_path()`'s attribute stack for the count formats' binary
    // test, built on first use: most walks never ask for counts.
    let mut diff_drivers: Option<super::cat_file::Textconv<'_>> = None;
    let mut blocks: Vec<Option<GraphBlock>> = Vec::new();
    // BLOCK-buffered, not line-buffered: Rust's stdout is a LineWriter, so writing
    // one terminated record per commit meant one write(2) per commit — 6375
    // syscalls for a full `log` on a deep history, which showed up as ~400ms of
    // system time against git's 8ms. git buffers and so does this now; the tail
    // is flushed below, and a closed pipe still surfaces as BrokenPipe. The
    // buffer is stdio's, so a read that dies further on (`die()` exits through
    // `std::process::exit`) still writes out the records printed before it, as
    // `exit()` flushes them in git.
    let mut stdout = crate::cstdio::block();
    let mut first = true;
    // Formats that need only what the walk produced skip the object read
    // entirely — the dominant cost of `--pretty=format:%H` on a deep history.
    let walk_only = match &pretty {
        Pretty::User(f) => !want_names && !emit_patch && format_is_walk_only(f),
        _ => false,
    };
    // `-p` renders each commit's patch from an immutable tree pair, so the patch
    // for a commit ten rows down the output does not depend on anything the rows
    // above it do. The window computes a batch of them across the thread pool
    // while the loop below stays a plain in-order stream — git computes them one
    // at a time on one core.
    // `prepare_order()` (diffcore-order.c:14-60) reads the order file the first
    // time `diffcore_order()` meets a non-empty queue and dies there if it
    // cannot. Read up front so the patch windows can sort by it; a failure is
    // held until the first record whose queue is non-empty.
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
    let mut patches = PatchWindow::new(
        emit_patch,
        show_root,
        diff_merges,
        all_need_diff,
        patch_opts.clone(),
        combined_hdr.clone(),
    );
    // Each record's text comes out of its own commit object, and reading 6000 of
    // them is the whole cost of a format like `--oneline` or `%s`. The window
    // renders a batch of records at a time across the thread pool; the loop below
    // still writes them one after another, in walk order.
    // ```c
    // const char *get_log_output_encoding(void)
    // {
    //         return git_log_output_encoding ? git_log_output_encoding
    //                 : get_commit_output_encoding();
    // }
    // const char *get_commit_output_encoding(void)
    // {
    //         return git_commit_encoding ? git_commit_encoding : "UTF-8";
    // }
    // ```
    //
    // (`environment.c:189-198`.) `--encoding=` wins, then `i18n.logOutputEncoding`,
    // then `i18n.commitEncoding`, and UTF-8 when none of them is set. The two config
    // keys write the *same* two slots the option does, so `--encoding=none` (the
    // empty string) still beats a configured `i18n.logOutputEncoding`.
    let output_encoding = crate::revfilter::log_output_encoding(&repo, log_encoding.as_deref());

    // The anchor list is final once the option scan is; it reaches the blob differ
    // through the process-wide slot. See [`super::diff_pairs::set_anchor_texts`].
    super::diff_pairs::set_anchor_texts(anchors);

    let mut entries = EntryWindow::new(EntryParams {
        left_right,
        cherry_mark,
        abbrev_commit,
        show_signature,
        show_parents,
        graph,
        children: children.as_ref(),
        date_mode,
        want_color,
        colors: &deco_colors,
        now,
        decorations: decorations.as_ref(),
        decorate,
        source_mode,
        mailmap: use_mailmap.then(|| mailmap.as_deref()).flatten(),
        terminator,
        rec_term: if z { 0u8 } else { b'\n' },
        empty_user_format,
        pretty: &pretty,
        notes: &notes_trees,
        notes_shown: notes_opt.show,
        expand_tabs,
        date_explicit,
        log_size,
        // `show_log()`'s `ctx.rev = opt; ctx.print_email_subject = 1;`
        // (log-tree.c:700-701), which is what puts `[<prefix>] ` on the
        // `Subject:` line and turns the RFC2047 encoding on.
        email: EmailStyle {
            subject_prefix: &cfg_subject_prefix,
            encode_headers: encode_email_headers,
            output_encoding: &output_encoding,
        },
        output_encoding: &output_encoding,
        fence_shown: Vec::new(),
    });
    // The pathspec set the name/stat formats are limited to, parsed once rather
    // than per commit. `--follow` replaces it per commit (see below).
    let mut path_limit = if diff_pathspecs.is_empty() {
        None
    } else {
        Some(PathspecMatcher::new(&repo, &diff_pathspecs)?)
    };
    // `-z` replaces the record terminator (and the separator between records) with NUL,
    // which is what `line_termination` feeds in git.
    let rec_term = if z { 0u8 } else { b'\n' };

    // `whatchanged` counts what it actually printed against `--max-count`.
    let mut printed = 0usize;
    let mut printed_last: Option<usize> = None;
    // `o->flags.has_changes` / `o->flags.check_failed`, the two bits
    // `diff_result_code()` (diff.c) turns into the exit status: `01` and `02`.
    let mut has_changes = false;
    let mut check_failed = false;

    // `log_tree_commit()` under `-m`: a merge is rendered once per parent, each record
    // carrying its own ` (from <oid>)` header insert and diffing against that parent.
    // Every other commit is one record against its first parent.
    // The repetition is the `for (;;)` loop in `log_tree_diff()`, so it happens
    // whenever that function gets past its early returns — `--diff-merges=separate -s`
    // repeats the header twice with no diff under either copy.
    // `log_tree_diff()` tests `opt->remerge_diff` *before* `opt->separate_merges`
    // (log-tree.c:1134 vs 1146), so a merge under `--remerge-diff` gets the one
    // remerge record rather than the per-parent repetition `set_remerge_diff()`'s
    // own `set_separate()` would otherwise ask for.
    let separate_merges =
        !remerge && diff_merges == DiffMerges::Separate && (all_need_diff || merges_need_diff);
    // `rev->always_show_header`: `cmd_log()` sets it, `cmd_whatchanged()` leaves
    // it to `--always`, and `cmd_log_init_finish()` clears it for a pickaxe,
    // `--diff-filter` or `--follow` whatever was asked (builtin/log.c:333-335).
    let always_show_header = (flavor != Flavor::WhatChanged || always_opt)
        && !has_pickaxe
        && patch_opts.diff_filter.is_none()
        && !follow;
    // `--no-commit-id` moves the header behind the diff (see the record assembly
    // below). Under `--graph` the diff ahead of the header is drawn with
    // `graph_padding_line()` before the commit row, which [`render_graph`] does
    // not lay out.
    if no_commit_id && graph {
        bail!("`--no-commit-id` with `--graph` is not ported");
    }
    // The parents each commit's diff is taken against: the walked ones, or the
    // `--full-diff` saved ones where the display list was rewritten.
    let diff_nodes: std::borrow::Cow<'_, [Node]> = match saved_parents.is_empty() {
        true => std::borrow::Cow::Borrowed(&nodes),
        false => std::borrow::Cow::Owned(
            nodes
                .iter()
                .map(|n| {
                    let mut n = n.clone();
                    if let Some(parents) = saved_parents.get(&n.id) {
                        n.parents = parents.clone();
                    }
                    n
                })
                .collect(),
        ),
    };
    // `opt->shown_dashes` across records: `next_commentary_block()` raises it when a
    // mail format fences its notes (log-tree.c:685-693, :893-898), and only
    // `log_tree_diff_flush()` lowers it (log-tree.c:929). `log_tree_diff()` reaches
    // that flush for a root under `show_root_diff`, a non-merge when
    // `all_need_diff`, and a merge only through `-m`/`--diff-merges=first-parent`'s
    // per-parent loop or `do_remerge_diff()`, never through `do_diff_combined()`
    // (log-tree.c:1188-1268); `-L` always flushes. A record that is not flushed
    // finds the flag the previous record left.
    if matches!(pretty, Pretty::Email | Pretty::MboxRd) && !notes_trees.is_empty() {
        let mut shown_dashes = false;
        let mut fence_shown = Vec::with_capacity(diff_nodes.len());
        for node in diff_nodes.iter() {
            let flushed = line_level
                || match node.parents.len() {
                    0 => all_need_diff && show_root,
                    1 => all_need_diff,
                    n => {
                        (all_need_diff || merges_need_diff)
                            && ((remerge && n == 2)
                                || (!remerge && matches!(diff_merges, DiffMerges::Separate | DiffMerges::FirstParent)))
                    }
                };
            if flushed {
                shown_dashes = false;
            }
            fence_shown.push(shown_dashes);
            if (flushed || always_show_header) && mail_notes_shown_dashes(&repo, &notes_trees, &pretty, node.id)? {
                shown_dashes = true;
            }
        }
        entries.params.fence_shown = fence_shown;
    }
    let records: Vec<(usize, Option<ObjectId>, Option<ObjectId>)> = diff_nodes
        .iter()
        .enumerate()
        .flat_map(|(ni, n)| {
            if separate_merges && n.parents.len() > 1 {
                // `-S`/`-G`: each iteration of `log_tree_diff()`'s `for (;;)` loop
                // flushes its own queue, so `diffcore_pickaxe()` rejected some of
                // these parents and kept others. The rejected ones produced no
                // record at all — `always_show_header` is off under a pickaxe
                // (`cmd_log_init_finish()`), so there is not even a bare header.
                n.parents
                    .iter()
                    .filter(|p| {
                        pickaxe_merge_parents
                            .as_ref()
                            .is_none_or(|hits| hits.contains(&(n.id, **p)))
                    })
                    .map(|p| (ni, Some(*p), Some(*p)))
                    .collect::<Vec<_>>()
            } else {
                vec![(ni, n.parents.first().copied(), None)]
            }
        })
        .collect();

    // `log_tree_commit()`'s `shown`, carried across the per-parent records of one
    // merge: `log_tree_diff()` returns whatever the `for (;;)` loop's flushes
    // reported, and only when *none* of them showed anything does the
    // `always_show_header` fallback print a single parentless header.
    let mut merge_shown_any = false;
    // `--check`'s attribute checks, one stack apiece for the whole walk as git keeps
    // each `static struct attr_check` (attr.c:910-918).
    let mut check_attrs = super::diff::AttrChecks::new(&repo);
    // `log_tree_commit()` prints `"\n%s\n"` with the break bar ahead of a commit
    // that is not linear — or, in `--reverse`'s output stage, behind it
    // (log-tree.c:1188-1197) — straight to the file, outside any line prefix.
    let write_break = |stdout: &mut crate::cstdio::Block, bar: &str| -> Result<()> {
        write!(stdout, "\n{bar}\n")?;
        Ok(())
    };
    for (ri, (ni, diff_parent, from)) in records.iter().copied().enumerate() {
        // The diff side of the record; the header renders from `nodes[ni]`.
        let node = &diff_nodes[ni];
        // One slot buys a commit, whose merge may be several records.
        if print_limit.is_some_and(|n| printed >= n) && printed_last != Some(ni) {
            break;
        }
        if let Some(bar) = break_bar.as_deref() {
            let first_record = ri == 0 || records[ri - 1].0 != ni;
            if first_record {
                let broken_before = match reverse {
                    false => linear.get(ni) == Some(&false),
                    true => ni > 0 && linear.get(ni - 1) == Some(&false),
                };
                if broken_before {
                    write_break(&mut stdout, bar)?;
                }
            }
        }
        // `do_remerge_diff()` (log-tree.c:1134-1142): a two-parent merge is re-merged
        // and its result tree takes the place of the parent this record diffs
        // against; an octopus is skipped with a warning instead.
        let remerge_here = match remerge && node.parents.len() > 1 {
            false => None,
            true if node.parents.len() > 2 => Some(super::show::Remerge::Octopus),
            true => Some(super::show::remerge_side(&repo, node.parents[0], node.parents[1], remerge_abbrev)?),
        };
        let octopus_here = matches!(remerge_here, Some(super::show::Remerge::Octopus));
        // `diff_tree_oid(&res.tree->object.oid, oid, "", &opt->diffopt)`
        // (log-tree.c:1076) — the left side is the re-merged tree, not a commit.
        // `setup_additional_headers()` keeps only the notices whose path the
        // pathspec matches, and drops the map when none do (log-tree.c:1000-1007).
        let (diff_parent, remerge_headers): (Option<ObjectId>, Vec<(Vec<u8>, Vec<String>)>) =
            match &remerge_here {
                Some(super::show::Remerge::Diff { tree, headers }) => {
                    let kept = match diff_pathspecs.is_empty() {
                        true => headers.clone(),
                        false => {
                            let specs = PathspecMatcher::new(&repo, &diff_pathspecs)?;
                            headers.iter().filter(|(p, _)| specs.matches(p)).cloned().collect()
                        }
                    };
                    (Some(*tree), kept)
                }
                _ => (diff_parent, Vec::new()),
            };
        // `include_conflict_headers` (diff.c:6610-6615): the pickaxe and a
        // `--diff-filter` take the conflict notices — and the empty queue they would
        // have rescued — back out.
        let show_conflict_headers = !has_pickaxe && patch_opts.diff_filter.is_none();
        // `opt->combine_merges` on a merge: `log_tree_diff()` hands this record to
        // `do_diff_combined()` (log-tree.c:1064-1065) instead of the per-parent loop,
        // so it is `diff_tree_combined()` that renders it.
        let combined_record = node.parents.len() > 1
            && !remerge
            && matches!(diff_merges, DiffMerges::Combined | DiffMerges::DenseCombined);
        // combine-diff.c:1495-1497, ahead of this record's header.
        if combined_record && !patch_opts.ignore_lines.is_empty() {
            return Err(crate::fatal::die(super::diff::COMBINED_IGNORE_LINES));
        }
        // `--graph` with `-S`/`-G`: git walked this commit and ran `graph_update()`
        // on it, then `log_tree_commit()` found nothing to print. The row is
        // dropped but the columns still move — the gap is what the `...` skip row
        // in [`render_graph`] marks. Only `--graph` gets here: every other path
        // dropped the commit from the list outright.
        if pickaxe_shown.as_ref().is_some_and(|hits| !hits.contains(&node.id)) {
            push_graph_block(&mut blocks, ni, None, &line_prefix);
            continue;
        }
        // Whether this record produced a diff queue; `whatchanged` prints nothing for
        // a commit that did not.
        let mut record_has_diff = false;
        // `log_tree_diff_flush()` reached its `diff_queue_is_empty()` test and it
        // came back true, which is its `return 0` — no header, no diff. Distinct
        // from `!record_has_diff`, which is also what an `-s` record looks like:
        // there the queue was never asked about, so the flush still ran.
        let mut record_queue_empty = false;
        // `--no-commit-id`: the record's diff output, printed ahead of the header.
        let mut diff_before_header: Vec<u8> = Vec::new();
        // The span of the record (`block`, or `diff_before_header` under
        // `--no-commit-id`) holding a two-way patch the painter already prefixed:
        // see [`super::diff::PatchOpts::line_prefix`].
        let mut painted: Option<(usize, usize)> = None;
        // The spans of the same buffer holding a combined patch's bare `printf()`
        // lines, which take neither `--line-prefix` nor a `--graph` row: see
        // [`super::diff::combined_bare_spans`].
        let mut bare: Vec<(usize, usize)> = Vec::new();
        // `--no-commit-id`: whether this record ends in `log_tree_commit()`'s
        // header. A per-parent `-m` record owes it only after the last parent.
        let mut header_owed = true;
        if walk_only {
            let Pretty::User(fmt) = &pretty else { unreachable!() };
            let mut block: Vec<u8> = Vec::new();
            expand_walk_only(&mut block, fmt, node, abbrev_commit, &abbrev_cache, &repo);
            // The record is still converted out of UTF-8 (pretty.c:2026-2046).
            user_format_to_output_encoding(&mut block, &output_encoding);
            if terminator && !empty_user_format {
                block.push(rec_term);
            }
            if graph {
                let term = terminator && !empty_user_format;
                push_graph_block(&mut blocks, ni, Some(GraphBlock::message_only(block, term)), &line_prefix);
                continue;
            }
            let mut piece: Vec<u8> = Vec::new();
            if !terminator && !first {
                piece.push(rec_term);
            }
            piece.extend_from_slice(&block);
            first = false;
            let piece = super::diff::apply_line_prefix(piece, &line_prefix);
            if let Err(e) = stdout.write_all(&piece) {
                if e.kind() == std::io::ErrorKind::BrokenPipe {
                    crate::sigpipe::exit_broken_pipe();
                }
                return Err(e.into());
            }
            continue;
        }
        let entry = match from {
            None => match entries.get(&repo, &nodes, ni, &abbrev_cache) {
                // `show_log()` has written what it takes from the id by then.
                Err(e) if !graph && e.downcast_ref::<UnreadableCommit>().is_some() => {
                    let mut piece: Vec<u8> = Vec::new();
                    if !terminator && !first {
                        piece.push(rec_term);
                    }
                    piece.extend(show_log_head(&repo, nodes[ni].id, &pretty, abbrev_commit));
                    let piece = super::diff::apply_line_prefix(piece, &line_prefix);
                    let _ = stdout.write_all(&piece).and_then(|()| stdout.flush());
                    return Err(e);
                }
                entry => entry?,
            },
            // A per-parent `-m` record is rendered on its own: the batched window has
            // one slot per commit and no room for the ` (from <oid>)` insert.
            Some(parent) => {
                entry_block_from(&repo, &nodes[ni], &entries.params, &abbrev_cache, Some(parent), false)?
            }
        };
        // Where `show_log()` stops and `log_tree_diff_flush()` takes over. Under
        // `--graph` that hand-over is where the graph's remaining rows are drained
        // (`graph_show_commit_msg`), so the split has to survive into
        // [`render_graph`]; everything appended below is diff output. `msg_len` ends
        // `msgbuf`, ahead of the terminator, and `head_len` begins it.
        let Entry { text: mut block, mut head_len, term: mut msg_term } = entry;
        let mut msg_len = block.len() - usize::from(msg_term);
        // What git has written of this record when `diff_flush()` reads its first blob, for
        // [`log_flavored`]: `show_log()`, and the separator `log_tree_diff_flush()` writes after
        // it for a format that is not `oneline` and a flush that prints (log-tree.c:939-967).
        // Under `--no-commit-id` there is neither. Only the stat formats, the patch and `--check` read blobs there;
        // `--check` also asks `whitespace_rule()`, whose `die()` comes after the same output.
        *shown = None;
        let reads_blobs = emit_patch || check || patch_opts.program_judges() || ((stat || numstat || shortstat) && !name_only && !name_status);
        // Under `-L` only the patch reads a blob here: the walk read the rest before
        // `show_log()`, and the patch asks `whitespace_rule()` once it has.
        if reads_blobs && !graph && (!line_level || emit_patch) && !probe_queue {
            let mut head: Vec<u8> = Vec::new();
            if !no_commit_id {
                if !terminator && !first {
                    head.push(rec_term);
                }
                head.extend_from_slice(&block);
                if !matches!(pretty, Pretty::Oneline) && !empty_user_format && !no_output_bit {
                    let dashes =
                        stat && emit_patch && !mail_notes_shown_dashes(&repo, &notes_trees, &pretty, node.id)?;
                    head.extend_from_slice(if dashes { b"---\n" } else { b"\n" });
                }
            }
            *shown = Some(super::diff::apply_line_prefix(head, &line_prefix));
        }

        // `log_tree_diff` short-circuits under `-L`: it flushes the pairs
        // `line_log_queue_pairs()` produced and returns, so neither the merge rule
        // nor `log.showRoot` applies — a surviving merge simply has no pairs, and a
        // root commit's creation pair is shown like any other.
        if line_level {
            let pairs = line_log_pairs.get(&node.id).map(Vec::as_slice).unwrap_or(&[]);
            let mut diff: Vec<u8> = Vec::new();
            if name_status {
                for (pair, _) in pairs {
                    let (status, path) = line_log_name_status(pair);
                    diff.push(status);
                    diff.push(b'\t');
                    diff.extend_from_slice(path);
                    diff.push(b'\n');
                }
            } else if name_only {
                for (pair, _) in pairs {
                    diff.extend_from_slice(&pair.path);
                    diff.push(b'\n');
                }
            } else {
                // `--raw` under `-L`, which git 2.55 renders from the same pair
                // queue as `--name-status` and through the ordinary
                // `diff_flush_raw()`: `:<old mode> <new mode> <old sha> <new sha>
                // <status>\t<path>`. Verified against git 2.55.0 on the corpus's
                // `Shape::Whitespace`, including `--abbrev=<n>` and `-z`.
                //
                // The letter and path are `line_log_name_status()`'s — the queued
                // `diff_filepair_dup()` carries no rename flag, so a pair whose
                // sides name different files still reports `M` against its
                // pre-image path, and no `R<score>` field is ever written.
                if raw {
                    let files: Vec<FileChange> = pairs
                        .iter()
                        .map(|(pair, _)| {
                            let (status, path) = line_log_name_status(pair);
                            FileChange {
                                path: path.to_vec(),
                                status,
                                added: 0,
                                deleted: 0,
                                is_binary: false,
                                old_size: 0,
                                new_size: 0,
                                source: None,
                                score: 0,
                                old_side: pair.old.map(|(id, kind)| (line_log::kind_mode(kind), id)),
                                new_side: pair.new.map(|(id, kind)| (line_log::kind_mode(kind), id)),
                                judged: (false, false),
                            }
                        })
                        .collect();
                    // `strip_prefix()` reaches the raw writer here as everywhere
                    // else, so `--relative` shortens these names too.
                    let rel = patch_opts.relative.as_deref().unwrap_or("");
                    emit_raw(&repo, &mut diff, &files, z, rel)?;
                }
                // `--raw -p` prints both, in that order, with a blank line between
                // — the one `dump_diff_hacky()` writes before its own output.
                if emit_patch && !pairs.is_empty() {
                    if !diff.is_empty() {
                        diff.push(b'\n');
                    }
                    // A `whitespace_rule()` lookup that dies leaves what `diff_flush()` wrote of
                    // this record's diff ahead of it out.
                    let patch = super::diff::line_range_patch(&repo, &mut check_attrs, pairs, 3, &patch_opts)
                        .map_err(|e| match e.downcast_ref::<super::diff::DiedInFlush>() {
                            Some(died) => {
                                let mut written = diff.clone();
                                written.extend_from_slice(&died.written);
                                super::diff::died_in_flush(crate::fatal::die(e.to_string()), written)
                            }
                            None => e,
                        })?;
                    diff.extend_from_slice(&patch);
                }
            }
            if no_commit_id {
                // `log_tree_diff_flush()` skips `show_log()` (log-tree.c:939) and
                // `log_tree_diff()` returns `!opt->loginfo`, i.e. nothing shown
                // (log-tree.c:1108-1112), so the header follows the diff.
                diff_before_header = diff;
            } else if !diff.is_empty() {
                // A merge's combined diff is separated from the header even under
                // `oneline`, which is the one format that otherwise runs the patch
                // straight on: `show_combined_diff()` writes the blank line itself.
                let combined_here = node.parents.len() > 1
                    && matches!(diff_merges, DiffMerges::Combined | DiffMerges::DenseCombined);
                // ```c
                // if ((opt->diffopt.output_format & ~DIFF_FORMAT_NO_OUTPUT) &&
                //     opt->verbose_header &&
                //     opt->commit_format != CMIT_FMT_ONELINE &&
                //     !commit_format_is_empty(opt->commit_format)) {
                // ```
                //
                // (log-tree.c:941-944.) `commit_format_is_empty()` tests the format
                // *string* — `CMIT_FMT_USERFORMAT` with nothing in it — not the
                // record it produced. A format whose expansion happened to come out
                // empty (`%N` on a commit with no note, `%d` on an undecorated one)
                // is still separated from its diff.
                if (!matches!(pretty, Pretty::Oneline) || combined_here) && !empty_user_format {
                    block.push(b'\n');
                }
                block.extend_from_slice(&diff);
            }
        }
        // `log_tree_diff()`'s early returns, in order (log-tree.c:1103-1152):
        //
        // ```c
        // int all_need_diff = opt->diff || opt->diffopt.flags.exit_with_status;
        // if (!all_need_diff && !opt->merges_need_diff)
        //         return 0;
        // ...
        // is_merge = parents && parents->next;
        // if (!is_merge && !all_need_diff)
        //         return 0;
        // if (!parents) { if (opt->show_root_diff) { … } return !opt->loginfo; }
        // if (is_merge) { … if (opt->separate_merges) { … } else return 0; }
        // ```
        //
        // So a merge needs a `--diff-merges` mode (`separate_merges` or
        // `combine_merges`) *and* one of the two diff flags; every other commit,
        // root included, needs only `all_need_diff`, and a root additionally obeys
        // `log.showRoot`. That is why `git whatchanged --first-parent` emits no
        // record at all for a merge: `cmd_whatchanged` installs no tweak, so the
        // mode stays `off`.
        // `DIFF_FORMAT_NO_OUTPUT` renders nothing, but `log_tree_diff_flush()` still
        // builds and tests the pair queue — and its answer is what decides whether
        // `whatchanged` prints the commit at all. So the queue is still walked
        // under `-s`/`-q`; only the rendering is skipped.
        // An octopus under `--remerge-diff` never reaches `do_remerge_diff()`: it
        // prints the header, then the warning, then `return 1` (log-tree.c:1135-1141),
        // so no queue is built and no format runs.
        // A per-parent `separate` record is the other shape that needs the queue
        // under `-s`/`-q`: the ` (from <oid>)` header is written by
        // `log_tree_diff_flush()` *after* its `diff_queue_is_empty()` test
        // (log-tree.c:931-940), so the queue is what decides whether the record
        // exists — and `git log -s --diff-merges=separate` names only the parents
        // the merge really differs against.
        else if !octopus_here
            && (want_names || emit_patch || probe_queue || check || exit_code || from.is_some())
            && if node.parents.len() > 1 {
                (all_need_diff || merges_need_diff) && diff_merges != DiffMerges::Off
            } else {
                all_need_diff && (show_root || !node.parents.is_empty())
            }
        {
            // `log_tree_diff_flush()` runs `diffcore_std()` before `show_log()`
            // (log-tree.c), so a commit whose diff cannot be completed prints no
            // header at all — the whole record is replaced by the `fatal`.
            if prefetch_pairs {
                prefetch_diff_pairs(&repo, node.id, diff_parent, path_limit.as_mut())?;
            }
            let mut diff: Vec<u8> = Vec::new();
            // `diff_flush()`'s `separator` counter: raised by the raw/name loop, by
            // the count-format block and by a non-empty `--summary`, and read once by
            // the patch format to decide whether a blank line precedes it. It is not
            // "the buffer is non-empty" — `show_dirstat()` writes without raising it
            // (diff.c:7238 sits outside the block that does), so `--dirstat -p` runs
            // the patch straight on.
            let mut separator = false;
            // Where in `diff` the painter-prefixed patch sits.
            let mut painted_diff: Option<(usize, usize)> = None;
            // Where in `diff` a combined patch's bare `printf()` lines sit.
            let mut bare_diff: Vec<(usize, usize)> = Vec::new();
            // `log_tree_diff_flush()` separates the message from the diff whenever the
            // pair queue is non-empty, even for a format that has nothing to say about
            // those pairs (`--summary` over a plain content change).
            let mut queue_nonempty = false;
            // The paths `diffcore_pickaxe()` left in the queue, which the patch is
            // rendered from. Empty and unused when no pickaxe ran.
            let mut pickaxe_paths: Vec<String> = Vec::new();
            // The paths a *combined* merge's own scan is left with once the pickaxe
            // has had its say. `None` when nothing narrows the combined path set;
            // `Some(vec![])` when the narrowing left nothing, which is not the same
            // thing — an empty pathspec means "no limit".
            let mut combined_paths: Option<Vec<String>> = None;
            if want_names || probe_queue || check || exit_code || has_pickaxe || from.is_some() {
                // `--name-only`/`--name-status` are the reported format when
                // present; git suppresses the count formats in that case, so the
                // blob reads they need are skipped too.
                let count_formats = (stat || numstat || shortstat) && !name_only && !name_status;
                // The record was rendered by a worker, which kept nothing; the
                // count formats need the commit itself for its tree.
                let commit = repo.find_object(node.id)?.try_into_commit()?;
                // `-- <pathspec>` limits what the name/stat formats report, not just
                // which commits reach them, and it limits the *tree diff* — so it
                // goes in ahead of rename detection, where git puts it.
                // `--follow` limits each commit by the name the file had there.
                let mut followed = match &node.follow_path {
                    Some(path) => Some(PathspecMatcher::new(&repo, &[path.to_string()])?),
                    None => None,
                };
                // `--follow` is the exception: its record is the rename *pair*
                // (`R100 a.txt renamed.txt`), so both sides have to survive into
                // rename detection and the limit is applied to the result instead.
                //
                // Only when `diff_might_be_rename()` finds a creation in the queue
                // the followed name limits, though (tree-diff.c): otherwise
                // `try_to_follow_renames()` never runs and that limited queue is the
                // record — which is how `-R` reports the followed file's deletion
                // rather than a rename nobody asked for.
                let follow_search = match followed.as_mut() {
                    Some(m) => {
                        let probe = super::diff::PatchOpts {
                            renames: Some(0),
                            break_opt: -1,
                            find_copies_harder: false,
                            ..patch_opts.clone()
                        };
                        collect_changes(
                            &repo,
                            &commit,
                            diff_parent,
                            false,
                            &super::diff::PatchOpts::default(),
                            Some(&probe),
                            Some(m),
                            None,
                        )?
                        .iter()
                        .any(|f| f.status == b'A')
                    }
                    None => false,
                };
                let pre = match followed.as_mut() {
                    Some(_) if follow_search => None,
                    Some(m) => Some(m),
                    None => path_limit.as_mut(),
                };
                // `try_to_follow_renames()` (tree-diff.c:631-640) does not reuse the
                // command's diffcore settings for the pair it goes looking for: it
                // builds its own `diff_options` with `flags.find_copies_harder = 1`,
                // keeps only `opt->rename_score` and `opt->break_opt` from the command
                // line, and the pair it finds replaces the queue outright
                // (`q->queue[0] = choice; q->nr = 1;`) with `found_follow = 1` telling
                // `diffcore_std()` to leave the rename information alone. So the entry
                // `--follow` reports is that pair's own status, which is `C` — not `R`
                // — whenever the file it came from is still there: `git log --follow
                // --name-status c.txt` reported `C100 d.txt c.txt` for the commit that
                // copied `d.txt`, where the command's own settings (plain `-M`, no
                // harder pass) can only see an addition.
                let follow_opts = follow_search.then(|| super::diff::PatchOpts {
                    find_copies_harder: true,
                    renames: Some(super::diffcore_rename::DETECT_COPY),
                    // `repo_diff_setup()` leaves `rename_limit` at -1 (diff.c:5128), so the pass
                    // takes `diff.renameLimit` (:5317-5318), never the command's `-l<n>`.
                    rename_limit: -1,
                    ..patch_opts.clone()
                });
                // A combined merge runs its passes on `diff_tree_combined()`'s copy of the
                // options (`diffopts = *opt`, combine-diff.c:1518), so the rename limit they
                // hit never reaches `diff_warn_rename_limit()`.
                let mut combined_warn = super::diffcore_rename::Warnings::default();
                let warn_slot = match combined_record {
                    true => &mut combined_warn,
                    false => &mut rename_warn,
                };
                let mut files = collect_changes(
                    &repo,
                    &commit,
                    diff_parent,
                    count_formats || patch_opts.counts_report(),
                    &patch_opts,
                    Some(follow_opts.as_ref().unwrap_or(&patch_opts)),
                    pre,
                    Some(warn_slot),
                )?;
                if count_formats {
                    let drivers = match diff_drivers.as_mut() {
                        Some(d) => d,
                        None => diff_drivers.insert(super::cat_file::Textconv::new(&repo)?),
                    };
                    apply_diff_drivers(&repo, drivers, &mut files, &patch_opts)?;
                }
                if let Some(m) = followed.as_mut() {
                    files.retain(|f| m.matches(&f.path));
                }
                // `--relative[=<path>]`'s *narrowing* half (`diff_queue()`'s prefix
                // test, diff.c:7630), which every format sees. The *shortening* half
                // is `strip_prefix()` (diff.c:5009) and is applied per format below,
                // because `diff_summary()` and `show_dirstat()` do not call it.
                if let Some(prefix) = &patch_opts.relative {
                    files.retain(|f| f.path.starts_with(prefix.as_bytes()));
                }
                // `diffcore_apply_filter()`: the name and stat formats report the
                // same filtered queue the patch renders.
                if let Some(filter) = &patch_opts.diff_filter {
                    super::diff::retain_diff_filter(filter, &mut files, |f| (f.status, f.score));
                }
                // `diffcore_pickaxe()` munges the queue itself, so every format below
                // sees only the pairs that matched — `git log -Sfoo --raw` names the
                // file that changed its occurrence count, not the whole commit. This
                // runs inside `diffcore_std()`, i.e. before the whitespace re-render
                // and before the queue is tested for emptiness.
                if let Some(px) = &pickaxe {
                    pickaxe_filter_files(&repo, px, &mut files)?;
                }
                // `-G` is `diff_grep()`, which tests each pair's *own* change text
                // rather than its blobs — but it sits in the same `diffcore_std()`
                // slot, so the queue it leaves behind is the one every format below
                // renders.
                if let Some(re) = &pickaxe_g_re {
                    grep_filter_files(&repo, re, pickaxe_all, patch_opts.text, &mut files)?;
                }
                if has_pickaxe {
                    // Both sides of a rename, since limiting the tree diff to the
                    // destination alone would hide the deletion the pair needs.
                    pickaxe_paths = files
                        .iter()
                        .flat_map(|f| {
                            std::iter::once(f.path.clone()).chain(f.source.iter().cloned())
                        })
                        .map(|p| String::from_utf8_lossy(&p).into_owned())
                        .collect();
                }
                // A combined merge is not rendered from this queue at all —
                // `diff_tree_combined()` builds its own path list — so the pickaxe
                // reaches it a different way, and the way depends on the kind:
                //
                //   * `-S`/`-G` raise `need_generic_pathscan` (combine-diff.c:1547-1553),
                //     which abandons the all-trees-at-once scan for
                //     `find_paths_generic()` (combine-diff.c:1380-1423): one ordinary
                //     `diff_tree_oid(parent_i, commit)` + `diffcore_std()` per parent,
                //     folded together by `intersect_paths()`. The combined section
                //     therefore covers only the paths *every* parent's filtered queue
                //     still names — which is why `git log --cc -S<needle>` on a merge
                //     whose resolution does not move the needle prints the header, the
                //     blank line, and no diff at all.
                //   * `--find-object` is masked out of that test
                //     (`& ~DIFF_PICKAXE_KIND_OBJFIND`, combine-diff.c:1552), so it keeps
                //     the multitree scan and is filtered afterwards by
                //     `combined_objfind()` (combine-diff.c:1468-1489), which keeps a
                //     path whose result-side *or any parent-side* id is a needle
                //     (`match_objfind`, combine-diff.c:1454-1466). A path's parent-side
                //     id is what the two-way diff against that parent calls its old
                //     side, so the union of the per-parent hits is that same set.
                //
                // Parent 0's queue is `files`, already built and filtered above.
                if combined_record && has_pickaxe {
                    let objfind = matches!(
                        pickaxe.as_ref().map(|p| &p.kind),
                        Some(super::diff_pairs::PickaxeKind::ObjFind(_))
                    );
                    let mut set: HashSet<Vec<u8>> = files.iter().map(|f| f.path.clone()).collect();
                    for parent in node.parents.iter().skip(1) {
                        let mut limit = match diff_pathspecs.is_empty() {
                            true => None,
                            false => Some(PathspecMatcher::new(&repo, &diff_pathspecs)?),
                        };
                        let mut other = collect_changes(
                            &repo,
                            &commit,
                            Some(*parent),
                            count_formats || patch_opts.counts_report(),
                            &patch_opts,
                            Some(&patch_opts),
                            limit.as_mut(),
                            Some(&mut combined_warn),
                        )?;
                        if let Some(prefix) = &patch_opts.relative {
                            other.retain(|f| f.path.starts_with(prefix.as_bytes()));
                        }
                        if let Some(filter) = &patch_opts.diff_filter {
                            super::diff::retain_diff_filter(filter, &mut other, |f| (f.status, f.score));
                        }
                        if let Some(px) = &pickaxe {
                            pickaxe_filter_files(&repo, px, &mut other)?;
                        }
                        if let Some(re) = &pickaxe_g_re {
                            grep_filter_files(&repo, re, pickaxe_all, patch_opts.text, &mut other)?;
                        }
                        let here: HashSet<Vec<u8>> = other.into_iter().map(|f| f.path).collect();
                        match objfind {
                            true => set.extend(here),
                            false => set.retain(|p| here.contains(p)),
                        }
                    }
                    combined_paths = Some(
                        set.into_iter().map(|p| String::from_utf8_lossy(&p).into_owned()).collect(),
                    );
                }
                // `diff_flush()` (diff.c:7210): under a whitespace rule the queue is
                // re-rendered quietly first and every pair whose patch came out empty
                // is dropped, so the raw, name and stat formats never mention a file
                // whose only change was whitespace — nor does the separator appear.
                // The queue is tested for emptiness *before* the quiet flush, so a
                // commit whose only change is whitespace still separates its message
                // from the (empty) diff.
                queue_nonempty = !files.is_empty();
                // `diff_queue_is_empty()` (diff.c:6607-6620): conflict headers make a
                // queue non-empty on their own, so a remerge whose only finding is a
                // notice still separates its message from the diff.
                if show_conflict_headers && !remerge_headers.is_empty() {
                    queue_nonempty = true;
                }
                let combined_merge = node.parents.len() > 1
                    && matches!(diff_merges, DiffMerges::Combined | DiffMerges::DenseCombined);
                // The pairs of the queue the raw, name and check formats list, when an external
                // program had a say in them, and what it died of.
                let mut asked: Option<Vec<FileChange>> = None;
                let mut asked_died: Option<anyhow::Error> = None;
                if patch_opts.program_judges() && !combined_merge && !files.is_empty() {
                    let lists = raw || name_only || name_status || check;
                    if lists || no_output_bit {
                        let follow_queue = follow_opts.as_ref();
                        let paths: Vec<String> = match &node.follow_path {
                            Some(path) => vec![path.to_string()],
                            None if has_pickaxe => pickaxe_paths.clone(),
                            None => diff_pathspecs.clone(),
                        };
                        let reported = super::diff::commit_pairs_reported(
                            &repo,
                            &mut check_attrs,
                            node.id,
                            diff_parent,
                            follow_queue.unwrap_or(&patch_opts),
                            &paths,
                            follow_queue.is_some(),
                            !lists,
                            has_changes,
                            &|path| {
                                !patch_opts.counts_report()
                                    || files.iter().find(|f| f.path == path).is_some_and(reports_change)
                            },
                        )?;
                        has_changes |= !reported.paths.is_empty();
                        asked_died = reported.died;
                        if lists {
                            asked = Some(files.iter().filter(|f| reported.paths.contains(&f.path)).cloned().collect());
                        }
                    }
                }
                if patch_opts.hides_lines() {
                    files.retain(reports_change);
                    // `o->found_changes`, which no commit lowers again: the pairs the raw, name
                    // and check formats list raise it, and so does the first one `-s` finds
                    // (diff.c:6545-6558, 7180-7197, 7243-7253).
                    if !patch_opts.program_judges()
                        && !combined_merge
                        && (raw || name_only || name_status || check || no_output_bit && exit_code)
                    {
                        has_changes |= !files.is_empty();
                    }
                }
                // `compute_diffstat()` *assigns* it (diff.c:7576).
                if patch_opts.from_contents()
                    && !combined_merge
                    && queue_nonempty
                    && !name_only
                    && !name_status
                    && (stat || numstat || shortstat || dirstat_on && dirstat.by_line)
                {
                    has_changes = !files.is_empty();
                }
                // `o->flags.has_changes`, the `01` bit of `diff_result_code()`.
                // `diff_tree_combined()` never sets it, so `--exit-code` on a merge
                // under `-c`/`--cc` reports 0; `--check` reports through
                // `check_failed` instead, which is why `--check --exit-code` is 2
                // rather than 3.
                //
                // It is an *assignment*, not an accumulation. `diffcore_std()` ends
                //
                // ```c
                // if (diff_queued_diff.nr && !options->flags.diff_from_contents)
                //         options->flags.has_changes = 1;
                // else
                //         options->flags.has_changes = 0;
                // ```
                //
                // (diff.c:7528-7531) and runs at the top of every
                // `log_tree_diff_flush()`, so the flag carries the *last* record's
                // answer and not the disjunction of all of them.
                // `diff_result_code()` (diff.c:7550-7552) reads it once, after the
                // walk. Measured against git 2.55.0:
                //
                // ```text
                // log -p --exit-code -2, oldest of the two an empty commit   0
                // log -1 -s --diff-merges=separate --exit-code on a merge
                //     whose second parent's tree it took whole               0
                // ```
                //
                // Records git never flushes — a root commit without
                // `show_root_diff`, a combined merge, an octopus under
                // `--remerge-diff` — reach no `diffcore_std()` at all and leave the
                // flag as the previous record set it, which is why the assignment
                // sits inside the same gates the flush does.
                //
                // Under `diff_from_contents`, `diff_flush()` ends by copying `found_changes`
                // over it instead (diff.c:7264-7269), which is what the blocks above keep here
                // and the patch adds to below.
                if !combined_merge && !patch_opts.from_contents() {
                    has_changes = queue_nonempty;
                }
                // A merge under a combined mode runs `diff_tree_combined()`
                // (combine-diff.c:1600-1610) instead of `diff_flush()`, and the two
                // do not agree on block order or on what earns the separator:
                //
                // ```c
                // if (opt->output_format & (DIFF_FORMAT_RAW | DIFF_FORMAT_NAME |
                //                           DIFF_FORMAT_NAME_STATUS)) {
                //         for (p = paths; p; p = p->next)
                //                 show_raw_diff(p, num_parent, rev);
                //         needsep = 1;
                // }
                // else if (opt->output_format & STAT_FORMAT_MASK)
                //         needsep = 1;
                // ```
                //
                // The `STAT_FORMAT_MASK` formats (numstat, diffstat, shortstat,
                // dirstat, summary — combine-diff.c:1371-1375) were already written
                // by `find_paths_generic()`'s `i == 0` pass, against the *first
                // parent*, so they precede the raw block rather than follow it. And
                // `needsep` answers to the format bits alone, which is why
                // `--summary -p` on a merge with an empty summary still separates.
                if let (Some(e), false) = (asked_died.take_if(|_| !raw && !name_only && !name_status), combined_merge) {
                    return Err(super::diff::died_in_flush(e, Vec::new()));
                }
                if check {
                    // `diff_flush_checkdiff()` in place of every other format.
                    // `diff_tree_combined()` never looks at `DIFF_FORMAT_CHECKDIFF`
                    // (combine-diff.c:1600-1610), so a merge under `-c`/`--cc`
                    // reports nothing at all — only the separator its own header
                    // block already wrote.
                    if !combined_merge {
                        check_failed |= super::diff::commit_check(
                            &repo,
                            &mut check_attrs,
                            &mut diff,
                            node.id,
                            diff_parent,
                            &patch_opts,
                            &diff_pathspecs,
                            patch_opts.from_contents().then(|| listed_names(asked.as_deref().unwrap_or(&files))).as_ref(),
                        )?;
                    }
                } else if combined_merge {
                    let rel = patch_opts.relative.as_deref().unwrap_or("");
                    let (fsep, fend) = if z { (0u8, 0u8) } else { (b'\t', b'\n') };
                    if !name_only && !name_status {
                        if numstat {
                            emit_numstat(&mut diff, &files, z, rel);
                        }
                        if stat {
                            emit_stat(&mut diff, &files, &stat_widths, compact_summary, rel, &patch_opts.colors)?;
                        }
                        if shortstat {
                            emit_shortstat(&mut diff, &files)?;
                        }
                        if dirstat_on {
                            super::diff::commit_dirstat(
                                &repo,
                                node.id,
                                diff_parent,
                                &patch_opts,
                                path_limit.as_mut(),
                                &dirstat,
                                &mut diff,
                            )?;
                        }
                        if summary {
                            emit_summary(&mut diff, &files);
                        }
                        if numstat || stat || shortstat || dirstat_on || summary {
                            separator = true;
                        }
                    }
                    // `find_paths_generic()`/`combined_objfind()` have already had
                    // their say about which paths survive; every block below reports
                    // the narrowed list, and nothing at all when it came out empty.
                    let (combined_limit, merge_hdr) =
                        combined_scope(&combined_hdr, combined_paths.as_deref(), &diff_pathspecs);
                    if combined_paths.as_ref().is_some_and(|v| v.is_empty()) {
                    } else if raw {
                        diff.extend_from_slice(&super::diff::merge_combined_raw(
                            &repo,
                            node.id,
                            &node.parents,
                            combined_limit,
                            crate::abbrev::configured_abbrev(&repo, repo.object_hash().len_in_hex())
                                .max(MINIMUM_ABBREV),
                            z,
                            true,
                            combined_all_paths,
                            merge_hdr.scan.as_ref(),
                        )?);
                        separator = true;
                    } else if name_only || name_status {
                        for (path, letters, names) in super::diff::merge_combined_names(
                            &repo,
                            node.id,
                            &node.parents,
                            combined_limit,
                            combined_all_paths,
                            merge_hdr.scan.as_ref(),
                        )? {
                            if name_status {
                                diff.extend_from_slice(letters.as_bytes());
                                diff.push(fsep);
                            }
                            // `show_raw_diff()` prints each parent's name for the path
                            // before the result's, under either name format
                            // (combine-diff.c:1268-1274).
                            if combined_all_paths {
                                for name in &names {
                                    diff.extend_from_slice(&name_field(name, z));
                                    diff.push(fsep);
                                }
                            }
                            diff.extend_from_slice(&name_field(&path, z));
                            diff.push(fend);
                        }
                        separator = true;
                    }
                } else {
                    // `diff_flush()`'s fixed order: the raw/name loop first, then the
                    // count formats. `--raw` does not displace them, so `--raw --stat`
                    // prints both.
                    // `strip_prefix()`'s reach (diff.c:5009): the raw, name and stat
                    // writers, and the patch. Not `--summary`, not `--dirstat` —
                    // neither calls it, so both keep the repository-root name.
                    let rel = patch_opts.relative.as_deref().unwrap_or("");
                    let listed = asked.as_deref().unwrap_or(&files);
                    if raw {
                        emit_raw(&repo, &mut diff, listed, z, rel)?;
                        separator = true;
                    }
                    let (fsep, fend) = if z { (0u8, 0u8) } else { (b'\t', b'\n') };
                    if name_status {
                        for f in listed {
                            diff.push(f.status);
                            // `diff_flush_name_status()`: a rename carries its similarity
                            // index and names both paths. Every name goes out through
                            // `write_name_quoted()`.
                            if let Some(source) = &f.source {
                                diff.extend_from_slice(format!("{:03}", f.score).as_bytes());
                                diff.push(fsep);
                                diff.extend_from_slice(&name_field(shorten_path(source, rel), z));
                            }
                            diff.push(fsep);
                            diff.extend_from_slice(&name_field(shorten_path(&f.path, rel), z));
                            diff.push(fend);
                        }
                        separator = true;
                    } else if name_only {
                        for f in listed {
                            diff.extend_from_slice(&name_field(shorten_path(&f.path, rel), z));
                            diff.push(fend);
                        }
                        separator = true;
                    }
                    // The pairs ahead of the one the program died on are out.
                    if let Some(e) = asked_died {
                        return Err(super::diff::died_in_flush(e, super::diff::apply_line_prefix(diff, &line_prefix)));
                    }
                    if !name_status && !name_only {
                        // git stacks the count formats in a fixed order: numstat, then
                        // the full stat block, then a bare shortstat summary if stat did
                        // not already print one.
                        if numstat || stat || shortstat {
                            separator = true;
                        }
                        if numstat {
                            emit_numstat(&mut diff, &files, z, rel);
                        }
                        // `diff_flush()` tests the two bits separately, so
                        // `--stat --shortstat` prints the stat block and then a
                        // second summary line.
                        if stat {
                            emit_stat(&mut diff, &files, &stat_widths, compact_summary, rel, &patch_opts.colors)?;
                        }
                        if shortstat {
                            emit_shortstat(&mut diff, &files)?;
                        }
                        // `diff_flush()`: dirstat sits between the stat formats
                        // and the summary. Note that `show_dirstat()` is the one
                        // format writer that does *not* `separator++` (diff.c:7238 is
                        // outside the block that does), so a bare `--dirstat -p` runs
                        // the patch straight on with no blank line between them —
                        // only `--dirstat=lines`, which is emitted from inside the
                        // diffstat block at diff.c:7233, gets the separator.
                        if dirstat_on {
                            if dirstat.by_line {
                                separator = true;
                            }
                            super::diff::commit_dirstat(
                                &repo,
                                node.id,
                                diff_parent,
                                &patch_opts,
                                path_limit.as_mut(),
                                &dirstat,
                                &mut diff,
                            )?;
                        }
                        if summary {
                            let before = diff.len();
                            emit_summary(&mut diff, &files);
                            // `!is_summary_empty(q)` guards the `separator++`, so a
                            // summary with nothing to say does not earn a blank line.
                            separator |= diff.len() != before;
                        }
                    }
                }
            }
            if emit_patch {
                // `diff_flush()` has written the formats ahead of the patch, and its
                // separator, by the time the patch reads a blob (diff.c:7210-7262).
                if let Some(head) = shown.as_mut() {
                    let mut ahead = diff.clone();
                    if separator {
                        ahead.push(rec_term);
                    }
                    head.extend_from_slice(&super::diff::apply_line_prefix(ahead, &line_prefix));
                }
                // The full patch, rendered by the same pipeline as `git diff` so
                // the two agree byte-for-byte. git separates a preceding count
                // format from the patch with a blank line.
                // Under `--follow` the limit is the name the file had *at this
                // commit*, not the one on the command line — and it differs from
                // commit to commit, so the batching window (one pathspec per fill)
                // cannot serve it.
                // Same substitution `try_to_follow_renames()` makes before the patch
                // is rendered: its own pass runs with `flags.find_copies_harder = 1`
                // and the `R`/`C` pair it finds becomes the whole queue, so the patch
                // for a followed file that was *copied* is a `copy from`/`copy to`
                // patch against its source — not the `new file mode` patch the
                // command's own `-M` can see.
                let follow_patch_opts = super::diff::PatchOpts {
                    find_copies_harder: true,
                    renames: Some(super::diffcore_rename::DETECT_COPY),
                    rename_limit: -1,
                    ..patch_opts.clone()
                };
                let follow_patch: Vec<u8> = match &node.follow_path {
                    Some(path) => super::diff::commit_patches(
                        &repo,
                        &[(node.id, from.or_else(|| node.parents.first().copied()))],
                        &follow_patch_opts,
                        &[path.to_string()],
                        true,
                    )?
                    .pop()
                    .unwrap_or_default(),
                    None => Vec::new(),
                };
                // A per-parent `-m` record diffs against *that* parent, which the
                // batched window (one first-parent patch per commit) cannot serve.
                // Under a pickaxe the narrowed render below serves it instead: it
                // diffs against the same parent and knows which pairs survived.
                let separate_patch: Vec<u8> = match from.filter(|_| !has_pickaxe) {
                    Some(parent) => super::diff::commit_patches(
                        &repo,
                        &[(node.id, Some(parent))],
                        &patch_opts,
                        &diff_pathspecs,
                        false,
                    )?
                    .pop()
                    .unwrap_or_default(),
                    None => Vec::new(),
                };
                // `diffcore_pickaxe()` filters the queue, and `diff_flush()` renders
                // the *filtered* queue — the patch included. The batched window has
                // one pathspec set for the whole span and cannot serve a limit that
                // differs per commit, so a pickaxe run renders this commit on its
                // own, against the paths that survived (both sides of a rename, since
                // limiting to the destination alone would hide the deletion).
                // `diff_parent` is the parent *this record* diffs against — the same
                // one `files`, and so `pickaxe_paths`, were built from — so a
                // per-parent `-m` record is served here too, narrowed to the pairs
                // its own `log_tree_diff_flush()` left in the queue.
                let pickaxe_patch: Vec<u8> = match has_pickaxe {
                    false => Vec::new(),
                    true if pickaxe_paths.is_empty() => Vec::new(),
                    true => super::diff::commit_patches(
                        &repo,
                        &[(node.id, diff_parent)],
                        &patch_opts,
                        &pickaxe_paths,
                        false,
                    )?
                    .pop()
                    .unwrap_or_default(),
                };
                // A combined merge under a pickaxe is still a combined merge:
                // `do_diff_combined()` renders it (log-tree.c:1064-1065) and the
                // needle narrowed its *path set*, not its shape. The batched window
                // renders the unnarrowed one, so this record is rendered on its own.
                let (pickaxe_limit, pickaxe_hdr) =
                    combined_scope(&combined_hdr, combined_paths.as_deref(), &diff_pathspecs);
                let combined_pickaxe_patch: Vec<u8> = match combined_record && has_pickaxe {
                    false => Vec::new(),
                    true if combined_paths.as_ref().is_some_and(|v| v.is_empty()) => Vec::new(),
                    true => super::diff::merge_combined_patch_painted(
                        &repo,
                        node.id,
                        &node.parents,
                        pickaxe_limit,
                        // `show_patch_diff()` (combine-diff.c:1030) opens with
                        // `context = opt->context`, so a combined merge honours
                        // `-U<n>` exactly as a two-way patch does.
                        patch_opts.ctx,
                        diff_merges == DiffMerges::DenseCombined,
                        &patch_opts.colors,
                        &pickaxe_hdr,
                    )?,
                };
                // A remerge record diffs the re-merged tree against the recorded one,
                // which the batched first-parent window cannot serve.
                let remerge_patch: Vec<u8> = match remerge_here.is_some() && !octopus_here {
                    false => Vec::new(),
                    true => super::diff::commit_patches(
                        &repo,
                        &[(node.id, diff_parent)],
                        // Spliced below by the `diff --git` lines it finds, so it is
                        // painted bare and prefixed with the rest of the record.
                        &super::diff::PatchOpts { line_prefix: Vec::new(), ..patch_opts.clone() },
                        &diff_pathspecs,
                        false,
                    )?
                    .pop()
                    .unwrap_or_default(),
                };
                let p: &[u8] = match (&node.follow_path, from) {
                    _ if remerge_here.is_some() => &remerge_patch,
                    (Some(_), _) => &follow_patch,
                    (None, _) if combined_record && has_pickaxe => &combined_pickaxe_patch,
                    (None, _) if has_pickaxe => &pickaxe_patch,
                    (None, Some(_)) => &separate_patch,
                    // `context = opt->context` (combine-diff.c:1030): the window
                    // renders a merge's combined patch, which reads `-U<n>`.
                    (None, None) => patches.get(&repo, &diff_nodes, ni, patch_opts.ctx, &diff_pathspecs, &mut rename_warn)?,
                };
                if patch_opts.from_contents() {
                    has_changes |= patch_opts.patch_reported(node.id, diff_parent);
                }
                // `additional_path_headers` (diff.c:3772-3777, 7050-7096): the
                // conflict notices the re-merge recorded, spliced into the sections
                // they belong to plus a header-only section for each path that has
                // no section of its own.
                let spliced;
                let p: &[u8] = match remerge_headers.is_empty() {
                    true => p,
                    false => {
                        spliced = super::show::splice_remerge_headers(
                            p.to_vec(),
                            &remerge_headers,
                            show_conflict_headers,
                            &patch_opts.colors,
                            (&patch_opts.src_prefix, &patch_opts.dst_prefix),
                        );
                        &spliced
                    }
                };
                if !p.is_empty() {
                    // `if (separator) emit_diff_symbol(DIFF_SYMBOL_SEPARATOR)`
                    // (diff.c): the blank line is owed by the *format writers* that
                    // raised `separator`, not by whatever happens to be in the
                    // buffer — which is why a non-`lines` `--dirstat` block does not
                    // earn one.
                    if separator {
                        // `DIFF_SYMBOL_SEPARATOR` writes `o->line_termination`
                        // (diff.c:1436-1440), so under `-z` the blank line between an
                        // earlier block and the patch is a NUL instead.
                        diff.push(rec_term);
                    }
                    let at = diff.len();
                    diff.extend_from_slice(p);
                    // The two-way patch was painted with the prefix; the combined
                    // one and a re-merge's spliced patch were not.
                    if !combined_record && remerge_here.is_none() {
                        painted_diff = Some((at, diff.len()));
                    }
                    // `show_combined_header()`'s `printf("mode ")` and
                    // `show_patch_diff()`'s `printf("Binary files differ\n")`
                    // (combine-diff.c:971, :1150) bypass `diff_line_prefix()`.
                    if combined_record && node.follow_path.is_none() {
                        bare_diff = super::diff::combined_bare_spans(p)
                            .into_iter()
                            .map(|(s, e)| (at + s, at + e))
                            .collect();
                    }
                }
            }
            // A merge's combined diff is separated from the header even under
            // `oneline`, which is the one format that otherwise runs the patch
            // straight on — and it is separated even when the combined diff came
            // out *empty*, because that separator is not `log_tree_diff_flush()`'s
            // at all. `diff_tree_combined()` prints the header and the blank line
            // itself, before it has scanned a single path:
            //
            // ```c
            // show_log_first = !!rev->loginfo && !rev->no_commit_id;
            // needsep = 0;
            // if (show_log_first) {
            //         show_log(rev);
            //
            //         if (rev->verbose_header && opt->output_format &&
            //             opt->output_format != DIFF_FORMAT_NO_OUTPUT &&
            //             !commit_format_is_empty(rev->commit_format))
            //                 printf("%s%c", diff_line_prefix(opt),
            //                        opt->line_termination);
            // }
            // ```
            //
            // (combine-diff.c:1512-1522.) So `git log -c` on a merge that is
            // TREESAME to every parent still prints its header followed by a blank
            // line, and `git whatchanged -c` — whose `always_show_header` is off —
            // prints that merge too, even though `do_diff_combined()` reports it as
            // not shown.
            let combined_here = node.parents.len() > 1
                && matches!(diff_merges, DiffMerges::Combined | DiffMerges::DenseCombined);
            // `if (opt->diffopt.output_format & ~DIFF_FORMAT_NO_OUTPUT)`
            // (log-tree.c): with nothing but `NO_OUTPUT` set there is no diff to
            // separate the message from, so `-s` prints no blank line either —
            // and combine-diff's own separator carries the same
            // `output_format != DIFF_FORMAT_NO_OUTPUT` test, which `probe_queue`
            // is exactly the state of.
            // ```c
            // if ((opt->diffopt.output_format & ~DIFF_FORMAT_NO_OUTPUT) && …)
            // ```
            //
            // (log-tree.c:941.) With no output format at all — `--exit-code` on its
            // own builds the queue without asking for one — there is nothing to
            // separate the message from, so no blank line is written either.
            if no_commit_id {
                // `log_tree_diff_flush()` skips `show_log()` under
                // `revs->no_commit_id` (log-tree.c:939), and `diff_tree_combined()`
                // likewise (`show_log_first`, combine-diff.c:1512): the diff comes
                // out alone, with no separator of its own. The header follows it —
                // see the record assembly below.
                if !probe_queue && (want_names || emit_patch || check) {
                    diff_before_header = std::mem::take(&mut diff);
                    painted = painted_diff;
                    bare = bare_diff.clone();
                }
            } else if (!diff.is_empty() || queue_nonempty || combined_here)
                && !probe_queue
                && (want_names || emit_patch || check)
            {
                // git puts a separator between the log message and the diff for
                // every format but `oneline` — and only when the message block
                // rendered something to separate from. A `--stat` block shown
                // together with `-p` is fenced off with a `---` line; every other
                // diff format uses a plain blank line.
                // `commit_format_is_empty()` again (log-tree.c:944): the test is on
                // the format string, so a `%N` that expanded to nothing still gets
                // its separator.
                if (!matches!(pretty, Pretty::Oneline) || combined_here) && !empty_user_format {
                    if combined_here {
                        // `diff_tree_combined()` writes this one itself, as
                        // `printf("%s%c", diff_line_prefix(opt), opt->line_termination)`
                        // (combine-diff.c:1514-1515) — so it is a NUL under `-z`, and
                        // it is never the `---` fence, which lives in
                        // `log_tree_diff_flush()` and is not on this path at all.
                        block.push(rec_term);
                    // A mail format that already fenced its notes block with `---`
                    // raised `opt->shown_dashes`, which suppresses this second one.
                    } else if stat
                        && emit_patch
                        && !mail_notes_shown_dashes(&repo, &notes_trees, &pretty, node.id)?
                    {
                        block.extend_from_slice(b"---\n");
                    } else {
                        block.push(b'\n');
                    }
                }
                let at = block.len();
                painted = painted_diff.map(|(s, e)| (at + s, at + e));
                bare = bare_diff.iter().map(|(s, e)| (at + s, at + e)).collect();
                block.extend_from_slice(&diff);
            }
            record_has_diff =
                !diff.is_empty() || !diff_before_header.is_empty() || queue_nonempty || combined_here;
            record_queue_empty = !record_has_diff;
        }
        // The octopus arm's own output: `show_log(opt)` has already written the
        // header, and the warning goes to the diff's own stream, so it is part of
        // the record rather than a diagnostic (log-tree.c:1136-1140). The `return 1`
        // that follows is what `record_has_diff` says here.
        if octopus_here {
            block.extend_from_slice(b"diff: warning: Skipping remerge-diff for octopus merges.\n");
            record_has_diff = true;
            record_queue_empty = false;
        }
        // `tmp_objdir_discard_objects(opt->remerge_objdir)` (log-tree.c:1087): the
        // next commit's re-merge must not see this one's objects.
        if remerge_here.is_some() {
            if let Some(odb) = &remerge_odb {
                odb.discard_objects()?;
            }
        }
        // ```c
        // if (diff_queue_is_empty(&opt->diffopt)) {
        //         …
        //         return 0;
        // }
        //
        // if (opt->loginfo && !opt->no_commit_id) {
        //         show_log(opt);
        // ```
        //
        // (log-tree.c:864-873.) The ` (from <oid>)` header belongs to the flush, so
        // a per-parent record whose queue came out empty prints nothing at all —
        // which is why `git log --diff-merges=separate -- <path>` shows only the
        // parents that path really differs against. If every parent came out empty,
        // `log_tree_diff()` reported `shown == 0` and `log_tree_commit()`'s
        // `always_show_header` prints one header with `log.parent = NULL`, i.e.
        // without the insert.
        if from.is_some() {
            let last_of_merge = records.get(ri + 1).is_none_or(|next| next.0 != ni);
            let shown_before = merge_shown_any;
            // The flag belongs to one merge, so it is cleared the moment that
            // merge's last per-parent record is reached.
            merge_shown_any = !last_of_merge && (shown_before || !record_queue_empty);
            if no_commit_id {
                // `log_tree_diff_flush()` never reaches `show_log()` here, so
                // `opt->loginfo` survives every parent, `log_tree_diff()` reports
                // nothing shown, and `log_tree_commit()` prints one header, with
                // `log.parent = NULL`, after the last parent's diff
                // (log-tree.c:939, 1156-1172, 1191-1194).
                if !last_of_merge {
                    if record_queue_empty {
                        continue;
                    }
                    header_owed = false;
                } else {
                    let entry = entry_block_from(
                        &repo,
                        &nodes[ni],
                        &entries.params,
                        &abbrev_cache,
                        None,
                        entries.params.fence_shown.get(ni).copied().unwrap_or(false),
                    )?;
                    (block, head_len, msg_term) = (entry.text, entry.head_len, entry.term);
                    msg_len = block.len() - usize::from(msg_term);
                }
            } else if record_queue_empty {
                if !last_of_merge || shown_before {
                    continue;
                }
                let entry = entry_block_from(
                    &repo,
                    &nodes[ni],
                    &entries.params,
                    &abbrev_cache,
                    None,
                    entries.params.fence_shown.get(ni).copied().unwrap_or(false),
                )?;
                (block, head_len, msg_term) = (entry.text, entry.head_len, entry.term);
                msg_len = block.len() - usize::from(msg_term);
                painted = None;
                bare.clear();
            }
        }
        // `cmd_whatchanged()` leaves `always_show_header` off, so `log_tree_commit()`
        // prints nothing at all for a commit whose diff queue came out empty — and
        // `cmd_log_walk()` hands the `--max-count` slot back.
        //
        // `cmd_log_init_finish()` (builtin/log.c:333) clears the same flag for
        // `git log` itself the moment a pickaxe, `--diff-filter` or `--follow` is in
        // play, because each of those *is* a queue filter: a commit that survives the
        // walk but loses every pair must print nothing rather than a bare header.
        if !always_show_header && (flavor == Flavor::WhatChanged || patch_opts.diff_filter.is_some()) {
            if !record_has_diff {
                // Under `--graph` the commit was still walked and graphed, so it
                // keeps its slot and prints no row (see [`render_graph`]).
                if graph {
                    push_graph_block(&mut blocks, ni, None, &line_prefix);
                }
                continue;
            }
            printed += usize::from(printed_last.replace(ni) != Some(ni));
        }
        // `diffcore_order()` reached a non-empty queue with an order file it
        // could not read: `diffcore_std()` runs before `show_log()`, so nothing of
        // this record is out yet.
        if record_has_diff {
            if let Some(e) = order_failure.take() {
                stdout.flush()?;
                return Err(e);
            }
        }
        if graph {
            // Buffer for the column layout, which spans all commits at once.
            let block = GraphBlock {
                text: block,
                head_len,
                msg_len,
                term: msg_term,
                bare,
                more: Vec::new(),
                lead: Vec::new(),
            };
            push_graph_block(&mut blocks, ni, Some(block), &line_prefix);
            continue;
        }

        // Stream this commit's block immediately, so `git log -p | head` stops
        // after a commit or two instead of computing every patch first. A
        // `format:`/built-in (separator) format precedes every record but the
        // first with a blank line; a `tformat:` record was already terminated
        // above, so no separator is inserted.
        let mut piece: Vec<u8> = Vec::new();
        if no_commit_id {
            // `log_tree_diff()` never cleared `opt->loginfo`, so it reported
            // nothing shown and `log_tree_commit()` prints the header afterwards —
            // only while `always_show_header` holds (log-tree.c:1189-1194). The
            // separator is `show_log()`'s, owed only once a header has been shown.
            piece = diff_before_header;
            if always_show_header && header_owed {
                if !terminator && !first {
                    piece.push(rec_term);
                }
                piece.extend_from_slice(&block);
                first = false;
            }
        } else {
            if !terminator && !first {
                piece.push(rec_term);
            }
            painted = painted.map(|(s, e)| (piece.len() + s, piece.len() + e));
            bare = bare.iter().map(|(s, e)| (piece.len() + s, piece.len() + e)).collect();
            piece.extend_from_slice(&block);
            first = false;
        }
        // `--line-prefix`: `emit_line_0()` writes `diff_line_prefix(o)` in front of
        // every emitted line, and for a history verb that includes the header
        // `show_log()` wrote. Applied per record because the records stream; a
        // record ends in its terminator, so the next record's leading prefix lands
        // exactly where an interior newline would have put it.
        let mut verbatim: Vec<(usize, usize)> = painted.into_iter().chain(bare).collect();
        verbatim.sort_unstable();
        let piece = super::diff::apply_line_prefix_except(piece, &line_prefix, &verbatim);
        // Each block ends in a newline, so the line-buffered stdout flushes it here;
        // a closed downstream pipe (`| head`) surfaces as a BrokenPipe on this write,
        // which is a normal stop rather than an error. No per-commit flush is needed.
        if let Err(e) = stdout.write_all(&piece) {
            if e.kind() == std::io::ErrorKind::BrokenPipe {
                crate::sigpipe::exit_broken_pipe();
            }
            return Err(e.into());
        }
    }

    if let (Some(bar), true) = (break_bar.as_deref(), reverse) {
        if !graph && !records.is_empty() && linear.get(nodes.len() - 1) == Some(&false) {
            write_break(&mut stdout, bar)?;
        }
    }
    // Persist whatever abbreviations this run had to compute, off the critical
    // path — the next `log` in any clone holding these objects reads them back.
    abbrev_cache.into_inner().flush();

    // `diff_result_code()` (diff.c): `01` when `--exit-code` saw changes, `02` when
    // `--check` found a whitespace error.
    // `cmd_log_walk_no_free()` reports a failed check alone (builtin/log.c:443-447).
    let result_code = match check_failed {
        true => 2,
        false => u8::from(exit_code && has_changes),
    };

    if graph {
        // `format:` separates records with a newline; `tformat:` already
        // terminated each block above. The separator is not simply appended to the
        // previous block: `show_log()` prints it once the *next* commit has been
        // through `graph_update()`, so [`render_graph`] emits it there.
        let separator = (!terminator).then_some(rec_term);
        // A `whatchanged --max-count` run stops mid-list: `get_revision()` returns
        // nothing once the cap is spent, so the commits past it were never walked
        // and never reached `graph_update()`.
        nodes.truncate(blocks.len());
        let mut graph_bare: Vec<(usize, usize)> = Vec::new();
        let out = render_graph(
            &nodes,
            &blocks,
            graph_colors(&repo),
            want_color,
            separator,
            first_parent,
            left_right,
            &interest,
            graph_max_lanes,
            no_graph_indent,
            &mut graph_bare,
        )?;
        let out = super::diff::apply_line_prefix_except(out, &line_prefix, &graph_bare);
        let rc = match stdout.write_all(&out) {
            Ok(()) => Ok(ExitCode::from(result_code)),
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                crate::sigpipe::exit_broken_pipe()
            }
            Err(e) => Err(e.into()),
        };
        rename_warn.emit("diff.renameLimit");
        rc
    } else {
        // Flush the tail: a block that did not end in a newline (an empty user
        // format) may still be buffered.
        let rc = match stdout.flush() {
            Ok(()) => Ok(ExitCode::from(result_code)),
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                crate::sigpipe::exit_broken_pipe()
            }
            Err(e) => Err(e.into()),
        };
        // `cmd_log_walk()` closes with `diff_result_code()`, whose
        // `diff_warn_rename_limit()` flushes stdout before it warns — so this lands
        // after the last record (builtin/log.c:443, diff.c:7038-7040).
        rename_warn.emit("diff.renameLimit");
        // The walk died after the records above were streamed. git's `die()` runs
        // between two `get_revision()` calls, so the prefix stands and the exit
        // code is 128 rather than `diff_result_code()`'s.
        if let Some(abort) = abort {
            // With a pathspec, `process_parents()` reaches `try_to_simplify_commit()`
            // (revision.c:1182) before its parent loop, and that diffs the commit
            // against each parent's tree — so the unreadable parent is hit there and
            // `die("cannot simplify commit %s (because of %s)")` (revision.c:1034-1037)
            // is the message, not the traversal one.
            return Ok(match pathspecs.is_empty() {
                true => abort.die_traverse(),
                false => abort.die_simplify(),
            });
        }
        rc
    }
}

/// `line_log_rewrite_one`: replace a parent that `-L` dropped by the first commit
/// below it that is worth drawing an edge to. The walk stops at a merge, at an
/// excluded (`^rev`) commit, and at a commit `-L` kept; running out of parents
/// removes the edge entirely (git's `rewrite_one_noparents`).
fn line_log_rewrite_one(
    parent: ObjectId,
    seen: &HashMap<ObjectId, (Vec<ObjectId>, bool)>,
    hidden: &HashSet<ObjectId>,
) -> Option<ObjectId> {
    let mut p = parent;
    loop {
        let Some((parents, kept)) = seen.get(&p) else {
            return Some(p);
        };
        if parents.len() > 1 || hidden.contains(&p) || *kept {
            return Some(p);
        }
        p = *parents.first()?;
    }
}

/// `remove_duplicate_parents()`: after rewriting, a parent reachable from another
/// parent adds nothing to the simplified ancestry, and git drops it — which is
/// what turns a merge whose two sides collapse onto one line back into an
/// ordinary commit (no `Merge:` header, no fork in the graph).
fn prune_redundant_parents(repo: &gix::Repository, parents: &mut Vec<ObjectId>) {
    if parents.len() < 2 {
        return;
    }
    let original = parents.clone();
    parents.retain(|p| {
        !original.iter().any(|other| {
            other != p
                && repo
                    .merge_base(*p, *other)
                    .map(|base| base.detach() == *p)
                    .unwrap_or(false)
        })
    });
}

/// `rewrite_one()` for pathspec simplification: walk past every simplified-away
/// ancestor until a shown commit (or one the walk never reached) is found, so
/// `--graph`/`--parents` draw the simplified history rather than the real one.
fn simplify_rewrite_one(
    parent: ObjectId,
    simplified: &HashMap<ObjectId, (Vec<ObjectId>, bool)>,
) -> Option<ObjectId> {
    let mut p = parent;
    loop {
        let Some((parents, shown)) = simplified.get(&p) else {
            return Some(p);
        };
        if *shown {
            return Some(p);
        }
        p = *parents.first()?;
    }
}

/// What `rewrite_parents()` dies on for a commit with these `parents`, in a walk
/// that streams: `rewrite_one_1()` runs `process_parents()` on every commit it
/// steps through, whether the walk has come to it or not (revision.c:3988-4010).
///
/// `walked` answers for the commits the walk popped: the parent a TREESAME one is
/// replaced by, or `Some(None)` where the rewrite stops.
pub(super) fn rewrite_abort(
    repo: &gix::Repository,
    parents: &[ObjectId],
    walked: &dyn Fn(&ObjectId) -> Option<Option<ObjectId>>,
    diff: &mut dyn super::simplify::TreeDiff,
    full_history: bool,
    first_parent: bool,
) -> Result<Option<WalkAbort>> {
    for parent in parents {
        let mut next = Some(*parent);
        let mut seen = HashSet::new();
        while let Some(id) = next.filter(|id| seen.insert(*id)) {
            if let Some(known) = walked(&id) {
                next = known;
                continue;
            }
            next = None;
            let grandparents = super::rev_list::commit_parents(repo, id);
            let compared = if first_parent { 1 } else { grandparents.len() };
            for grandparent in grandparents.iter().take(compared) {
                match gix::odb::store::defer_die(|| WalkAbort::diagnose(repo, *grandparent, id)) {
                    Ok(Some(_)) if graph_only_tree(repo, *grandparent).is_some() => {}
                    Ok(Some(abort)) => return Ok(Some(abort)),
                    Err(fatal) => return Ok(Some(WalkAbort::died(id, fatal))),
                    Ok(None) => {}
                }
                let lone = grandparents.len() == 1 || first_parent;
                if (lone || !full_history) && !diff.differs(id, Some(*grandparent))? {
                    next = Some(*grandparent);
                    break;
                }
            }
        }
    }
    Ok(None)
}

/// The `--name-status` letter and path of a `-L` file pair.
///
/// `diff_resolve_rename_copy()` re-derives the letter from the two filespecs of the
/// `diff_filepair_dup()` the `-L` queue holds, and that copy carries no rename flag —
/// so even a pair whose sides name different files reports a plain `M`.
/// `diff_flush_raw()` then prints the pre-image path for anything but `R`/`C`.
fn line_log_name_status(pair: &line_log::Pair) -> (u8, &gix::bstr::BString) {
    match (pair.old, pair.new) {
        (None, _) => (b'A', &pair.path),
        (_, None) => (b'D', &pair.old_path),
        _ => (b'M', &pair.old_path),
    }
}

/// Parse a `-n`/`--max-count` value the way git does: a base-10 signed integer
/// with no trailing garbage. A negative value means "unlimited" (git's `-1`
/// sentinel), reported as `Ok(None)`; a non-negative value caps the walk.
/// `Err(())` marks a value git rejects with `fatal: '<value>': not an integer`.
/// The `--output-indicator-*` option a token names, whether it is glued to its
/// value or not. `OPT_CALLBACK_F(..., diff_opt_char)` declares all three with a
/// required argument (diff.c:6146-6160), so the bare spelling takes the next entry.
pub(crate) fn indicator_name(a: &str) -> Option<&'static str> {
    match a.split_once('=').map_or(a, |(n, _)| n) {
        "--output-indicator-new" => Some("--output-indicator-new"),
        "--output-indicator-old" => Some("--output-indicator-old"),
        "--output-indicator-context" => Some("--output-indicator-context"),
        _ => None,
    }
}

pub(crate) fn parse_max_count(value: &str) -> Result<Option<usize>, ()> {
    match parse_int(value) {
        Some(n) if n < 0 => Ok(None),
        Some(n) => Ok(Some(n as usize)),
        None => Err(()),
    }
}

/// Parse a `--skip=<n>` value the way `revision.c` does: `strtol_i` into a signed
/// `skip_count`, which the walk then only ever tests with `> 0`. So a negative
/// value is accepted and skips nothing (verified against git 2.55.0:
/// `git log --skip=-1` lists the whole history), while a non-numeric value is
/// `fatal: '<value>': not an integer`.
pub(crate) fn parse_skip(value: &str) -> Result<usize, ()> {
    match parse_int(value) {
        Some(n) if n < 0 => Ok(0),
        Some(n) => Ok(n as usize),
        None => Err(()),
    }
}

/// A base-10 signed integer git would accept: optional `+`/`-`, then digits only,
/// no trailing characters, no overflow. Returns `None` for anything else.
fn parse_int(value: &str) -> Option<i64> {
    let (neg, digits) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i64 = digits.parse().ok()?;
    Some(if neg { -n } else { n })
}

/// Whether `spec` names a path, so git treats an unresolvable revision token as a
/// pathspec instead of erroring (`git checkout`-style disambiguation, git's
/// `verify_filename`). True when the path is present in the working tree, or is
/// tracked in the index — the latter covers `git log <file>` for a path that was
/// deleted from the worktree but still has history.
pub(super) fn spec_is_path(repo: &gix::Repository, spec: &str) -> bool {
    // `verify_filename()`'s own test, which is what decides the fallback in git:
    //
    // ```c
    // if (looks_like_pathspec(arg) || check_filename(prefix, arg))
    //         return;
    // die_verify_filename(repo, prefix, arg, diagnose_misspelt_rev);
    // ```
    //
    // (setup.c:289-291.) Two shapes an `exists()` test misses. `looks_like_pathspec()`
    // (setup.c:232-260) accepts an unescaped glob special and the long-form `:(…)`
    // magic whatever the working tree holds, so `:(exclude)sub` is a pathspec even
    // though nothing of that name is on disk. `check_filename()` (setup.c:173-200)
    // strips the short-form magic `:/`, `:!` and `:^` before it stats, so `:^sub`
    // stats `sub` — and a bare `:/`, `:!` or `:^` is accepted outright, because
    // "excluding everything is silly, but allowed". Without this every one of them
    // fell through to `ambiguous argument`.
    if crate::setup::looks_like_pathspec(spec) || crate::setup::check_filename(spec) {
        return true;
    }
    let needle = spec.strip_suffix('/').unwrap_or(spec);
    if needle.is_empty() {
        return false;
    }
    let Ok(index) = repo.open_index() else {
        return false;
    };
    let n = needle.as_bytes();
    index.entries().iter().any(|e| {
        let p: &[u8] = e.path(&index).as_ref();
        // Exact file, or a directory prefix (`p` lies under `needle/`).
        p == n || (p.len() > n.len() && p.starts_with(n) && p[n.len()] == b'/')
    })
}

/// The fatal `setup_revisions()` raises for a revision argument it could not
/// resolve. `spec` is the token as written, `^` and range separator included.
///
/// Three shapes, in the order git reaches them:
///
/// * A well-formed object name that is not in the database dies inside `get_oid()`
///   itself — `fatal: bad object <hex>` — before `handle_revision_arg()` ever
///   returns a failure, so the leading `^` has already been stripped by then.
/// * A token starting with `^` (or any token after a `--`) is
///   `die(_("bad revision '%s'"), arg)`, naming the whole token.
/// * Anything else falls through to `verify_filename()`, whose
///   `diagnose_misspelt_rev` text is the three-line "ambiguous argument" — and it
///   too names the whole token, so `nosuch..main` is reported as written rather
///   than as the endpoint that failed.
pub(super) fn bad_revision_message(spec: &str, hex_len: usize) -> String {
    bad_revision_message_gated(spec, hex_len, false)
}

/// [`bad_revision_message`] with the *other* half of its own condition supplied.
///
/// git gates the second shape above on two things, not one
/// (`setup_revisions()`, `revision.c`):
///
/// ```c
/// if (handle_revision_arg(arg, revs, flags, revarg_opt)) {
///         int j;
///         if (seen_dashdash || *arg == '^')
///                 die(_("bad revision '%s'"), arg);
///         for (j = i; j < argc; j++)
///                 verify_filename(revs->prefix, argv[j], j == i);
///         …
/// }
/// ```
///
/// `seen_dashdash` is decided by a scan of the whole argument vector before any
/// operand is resolved, so it is not "after a `--`" in argv order — a separator
/// anywhere makes *every* operand revision-only, including the ones written in
/// front of it. `git diff nosuch..HEAD --` is therefore `bad revision`, while the
/// same operand with no separator is still a pathspec candidate and gets the
/// three-line `ambiguous argument` text.
///
/// A caller that has not scanned for a separator passes `false` and gets exactly
/// the behaviour [`bad_revision_message`] always had.
pub(super) fn bad_revision_message_gated(
    spec: &str,
    hex_len: usize,
    seen_dashdash: bool,
) -> String {
    let bare = spec.strip_prefix('^').unwrap_or(spec);
    if bare.len() == hex_len && bare.bytes().all(|b| b.is_ascii_hexdigit()) {
        return format!("fatal: bad object {bare}\n");
    }
    if seen_dashdash || spec.starts_with('^') {
        return format!("fatal: bad revision '{spec}'\n");
    }
    format!(
        "fatal: ambiguous argument '{spec}': unknown revision or path not in the working tree.\n\
         Use '--' to separate paths from revisions, like this:\n\
         'git <command> [<revision>...] -- [<file>...]'\n"
    )
}

/// [`bad_revision_message`] with the repository in hand, which is the only way to
/// tell a range apart from a name that merely looks like one.
///
/// `setup_revisions()` reaches `handle_dotdot()` *before* the single-name path, so
/// a token holding `..` gets the range diagnosis when it earns one and falls back
/// to the plain message otherwise. Every caller that has a repository should use
/// this; [`bad_revision_message`] stays as the shape-only half.
pub(super) fn bad_revision_message_in(repo: &gix::Repository, spec: &str) -> String {
    bad_revision_message_in_gated(repo, spec, false)
}

/// [`bad_revision_message_in`] with `setup_revisions()`'s `seen_dashdash` in hand,
/// for a command that scanned its argument vector for the separator — see
/// [`bad_revision_message_gated`] for the C and for why the flag is not positional.
///
/// The two checks in front of the shape test are unaffected by it: a range whose
/// endpoints resolved but whose objects are missing dies in `handle_dotdot_1()`,
/// and a reflog selector past the end of the log dies inside `get_oid()` — both
/// *before* `setup_revisions()` gets its failure back and consults the gate.
pub(super) fn bad_revision_message_in_gated(
    repo: &gix::Repository,
    spec: &str,
    seen_dashdash: bool,
) -> String {
    // `interpret_branch_mark()` dies while `handle_dotdot_1()` is still resolving
    // its first endpoint, so an `@{u}` that names no upstream is reported *before*
    // the range diagnostic — and, since the two `repo_get_oid_with_context()` calls
    // are joined by `||`, only up to the endpoint that failed. What the range
    // resolution then hands back is `-1`, and `handle_revision_arg_1()` re-reads
    // the whole token as one name: `nosuchrev..lonely@{u}` is stock's
    // `fatal: no such branch: 'nosuchrev..lonely'`.
    for endpoint in revision_endpoints(spec) {
        if let Some(message) = crate::objname::upstream_mark_fatal(repo, endpoint) {
            return format!("fatal: {message}\n");
        }
        // Diagnosing a token that has already been resolved and warned about, so
        // this resolution says nothing at all.
        if crate::objname::resolve_quiet(repo, endpoint).is_none() {
            break;
        }
    }
    if let Some(message) = crate::objname::upstream_mark_fatal(repo, spec) {
        return format!("fatal: {message}\n");
    }
    // `prefix_path()` dies inside `get_oid_with_context_1()`, so a `../` path arm
    // that climbs out of the work tree never reaches `die_verify_filename()` and
    // never gets its magic-pathspec guard.
    if let Some(message) = crate::objpath::relative_path_fatal(repo, spec) {
        return format!("fatal: {message}\n");
    }
    if let Some(message) = crate::objname::dotdot_fatal(repo, spec) {
        return message;
    }
    // `read_ref_at()` dies inside `get_oid()` for a selector past the end of the
    // log, so this never becomes the "ambiguous argument" fallback.
    if let Some(crate::objname::ReflogReach::Fatal(message)) =
        crate::objname::reflog_reach(repo, spec.strip_prefix('^').unwrap_or(spec))
    {
        return format!("fatal: {message}\n");
    }
    // `peel_onion()` reports an unreachable `^{<type>}` through `error()` while
    // the resolution is still running, and the frame then falls back to
    // `get_oid_basic()` on its whole name (object-name.c:1127-1133), which warns
    // about a reflog it reads back past — all ahead of whatever the caller then
    // dies with. [`warn_operand`] gave the innermost name's warning already.
    // `handle_revision_arg_1()` strips the exclusion mark before resolving, so
    // `^main^{blob}` is measured as `main^{blob}`.
    let mut message =
        crate::objname::peel_fallback_text(repo, spec.strip_prefix('^').unwrap_or(spec), false);
    let generic =
        bad_revision_message_gated(spec, repo.object_hash().len_in_hex(), seen_dashdash);
    // `die_verify_filename()` gives the operand one more pass, with
    // `GET_OID_ONLY_TO_DIE`, and `<rev>:<path>` / `:<n>:<path>` have their own
    // messages there — far more specific than the fallback below. The two shapes
    // that die inside `handle_revision_arg()` never reach it, which is exactly
    // the pair `bad_revision_message_gated` answers with `bad revision`/`bad
    // object`, so the diagnosis is asked for only when the fallback would be the
    // three-line `ambiguous argument` text.
    if generic.starts_with("fatal: ambiguous argument") {
        // `maybe_die_on_misspelt_object_name()` resolves with
        // `GET_OID_ONLY_TO_DIE | GET_OID_QUIETLY` (object-name.c:1887), so
        // `get_oid_basic()` warns about a reflog read back past only below a
        // `~<n>`/`^<n>`, whose recursion drops the flag: `HEAD@{<old date>}^`
        // warns twice in all, `HEAD@{<old date>}:<path>` once.
        if crate::objname::quiet_lost_in_navigation(spec) {
            if let Some(warning) = crate::objname::reflog_reach_warning(repo, spec) {
                message.push_str(&warning);
            }
        }
        // `die_verify_filename()` resolves the operand once more, so its
        // `error()` comes out a second time — but only on this branch: the
        // `bad revision`/`bad object` shapes die inside `handle_revision_arg()`
        // and never reach `verify_filename()`. A prefix below a `~<n>`/`^<n>` lost
        // that pass's `GET_OID_QUIETLY`, so its ambiguity block comes out again
        // too (object-name.c:1880-1889).
        message.push_str(&crate::objname::misspelt_short_oid_report(repo, spec));
        message.push_str(&crate::objname::peel_fallback_text(repo, spec, true));
        if let Some(diagnosis) = crate::objpath::verify_filename_diagnosis(repo, spec) {
            message.push_str(&format!("fatal: {diagnosis}\n"));
            return message;
        }
    }
    message.push_str(&generic);
    message
}

/// The fatal `handle_revision_arg()` raises *itself*, or `None` when the token is
/// still free to become a pathspec.
///
/// [`bad_revision_message_in`] answers "what does git say once this argument has
/// failed"; this answers the question a caller has to ask first, because
/// `setup_revisions()` has two quite different endings:
///
/// ```c
/// if (handle_revision_arg(arg, revs, flags, revarg_opt)) {
///         if (seen_dashdash || *arg == '^')
///                 die(_("bad revision '%s'"), arg);
///         for (j = i; j < argc; j++)
///                 verify_filename(revs->prefix, argv[j], j == i);
///         …
/// }
/// ```
///
/// — a *returned* failure may still end up a pathspec, while the two shapes here
/// die inside `handle_revision_arg()` and never reach that block at all:
///
/// * `dotdot_missing()`, for a range whose endpoints resolved but whose objects
///   are not in the database (see [`crate::objname::dotdot_fatal`]);
/// * `get_reference()`'s `die("bad object %s", name)`, for a name that
///   [`crate::objname::full_hex`] decoded and `parse_object()` could not find —
///   with the leading `^` already stripped, since `handle_revision_arg_1()`
///   advances past it before resolving.
///
/// So a caller with a filename fallback must consult this before taking it: `git
/// log <absent-full-hex>` is `fatal: bad object`, not a pathspec, even when a file
/// of that name is sitting in the working tree.
///
/// One thing does come between the name resolving and `get_reference()` dying,
/// and it is the reason `cant_be_filename` is a parameter:
///
/// ```c
/// if (get_oid_with_context(revs->repo, arg, get_sha1_flags, &oid, &oc))
///         return revs->ignore_missing ? 0 : -1;
/// if (!cant_be_filename)
///         verify_non_filename(revs->prefix, arg);
/// object = get_reference(revs, arg, &oid, flags ^ local_flags);
/// ```
///
/// A name that resolved *and* names an existing file is "both revision and
/// filename" whether or not the object is there, so that message wins over
/// `bad object`. `cant_be_filename` is `REVARG_CANNOT_BE_FILENAME`, which
/// `setup_revisions()` sets only for arguments in front of a `--` it found itself.
///
/// `handle_dotdot_1()` runs the same check on `full_name`, between resolving the
/// two endpoints and `parse_object()`ing them, so a range that is *also* a
/// working-tree path is "both revision and filename" ahead of
/// `dotdot_missing()`. This port takes the range branch first and so misses that
/// ordering; the shape needs a file literally named `<rev>..<rev>`, and no case
/// in the differential or the parity corpus reaches it.
/// The name `handle_revision_arg_1()` hands `verify_non_filename()` for one
/// operand.
///
/// `handle_dotdot_1()` restores the separator before its own call
/// (`revision.c:2024-2028`):
///
/// ```c
/// if (!cant_be_filename) {
///         *dotdot = '.';
///         verify_non_filename(revs->prefix, arg);
///         *dotdot = '\0';
/// }
/// ```
///
/// — so a range is checked as it was written, and `dual..main` is not a filename
/// even where `dual` is. Every other shape reaches the call at
/// `revision.c:2156-2157` with `arg` already advanced past the parent mark
/// (`arg = arg_minus_dash`) and past a leading `^`.
pub(super) fn non_filename_name(token: &str) -> &str {
    if token.contains("..") {
        return token;
    }
    let base = match crate::objname::parents_only(token) {
        crate::objname::ParentsOnly::Mark { base, .. } => base,
        _ => token,
    };
    base.strip_prefix('^').unwrap_or(base)
}

/// `verify_non_filename()` at the one place `setup_revisions()` runs it: after an
/// operand has resolved as a revision and before it is pended.
///
/// `cant_be_filename` is `REVARG_CANNOT_BE_FILENAME`, which `setup_revisions()`
/// derives from its own scan for a `--` (`revision.c:2852-2854`), so a separator
/// anywhere on the line stands the check down for every operand.
pub(super) fn non_filename_fatal(
    repo: &gix::Repository,
    name: &str,
    cant_be_filename: bool,
) -> Option<ExitCode> {
    if cant_be_filename {
        return None;
    }
    let message = crate::setup::verify_non_filename(repo, name)?;
    eprintln!("fatal: {message}");
    Some(ExitCode::from(128))
}

pub(super) fn early_revision_fatal(
    repo: &gix::Repository,
    spec: &str,
    cant_be_filename: bool,
) -> Option<String> {
    if let Some(message) = crate::objname::dotdot_fatal(repo, spec) {
        return Some(message);
    }
    let bare = spec.strip_prefix('^').unwrap_or(spec);
    // `read_ref_at()` dies inside `get_oid()`, so an out-of-range reflog selector
    // never reaches the pathspec fallback the way an unresolvable name does.
    if let Some(crate::objname::ReflogReach::Fatal(message)) =
        crate::objname::reflog_reach(repo, bare)
    {
        return Some(format!("fatal: {message}\n"));
    }
    if !crate::objname::resolves_but_absent(repo, bare) {
        return None;
    }
    if !cant_be_filename {
        if let Some(message) = crate::setup::verify_non_filename(repo, bare) {
            return Some(format!("fatal: {message}\n"));
        }
    }
    Some(bad_revision_message(bare, repo.object_hash().len_in_hex()))
}

// ---------------------------------------------------------------------------
// Revision walk
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    /// git's default: pure commit-date order.
    Default,
    /// `--date-order`: topological, breaking ties by commit date.
    Date,
    /// `--topo-order`: topological, following the graph rather than the clock.
    Topo,
    /// `--author-date-order`: topological, breaking ties by *author* date.
    ///
    /// `REV_SORT_BY_AUTHOR_DATE` (revision.c:2456-2458). The commit date a walk
    /// normally orders by is the one a rebase or an amend rewrites; the author date
    /// survives both, so this is the order that keeps a rewritten history in the
    /// sequence its patches were written in.
    AuthorDate,
}

/// `--no-walk[=(sorted|unsorted)]` (`revision.c`'s `no_walk` field).
///
/// The named commits are shown and nothing is traversed, which is how a caller
/// asks for "just these objects" — `git log --no-walk <a> <b>` is two records,
/// not two histories.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NoWalk {
    /// The default: the named commits in commit-date order, newest first.
    Sorted,
    /// `--no-walk=unsorted`: the order they were named in.
    Unsorted,
}

/// What the walk needs to know about a commit, read once up front.
/// Everything a commit's record needs beyond the commit itself: the flags and
/// lookup tables that are fixed for the whole command.
struct EntryParams<'a> {
    /// `revs->left_right`: print `<`/`>` in front of each object name.
    left_right: bool,
    /// `revs->cherry_mark`: print `+`, and `=` for a patch-equivalent commit.
    cherry_mark: bool,
    abbrev_commit: bool,
    /// `--show-signature` / `--no-show-signature`.
    show_signature: bool,
    show_parents: bool,
    /// `--graph`: suppresses the `--boundary` mark, which the `o` node draws instead
    /// (`show_log` skips `put_revision_mark` whenever a graph is active).
    graph: bool,
    /// `--children`: each commit`s children among the walked set, or `None` when
    /// the flag is off.
    children: Option<&'a HashMap<ObjectId, Vec<ObjectId>>>,
    date_mode: DateMode,
    want_color: bool,
    /// The resolved `color.decorate.*` / `color.diff.commit` slots.
    colors: &'a super::color::DecorateColors,
    now: i64,
    decorations: Option<&'a Decorations>,
    decorate: DecorateStyle,
    source_mode: bool,
    /// `--use-mailmap` / `log.mailmap`: the loaded mailmap, or `None` when the
    /// identities are shown as recorded.
    mailmap: Option<&'a Mailmap>,
    terminator: bool,
    /// `-z`: the byte a `tformat:` record is terminated with.
    rec_term: u8,
    empty_user_format: bool,
    pretty: &'a Pretty,
    /// The notes trees to render after the message; empty when notes are off.
    notes: &'a [super::notes::Tree],
    /// Whether the notes display is on at all — see [`RenderCtx::notes_shown`].
    notes_shown: bool,
    /// `--expand-tabs[=<n>]` / `--no-expand-tabs`; see [`RenderCtx::expand_tabs`].
    expand_tabs: Option<usize>,
    /// `revs->date_mode_explicit`: see [`RenderCtx::date_explicit`].
    date_explicit: bool,
    /// `--log-size`: see [`RenderCtx::log_size`].
    log_size: bool,
    /// See [`RenderCtx::email`].
    email: EmailStyle<'a>,
    /// `get_log_output_encoding()` (`environment.c:189-193`): the charset commit
    /// messages are re-coded into before they are rendered. Empty means
    /// `--encoding=none` — hand the stored bytes back untouched.
    output_encoding: &'a str,
    /// Per node index, `opt->shown_dashes` as that record's `show_log()` finds it;
    /// see [`RenderCtx::notes_fence_shown`]. Empty outside the mail formats.
    fence_shown: Vec<bool>,
}

/// A look-ahead buffer of rendered commit records.
///
/// Reading a commit object and expanding its format is per-commit work with no
/// shared state, and on a deep history it is the entire cost of `--oneline`,
/// `%s` or the default format — the walk itself is already cheap. The window
/// renders `SPAN` records at a time across the thread pool and hands them out in
/// order, so the caller stays a simple in-order loop and memory is bounded by
/// the span, not the history.
struct EntryWindow<'a> {
    params: EntryParams<'a>,
    /// Index of `slots[0]` within the caller's node list.
    start: usize,
    slots: Vec<Entry>,
}

impl<'a> EntryWindow<'a> {
    /// Records rendered per refill. Records are small (a line for `--oneline`,
    /// a paragraph for the default format), so the span can be wide.
    const SPAN: usize = 256;
    /// Records per worker. An object read plus a format expansion is small work,
    /// so a batch must be sizeable before threads repay their setup.
    const PER_WORKER: usize = 32;

    fn new(params: EntryParams<'a>) -> Self {
        EntryWindow { params, start: 0, slots: Vec::new() }
    }

    /// The rendered record for `nodes[i]`, refilling the window when `i` runs
    /// past it. The record is moved out: the caller appends its diff to it.
    fn get(
        &mut self,
        repo: &gix::Repository,
        nodes: &[Node],
        i: usize,
        abbrev: &std::cell::RefCell<AbbrevCache>,
    ) -> Result<Entry> {
        if i < self.start || i >= self.start + self.slots.len() {
            let end = (i + Self::SPAN).min(nodes.len());
            self.slots = match self.render_span(repo, &nodes[i..end], i, abbrev) {
                // Only the record whose turn it is may end the command.
                Err(e) if e.downcast_ref::<UnreadableCommit>().is_some() => {
                    self.render_span(repo, &nodes[i..=i], i, abbrev)?
                }
                slots => slots?,
            };
            self.start = i;
        }
        Ok(std::mem::take(&mut self.slots[i - self.start]))
    }

    fn render_span(
        &self,
        repo: &gix::Repository,
        span: &[Node],
        base: usize,
        abbrev: &std::cell::RefCell<AbbrevCache>,
    ) -> Result<Vec<Entry>> {
        let workers = crate::threads::count(span.len(), Self::PER_WORKER);
        if workers <= 1 {
            return span
                .iter()
                .enumerate()
                .map(|(k, n)| entry_block(repo, n, &self.params, abbrev, base + k))
                .collect();
        }

        let cursor = std::sync::atomic::AtomicUsize::new(0);
        let mut done: Vec<(usize, Entry)> = Vec::with_capacity(span.len());
        let mut caches: Vec<AbbrevCache> = Vec::with_capacity(workers);
        let mut failure: Option<anyhow::Error> = None;
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let proto = repo.clone();
                // A worker abbreviates ids of its own, so it takes a fork of the
                // cache — the ledger's half is shared, the new half is private
                // until it is merged back below.
                let mine_abbrev = std::cell::RefCell::new(abbrev.borrow().fork());
                let cursor = &cursor;
                let params = &self.params;
                #[allow(clippy::type_complexity)] // per-worker (rows, abbrev-cache) result
                handles.push(scope.spawn(move || -> Result<(Vec<(usize, Entry)>, AbbrevCache)> {
                    let repo = proto;
                    let mut mine = Vec::new();
                    loop {
                        let i = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(node) = span.get(i) else { break };
                        mine.push((i, entry_block(&repo, node, params, &mine_abbrev, base + i)?));
                    }
                    Ok((mine, mine_abbrev.into_inner()))
                }));
            }
            for h in handles {
                match h.join() {
                    Ok(Ok((mine, cache))) => {
                        done.extend(mine);
                        caches.push(cache);
                    }
                    Ok(Err(e)) => {
                        failure.get_or_insert(e);
                    }
                    Err(_) => {
                        failure.get_or_insert_with(|| anyhow::anyhow!("log worker panicked"));
                    }
                }
            }
        });
        if let Some(e) = failure {
            return Err(e);
        }
        for cache in caches {
            abbrev.borrow_mut().absorb(cache);
        }

        done.sort_by_key(|(i, _)| *i);
        Ok(done.into_iter().map(|(_, block)| block).collect())
    }
}

/// One commit's rendered record, with no diff attached: what `show_log()` prints
/// ahead of `msgbuf`, `msgbuf` itself, and the record terminator.
#[derive(Default)]
struct Entry {
    text: Vec<u8>,
    /// Where `msgbuf` begins in `text` (see [`render_entry`]).
    head_len: usize,
    /// Whether `text` ends in the terminator `show_log()` prints after `msgbuf`
    /// (log-tree.c:916-920).
    term: bool,
}

fn entry_block(
    repo: &gix::Repository,
    node: &Node,
    p: &EntryParams<'_>,
    abbrev: &std::cell::RefCell<AbbrevCache>,
    index: usize,
) -> Result<Entry> {
    entry_block_from(repo, node, p, abbrev, None, p.fence_shown.get(index).copied().unwrap_or(false))
}

/// [`entry_block`] with `show_log()`'s ` (from <oid>)` insert, which the per-parent
/// records `-m` prints carry after the commit id and before any decorations.
fn entry_block_from(
    repo: &gix::Repository,
    node: &Node,
    p: &EntryParams<'_>,
    abbrev: &std::cell::RefCell<AbbrevCache>,
    from: Option<ObjectId>,
    notes_fence_shown: bool,
) -> Result<Entry> {
    let mut commit = read_commit_buffer(repo, node.id)?;
    // `show_log()` renders from `repo_logmsg_reencode(commit, NULL, encoding)`
    // (`pretty.c:2315-2316`) rather than from the stored buffer, so the whole
    // object — headers included — is re-coded before anything reads it.
    //
    // A *user* format takes the other road. `pretty_print_commit()` hands
    // `CMIT_FMT_USERFORMAT` straight to `repo_format_commit_message()`
    // (`pretty.c:2318-2322`), which re-codes the commit to **UTF-8** whatever
    // `--encoding` said (`pretty.c:1734`), expands the format against those bytes,
    // and only then converts the finished record out of UTF-8 into the requested
    // encoding (`pretty.c:2026-2046`). The observable difference is
    // `--encoding=none`: the built-in formats print the stored bytes untouched,
    // while a user format still prints UTF-8.
    // `reference` is not a format of its own in git: `get_commit_format()` sets
    // `CMIT_FMT_USERFORMAT` and saves `%C(auto)%h (%s, %ad)` as the user format
    // (pretty.c`s `setup_commit_format`), so it takes the user-format road too.
    let user_format = matches!(p.pretty, Pretty::User(_) | Pretty::Reference);
    logmsg_reencode(&mut commit.data, if user_format { "UTF-8" } else { p.output_encoding });
    logmsg_c_string(&mut commit.data);
    // `--parents` then `--children` decorate the header with ids, in that order
    // (`show_log` prints `print_parents` before `children`). A child list is what
    // the walk saw, so it names only commits this run reached.
    let mut extra = Vec::new();
    let push_ids = |ids: &[ObjectId], out: &mut Vec<u8>| {
        for id in ids {
            out.push(b' ');
            let attached = id.attach(repo);
            if p.abbrev_commit {
                out.extend_from_slice(abbrev.borrow_mut().get(attached).as_bytes());
            } else {
                out.extend_from_slice(attached.to_string().as_bytes());
            }
        }
    };
    if p.show_parents {
        push_ids(&node.parents, &mut extra);
    }
    if let Some(children) = p.children {
        push_ids(children.get(&node.id).map_or(&[][..], Vec::as_slice), &mut extra);
    }
    if let Some(parent) = from {
        extra.extend_from_slice(b" (from ");
        let attached = parent.attach(repo);
        if p.abbrev_commit {
            extra.extend_from_slice(abbrev.borrow_mut().get(attached).as_bytes());
        } else {
            extra.extend_from_slice(attached.to_string().as_bytes());
        }
        extra.push(b')');
    }
    let ctx = RenderCtx {
        abbrev_commit: p.abbrev_commit,
        abbrev,
        date_mode: p.date_mode.clone(),
        extra,
        want_color: p.want_color,
        colors: p.colors,
        now: p.now,
        decorations: p.decorations,
        decorate: p.decorate,
        // A `-g` record has no source to print: git never pends the commit itself
        // under `--walk-reflogs`, so `revs->sources` records no name for it and
        // `--source` adds nothing — not even the separating tab.
        source: if p.source_mode && node.reflog.is_none() {
            Some(node.source.as_bytes())
        } else {
            None
        },
        show_signature: p.show_signature,
        mailmap: p.mailmap,
        notes: p.notes,
        notes_shown: p.notes_shown,
        notes_fence_shown,
        repo,
        // `get_revision_mark()` (revision.c): boundary, then patch-equivalent, then the
        // symmetric side, then `--cherry-mark`'s plain `+`. `put_revision_mark()` follows the
        // mark with a space in the oneline formats, which is the shape this field carries.
        mark: match () {
            _ if p.graph => "",
            _ if node.boundary => "- ",
            _ if node.patch_same => "= ",
            _ if p.left_right => {
                if node.symmetric_left {
                    "< "
                } else {
                    "> "
                }
            }
            _ if p.cherry_mark => "+ ",
            _ => "",
        },
        // `%m` asks the same function with a NULL `rev_info`, which skips the
        // graph and cherry-mark arms and makes the symmetric side the fallback.
        revision_mark: match () {
            _ if node.boundary => "-",
            _ if node.patch_same => "=",
            _ if node.symmetric_left => "<",
            _ => ">",
        },
        parents: &node.parents,
        graph_width: node.graph_width,
        expand_tabs: p.expand_tabs,
        reflog: node.reflog.as_ref(),
        date_explicit: p.date_explicit,
        log_size: p.log_size,
        email: p.email,
    };
    let mut text: Vec<u8> = Vec::new();
    let head_len = render_entry(&mut text, &commit, p.pretty, &ctx)?;
    // A `tformat:` record is terminated by a newline. git still terminates a
    // record whose expansion happened to be empty (so `%d` prints one line per
    // commit); only the genuinely empty user format emits no terminator.
    // The `-g` oneline record already ended itself: see [`render_entry`].
    let reflog_oneline = node.reflog.is_some() && matches!(p.pretty, Pretty::Oneline);
    let term = p.terminator && !p.empty_user_format && !reflog_oneline;
    if term {
        text.push(p.rec_term);
    }
    Ok(Entry { text, head_len, term })
}

/// A look-ahead buffer of rendered `-p` patch bodies.
///
/// The output is a stream, but the work behind it is not sequential: a commit's
/// patch is a pure function of its tree and its first parent's, both immutable.
/// So instead of computing one patch, printing it, and leaving the rest of the
/// machine idle — which is all git can do — the window computes the next
/// `SPAN` commits' patches at once across the thread pool and hands them out in
/// order. Memory stays bounded by the span rather than by the length of the
/// history, so `log -p` over ten thousand commits still streams.
///
/// Commits the caller will not show a diff for (merges, and root commits under
/// `log.showRoot=false`) get an empty slot rather than a wasted diff.
struct PatchWindow {
    active: bool,
    show_root: bool,
    /// `--diff-merges=<mode>`: what a merge commit's patch shows.
    merges: DiffMerges,
    /// `revs->diff`, `log_tree_diff()`'s `all_need_diff` (log-tree.c:1103): whether
    /// the command line asked for diff output at all. A *non*-merge is diffed only
    /// when it is set, which is what leaves `git log --diff-merges=separate` diffing
    /// merges and nothing else.
    all_need_diff: bool,
    /// The diff options the patch bodies are rendered with (`-U<n>`, `-w`, …).
    patch_opts: super::diff::PatchOpts,
    /// `show_combined_header()`'s options for a merge under `-c`/`--cc`.
    combined_hdr: super::diff::CombinedHeaderOpts,
    /// Index of `slots[0]` within the caller's node list.
    start: usize,
    /// Each commit's patch, or how its diff ended, with the `error()` lines its reads printed.
    slots: Vec<super::diff::Ahead>,
}

impl PatchWindow {
    /// Commits computed per refill. Large enough to keep every core busy on a
    /// wide box, small enough that the buffered patches stay a few megabytes.
    const SPAN: usize = 64;


    fn new(
        active: bool,
        show_root: bool,
        merges: DiffMerges,
        all_need_diff: bool,
        patch_opts: super::diff::PatchOpts,
        combined_hdr: super::diff::CombinedHeaderOpts,
    ) -> Self {
        PatchWindow {
            active,
            show_root,
            merges,
            all_need_diff,
            patch_opts,
            combined_hdr,
            start: 0,
            slots: Vec::new(),
        }
    }

    /// `log_tree_diff()`'s three early returns (log-tree.c:1119-1152): a merge is
    /// diffed only under a `--diff-merges` mode other than `off` — which is what
    /// `-m`/`-c`/`--cc` and `cmd_log`'s `--first-parent` tweak select — every other
    /// commit only when the command line asked for diff output, and a root commit's
    /// empty-tree diff additionally obeys `log.showRoot`.
    fn diffable(&self, node: &Node) -> bool {
        if node.parents.len() > 1 {
            return self.merges != DiffMerges::Off;
        }
        self.all_need_diff && (self.show_root || !node.parents.is_empty())
    }

    /// The patch body for `nodes[i]`, refilling the window when `i` runs past it.
    ///
    /// A merge is rendered here rather than through the batch: its shape depends on
    /// the `--diff-merges` mode, and the combined form needs every parent's tree at
    /// once.
    fn get<'a>(
        &'a mut self,
        repo: &gix::Repository,
        nodes: &[Node],
        i: usize,
        ctx: u32,
        paths: &[String],
        // `opt->diffopt`'s rename warnings, which each commit's rename pass updates as
        // the record is reached (`diffcore_rename()`, diffcore-rename.c:1092, :1111).
        rename_warn: &mut super::diffcore_rename::Warnings,
    ) -> Result<&'a [u8]> {
        if !self.active {
            return Ok(&[]);
        }
        if i < self.start || i >= self.start + self.slots.len() {
            // External programs run in the order of the records, which a count kept across them
            // (`o->diff_path_counter`) and the programs' own output show.
            let size = if self.patch_opts.allow_external { 1 } else { Self::SPAN };
            let end = (i + size).min(nodes.len());
            let span = &nodes[i..end];
            // Only diffable commits become jobs; `at[k]` is the slot that job
            // `k`'s result belongs in, so the batch carries no wasted diffs.
            let mut jobs: Vec<(ObjectId, Option<ObjectId>)> = Vec::with_capacity(span.len());
            let mut at: Vec<usize> = Vec::with_capacity(span.len());
            // A merge under `combined`/`dense-combined` needs every parent tree at
            // once, so it is rendered on its own rather than as a two-way job.
            let mut merged: Vec<(usize, super::diff::Ahead)> = Vec::new();
            for (k, n) in span.iter().enumerate() {
                if !self.diffable(n) {
                    continue;
                }
                if n.parents.len() > 1 {
                    match self.merges {
                        DiffMerges::Combined | DiffMerges::DenseCombined => {
                            merged.push((
                                k,
                                super::diff::Ahead::run(|| {
                                    super::diff::merge_combined_patch_painted(
                                        repo,
                                        n.id,
                                        &n.parents,
                                        paths,
                                        ctx,
                                        self.merges == DiffMerges::DenseCombined,
                                        &self.patch_opts.colors,
                                        &self.combined_hdr,
                                    )
                                }),
                            ));
                            continue;
                        }
                        // `separate` repeats the *record* once per parent, so the
                        // render loop asks for each of those patches itself and this
                        // window has nothing to contribute.
                        DiffMerges::Separate => continue,
                        // `first-parent` is an ordinary two-way job.
                        DiffMerges::FirstParent | DiffMerges::Off => {}
                    }
                }
                jobs.push((n.id, n.parents.first().copied()));
                at.push(k);
            }
            let computed = super::diff::commit_patches_ahead(repo, &jobs, &self.patch_opts, paths)?;
            self.slots = (0..span.len())
                .map(|_| super::diff::Ahead::empty())
                .collect();
            for (slot, patch) in at.into_iter().zip(computed) {
                self.slots[slot] = patch;
            }
            for (slot, patch) in merged {
                self.slots[slot] = patch;
            }
            self.start = i;
        }
        // The record is due: what its reads printed goes out now, and a read that died dies
        // here, with every earlier record written (log-tree.c:1176-1222).
        let slot = &mut self.slots[i - self.start];
        record_rename_warnings(rename_warn, slot.rename_warn);
        crate::unpack_sparse::replay_lookups(repo, slot.lookups.drain(..));
        for line in slot.errors.drain(..) {
            eprintln!("{line}");
        }
        if slot.patch.is_err() {
            return std::mem::replace(&mut slot.patch, Ok(Vec::new())).map(|_| &[][..]);
        }
        Ok(slot.patch.as_deref().unwrap_or_default())
    }
}

/// `--diff-merges=<mode>` (diff-merges.c): what a merge commit's patch shows.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum DiffMerges {
    /// The default: a merge gets no patch.
    Off,
    /// `-m` / `--diff-merges=separate`: one ordinary patch per parent, each
    /// preceded by its own copy of the commit header.
    Separate,
    /// `-c` / `--diff-merges=combined`: one `diff --combined` section per path
    /// that differs from every parent.
    Combined,
    /// `--cc` / `--diff-merges=dense-combined`: the same, headed `diff --cc`.
    DenseCombined,
    /// `--diff-merges=first-parent`: an ordinary patch against the first parent.
    FirstParent,
}

/// `diff_merges_setup_func_t` (diff-merges.c:7): which of the setters
/// `func_by_opt()` hands back runs — `set_none`, `set_first_parent`,
/// `set_separate`, `set_combined`, `set_dense_combined` or `set_remerge_diff`.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum MergesSetup {
    None,
    FirstParent,
    Separate,
    Combined,
    DenseCombined,
    Remerge,
}

impl MergesSetup {
    /// `func_by_opt()` (diff-merges.c:70-87). `m` and `on` return
    /// `set_to_default`, which starts as `set_separate` (diff-merges.c:10) and
    /// which `log.diffMerges` moves ([`diff_merges_default`]); `default` is its
    /// value.
    pub(crate) fn by_opt(v: &str, default: MergesSetup) -> Option<Self> {
        Some(match v {
            "off" | "none" => MergesSetup::None,
            "1" | "first-parent" => MergesSetup::FirstParent,
            "separate" => MergesSetup::Separate,
            "c" | "combined" => MergesSetup::Combined,
            "cc" | "dense-combined" => MergesSetup::DenseCombined,
            "r" | "remerge" => MergesSetup::Remerge,
            "m" | "on" => default,
            _ => return None,
        })
    }

    /// The `separate_merges`/`first_parent_merges`/`combine_merges`/
    /// `dense_combined_merges` mode the setter leaves, as [`DiffMerges`] spells it,
    /// and whether it raised `remerge_diff`. `set_remerge_diff()` is carried as
    /// `separate` beside the flag, which `log_tree_diff()` tests first
    /// (log-tree.c:1134).
    pub(crate) fn mode(self) -> (DiffMerges, bool) {
        match self {
            MergesSetup::None => (DiffMerges::Off, false),
            MergesSetup::FirstParent => (DiffMerges::FirstParent, false),
            MergesSetup::Separate => (DiffMerges::Separate, false),
            MergesSetup::Combined => (DiffMerges::Combined, false),
            MergesSetup::DenseCombined => (DiffMerges::DenseCombined, false),
            MergesSetup::Remerge => (DiffMerges::Separate, true),
        }
    }

    /// `simplify_history = 0`, which `set_separate()` (and `set_first_parent()`
    /// through it) and `set_remerge_diff()` do (diff-merges.c:40, :67).
    pub(crate) fn clears_simplify_history(self) -> bool {
        matches!(self, MergesSetup::FirstParent | MergesSetup::Separate | MergesSetup::Remerge)
    }
}

/// [`diff_merges_default`] for a command that parses its options before this
/// port opens the repository — a lone `-h`, which `parse_options()` answers,
/// and `git show` — where `git_log_config()` has already run (builtin/log.c:674,
/// :792, :837). Outside a repository the setter stays `set_separate`, and
/// opening it is left to the caller, which reports the failure.
pub(crate) fn diff_merges_config_gently() -> MergesSetup {
    match crate::setup::discover() {
        Ok(repo) => diff_merges_default(&repo),
        Err(_) => MergesSetup::Separate,
    }
}

/// `set_to_default` after `git_log_config()` has run (builtin/log.c:498-502):
///
/// ```c
/// if (!strcmp(var, "log.diffmerges")) {
///         if (!value)
///                 return config_error_nonbool(var);
///         return diff_merges_config(value);
/// }
/// ```
///
/// The callback sees every occurrence in configuration order, so the first one
/// that `diff_merges_config()` refuses (diff-merges.c:103-112) ends the command
/// with `configset_iter()`'s `git_die_config_linenr()` (config.c:1654-1673),
/// even when a later line would have set a valid value; a valueless one prints
/// `config_error_nonbool()`'s `error()` first. `m`/`on` assign `set_to_default`
/// to itself, so they leave whatever an earlier line chose.
pub(crate) fn diff_merges_default(repo: &gix::Repository) -> MergesSetup {
    let mut default = MergesSetup::Separate;
    for v in crate::config::walk_config(repo).into_iter().filter(|v| v.key == "log.diffmerges") {
        let Some(value) = v.value.as_deref() else {
            eprintln!("error: missing value for '{}'", v.key);
            crate::config::die_128(&v.origin.die_linenr(&v.key));
        };
        match MergesSetup::by_opt(value, default) {
            Some(setup) => default = setup,
            None => crate::config::die_128(&v.origin.die_linenr(&v.key)),
        }
    }
    default
}

#[derive(Clone)]
pub(crate) struct Node {
    pub(crate) id: ObjectId,
    pub(crate) parents: Vec<ObjectId>,
    pub(crate) time: i64,
    /// `--source`: the ref/argument this commit was first reached from. Empty when
    /// `--source` is off (the field is never rendered in that case).
    pub(crate) source: String,
    /// Order this node entered the frontier, which is what breaks a date tie.
    /// Set by the walk at push time; never rendered.
    pub(crate) seq: u64,
    /// `--boundary`: an excluded commit that a shown commit descends from, which
    /// git prints with a `-` mark after the rest of the walk.
    pub(crate) boundary: bool,
    /// `SYMMETRIC_LEFT`: reachable from the left endpoint of an `A...B`, which is what
    /// `--left-right` prints as `<` and what `cherry_pick_list()` splits the difference on.
    pub(crate) symmetric_left: bool,
    /// `PATCHSAME`: `cherry_pick_list()` found this commit's change on the other side of the
    /// symmetric difference. Printed as `=`, or dropped outright by `--cherry-pick`.
    pub(crate) patch_same: bool,
    /// `--follow`: the name the tracked file had *at this commit*, which is what
    /// its diff and name formats are limited to. `None` when not following.
    pub(crate) follow_path: Option<gix::bstr::BString>,
    /// `graph_width(opt->graph)` at the moment `show_log()` renders this commit —
    /// the width of the `--graph` prefix its first row carries, which a `%<|(<N>)`
    /// column target has to leave room for. Zero unless `--graph` is on; filled in
    /// by [`measure_graph_widths`] once the walk's node list is final.
    pub(crate) graph_width: i32,
    /// `-g`/`--walk-reflogs`: the reflog entry this record stands for. `None` for
    /// an ordinary ancestry walk, which is what leaves every `%g…` placeholder and
    /// the `Reflog:` header lines empty.
    pub(crate) reflog: Option<ReflogEntry>,
}

/// One walked reflog entry: git's `struct reflog_info` together with the
/// `<ref>@{…}` selector [`ReflogEntry::selector`] prints for it.
///
/// A reflog walk yields one of these per entry, newest first, and the same commit
/// may appear under several of them — a reflog records where a ref *was*, so a
/// reset and the commit it went back to are two entries naming one object.
#[derive(Clone)]
pub(crate) struct ReflogEntry {
    /// `commit_reflog->reflogs->ref`: the ref as `-g` was asked for it — `HEAD`,
    /// `main`, or the full name `--all` supplies. The `Reflog:` line and `%gD`
    /// print it as-is; `%gd` shortens it.
    refname: String,
    /// `reflogs->nr - 2 - recno` once the entry has been consumed: its `@{<n>}`.
    index: usize,
    /// The entry's own clock — what `@{<date>}` prints under an explicit `--date=`,
    /// and what orders a walk spanning several reflogs.
    time: gix::date::Time,
    /// `info->email`, which git prints whole inside the `Reflog:` parentheses.
    who_name: Vec<u8>,
    who_email: Vec<u8>,
    /// The entry's message, without its trailing newline (`%gs`).
    message: Vec<u8>,
    /// `info->noid`: what the ref pointed at *after* this update, which is the
    /// commit the record shows.
    new_oid: ObjectId,
    /// `commit_reflog->selector`: how the walk was asked for, which decides
    /// whether the selector prints an index or a date.
    kind: ReflogSelector,
}

/// git's `enum selector_type`: how the `@{…}` on a `-g` argument was spelled.
///
/// It outranks `--date=`: `HEAD@{1}` keeps index selectors under `--date=short`,
/// and `HEAD@{yesterday}` prints dates without one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReflogSelector {
    /// No `@{…}`: index form unless `--date=` was given (git's `force_date`).
    None,
    /// `@{<n>}`: always the index form.
    Index,
    /// `@{<date>}`: always the date form.
    Date,
}

/// Where in a ref's log a `-g <name>` argument starts, per `add_reflog_for_walk()`.
enum ReflogStart {
    /// No `@{…}` suffix: the newest entry.
    Newest,
    /// `@{<n>}`: `n` entries back from the newest. `strtoul()`'s value lands in
    /// `int recno`, so a count that wraps negative is looked up by time instead.
    Index(i32),
    /// `@{<date>}`: the newest entry that was already current then.
    Date(i64),
}

/// Split a `-g` argument into the ref to read and the entry to start at.
///
/// `add_reflog_for_walk()` looks at the *first* `@`, requires a `{` after it, and
/// reads the rest with `strtoul`: digits followed by `}` is an index, anything
/// else goes to `approxidate()`. A name without `@{` starts at the newest entry.
fn split_reflog_name(name: &str) -> (&str, ReflogStart) {
    let Some(at) = name.find('@') else {
        return (name, ReflogStart::Newest);
    };
    let Some(inner) = name[at + 1..].strip_prefix('{') else {
        return (name, ReflogStart::Newest);
    };
    let base = &name[..at];
    // `recno = strtoul(at + 2, &ep, 10); if (*ep != '}')` (reflog-walk.c:172-173):
    // `strtoul()` skips leading whitespace and takes a sign, and answers 0
    // having consumed nothing for an empty run, which is what `@{}` gets.
    let (recno, end) = super::show_branch::strtoul(inner);
    if inner[end..].starts_with('}') {
        (base, ReflogStart::Index(recno))
    } else {
        // git hands `approxidate` the tail as-is, closing brace included; it
        // tokenizes on non-alphanumerics and ignores what it cannot read.
        (base, ReflogStart::Date(crate::date::approxidate(inner)))
    }
}

impl ReflogEntry {
    /// `get_reflog_timestamp()` (reflog-walk.c:302-312): the entry's own clock, which
    /// `comparison_date()` (revision.c:4211-4217) measures `--since`/`--until` against.
    pub(crate) fn seconds(&self) -> i64 {
        self.time.seconds
    }

    /// `get_reflog_selector()`: `<ref>@{<n>}`, or `<ref>@{<date>}` when `--date=`
    /// was given on the command line (git's `force_date`, i.e.
    /// `revs->date_mode_explicit`). `shorten` is `%gd`'s short ref; the `Reflog:`
    /// line and `%gD` pass `false`.
    fn selector(
        &self,
        repo: &gix::Repository,
        shorten: bool,
        date_mode: DateMode,
        force_date: bool,
        now: i64,
    ) -> String {
        // `refs_shorten_unambiguous_ref(store, ref, 0)` (reflog-walk.c:252) — the
        // *non-strict* form, which walks `ref_rev_parse_rules` and keeps the
        // shortest suffix that resolves back to this ref and no other. A plain
        // category strip is not the same function: with both `refs/heads/dup` and
        // `refs/tags/dup` present, stock shortens `refs/heads/dup` to `heads/dup`
        // (measured), because `dup` would be ambiguous.
        let name = if shorten {
            super::reflog::shorten_ref_unambiguous(repo, &self.refname)
        } else {
            self.refname.clone()
        };
        // `selector == SELECTOR_DATE || (selector == SELECTOR_NONE && force_date)`.
        let force_date = match self.kind {
            ReflogSelector::Date => true,
            ReflogSelector::Index => false,
            ReflogSelector::None => force_date,
        };
        if force_date {
            let when = fmt_time(self.time.seconds, self.time.offset, date_mode, now);
            format!("{name}@{{{when}}}")
        } else {
            format!("{name}@{{{}}}", self.index)
        }
    }
}

/// `read_complete_reflog()`'s four spellings of the argument (reflog-walk.c:68-103),
/// in the order it tries them: as typed, then the reference it resolves to under
/// `RESOLVE_REF_READING`, then `refs/<name>`, then `refs/heads/<name>`.
///
/// The last two are what make `git log -g <name>` work for a name whose *resolution*
/// lands somewhere without a log. With both a branch and a tag called `dup`,
/// `refs_resolve_refdup()` answers `refs/tags/dup` (tags precede heads in
/// `ref_rev_parse_rules`) and that ref has no reflog, so only the `refs/heads/`
/// spelling reaches the branch's log — measured against stock 2.55.0, which prints
/// `dup@{0}` there while resolution alone finds nothing.
fn reflog_candidates(repo: &gix::Repository, name: &str) -> Vec<String> {
    [
        Some(name.to_string()),
        super::reflog::resolve_ref_reading(repo, name),
        Some(format!("refs/{name}")),
        Some(format!("refs/heads/{name}")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// `read_complete_reflog()` (reflog-walk.c:68-103): the entries of the first of
/// [`reflog_candidates`] that has any, each recorded under `ref` **as typed**
/// (`reflogs->ref = xstrdup(ref)`), whichever spelling supplied them.
fn read_complete_reflog(
    repo: &gix::Repository,
    name: &str,
    kind: ReflogSelector,
) -> Result<Vec<ReflogEntry>> {
    let mut items: Vec<ReflogEntry> = Vec::new();
    for cand in reflog_candidates(repo, name) {
        let Some(reference) = repo.try_find_reference(cand.as_str()).ok().flatten() else {
            continue;
        };
        let mut platform = reference.log_iter();
        let Some(iter) = platform.all()? else {
            continue;
        };
        read_reflog_entries(iter, name, kind, &mut items);
        // `if (reflogs->nr == 0)` guards each fallback, so the first spelling with
        // any entry at all is the one that answers.
        if !items.is_empty() {
            break;
        }
    }
    Ok(items)
}

/// A ref's whole reflog in git's stored order (oldest entry first), each entry
/// carrying the `@{<n>}` index its selector prints — `add_reflog_for_walk()`'s
/// lookup (reflog-walk.c:189-210).
///
/// `read_complete_reflog()` runs on the name as typed; only when that finds no
/// entry does `repo_dwim_log()` get a say, and only a single match replaces the
/// name (`if (ret > 1) free(b); else if (ret == 1) { … branch = b; … }`) before
/// the log is read again under it. That is why `-g main` keeps `main@{0}`, while
/// `-g origin/main` prints `refs/remotes/origin/main@{0}` and `-g @` prints
/// `HEAD@{0}`: `repo_dwim_log()` runs `substitute_branch_name()` first, which
/// turns a bare `@` into `HEAD` (refs.c:839-843).
///
/// `None` means the ref has no log. That is not an error: `add_reflog_for_walk()`
/// answers -1 and `add_pending_object_with_path()` returns without pending the
/// commit either way, so `git log -g <tag>` prints nothing and exits 0.
fn read_reflog(
    repo: &gix::Repository,
    name: &str,
    kind: ReflogSelector,
) -> Result<Option<Vec<ReflogEntry>>> {
    let mut items = read_complete_reflog(repo, name, kind)?;
    if items.is_empty() {
        if let (1, Some(dwimmed)) = crate::objname::dwim_log(repo, name) {
            items = read_complete_reflog(repo, &dwimmed, kind)?;
        }
    }
    if items.is_empty() {
        return Ok(None);
    }
    let nr = items.len();
    for (k, item) in items.iter_mut().enumerate() {
        item.index = nr - 1 - k;
    }
    Ok(Some(items))
}

/// `read_one_reflog()`: one stored line per entry, in the order the file holds them
/// (oldest first). The `@{<n>}` index is filled in by the caller, since it counts
/// down from the newest and is only known once the whole log has been read.
fn read_reflog_entries<'a>(
    iter: impl Iterator<Item = std::result::Result<gix::refs::file::log::LineRef<'a>, gix::refs::file::log::iter::decode::Error>>,
    refname: &str,
    kind: ReflogSelector,
    items: &mut Vec<ReflogEntry>,
) {
    for line in iter {
        let Ok(line) = line else { break };
        items.push(ReflogEntry {
            refname: refname.to_string(),
            // Filled in below: the index counts down from the newest entry, so it
            // is only known once the whole log has been read.
            index: 0,
            time: line.signature.time().ok().unwrap_or_default(),
            who_name: line.signature.name.to_vec(),
            who_email: line.signature.email.to_vec(),
            message: line.message.to_vec(),
            new_oid: line.new_oid(),
            kind,
        });
    }
}

/// One `struct commit_reflog`: a ref's complete log plus `recno`, the cursor that
/// walks it from the newest entry down.
struct ReflogCursor {
    items: Vec<ReflogEntry>,
    recno: i64,
}

impl ReflogCursor {
    /// `next_reflog_commit()`: step `recno` past any entry whose new object is not
    /// a commit — a reflog records ref updates, and a ref may have pointed at a
    /// tag, a tree, or an object this repository no longer holds.
    fn advance(&mut self, repo: &gix::Repository) {
        while self.recno >= 0 {
            let id = self.items[self.recno as usize].new_oid;
            if matches!(repo.find_header(id).map(|h| h.kind()), Ok(gix::objs::Kind::Commit)) {
                return;
            }
            self.recno -= 1;
        }
    }

    /// `log_timestamp()`: the clock of the entry the cursor is sitting on.
    fn time(&self) -> i64 {
        self.items[self.recno as usize].time.seconds
    }
}

/// `-g`/`--walk-reflogs`: the node list `next_reflog_entry()` produces.
///
/// Every named ref's log is read whole, then drained newest-entry-first across all
/// of them at once — git picks the log whose current entry is newest, and compares
/// with `>` so a tie leaves the earlier-named log ahead. Each node keeps the
/// commit's **real** parents: git saves them before the walk and `log_tree_diff()`
/// reads them back, so both the diff a record shows and the pathspec pruning that
/// decides whether it is shown at all are the ordinary ones. Only the *selection*
/// of commits comes from the reflog, which is why one commit can appear several
/// times over.
pub(super) fn reflog_walk(repo: &gix::Repository, names: &[String]) -> Result<Vec<Node>> {
    let reader = NodeReader::new(repo);
    let mut logs: Vec<ReflogCursor> = Vec::new();
    for name in names {
        // `add_pending_object_with_path()` (revision.c:306-316) hands
        // `add_reflog_for_walk()` the operand after `repo_interpret_branch_name()`,
        // with what the rewrite did not consume appended: `@{-1}` walks the
        // prior branch's log and `@{-1}@{1}` starts one entry into it.
        let name = reflog_walk_name(repo, name);
        let name = name.as_str();
        let (base, start) = split_reflog_name(name);
        let kind = match start {
            ReflogStart::Newest => ReflogSelector::None,
            ReflogStart::Index(_) => ReflogSelector::Index,
            ReflogStart::Date(_) => ReflogSelector::Date,
        };
        // `if (*branch == '\0') branch = resolve_refdup("HEAD")`: a bare `@{…}`
        // names the branch `HEAD` points at, so the selector shows that ref.
        let resolved;
        let base = if base.is_empty() {
            resolved = repo
                .head()
                .ok()
                .and_then(|h| h.referent_name().map(|n| n.as_bstr().to_str_lossy().into_owned()))
                .unwrap_or_else(|| "HEAD".to_string());
            resolved.as_str()
        } else {
            base
        };
        let Some(items) = read_reflog(repo, base, kind)? else { continue };
        let nr = items.len() as i64;
        let recno = match start {
            ReflogStart::Newest => nr - 1,
            // `commit_reflog->recno = reflogs->nr - recno - 1`, unchecked: a count
            // past the end simply leaves the cursor below zero and walks nothing.
            ReflogStart::Index(n) if n >= 0 => nr - i64::from(n) - 1,
            // `get_reflog_recno_by_time()`: the newest entry already current then,
            // or nothing at all when the log does not go back that far. The test
            // `timestamp >= array->items[i].timestamp` (reflog-walk.c:110) is over
            // `timestamp_t`, which is unsigned, so a date before the epoch
            // (`100.years.ago`) wraps past every entry and starts at the newest.
            // A negative `recno` takes the `recno < 0` arm with `timestamp` still
            // 0 (reflog-walk.c:156, :220-225).
            ReflogStart::Index(_) | ReflogStart::Date(_) => {
                let when = match start {
                    ReflogStart::Date(when) => when,
                    _ => 0,
                };
                match (0..items.len()).rev().find(|&i| when as u64 >= items[i].time.seconds as u64) {
                    Some(i) => i as i64,
                    None => continue,
                }
            }
        };
        let mut cursor = ReflogCursor { items, recno };
        cursor.advance(repo);
        logs.push(cursor);
    }

    let mut nodes: Vec<Node> = Vec::new();
    loop {
        let mut best: Option<usize> = None;
        for (li, log) in logs.iter().enumerate() {
            if log.recno < 0 {
                continue;
            }
            if best.is_none_or(|b| log.time() > logs[b].time()) {
                best = Some(li);
            }
        }
        let Some(bi) = best else { break };
        let entry = logs[bi].items[logs[bi].recno as usize].clone();
        logs[bi].recno -= 1;
        logs[bi].advance(repo);
        let mut node = reader.read(repo, entry.new_oid)?;
        node.seq = nodes.len() as u64;
        node.reflog = Some(entry);
        nodes.push(node);
    }
    Ok(nodes)
}

/// `revs->def` when nothing was named: `get_oid_with_context(revs->def, …)`,
/// and `diagnose_missing_default()` (revision.c:2985-2998) when that fails — a
/// symbolic ref to a branch with no commits yet names the branch, anything else
/// is "broken". `Err` is the `die()` text without its `fatal: ` prefix.
pub(super) fn resolve_default(repo: &gix::Repository, def: &str) -> std::result::Result<ObjectId, String> {
    if let Some(id) = crate::objname::resolve(repo, def) {
        return Ok(id);
    }
    // `refs_resolve_ref_unsafe(…, def, 0, NULL, &flags)`: the name exactly as
    // given, no DWIM — so a bare branch name is not found at all.
    let unborn = repo
        .try_find_reference(def)
        .ok()
        .flatten()
        .filter(|r| r.name().as_bstr() == def)
        .and_then(|r| match r.target() {
            gix::refs::TargetRef::Symbolic(target) => Some(target.as_bstr().to_string()),
            gix::refs::TargetRef::Object(_) => None,
        });
    match unborn {
        Some(target) => {
            let branch = target.strip_prefix("refs/heads/").unwrap_or(&target);
            Err(format!("your current branch '{branch}' does not have any commits yet"))
        }
        None => Err("your current branch appears to be broken".to_string()),
    }
}

/// What `prepare_show_merge()` (revision.c:1994-2039) adds to a walk for
/// `--merge`: `HEAD` (pended with `SYMMETRIC_LEFT`), the other side of the
/// operation in progress, their merge bases as `UNINTERESTING | BOTTOM`, and a
/// pathspec of the conflicted index paths that the user's pathspec selects.
pub(super) struct ShowMerge {
    pub(super) head: ObjectId,
    pub(super) other: ObjectId,
    /// `lookup_other_head()`'s answer, which is the name the tip is pended under.
    pub(super) other_name: &'static str,
    pub(super) bases: Vec<ObjectId>,
    /// Each unmerged path once, in index order. Empty means no path limiting at
    /// all — `parse_pathspec()` of an empty list — not "match nothing".
    pub(super) paths: Vec<Vec<u8>>,
}

/// `prepare_show_merge()` and `lookup_other_head()` (revision.c:1975-2039).
/// `Err` is a `die()` text without its `fatal: ` prefix.
pub(super) fn prepare_show_merge(
    repo: &gix::Repository,
    user_pathspecs: &[Vec<u8>],
) -> Result<std::result::Result<ShowMerge, String>> {
    let Ok(head) = repo.head_id().map(|id| id.detach()) else {
        return Ok(Err("--merge without HEAD?".to_string()));
    };
    // `refs_read_ref_full(…, RESOLVE_REF_READING | RESOLVE_REF_NO_RECURSE, …)`:
    // the pseudoref file itself, whose first line is the id (`MERGE_HEAD` of an
    // octopus holds one per line). A `ref: ` line reads back as the null id.
    let mut found: Option<(&'static str, ObjectId)> = None;
    for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "REBASE_HEAD"] {
        // A reftable repository keeps all but `MERGE_HEAD` in the worktree's
        // stack: the record itself, a symbolic one refused the same way.
        if crate::refstore::is_reftable(repo) {
            match crate::refstore::state_ref_read(repo, name)? {
                Some(crate::refstore::StateRef::Object(id)) => {
                    found = Some((name, id));
                    break;
                }
                Some(crate::refstore::StateRef::Symbolic(_)) => {
                    return Ok(Err(format!("{name} exists but is a symbolic ref")));
                }
                None => continue,
            }
        }
        let Ok(text) = std::fs::read(repo.git_dir().join(name)) else { continue };
        let first = text.split(|&b| b == b'\n').next().unwrap_or_default();
        if first.starts_with(b"ref:") {
            return Ok(Err(format!("{name} exists but is a symbolic ref")));
        }
        let hex_len = repo.object_hash().len_in_hex();
        if let Some(id) = first.get(..hex_len).and_then(|hex| ObjectId::from_hex(hex).ok()) {
            found = Some((name, id));
            break;
        }
    }
    let Some((other_name, other)) = found else {
        return Ok(Err("--merge requires one of the pseudorefs MERGE_HEAD, CHERRY_PICK_HEAD, \
                       REVERT_HEAD or REBASE_HEAD"
            .to_string()));
    };
    let bases: Vec<ObjectId> = match repo.merge_bases_many(head, &[other]) {
        Ok(bases) => bases.into_iter().map(|b| b.detach()).collect(),
        Err(_) => Vec::new(),
    };
    // `ce_path_match(istate, ce, &revs->prune_data, NULL)` per unmerged path, the
    // stages of one path counted once.
    let index = repo.index_or_load_from_head_or_empty()?;
    let matcher = match user_pathspecs.is_empty() {
        true => None,
        false => Some(PathspecMatcher::new(repo, user_pathspecs)?),
    };
    let mut paths: Vec<Vec<u8>> = Vec::new();
    for entry in index.entries() {
        if entry.stage() == gix::index::entry::Stage::Unconflicted {
            continue;
        }
        let path = entry.path(&index).to_vec();
        if paths.last() == Some(&path) {
            continue;
        }
        if matcher.as_ref().is_none_or(|m| m.matches(&path)) {
            paths.push(path);
        }
    }
    Ok(Ok(ShowMerge { head, other, other_name, bases, paths }))
}

/// The excluded revision a `--walk-reflogs` run would have to start from, spelled
/// the way `add_reflog_for_walk()` names it.
///
/// git expands `a..b` into `b ^a` and `a...b` into `a b ^<merge-base>`, so either
/// range pends an UNINTERESTING tip; `--not` swaps which side that is. `None` when
/// every argument is a plain positive revision.
pub(super) fn reflog_excluded_tip(
    repo: &gix::Repository,
    revs: &[String],
    negated: &[bool],
    seen_dashdash: bool,
) -> Option<String> {
    reflog_excluded_spec(repo, revs, negated, seen_dashdash).map(|name| reflog_walk_name(repo, &name))
}

/// The name `add_pending_object_with_path()` (revision.c:306-316) hands
/// `add_reflog_for_walk()` for a pended operand:
///
/// ```c
/// int len = repo_interpret_branch_name(the_repository, name, namelen, &buf, &options);
/// if (0 < len && len < namelen && buf.len)
///         strbuf_addstr(&buf, name + len);
/// add_reflog_for_walk(revs->reflog_info, (struct commit *)obj,
///                     buf.buf[0] ? buf.buf: name);
/// ```
///
/// [`crate::objname::interpret_branch_name`] answers with the tail already
/// appended.
fn reflog_walk_name(repo: &gix::Repository, name: &str) -> String {
    match crate::objname::interpret_branch_name(repo, name) {
        Some(Ok(rewritten)) if !rewritten.is_empty() => rewritten,
        _ => name.to_string(),
    }
}

/// [`reflog_excluded_tip`] before the name is interpreted.
fn reflog_excluded_spec(
    repo: &gix::Repository,
    revs: &[String],
    negated: &[bool],
    seen_dashdash: bool,
) -> Option<String> {
    for (spec, flip) in revs.iter().zip(negated.iter().copied()) {
        // `handle_revision_arg()` resolves the operand before anything is
        // pended, so a name `get_oid_basic()` refuses for its `@{-…}` ends at
        // `bad revision`/`ambiguous argument` and never reaches
        // `add_reflog_for_walk()`.
        if crate::objname::nth_prior_refused_operand(repo, spec) {
            return None;
        }
        // `handle_revision_arg_1()` returns before `handle_dotdot()` for a
        // bare `..`, so it is never pended and `add_reflog_for_walk()` never
        // sees it -- nor anything after it, because that operand sends
        // `setup_revisions()` down the filename fallback, which makes prune
        // data of the rest of argv. Splitting it here instead read `..` as
        // `HEAD..HEAD` and raised `cannot walk reflogs for HEAD` ahead of the
        // pathspec layer's own diagnosis.
        if crate::objname::is_parent_directory_pathspec(spec, seen_dashdash) {
            return None;
        }
        if let Some(rest) = spec.strip_prefix('^') {
            if !flip {
                return Some(rest.to_string());
            }
            continue;
        }
        // `<rev>^!` and `<rev>^-<n>` pend the selected parents with
        // `flags ^ (UNINTERESTING | BOTTOM)`, and `add_parents_only()` pends
        // each one under `arg_` -- the operand with the mark already cut off.
        // So the name `add_reflog_for_walk()` dies with is `<rev>`, not the
        // operand as written. `^@` is the exception the flag records: it keeps
        // `flags`, pends the parents interesting, and leaves
        // `git reflog show HEAD^@` walking `HEAD`'s log.
        if let crate::objname::ParentsOnly::Mark { base, replaces, .. } =
            crate::objname::parents_only(spec)
        {
            if !replaces && !flip {
                return Some(crate::objname::uninteresting_mark(base).0.to_string());
            }
        }
        if let Some((lhs, rhs)) = spec.split_once("...") {
            let l = if lhs.is_empty() { "HEAD" } else { lhs };
            let r = if rhs.is_empty() { "HEAD" } else { rhs };
            // Each side through [`resolve_rev`], whose reflog reader takes the
            // frame fallback a failed peel leaves (object-name.c:1127-1133).
            let (l, r) = (resolve_rev(repo, l).ok()?, resolve_rev(repo, r).ok()?);
            return repo.merge_base(l, r).ok().map(|b| b.detach().to_string());
        }
        if let Some((lhs, rhs)) = spec.split_once("..") {
            let excluded = if flip { rhs } else { lhs };
            return Some(if excluded.is_empty() { "HEAD".to_string() } else { excluded.to_string() });
        }
        if flip {
            return Some(spec.clone());
        }
    }
    None
}

/// Heap order for the walk's frontier: newest commit-date first, ties broken by
/// insertion order — the commit that entered the frontier first pops first.
///
/// git's frontier is a list kept sorted by `commit_list_insert_by_date()`, which
/// walks past every entry whose date is *not older* than the new one before
/// splicing it in. Equal dates therefore come out first-in-first-out, and equal
/// dates are the norm rather than the exception: an import, a scripted series,
/// or any two commits inside the same second all tie. Breaking those ties by
/// object id instead reorders `git log` against git — and against this port's
/// own `rev-list`, which goes through gitoxide's date-ordered walk.
impl Ord for Node {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.time.cmp(&other.time).then_with(|| other.seq.cmp(&self.seq))
    }
}
impl PartialOrd for Node {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.time == other.time && self.seq == other.seq
    }
}
impl Eq for Node {}

/// Abbreviated object ids, memoised in the zero-copy cache.
///
/// `gix`'s `shorten_or_id()` disambiguates a prefix against the whole object
/// database on EVERY call, which measures ~60-90us per id here regardless of
/// repository size — on a 6375-commit `log --oneline` that alone is ~480ms of
/// the 530ms runtime (`%H` renders in 50ms, `%h` in 534ms; the delta is nothing
/// but abbreviation). git pays a couple of binary searches for the same answer.
///
/// The answer is a pure function of an immutable object id and the repository's
/// current hex length, so it is cached machine-wide, keyed by both. Object ids
/// are content addresses, so an entry is valid for every clone that holds the
/// object; the hex length is part of the key because the correct abbreviation
/// grows as a repository does, and a stale, now-ambiguous prefix must never be
/// served.
///
/// Nothing is loaded up front. The store is an mmap'd image searched per id
/// (`crate::rcache`), so a `log -5` touches a handful of pages instead of
/// decoding every abbreviation the machine has ever computed — which is what
/// reading them out of the SQLite ledger cost, hex-parsing each id on the way in.
struct AbbrevCache {
    /// The width `gix::Id::shorten_or_id()` will start disambiguating from for
    /// this repository, which is the half of the key that is not the object id.
    ///
    /// It has to be the *resolved* width and not the raw `core.abbrev` text,
    /// because `core.abbrev` is three different things (`git_default_core_config()`,
    /// environment.c):
    ///
    /// ```c
    /// if (!strcmp(var, "core.abbrev")) {
    ///         if (!value)
    ///                 return config_error_nonbool(var);
    ///         if (!strcasecmp(value, "auto"))
    ///                 default_abbrev = -1;
    ///         else if (!git_parse_maybe_bool_text(value))
    ///                 default_abbrev = GIT_MAX_HEXSZ;
    ///         else {
    ///                 int abbrev = git_config_int(var, value, ctx->kvi);
    ///                 if (abbrev < minimum_abbrev)
    ///                         return error(_("abbrev length out of range: %d"), abbrev);
    ///                 default_abbrev = abbrev;
    ///         }
    ///         return 0;
    /// }
    /// ```
    ///
    /// `auto` is a *derived* width and a false-y word (`no`, `off`, `false`, the
    /// empty value) is the **whole** hash — two answers that are never the same
    /// and must never share a key. Reading the key with `.integer("core.abbrev")`
    /// did share it: no integer parses out of `no`, so it and `auto` both landed
    /// on `0`. One `git -c core.abbrev=no log --oneline` then wrote every id it
    /// touched into `~/.zvcs/cache/abbrev` at 40 characters under the key `auto`
    /// reads, and every later `git log --oneline` in any clone on that machine
    /// served the full hash back — a persistent, machine-wide corruption from a
    /// single invocation, not per-process state.
    ///
    /// Resolving `auto` to its concrete width fixes a second, quieter version of
    /// the same hole: at `0` every `auto` repository shared one key, so an
    /// abbreviation computed while a repository was small stayed cached after it
    /// grew enough to need a longer prefix. [`crate::abbrev::configured_abbrev`]
    /// is the port of the C above and is shared with every other verb that has to
    /// agree on this width.
    hex_len: usize,
    /// The object store the abbreviations are unique in, and its state — the
    /// other half of what an answer depends on. `None` when the store's
    /// alternates cannot be resolved, which bypasses the shared image entirely.
    stamp: Option<std::sync::Arc<crate::abbrev::StoreStamp>>,
    /// Abbreviations computed by THIS cache. Anything else is one lookup away in
    /// the shared image, so only what the image lacks is held here.
    local: std::collections::HashMap<ObjectId, String>,
    /// New rows for the cache: the id's raw bytes as the image keys them, and the
    /// store generation the abbreviation was computed under.
    fresh: Vec<(Vec<u8>, u64, String)>,
}

impl AbbrevCache {
    fn new(repo: &gix::Repository) -> Self {
        // See [`AbbrevCache::hex_len`]: the resolved width, never the raw config
        // text, because `no`/`off`/`false` and `auto` are different answers.
        let hex_len = crate::abbrev::configured_abbrev(repo, repo.object_hash().len_in_hex());
        let stamp = crate::abbrev::StoreStamp::new(repo).map(std::sync::Arc::new);
        AbbrevCache { hex_len, stamp, local: Default::default(), fresh: Vec::new() }
    }

    /// A cache for a worker thread: the shared image and the store stamp need no
    /// handing over, and anything the worker computes stays private until
    /// [`absorb`](Self::absorb) takes it.
    fn fork(&self) -> Self {
        AbbrevCache {
            hex_len: self.hex_len,
            stamp: self.stamp.clone(),
            local: Default::default(),
            fresh: Vec::new(),
        }
    }

    /// Take what a forked cache computed. Two workers may have shortened the same
    /// id, which is harmless — the cache write is keyed by id, so a duplicate row
    /// overwrites itself with the same value.
    fn absorb(&mut self, other: Self) {
        self.local.extend(other.local);
        self.fresh.extend(other.fresh);
    }

    fn get(&mut self, id: gix::Id<'_>) -> String {
        let oid = id.detach();
        if let Some(short) = self.local.get(&oid) {
            return short.clone();
        }
        // The generation is read before the answer is computed, never after: see
        // [`crate::abbrev::StoreStamp`] for why that ordering is what keeps a
        // concurrently written object from being cached under the wrong state.
        let generation = self.stamp.as_ref().map(|s| s.generation(oid.as_slice()));
        if let Some(generation) = generation {
            if let Some(short) = crate::rcache::abbrev_load(oid.as_slice(), self.hex_len, generation) {
                return short.to_string();
            }
        }
        let short = id.shorten_or_id().to_string();
        if let Some(generation) = generation {
            self.fresh.push((oid.as_slice().to_vec(), generation, short.clone()));
        }
        self.local.insert(oid, short.clone());
        short
    }

    /// Hand what this run computed to the cache's writer thread.
    ///
    /// The rows are queued rather than written here: the command has its
    /// abbreviations already, and `run()` waits for the queue once, after the
    /// output is on its way. Losing a batch would only cost a recomputation, so
    /// nothing here reports an error.
    fn flush(self) {
        if self.fresh.is_empty() {
            return;
        }
        crate::rcache::cache_write(crate::rcache::CacheWrite::Abbrev {
            hex_len: self.hex_len,
            rows: self.fresh,
        });
    }
}

/// The byte two hex digits name, or `None` if either is not a hex digit. Upper
/// and lower case both count, as in git.
fn hex_byte(hi: Option<char>, lo: Option<char>) -> Option<u8> {
    let nibble = |c: Option<char>| c?.to_digit(16).map(|v| v as u8);
    Some((nibble(hi)? << 4) | nibble(lo)?)
}

/// Whether a user format can be rendered from the WALK alone — the ids and
/// parents already in hand — without reading each commit object.
///
/// git's `%H`/`%h`/`%P`/`%p` need nothing the walk did not already produce, and
/// on a deep history the object read is the whole cost: rendering `%H` for 6375
/// commits spent ~40ms opening objects for data it never used, which is why
/// zvcs's `%H` was slower than its own `--oneline`.
///
/// Anything else — a date, an author, a message, a decoration, a colour — still
/// takes the object, so the check is a deliberate whitelist: an unknown
/// placeholder answers `false` and keeps the faithful path.
fn format_is_walk_only(fmt: &str) -> bool {
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' {
            i += 1;
            continue;
        }
        let Some(&p) = chars.get(i + 1) else { return false };
        match p {
            'H' | 'h' | 'P' | 'p' | 'n' | '%' => i += 2,
            _ => return false,
        }
    }
    true
}

/// Expand a walk-only format for one node. Mirrors the placeholder handling in
/// [`expand_format`] for exactly the subset [`format_is_walk_only`] admits.
fn expand_walk_only(
    out: &mut Vec<u8>,
    fmt: &str,
    node: &Node,
    abbrev_commit: bool,
    cache: &std::cell::RefCell<AbbrevCache>,
    repo: &gix::Repository,
) {
    let short = |id: ObjectId| -> String {
        if abbrev_commit || true {
            cache.borrow_mut().get(id.attach(repo))
        } else {
            id.to_string()
        }
    };
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(chars[i].encode_utf8(&mut buf).as_bytes());
            i += 1;
            continue;
        }
        match chars.get(i + 1) {
            Some('H') => out.extend_from_slice(node.id.to_string().as_bytes()),
            Some('h') => out.extend_from_slice(short(node.id).as_bytes()),
            Some('P') => {
                let text: Vec<String> = node.parents.iter().map(ToString::to_string).collect();
                out.extend_from_slice(text.join(" ").as_bytes());
            }
            Some('p') => {
                let text: Vec<String> = node.parents.iter().map(|p| short(*p)).collect();
                out.extend_from_slice(text.join(" ").as_bytes());
            }
            Some('n') => out.push(b'\n'),
            Some('%') => out.push(b'%'),
            _ => {}
        }
        i += 2;
    }
}

/// Resolve a single revision to its object id (a range endpoint), `Err(())` if it
/// doesn't name anything — the caller turns that into git's bad-revision error.
/// The names `handle_revision_arg_1()` hands to `get_oid_with_context()` for one
/// revision argument: both endpoints of a range, the base of a `^@`/`^!` mark,
/// or the argument itself with any leading `^` stripped.
///
/// Only used to decide what to warn about — the resolutions themselves are spread
/// across the branches below, and several of them ask twice.
/// Everything `get_oid_basic()` writes to stderr for one revision operand, in
/// git's order: the `refname … is ambiguous.` block (object-name.c:902-912 and
/// 964-967) first, then the reflog reach warning (object-name.c:1006-1011).
///
/// `handle_revision_arg_1()` puts every endpoint of the token through
/// `get_oid_with_context()`, so both fire once per endpoint — twice for a range.
/// A range is not two independent operands, though: `handle_dotdot_1()` joins its
/// two resolutions with `||`
///
/// ```c
/// if (repo_get_oid_with_context(r, a, oc_flags, &a_oid, &a_oc) ||
///     repo_get_oid_with_context(r, b, oc_flags, &b_oid, &b_oc))
///         return -1;
/// ```
///
/// so a left endpoint that does not resolve means the right one is never looked
/// at and warns about nothing — `nosuch..<40-hex-ref>` is silent in stock 2.55.0
/// while `<40-hex-ref>..nosuch` warns once.
/// [`crate::objname::warn_dotdot_endpoints`] owns that rule for the ambiguity
/// half; the reflog half stops at the same place.
///
/// `ambiguity` is `warn_on_object_refname_ambiguity`, which
/// `read_revisions_from_stdin()` clears around a `--stdin` read. The reflog
/// warning carries no such gate, so it fires for a stdin line too.
pub(super) fn warn_operand(repo: &gix::Repository, spec: &str, ambiguity: bool) {
    let endpoints = revision_endpoints(spec);
    let range = crate::objname::split_range(spec).is_some();
    {
        // `ambiguity` is git's own switch, so hold it rather than skip the block:
        // it gates `get_oid_basic()`'s full-hex branch only, and the plain-name
        // warning underneath it has no such gate. Stock
        // `printf dup | git rev-list --stdin` prints
        // `warning: refname 'dup' is ambiguous.` while the same command is silent
        // for a 40-hex ref name.
        let _switch = (!ambiguity).then(crate::objname::AmbiguityWarnings::off);
        if range {
            crate::objname::warn_dotdot_endpoints(repo, spec);
        } else {
            for endpoint in &endpoints {
                crate::objname::warn_ambiguous_refname(repo, endpoint);
            }
        }
    }
    for endpoint in &endpoints {
        // `handle_dotdot()` runs before `handle_revision_arg_1()` strips the
        // exclusion mark, so an endpoint still carrying it fails the pair.
        if range && endpoint.starts_with('^') {
            break;
        }
        // `read_ref_at()`'s own `warning()` (`refs.c:1135`, `refs.c:1141`) comes
        // out of the same `get_oid_basic()` call as the one below it, just from
        // one frame deeper, so both belong on this one pass over the endpoints.
        if let Some(message) = crate::objname::read_ref_at_warning(repo, endpoint) {
            eprintln!("warning: {message}");
        }
        if let Some(warning) = crate::objname::reflog_reach_warning(repo, endpoint) {
            eprint!("{warning}");
        }
        // `peel_onion()`'s `error()` and the `get_oid_basic()` fallback after it
        // (`object-name.c:897-903`, :1127-1133) come out of the same
        // resolution, for an operand that then resolves anyway:
        // `HEAD@{1}^{blob}` is answered by reading `1}^{blob` as a date on
        // HEAD's log. A plain operand that fails reports them in its fatal
        // instead (see [`bad_revision_message_in_gated`]); a range endpoint
        // has no fatal of its own, since what dies is the whole token, whose
        // name `peel_onion()` cannot cut.
        if range || crate::objname::resolve_quiet(repo, endpoint).is_some() {
            crate::objname::report_peel_fallbacks(repo, endpoint);
        }
        if range {
            // Already warned about above, so this is the same resolution rather
            // than a second operand — `resolve_quiet` and not
            // [`crate::objname::AmbiguityWarnings`], whose switch git only reads
            // in `get_oid_basic()`'s full-hex branch and so cannot suppress the
            // plain-name warning.
            if crate::objname::resolve_quiet(repo, endpoint).is_none() {
                break;
            }
        }
    }
}

pub(super) fn revision_endpoints(spec: &str) -> Vec<&str> {
    if let Some(range) = crate::objname::split_range(spec) {
        return vec![range.a, range.b];
    }
    let base = spec
        .strip_suffix("^@")
        .or_else(|| spec.strip_suffix("^!"))
        .filter(|b| !b.is_empty())
        .unwrap_or(spec);
    vec![base.strip_prefix('^').filter(|rest| !rest.is_empty()).unwrap_or(base)]
}

fn resolve_rev(repo: &gix::Repository, spec: &str) -> Result<ObjectId, ()> {
    // `get_oid_basic()` answers a reflog operand, and a frame whose peel failed
    // falls back to it whole (`object-name.c:1127-1133`), so `^HEAD@{1}^{blob}`
    // excludes what `HEAD@{1}^{blob}` would walk — see
    // [`crate::objname::reflog_spec_oid`].
    if crate::objname::resolves_through_reflog(spec) {
        return crate::objname::reflog_spec_oid(repo, spec).map(|id| peel_to_commit(repo, id)).ok_or(());
    }
    // `get_short_oid()` under `GET_OID_COMMITTISH` decides a hex prefix in it
    // (revision.c:2074, :2227-2228); see [`crate::objname::hinted_spec`].
    let spec = crate::objname::hinted_spec(repo, spec, Some("committish")).ok_or(())?;
    let spec = spec.as_ref();
    repo.rev_parse_single(spec)
        .map(|id| id.detach())
        .or_else(|_| committish_short_oid(repo, spec).ok_or(()))
        .map(|id| peel_to_commit(repo, id))
}

/// `repo_get_oid_committish()`: the short-id lookup `log` runs and `rev-list`
/// does not.
///
/// `cmd_log_init()` sets `opt.revarg_opt = REVARG_COMMITTISH` (`builtin/log.c`),
/// which `handle_revision_arg_1()` turns into `GET_OID_COMMITTISH`
/// (`revision.c:2151-2152`):
///
/// ```c
/// if (revarg_opt & REVARG_COMMITTISH)
///         get_sha1_flags |= GET_OID_COMMITTISH;
/// ```
///
/// `get_short_oid()` then installs `disambiguate_committish_only` as `ds.fn`
/// (`object-name.c:527-537`), so a prefix shared by a commit and a blob resolves
/// to the commit instead of being ambiguous. `cmd_rev_list()` sets no such
/// option, which is why the same prefix is `short object ID … is ambiguous`
/// there and a walk here.
///
/// Only the bare-prefix spelling is covered: every suffixed form goes through
/// gitoxide's revspec parser, which has no hook for a type-preferring lookup.
fn committish_short_oid(repo: &gix::Repository, spec: &str) -> Option<ObjectId> {
    if spec.len() < crate::abbrev::MINIMUM_ABBREV
        || spec.len() >= repo.object_hash().len_in_hex()
        || !spec.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let prefix = gix::hash::Prefix::from_hex(&spec.to_ascii_lowercase()).ok()?;
    let mut candidates = std::collections::HashSet::new();
    repo.objects.lookup_prefix(prefix, Some(&mut candidates)).ok()?;
    // `disambiguate_committish_only()` keeps a commit, and a tag because a tag
    // peels towards one (`object-name.c:340-360`).
    let mut committish = candidates.iter().copied().filter(|id| {
        matches!(
            repo.find_header(*id).ok().map(|h| h.kind()),
            Some(gix::object::Kind::Commit) | Some(gix::object::Kind::Tag)
        )
    });
    let only = committish.next()?;
    committish.next().is_none().then_some(only)
}

/// The commit a revision names, following annotated tags.
///
/// `git log v1.0` walks from the COMMIT the tag points at; the tag object itself
/// is not a walkable node. Without this, every release tag — the most natural
/// thing to `git log` — failed with "was supposed to be of kind commit, but was
/// kind tag". A spec that names something with no commit behind it (a tree, a
/// blob) is left as-is so the walk reports it the way git does.
fn peel_to_commit(repo: &gix::Repository, id: ObjectId) -> ObjectId {
    repo.find_object(id)
        .ok()
        .and_then(|obj| obj.peel_tags_to_end().ok())
        .filter(|obj| obj.kind == gix::object::Kind::Commit)
        .map_or(id, |obj| obj.id)
}

/// Whether a revision argument puts anything on the UNINTERESTING side, judged from
/// the token alone.
///
/// `handle_revision_arg()` answers this from the objects it resolved, but a command
/// still scanning its arguments needs the same answer before it resolves anything:
/// `add_pending_object_with_path()` clears `revs->no_walk` the moment an
/// UNINTERESTING object is pended, which is `git-rev-list(1)`'s "`--no-walk` … has
/// no effect if a range is specified". Both spellings are positional, so the test
/// has to run per token rather than over the finished set.
///
/// Five forms exclude: `^<rev>`, the left side of `<a>..<b>`, the merge bases of
/// `<a>...<b>`, the parents `<rev>^!` adds, and — only under `--not`, which flips
/// them — the parents `<rev>^@` adds. `--not` flips the sense of the first and
/// leaves the ranges and `^!` alone, because each of those excludes one side of
/// itself whichever way round it is read.
pub(super) fn argument_excludes(spec: &str, negated: bool) -> bool {
    if spec.contains("..") {
        return true;
    }
    match crate::objname::parents_only(spec) {
        // `^!` and `^-<n>` pend the selected parents with
        // `flags ^ (UNINTERESTING | BOTTOM)` and the commit itself with `flags`
        // (revision.c:2186-2207), so whichever way `--not` leaves them one of the
        // two sides is always UNINTERESTING.
        crate::objname::ParentsOnly::Mark { replaces: false, .. } => true,
        // `^@` pends only the parents, and with `flags` unchanged — so they are
        // UNINTERESTING exactly when `--not` or a leading `^` on the base says so.
        crate::objname::ParentsOnly::Mark { base, replaces: true, .. } => {
            negated ^ base.starts_with('^')
        }
        _ => spec.starts_with('^') != negated,
    }
}

/// Whether [`argument_excludes`] holds whatever the objects turn out to be. The
/// merge bases of `<a>...<b>` and the parents of `<rev>^!`, `<rev>^-<n>` and
/// `<rev>^@` may be none at all, and then nothing clears `revs->no_walk`.
pub(super) fn argument_surely_excludes(spec: &str, negated: bool) -> bool {
    argument_excludes(spec, negated)
        && (negated || !spec.contains("..."))
        && matches!(crate::objname::parents_only(spec), crate::objname::ParentsOnly::Absent)
}

/// `repo_get_commit_buffer()` (commit.c:387-404) for a commit the commit-graph
/// supplied: dies when the object database cannot.
pub(super) fn commit_buffer<'r>(repo: &'r gix::Repository, id: ObjectId) -> Result<gix::Commit<'r>> {
    read_commit_buffer(repo, id).map_err(UnreadableCommit::raise)
}

/// [`commit_buffer`] for a record rendered ahead of its turn: the failure is an
/// [`UnreadableCommit`] that has printed nothing yet.
fn read_commit_buffer<'r>(repo: &'r gix::Repository, id: ObjectId) -> Result<gix::Commit<'r>> {
    let (object, lines) = gix::odb::store::capture_errors(|| repo.find_object(id));
    match object {
        Ok(object) => {
            lines.iter().for_each(|line| eprintln!("{line}"));
            Ok(object.try_into_commit()?)
        }
        Err(_) => Err(match super::fsck::corrupt_loose_object(repo, id) {
            Some(corrupt) => UnreadableCommit { errors: corrupt.errors, fatal: corrupt.fatal },
            None => UnreadableCommit { errors: Vec::new(), fatal: format!("cannot read commit object {id}") },
        }
        .into()),
    }
}

/// The `error:` lines and the `die()` of a commit buffer that cannot be read.
#[derive(Debug)]
struct UnreadableCommit {
    errors: Vec<String>,
    fatal: String,
}

impl UnreadableCommit {
    /// Print the lines and turn the rest into the `fatal:` the command ends with;
    /// any other error passes through.
    fn raise(err: anyhow::Error) -> anyhow::Error {
        match err.downcast::<UnreadableCommit>() {
            Ok(unreadable) => {
                unreadable.errors.iter().for_each(|line| eprintln!("{line}"));
                crate::fatal::die(unreadable.fatal)
            }
            Err(err) => err,
        }
    }
}

impl std::fmt::Display for UnreadableCommit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.fatal)
    }
}

impl std::error::Error for UnreadableCommit {}

/// `get_commit_tree_oid()` (commit.c:421-435) for a commit the object database
/// cannot supply but the commit-graph can.
pub(super) fn graph_only_tree(repo: &gix::Repository, id: ObjectId) -> Option<ObjectId> {
    if gix::odb::store::capture_errors(|| repo.find_header(id).is_ok()).0 {
        return None;
    }
    let graph = repo.commit_graph_if_enabled().ok().flatten()?;
    graph.commit_by_id(id).map(|commit| commit.root_tree_id().to_owned())
}

/// What `show_log()` has written by the time it asks for the commit's buffer
/// (log-tree.c:716-760): the id alone under `--oneline`, the `commit` line under
/// the built-in multi-line formats, nothing under a user format.
pub(super) fn show_log_head(repo: &gix::Repository, id: ObjectId, pretty: &Pretty, abbrev: bool) -> Vec<u8> {
    let name = if abbrev { crate::abbrev::default_unique_abbrev(repo, &id) } else { id.to_string() };
    match pretty {
        Pretty::Oneline => format!("{name} ").into_bytes(),
        Pretty::Short | Pretty::Medium | Pretty::Full | Pretty::Fuller | Pretty::Raw => {
            format!("commit {name}\n").into_bytes()
        }
        _ => Vec::new(),
    }
}

/// The commits a revision argument's `~<n>` / `^<n>` chain reads the parents of.
///
/// `get_oid_1()` follows such a chain one commit at a time, parsing each commit
/// it steps *off*. Which commits are parsed matters under `--no-walk`, where
/// `mark_parents_uninteresting()` is the only thing that spreads UNINTERESTING
/// and stops as soon as it meets a commit whose parents are not loaded yet
/// (revision.c:262-269, "normally we haven't parsed the parent yet"). So
/// `git rev-list --no-walk ^main main~2` drops `main~2` — walking to it parsed
/// the commit in between — while `^main side` keeps `side`, which names the same
/// generation through a ref and parses nothing on the way.
///
/// Only the `~<n>` and `^<n>` suffixes are read here. Any other spelling
/// (`^{commit}`, `@{…}`, `:/text`) ends the scan and contributes nothing, which
/// is the safe direction: fewer commits known to be parsed means less of the
/// history is marked, never more.
pub(super) fn navigation_path(repo: &gix::Repository, spec: &str) -> Vec<ObjectId> {
    // Peel the trailing chain off the base name, right to left.
    let mut ops: Vec<(u8, usize)> = Vec::new();
    let mut end = spec.len();
    while let Some(pos) = spec[..end].rfind(['~', '^']) {
        let tail = &spec[pos + 1..end];
        if !tail.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        ops.push((spec.as_bytes()[pos], if tail.is_empty() { 1 } else { tail.parse().unwrap_or(1) }));
        end = pos;
    }
    if ops.is_empty() || end == 0 {
        return Vec::new();
    }
    ops.reverse();
    let Ok(base) = repo.rev_parse_single(&spec[..end]) else {
        return Vec::new();
    };
    let Ok(commit) = repo.find_object(base.detach()).and_then(|o| o.peel_tags_to_end()) else {
        return Vec::new();
    };
    let mut cur = commit.id;
    let mut path = Vec::new();
    // One step reads `cur`'s parent list, so `cur` — not the commit stepped to —
    // is what ends up parsed.
    let mut step = |cur: &mut ObjectId, nth: usize, path: &mut Vec<ObjectId>| -> bool {
        let parents: Vec<ObjectId> =
            match repo.find_object(*cur).ok().and_then(|o| o.try_into_commit().ok()) {
                Some(c) => c.parent_ids().map(|p| p.detach()).collect(),
                None => return false,
            };
        path.push(*cur);
        match parents.get(nth.saturating_sub(1)) {
            Some(p) => {
                *cur = *p;
                true
            }
            None => false,
        }
    };
    for (op, n) in ops {
        if op == b'~' {
            for _ in 0..n {
                if !step(&mut cur, 1, &mut path) {
                    return path;
                }
            }
        } else if n > 0 && !step(&mut cur, n, &mut path) {
            // `<rev>^0` peels without reading a parent, so it parses nothing.
            return path;
        }
    }
    path
}

/// git's UNINTERESTING set as it stands under `--no-walk`.
///
/// `prepare_revision_walk()` returns before `limit_list()` when `revs->no_walk`
/// survived, so nothing paints the flag over the history: the only commits
/// carrying it are the negative endpoints themselves, their direct parents, and
/// whatever `mark_parents_uninteresting()` could reach onward through commits
/// the command line had already parsed (see [`navigation_path`]). A caller that
/// hands the full [`ancestor_closure`] to a `--no-walk` list drops commits git
/// still prints — `git log --no-walk main..side` keeps `side` even when `side`
/// is an ancestor of `main`.
pub(super) fn no_walk_uninteresting(
    repo: &gix::Repository,
    negatives: &[ObjectId],
    parsed: &HashSet<ObjectId>,
) -> HashSet<ObjectId> {
    let mut set: HashSet<ObjectId> = negatives.iter().copied().collect();
    // The negatives were parsed by `handle_commit()` itself, so their own parent
    // lists are always read; everything below that needs `parsed`.
    let mut stack: Vec<ObjectId> = negatives.to_vec();
    while let Some(id) = stack.pop() {
        let Some(commit) = repo.find_object(id).ok().and_then(|o| o.try_into_commit().ok()) else {
            continue;
        };
        for p in commit.parent_ids() {
            let pid = p.detach();
            if set.insert(pid) && parsed.contains(&pid) {
                stack.push(pid);
            }
        }
    }
    set
}

/// Everything a set of negative endpoints covers — the roots and every ancestor —
/// gathered by a plain ancestor DFS.
///
/// This is git's `UNINTERESTING` after `mark_parents_uninteresting()` has run over
/// the whole set, and it is what a caller needs when the flag has to be read off an
/// *object* rather than followed during a walk: `log` pre-seeds its `seen` set with
/// it, and `bundle` decides which pending refs still get written from it. A caller
/// that only walks does not need this — `gix-traverse` paints the same commits itself.
pub(super) fn ancestor_closure(repo: &gix::Repository, roots: &[ObjectId]) -> Result<HashSet<ObjectId>> {
    ancestor_closure_opt(repo, roots, false)
}

/// The commits `get_merge_bases_many_0()` (commit-reach.c) parses on its way to the
/// merge bases of `one` and `twos`, which are the commits whose parent lists
/// `mark_parents_uninteresting()` can follow afterwards.
///
/// `paint_down_to_common()` parses each parent it is about to queue with a flag the
/// parent lacks, and `remove_redundant_no_gen()` paints again from every base when
/// there are several. Without a commit-graph every generation is
/// `GENERATION_NUMBER_INFINITY`, so `paint_queue_get()` stops only once nothing
/// but `STALE` commits is queued. A repository with a commit-graph takes the
/// generation cut-offs this port does not model, and gets `None`.
pub(super) fn merge_base_parsed(
    repo: &gix::Repository,
    one: ObjectId,
    twos: &[ObjectId],
) -> Option<HashSet<ObjectId>> {
    if repo.commit_graph().is_ok() {
        return None;
    }
    const PARENT1: u8 = 1;
    const PARENT2: u8 = 2;
    const STALE: u8 = 4;
    const RESULT: u8 = 8;
    const ENQUEUED: u8 = 16;
    let reader = NodeReader::new(repo);
    let mut nodes: HashMap<ObjectId, (i64, Vec<ObjectId>)> = HashMap::new();
    let mut parsed: HashSet<ObjectId> = HashSet::new();
    let mut parse = |id: ObjectId, parsed: &mut HashSet<ObjectId>| -> Option<(i64, Vec<ObjectId>)> {
        parsed.insert(id);
        if let Some(node) = nodes.get(&id) {
            return Some(node.clone());
        }
        let node = reader.read(repo, id).ok()?;
        nodes.insert(id, (node.time, node.parents.clone()));
        Some((node.time, node.parents))
    };
    // `paint_down_to_common()` with its `paint_state` counters (commit-reach.c:87-275),
    // returning the flags it left, which the caller reads and then clears.
    let mut paint = |one: ObjectId, twos: &[ObjectId], parsed: &mut HashSet<ObjectId>| -> Option<(Vec<ObjectId>, HashMap<ObjectId, u8>)> {
        let mut flags: HashMap<ObjectId, u8> = HashMap::new();
        let mut result: Vec<ObjectId> = Vec::new();
        *flags.entry(one).or_default() |= PARENT1;
        if twos.is_empty() {
            return Some((vec![one], flags));
        }
        // `compare_commits_by_gen_then_commit_date()`: every generation is infinite
        // here, so the newest date wins and a tie keeps queue order.
        let mut queue: std::collections::BinaryHeap<(i64, std::cmp::Reverse<u64>, ObjectId)> =
            std::collections::BinaryHeap::new();
        let mut ctr = 0u64;
        let (mut p1, mut p2, mut mb) = (0usize, 0usize, 0usize);
        let count = |f: u8, delta: isize, p1: &mut usize, p2: &mut usize, mb: &mut usize| {
            let slot = match f & (PARENT1 | PARENT2 | STALE) {
                PARENT1 => p1,
                PARENT2 => p2,
                x if x == PARENT1 | PARENT2 => mb,
                _ => return,
            };
            *slot = slot.wrapping_add_signed(delta);
        };
        let mut put = |id: ObjectId,
                       add: u8,
                       flags: &mut HashMap<ObjectId, u8>,
                       queue: &mut std::collections::BinaryHeap<(i64, std::cmp::Reverse<u64>, ObjectId)>,
                       time: i64,
                       counters: (&mut usize, &mut usize, &mut usize)| {
            let (p1, p2, mb) = counters;
            let f = flags.entry(id).or_default();
            let old = *f;
            *f |= add;
            if old & ENQUEUED != 0 {
                count(old, -1, p1, p2, mb);
                count(*f, 1, p1, p2, mb);
            } else {
                *f |= ENQUEUED;
                queue.push((time, std::cmp::Reverse(ctr), id));
                ctr += 1;
                count(*f, 1, p1, p2, mb);
            }
        };
        let time = parse(one, parsed)?.0;
        put(one, 0, &mut flags, &mut queue, time, (&mut p1, &mut p2, &mut mb));
        for &two in twos {
            let time = parse(two, parsed)?.0;
            put(two, PARENT2, &mut flags, &mut queue, time, (&mut p1, &mut p2, &mut mb));
        }
        // `paint_queue_get()`: the counters still include the commit being popped.
        while let Some((_, _, id)) = queue.pop() {
            let f = flags.get_mut(&id).expect("queued");
            *f &= !ENQUEUED;
            let current = *f;
            if mb == 0 && p1 == 0 && p2 == 0 {
                break;
            }
            count(current, -1, &mut p1, &mut p2, &mut mb);
            let mut paint_flags = current & (PARENT1 | PARENT2 | STALE);
            if paint_flags == PARENT1 | PARENT2 {
                if current & RESULT == 0 {
                    *flags.get_mut(&id).expect("queued") |= RESULT;
                    result.push(id);
                }
                paint_flags |= STALE;
            }
            let parents = parse(id, parsed)?.1;
            for p in parents {
                if flags.get(&p).copied().unwrap_or(0) & paint_flags == paint_flags {
                    continue;
                }
                let time = parse(p, parsed)?.0;
                put(p, paint_flags, &mut flags, &mut queue, time, (&mut p1, &mut p2, &mut mb));
            }
        }
        Some((result, flags))
    };
    // `merge_bases_many()` keeps the results the paint did not later mark `STALE`.
    if twos.contains(&one) {
        return Some(parsed);
    }
    let (result, flags) = paint(one, twos, &mut parsed)?;
    let bases: Vec<ObjectId> =
        result.into_iter().filter(|id| flags.get(id).copied().unwrap_or(0) & STALE == 0).collect();
    if bases.len() > 1 {
        // `remove_redundant_no_gen()` (commit-reach.c): paint from each base still
        // standing against the others; a base the others reach is redundant.
        let mut redundant = vec![false; bases.len()];
        for i in 0..bases.len() {
            if redundant[i] {
                continue;
            }
            let others: Vec<usize> = (0..bases.len()).filter(|&j| j != i && !redundant[j]).collect();
            let work: Vec<ObjectId> = others.iter().map(|&j| bases[j]).collect();
            let (_, flags) = paint(bases[i], &work, &mut parsed)?;
            if flags.get(&bases[i]).copied().unwrap_or(0) & PARENT2 != 0 {
                redundant[i] = true;
            }
            for &j in &others {
                if flags.get(&bases[j]).copied().unwrap_or(0) & PARENT1 != 0 {
                    redundant[j] = true;
                }
            }
        }
    }
    Some(parsed)
}

/// What `limit_list()` (revision.c:1446-1516) leaves behind on the objects: the
/// commits it painted `UNINTERESTING` and the ones carrying `SYMMETRIC_LEFT`.
pub(super) struct LimitPaint {
    pub(super) uninteresting: HashSet<ObjectId>,
    pub(super) left: HashSet<ObjectId>,
    /// The parent of an interesting commit `process_parents()` could not parse,
    /// which makes `limit_list()` return -1 (revision.c:1189-1205): the paint
    /// stops there, and the caller's setup fails.
    pub(super) abort: Option<WalkAbort>,
    /// The merges `try_to_simplify_commit()` cut down to one parent, with that
    /// parent (revision.c:1038-1054).
    pub(super) pruned: HashMap<ObjectId, ObjectId>,
}

/// The inputs of [`limit_list_paint`] that come from the command line.
pub(super) struct LimitInput<'a> {
    /// The positive tips with their `SYMMETRIC_LEFT` flag, in pending order.
    pub(super) tips: &'a [(ObjectId, bool)],
    /// The `UNINTERESTING` pending commits, merge bases of `A...B` included.
    pub(super) negatives: &'a [ObjectId],
    /// Commits whose parent lists were read before the walk (see [`navigation_path`]).
    pub(super) parsed: &'a HashSet<ObjectId>,
    pub(super) first_parent: bool,
    pub(super) exclude_first_parent_only: bool,
    pub(super) ages: &'a crate::revopt::Ages,
}

/// `limit_list()`'s commit-date walk, run for what it paints: `process_parents()`
/// passes `UNINTERESTING` from an uninteresting commit to all its parents
/// (revision.c:1146-1173) and `SYMMETRIC_LEFT` from an interesting one to the
/// parents it follows (revision.c:1182-1219), and `mark_parents_uninteresting()`
/// (revision.c:278-292) carries a fresh `UNINTERESTING` down every parent list
/// already read. The walk leaves through `still_interesting()` (revision.c:1306-1327):
/// once nothing interesting is queued and the queue's newest commit is older than
/// the last interesting one listed, it pops `SLOP` more uninteresting commits and
/// stops. Under clock skew that stop comes before the uninteresting side has
/// reached history the interesting side already listed, which then stays
/// interesting and is shown, as git shows it.
///
/// `try_to_simplify_commit()`'s parent pruning under a pathspec is not modelled:
/// every parent of an interesting commit is followed.
pub(super) fn limit_list_paint(repo: &gix::Repository, input: &LimitInput<'_>) -> LimitPaint {
    limit_list_paint_simplified(repo, input, None)
}

/// [`limit_list_paint`] with `try_to_simplify_commit()`'s merge pruning: `treesame`
/// answers whether a commit is TREESAME to a parent over the pathspec
/// (`rev_compare_tree()`), and is absent when nothing prunes.
pub(super) fn limit_list_paint_simplified(
    repo: &gix::Repository,
    input: &LimitInput<'_>,
    mut treesame: Option<&mut dyn FnMut(ObjectId, ObjectId) -> Result<bool>>,
) -> LimitPaint {
    const UNINTERESTING: u8 = 1;
    const SEEN: u8 = 2;
    const LEFT: u8 = 4;
    // `SLOP` (revision.c:1304).
    const SLOP: u32 = 5;
    struct Entry {
        flags: u8,
        time: i64,
        // `commit->parents` once the commit is parsed.
        parents: Option<Vec<ObjectId>>,
    }
    let reader = NodeReader::new(repo);
    let mut commits: HashMap<ObjectId, Entry> = HashMap::new();
    // `repo_parse_commit_gently()`: reads the date and the parent list once.
    let parse = |commits: &mut HashMap<ObjectId, Entry>, id: ObjectId| {
        let entry = commits.entry(id).or_insert(Entry { flags: 0, time: 0, parents: None });
        if entry.parents.is_none() {
            match reader.read(repo, id) {
                Ok(node) => {
                    entry.time = node.time;
                    entry.parents = Some(node.parents);
                }
                Err(_) => entry.parents = Some(Vec::new()),
            }
        }
    };
    // `repo_parse_commit_gently()` inside `limit_list()`'s walk: the same read, but
    // one that fails hands back what it printed and leaves the commit unparsed, so
    // the next child to reach it parses it, and fails, again (commit.c:525-534,
    // 641-660).
    let try_parse =
        |commits: &mut HashMap<ObjectId, Entry>, id: ObjectId, child: ObjectId| -> Result<(), WalkAbort> {
            let entry = commits.entry(id).or_insert(Entry { flags: 0, time: 0, parents: None });
            if entry.parents.is_some() {
                return Ok(());
            }
            match reader.read_parent(repo, id) {
                Ok(node) => {
                    entry.time = node.time;
                    entry.parents = Some(node.parents);
                    Ok(())
                }
                Err(_) => Err(WalkAbort::rediagnose(repo, id, child).unwrap_or(WalkAbort {
                    missing: id,
                    child,
                    cause: ParentReadFailure::Unreadable,
                })),
            }
        };
    // `mark_parents_uninteresting()`: descend through parsed commits only, and stop
    // at one already marked (`mark_one_parent_uninteresting()`, revision.c:254-276).
    let exclude_first = input.exclude_first_parent_only;
    let mark_parents_uninteresting = |commits: &mut HashMap<ObjectId, Entry>, id: ObjectId| {
        let take = if exclude_first { 1 } else { usize::MAX };
        let mut pending: Vec<ObjectId> = commits
            .get(&id)
            .and_then(|e| e.parents.as_ref())
            .map(|p| p.iter().take(take).copied().collect())
            .unwrap_or_default();
        while let Some(p) = pending.pop() {
            let entry = commits.entry(p).or_insert(Entry { flags: 0, time: 0, parents: None });
            if entry.flags & UNINTERESTING != 0 {
                continue;
            }
            entry.flags |= UNINTERESTING;
            if let Some(parents) = &entry.parents {
                pending.extend(parents.iter().take(take).copied());
            }
        }
    };
    for &id in input.parsed {
        parse(&mut commits, id);
    }
    // `prepare_revision_walk()` lists each pending commit once, sorted by date
    // with ties kept in pending order (`commit_list_sort_by_date()` is stable).
    let mut pending: Vec<ObjectId> = Vec::new();
    for &(id, left) in input.tips {
        parse(&mut commits, id);
        let entry = commits.get_mut(&id).expect("parsed");
        if left {
            entry.flags |= LEFT;
        }
        if entry.flags & SEEN == 0 {
            entry.flags |= SEEN;
            pending.push(id);
        }
    }
    for &id in input.negatives {
        parse(&mut commits, id);
        commits.get_mut(&id).expect("parsed").flags |= UNINTERESTING;
        // `handle_commit()` marks the ancestry it can already see (revision.c:432-433).
        mark_parents_uninteresting(&mut commits, id);
        let entry = commits.get_mut(&id).expect("parsed");
        if entry.flags & SEEN == 0 {
            entry.flags |= SEEN;
            pending.push(id);
        }
    }
    pending.sort_by(|a, b| commits[b].time.cmp(&commits[a].time));
    // `compare_commits_by_commit_date()`, newest first; equal dates leave in
    // insertion order (`prio_queue`'s counter).
    let mut queue: std::collections::BinaryHeap<(i64, std::cmp::Reverse<u64>, ObjectId)> =
        std::collections::BinaryHeap::new();
    let mut ctr = 0u64;
    let mut put = |queue: &mut std::collections::BinaryHeap<_>, time: i64, id: ObjectId| {
        queue.push((time, std::cmp::Reverse(ctr), id));
        ctr += 1;
    };
    for id in pending {
        put(&mut queue, commits[&id].time, id);
    }
    let mut slop = SLOP;
    let mut date = i64::MAX;
    let mut interesting_cache: Option<ObjectId> = None;
    let mut abort: Option<WalkAbort> = None;
    let mut pruned: HashMap<ObjectId, ObjectId> = HashMap::new();
    while let Some((_, _, id)) = queue.pop() {
        if interesting_cache == Some(id) {
            interesting_cache = None;
        }
        let time = commits[&id].time;
        // `if (revs->max_age != -1 && (commit->date < revs->max_age))` (revision.c:1474-1475).
        if input.ages.below_max_age(time) {
            commits.get_mut(&id).expect("queued").flags |= UNINTERESTING;
        }
        // `process_parents()`; a queued commit is never popped twice, so `ADDED`
        // needs no bit of its own here.
        let flags = commits[&id].flags;
        let parents = commits[&id].parents.clone().unwrap_or_default();
        if flags & UNINTERESTING != 0 {
            for p in parents {
                commits.entry(p).or_insert(Entry { flags: 0, time: 0, parents: None }).flags |= UNINTERESTING;
                // `if (repo_parse_commit_gently(revs->repo, p, 1) < 0) continue;`
                // (revision.c:1155-1159): `quiet_on_missing` silences only `Could
                // not read %s`, and a corrupt loose object still dies in the read.
                if let Err(failed) = try_parse(&mut commits, p, id) {
                    failed.report_gently();
                    if exclude_first {
                        break;
                    }
                    continue;
                }
                mark_parents_uninteresting(&mut commits, p);
                let entry = commits.get_mut(&p).expect("parsed");
                if entry.flags & SEEN == 0 {
                    entry.flags |= SEEN;
                    let t = entry.time;
                    put(&mut queue, t, p);
                }
                if exclude_first {
                    break;
                }
            }
        } else {
            let pass = flags & LEFT;
            let mut parents = parents;
            // `try_to_simplify_commit()` (revision.c:1182, 1014-1054): a merge's
            // parents are parsed in order up to the first relevant one it is
            // TREESAME to, which then stands alone in `commit->parents`. A parent
            // it cannot parse dies with `cannot simplify commit`, which the caller
            // raises from the abort.
            if let Some(same) = treesame.as_deref_mut().filter(|_| parents.len() > 1) {
                for (nth, &p) in parents.clone().iter().enumerate() {
                    if nth == 1 && input.first_parent {
                        break;
                    }
                    if let Err(failed) = try_parse(&mut commits, p, id) {
                        abort = Some(failed);
                        break;
                    }
                    // `relevant_commit()`: not UNINTERESTING, or a BOTTOM one.
                    let relevant = commits[&p].flags & UNINTERESTING == 0 || input.negatives.contains(&p);
                    if relevant && same(id, p).unwrap_or(false) {
                        parents = vec![p];
                        commits.get_mut(&id).expect("queued").parents = Some(vec![p]);
                        pruned.insert(id, p);
                        break;
                    }
                }
                if abort.is_some() {
                    break;
                }
            }
            for p in parents {
                // `repo_parse_commit_gently(revs->repo, p, 0) < 0` → `return -1`
                // (revision.c:1194-1205): `limit_list()` gives up on the spot.
                if let Err(failed) = try_parse(&mut commits, p, id) {
                    abort = Some(failed);
                    break;
                }
                let entry = commits.get_mut(&p).expect("parsed");
                entry.flags |= pass;
                if entry.flags & SEEN == 0 {
                    entry.flags |= SEEN;
                    let t = entry.time;
                    put(&mut queue, t, p);
                }
                if input.first_parent {
                    break;
                }
            }
            if abort.is_some() {
                break;
            }
        }
        if flags & UNINTERESTING != 0 {
            mark_parents_uninteresting(&mut commits, id);
            // `still_interesting()` with `everybody_uninteresting()` (revision.c:477-495).
            slop = match queue.peek() {
                None => 0,
                Some(&(head, _, _)) if date <= head => SLOP,
                Some(_) => {
                    let cached = interesting_cache.is_some_and(|c| commits[&c].flags & UNINTERESTING == 0);
                    let found = cached
                        || match queue.iter().find(|(_, _, q)| commits[q].flags & UNINTERESTING == 0) {
                            Some(&(_, _, q)) => {
                                interesting_cache = Some(q);
                                true
                            }
                            None => false,
                        };
                    if found { SLOP } else { slop - 1 }
                }
            };
            if slop == 0 {
                break;
            }
            continue;
        }
        // `min_age` and `max_age_as_filter` keep the commit out of the list, and
        // out of `date` (revision.c:1487-1493).
        if input.ages.ignores(time) {
            continue;
        }
        date = time;
    }
    let mut paint = LimitPaint { uninteresting: HashSet::new(), left: HashSet::new(), abort, pruned };
    for (id, entry) in commits {
        if entry.flags & UNINTERESTING != 0 {
            paint.uninteresting.insert(id);
        }
        if entry.flags & LEFT != 0 {
            paint.left.insert(id);
        }
    }
    paint
}

/// [`ancestor_closure`] with `revs->exclude_first_parent_only` in hand.
///
/// ```c
/// for (l = commit->parents; l; l = l->next) {
///         mark_one_parent_uninteresting(revs, l->item, &pending);
///         if (revs->exclude_first_parent_only)
///                 break;
/// }
/// ```
///
/// (`revision.c`, `mark_parents_uninteresting()`.) `--exclude-first-parent-only`
/// stops the marking at each commit's first parent, so `^<merge>` hides the merge
/// and its first-parent chain while everything that was merged *in* stays visible.
pub(super) fn ancestor_closure_opt(
    repo: &gix::Repository,
    roots: &[ObjectId],
    first_parent_only: bool,
) -> Result<HashSet<ObjectId>> {
    let mut set: HashSet<ObjectId> = HashSet::new();
    let mut stack: Vec<ObjectId> = Vec::new();
    for &r in roots {
        if set.insert(r) {
            stack.push(r);
        }
    }
    while let Some(id) = stack.pop() {
        let Ok(obj) = repo.find_object(id) else { continue };
        let Ok(commit) = obj.try_into_commit() else { continue };
        for p in commit.parent_ids() {
            let pid = p.detach();
            if set.insert(pid) {
                stack.push(pid);
            }
            if first_parent_only {
                break;
            }
        }
    }
    Ok(set)
}

fn read_node(repo: &gix::Repository, id: ObjectId) -> Result<Node> {
    Ok(node_of(id, repo.find_object(id)?.try_into_commit()?))
}

/// The walk's [`Node`] for the commit `id`, read off its object.
fn node_of(id: ObjectId, commit: gix::Commit<'_>) -> Node {
    Node {
        symmetric_left: false,
        patch_same: false,
        id,
        parents: commit.parent_ids().map(|p| p.detach()).collect(),
        time: commit_date(&commit),
        seq: 0,
        boundary: false,
        follow_path: None,
        source: String::new(),
        graph_width: 0,
        reflog: None,
    }
}

/// The walk needs exactly three things per commit — id, parents, commit time —
/// and all three live in the **commit-graph** when the repository has one, which
/// is why git can walk a 6000-commit history without touching the object
/// database. `read_node` decodes a full commit object (zlib inflate, header
/// parse) for the same three fields.
///
/// This reader prefers the graph and falls back to the object for any commit the
/// graph does not carry (a graph written before the newest commits, or none at
/// all), so the walk is always correct and merely faster when the graph is
/// current.
struct NodeReader {
    graph: Option<gix::commitgraph::Graph>,
}

impl NodeReader {
    fn new(repo: &gix::Repository) -> Self {
        NodeReader { graph: repo.commit_graph().ok() }
    }

    fn read(&self, repo: &gix::Repository, id: ObjectId) -> Result<Node> {
        if let Some(graph) = &self.graph {
            if let Some(commit) = graph.commit_by_id(id) {
                let parents: Vec<ObjectId> = commit
                    .iter_parents()
                    .filter_map(|p| p.ok())
                    .map(|pos| graph.commit_at(pos).id().to_owned())
                    .collect();
                return Ok(Node {
                    symmetric_left: false,
                    patch_same: false,
                    id,
                    parents,
                    time: commit.committer_timestamp() as i64,
                    source: String::new(),
                    seq: 0,
                    boundary: false,
                    follow_path: None,
                    graph_width: 0,
                    reflog: None,
                });
            }
        }
        read_node(repo, id)
    }

    /// [`Self::read`] for a parent `process_parents()` parses
    /// (revision.c:1189-1194): a read from the object database also has to get
    /// past `parse_commit_buffer()` (commit.c:539-563), which refuses what the
    /// lenient object decoder takes. A commit the graph carries is parsed from
    /// the graph instead (commit.c:625-639), so that one is not checked.
    fn read_parent(&self, repo: &gix::Repository, id: ObjectId) -> Result<Node> {
        if self.graph.as_ref().is_some_and(|graph| graph.commit_by_id(id).is_some()) {
            return self.read(repo, id);
        }
        let obj = repo.find_object(id)?;
        if obj.kind == gix::object::Kind::Commit {
            let hexsz = repo.object_hash().len_in_hex();
            if super::fsck::parse_commit_buffer(id, &obj.data, hexsz).is_err() {
                bail!("parse_commit_buffer() refused {id}");
            }
        }
        Ok(node_of(id, obj.try_into_commit()?))
    }
}

/// git's `commit_list_insert_by_date`: keep the list newest-first, and place a
/// commit *after* every commit with the same date so equal timestamps come out
/// in insertion order — the tie-break git's priority queue also uses.
#[allow(dead_code)] // faithful port of git's commit_list_insert_by_date; kept for the walk.
fn insert_by_date(list: &mut Vec<Node>, node: Node) {
    let pos = list
        .iter()
        .position(|e| e.time < node.time)
        .unwrap_or(list.len());
    list.insert(pos, node);
}

/// The read failure that ends a walk: git's `error("Could not read %s")` plus the
/// commit whose parent list named the object.
///
/// `repo_parse_commit_internal()` (commit.c:641-645) reports the *object it could
/// not read*; `get_revision_1()` (revision.c:4466-4471) then dies naming the
/// commit whose parents it was traversing, so the two lines carry two different
/// ids. Keeping both is the whole reason this type exists rather than a bare
/// `ObjectId`.
///
/// The pair is reachable without a damaged object database: an `info/grafts` line
/// may name a parent this repository does not have, and `lookup_commit_graft()`
/// (commit.c:332-340) substitutes it unconditionally.
#[derive(Debug, Clone)]
pub(super) struct WalkAbort {
    /// The object `error("Could not read %s")` names — the parent that is absent.
    pub(super) missing: ObjectId,
    /// The commit whose parent list named [`missing`](Self::missing), which is what
    /// every one of git's follow-up messages names.
    pub(super) child: ObjectId,
    /// How `repo_parse_commit_gently()` failed on [`missing`](Self::missing).
    pub(super) cause: ParentReadFailure,
}

/// The ways `repo_parse_commit_internal()` (commit.c:600-660) fails on a parent
/// `process_parents()` reads (revision.c:1189-1194).
#[derive(Debug, Clone)]
pub(super) enum ParentReadFailure {
    /// The odb has no such object: `error("Could not read %s")` (commit.c:641-645).
    Unreadable,
    /// The object was read but is no commit (`error("Object %s not a commit")`,
    /// commit.c:646-650), or `parse_commit_buffer()` refused it (`bogus commit
    /// object`, `bad tree pointer in commit`, `bad parents in commit`,
    /// commit.c:539-563): the whole `error:` line it printed.
    Refused(String),
    /// The read itself died: `do_lookup_replace_object()`'s `die(_("replace depth
    /// too high for object %s"))` (replace-object.c:82) on a replacement cycle, or
    /// `odb_read_object()`'s `die(_("loose object %s (stored in %s) is corrupt"))`
    /// under `OBJECT_INFO_DIE_IF_CORRUPT` (commit.c:617-618, odb.c:597-605) after
    /// the `error:` lines of the failed inflate. `die()` exits on the spot, so none
    /// of the walk's follow-up messages is printed — only these, after what the
    /// walk had already streamed.
    Died {
        /// The `error:` lines the read printed before it died.
        errors: Vec<String>,
        /// The message `die()` prints after `fatal: `.
        fatal: String,
    },
}

impl WalkAbort {
    /// The abort for `child`'s parent `missing`, which `repo_parse_commit_gently()`
    /// failed on: what that failure printed, found by reading the object again.
    ///
    /// `None` when the parent reads and parses after all.
    pub(super) fn diagnose(repo: &gix::Repository, missing: ObjectId, child: ObjectId) -> Option<WalkAbort> {
        let cause = match repo.find_object(missing) {
            Err(_) => match super::fsck::corrupt_loose_object(repo, missing) {
                Some(corrupt) => ParentReadFailure::Died { errors: corrupt.errors, fatal: corrupt.fatal },
                None => ParentReadFailure::Unreadable,
            },
            Ok(obj) if obj.kind != gix::object::Kind::Commit => {
                ParentReadFailure::Refused(format!("error: Object {missing} not a commit"))
            }
            Ok(obj) => {
                let hexsz = repo.object_hash().len_in_hex();
                match super::fsck::parse_commit_buffer(missing, &obj.data, hexsz) {
                    Ok(_) => return None,
                    Err(failed) => ParentReadFailure::Refused(failed.diagnostic?),
                }
            }
        };
        Some(WalkAbort { missing, child, cause })
    }

    /// [`Self::diagnose`] after the walk's own read of `missing` failed. That read
    /// already printed what the object database prints for the object (a pack that
    /// does not match its index, say), and git reads it once, in
    /// `repo_parse_commit_gently()` (commit.c:600-660), so the lines this second
    /// read prints are dropped.
    pub(super) fn rediagnose(repo: &gix::Repository, missing: ObjectId, child: ObjectId) -> Option<WalkAbort> {
        gix::odb::store::capture_errors(|| Self::diagnose(repo, missing, child)).0
    }

    /// The abort for a read of a parent of `child` that died: see
    /// [`ParentReadFailure::Died`].
    pub(super) fn died(child: ObjectId, fatal: String) -> WalkAbort {
        WalkAbort { missing: child, child, cause: ParentReadFailure::Died { errors: Vec::new(), fatal } }
    }

    /// Recover the abort point from a walk that reported the read failure late.
    ///
    /// `gix-traverse`'s `Simple` queues a parent id without reading it and only
    /// fails when that id is popped, so a caller built on it has already collected
    /// the commit whose parent list git would have died on. git's own order is the
    /// one in [`walk_reporting`]: the *first* commit whose parent list names an
    /// unreadable object is where `process_parents()` returns -1, and that commit
    /// is not emitted. This finds it in the collected order and reports both its
    /// index — everything from there on was never printed by git — and the pair of
    /// ids the messages need.
    ///
    /// `None` means the walk failed for some other reason, which the caller should
    /// keep reporting the way it did before.
    ///
    /// git reads each parent once, in `process_parents()` (revision.c:1189-1194),
    /// and every read of an object the odb cannot produce prints what the odb
    /// prints for it again. So no parent is read twice here: one the walk returned
    /// was read by it, and `failed`, the id the walk's error names, is the one its
    /// read just failed on.
    pub(super) fn locate(
        repo: &gix::Repository,
        walked: &[ObjectId],
        parents_of: &HashMap<ObjectId, Vec<ObjectId>>,
        failed: Option<ObjectId>,
    ) -> Option<(usize, WalkAbort)> {
        for (at, id) in walked.iter().enumerate() {
            for parent in parents_of.get(id).into_iter().flatten() {
                let named = failed == Some(*parent);
                if parents_of.contains_key(parent) && !named {
                    continue;
                }
                // The id the walk's own read failed on stays the abort point even
                // when `parse_commit_buffer()` would have taken it.
                let diagnosed = match named {
                    true => Self::rediagnose(repo, *parent, *id),
                    false => Self::diagnose(repo, *parent, *id),
                };
                let abort = diagnosed.or_else(|| {
                    named.then_some(WalkAbort {
                        missing: *parent,
                        child: *id,
                        cause: ParentReadFailure::Unreadable,
                    })
                });
                if let Some(abort) = abort {
                    return Some((at, abort));
                }
            }
        }
        None
    }

    /// The commit a `gix` walk's error says its read failed on, for [`Self::locate`].
    pub(super) fn failed_on(err: &gix::revision::walk::iter::Error) -> Option<ObjectId> {
        use gix::objs::find::existing_iter::Error as Read;
        use gix::traverse::commit::simple::Error as Walk;
        match err {
            gix::revision::walk::iter::Error::SimpleTraversal(Walk::Find(
                Read::NotFound { oid } | Read::ObjectKind { oid, .. },
            )) => Some(*oid),
            _ => None,
        }
    }

    /// `error("Could not read %s", oid_to_hex(&item->object.oid))` (commit.c:641-645).
    ///
    /// Every one of git's endings for this failure opens with this line, because it
    /// is printed by the parse itself rather than by whoever asked for the parse.
    /// The other two causes print their own line in its place, and a died read
    /// printed nothing before its `fatal:`.
    pub(super) fn report(&self) {
        match &self.cause {
            ParentReadFailure::Unreadable => eprintln!("error: Could not read {}", self.missing),
            ParentReadFailure::Refused(line) => eprintln!("{line}"),
            ParentReadFailure::Died { .. } => {}
        }
    }

    /// A [`ParentReadFailure::Died`] read's `die()`: its `error:` lines, then
    /// `fatal:` and 128, on the spot.
    fn die_if_died(&self) {
        if let ParentReadFailure::Died { errors, fatal } = &self.cause {
            for line in errors {
                eprintln!("{line}");
            }
            gix::odb::store::die(fatal);
        }
    }

    /// What `repo_parse_commit_gently(r, p, 1)` printed for the failure: `Could
    /// not read %s` is the line `quiet_on_missing` silences (commit.c:641-645); the
    /// others print, and a died read dies.
    pub(super) fn report_gently(&self) {
        self.die_if_died();
        if let ParentReadFailure::Refused(line) = &self.cause {
            eprintln!("{line}");
        }
    }

    /// The `error:` lines and `fatal:` of a [`ParentReadFailure::Died`] read, which every ending below
    /// gives way to: that `die()` fired inside the read, before the walk could
    /// report anything of its own.
    fn died_code(&self) -> Option<ExitCode> {
        let ParentReadFailure::Died { errors, fatal } = &self.cause else { return None };
        for line in errors {
            eprintln!("{line}");
        }
        eprintln!("fatal: {fatal}");
        Some(ExitCode::from(128))
    }

    /// `die("Failed to traverse parents of commit %s")` (revision.c:4467-4471 for
    /// the streaming walk, revision.c:3953-3956 for the topological one).
    ///
    /// This is the ending for a walk that had already started handing commits to
    /// its caller, so anything printed before the abort stands.
    pub(super) fn die_traverse(self) -> ExitCode {
        if let Some(code) = self.died_code() {
            return code;
        }
        self.report();
        eprintln!("fatal: Failed to traverse parents of commit {}", self.child);
        ExitCode::from(128)
    }

    /// `die(_("revision walk setup failed"))` — `builtin/log.c`'s and
    /// `builtin/rev-list.c`'s reaction to `prepare_revision_walk()` returning
    /// non-zero.
    ///
    /// An order that has to see the whole history before it can emit anything
    /// (`--topo-order`, `--date-order`, and `--graph`, which implies the first)
    /// runs `limit_list()`/`sort_in_topological_order()` inside
    /// `prepare_revision_walk()` (revision.c:4033-4039), so the failure happens
    /// before the first commit is printed and the message is the generic one.
    pub(super) fn die_setup(self) -> ExitCode {
        if let Some(code) = self.died_code() {
            return code;
        }
        self.report();
        eprintln!("fatal: revision walk setup failed");
        ExitCode::from(128)
    }

    /// `die("cannot simplify commit %s (because of %s)")` (revision.c:1034-1037).
    ///
    /// With a pathspec, `process_parents()` calls `try_to_simplify_commit()` before
    /// it walks the parent list, and that has to diff the commit against each
    /// parent's tree — so the unreadable parent is hit by
    /// `repo_parse_commit(the_repository, p)` there first and this message wins.
    pub(super) fn die_simplify(self) -> ExitCode {
        if let Some(code) = self.died_code() {
            return code;
        }
        self.report();
        eprintln!(
            "fatal: cannot simplify commit {} (because of {})",
            self.child, self.missing
        );
        ExitCode::from(128)
    }
}

/// What `repo_parse_commit_gently(revs->repo, p, 1)` prints for each parent of an
/// uninteresting commit `limit_list()` could not parse (revision.c:1155-1159), in
/// the order it tried them: `quiet_on_missing` silences only `Could not read %s`
/// (commit.c:641-645), so `Object %s not a commit` and `parse_commit_buffer()`'s
/// lines still print, and a corrupt loose object still dies under
/// `OBJECT_INFO_DIE_IF_CORRUPT` (commit.c:617-618) — the `Err`, after its own
/// `error:` lines and `fatal:`.
pub(super) fn report_gentle_parse_failures(repo: &gix::Repository, failed: &[ObjectId]) {
    for &id in failed {
        if let Some(abort) = WalkAbort::rediagnose(repo, id, id) {
            abort.report_gently();
        }
    }
}

/// The commits `tips` reach and `hidden` does not, newest first, each with its
/// parents, and the read failure that ended the walk: for the commands that print
/// nothing until the walk is over.
pub(super) fn walk_range(
    repo: &gix::Repository,
    tips: &[ObjectId],
    hidden: &[ObjectId],
    first_parent: bool,
) -> Result<(Vec<(ObjectId, Vec<ObjectId>)>, Option<WalkAbort>)> {
    use gix::traverse::commit::simple::{collect_gentle_parse_failures, CommitTimeOrder};
    let mut platform = repo
        .rev_walk(tips.to_vec())
        .sorting(gix::revision::walk::Sorting::ByCommitTime(CommitTimeOrder::NewestFirst));
    if first_parent {
        platform = platform.first_parent_only();
    }
    if !hidden.is_empty() {
        platform = platform.with_hidden(hidden.to_vec());
    }
    let mut walk = platform.all()?;
    let mut order: Vec<ObjectId> = Vec::new();
    let mut parents_of: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    let mut abort = None;
    loop {
        // `limit_list()` parses an uninteresting commit's parents gently and goes on,
        // past what those parses print (revision.c:1155-1159).
        let (info, gentle) = collect_gentle_parse_failures(|| gix::odb::store::defer_die(|| walk.next()));
        report_gentle_parse_failures(repo, &gentle);
        // A read that died did so for the commit popped last.
        let info = match info {
            Ok(info) => info,
            Err(fatal) => {
                let child = order.last().copied().unwrap_or_else(|| ObjectId::null(repo.object_hash()));
                abort = Some(WalkAbort::died(child, fatal));
                break;
            }
        };
        match info {
            None => break,
            Some(Ok(info)) => {
                order.push(info.id);
                parents_of.insert(info.id, info.parent_ids.to_vec());
            }
            // The iterator notices the unreadable parent one commit later than
            // `process_parents()` does, so the abort is put back where git has it.
            Some(Err(err)) => match WalkAbort::locate(repo, &order, &parents_of, WalkAbort::failed_on(&err)) {
                Some((at, found)) => {
                    order.truncate(at);
                    abort = Some(found);
                    break;
                }
                None => return Err(err.into()),
            },
        }
    }
    let walked = order.into_iter().map(|id| (id, parents_of.remove(&id).unwrap_or_default())).collect();
    Ok((walked, abort))
}

/// What `repo_parse_commit()` printed for a commit it could not parse, which is
/// the caller's line to follow: `Could not read %s` for an absent object
/// (commit.c:641-645), `Object %s not a commit` (commit.c:646-650), or
/// `parse_commit_buffer()`'s refusal (commit.c:539-563). A corrupt loose object
/// never returns: `OBJECT_INFO_DIE_IF_CORRUPT` (commit.c:617-618) dies in the read,
/// after the inflate's `error:` lines.
pub(super) fn report_parse_failure(repo: &gix::Repository, id: ObjectId) {
    let abort = WalkAbort::rediagnose(repo, id, id).unwrap_or(WalkAbort {
        missing: id,
        child: id,
        cause: ParentReadFailure::Unreadable,
    });
    abort.die_if_died();
    abort.report();
}

/// Breadth-first walk over the reachable history, newest commit first. With
/// `first_parent`, only the first parent of each commit is followed — git's
/// `--first-parent`.
pub(super) fn walk(
    repo: &gix::Repository,
    tips: &[ObjectId],
    tip_sources: &[String],
    first_parent: bool,
    hidden: &HashSet<ObjectId>,
    budget: Option<usize>,
    no_walk: Option<NoWalk>,
) -> Result<Vec<Node>> {
    let (nodes, abort) = walk_reporting(repo, tips, tip_sources, first_parent, hidden, budget, no_walk, None)?;
    match abort {
        // A caller that has nowhere to stream a partial history to sees the read
        // failure as an ordinary error, which is what it was before the walk
        // learned to report it.
        Some(abort) => Err(anyhow!(
            "An object with id {} could not be found",
            abort.missing
        )),
        None => Ok(nodes),
    }
}

/// [`walk`], but handing back the commits it managed to walk alongside the read
/// failure that stopped it, so a caller can stream the prefix git streams.
///
/// git never collects a history before printing it: `get_revision_1()`
/// (revision.c:4416-4491) pops one commit, calls `process_parents()` on it, and
/// only then returns it to `cmd_log_walk()`. `process_parents()`
/// (revision.c:1189-1194) parses every parent of the popped commit through
/// `repo_parse_commit_gently(revs->repo, p, 0)`, and a parent the object
/// database does not have makes that print `error("Could not read %s")`
/// (commit.c:641-645) and return -1, which is `die("Failed to traverse parents
/// of commit %s")` (revision.c:4467-4471) naming the *popped* commit rather than
/// the parent. Everything popped before it has already been printed.
///
/// So the abort point is "after the previous commit was emitted, before this one
/// is" — exactly where this loop stops, since it reads a node's parents before
/// pushing the node onto `out`.
pub(super) fn walk_reporting(
    repo: &gix::Repository,
    tips: &[ObjectId],
    tip_sources: &[String],
    first_parent: bool,
    hidden: &HashSet<ObjectId>,
    budget: Option<usize>,
    no_walk: Option<NoWalk>,
    mut treesame: Option<&mut dyn FnMut(ObjectId, ObjectId) -> Result<bool>>,
) -> Result<(Vec<Node>, Option<WalkAbort>)> {
    // Shallow commits (from `.git/shallow`, as a `--depth` clone leaves) are grafted
    // to have no parents: the walk must stop at them, not try to read their absent
    // parent objects (which is git's `is_repository_shallow` / grafting behaviour).
    let shallow: HashSet<ObjectId> = repo
        .shallow_commits()
        .ok()
        .flatten()
        .map(|c| c.iter().copied().collect())
        .unwrap_or_default();

    // Pre-seeding `seen` with the hidden (uninteresting) commits means any tip or
    // parent reachable from a negative range endpoint is never emitted or traversed
    // — git's `..` exclusion, implemented as a boundary the walk cannot cross.
    let reader = NodeReader::new(repo);
    let mut seen: HashSet<ObjectId> = hidden.clone();
    // A binary heap, not a date-sorted Vec: the frontier is popped newest-first,
    // and both the push and the pop are logarithmic. The previous sorted-insert
    // plus `remove(0)` made a full walk quadratic in the number of commits.
    let mut pending: std::collections::BinaryHeap<Node> = std::collections::BinaryHeap::new();
    // Insertion order, which is what decides a date tie — see `Node`'s `Ord`.
    // Tips enter in argument order and parents in parent order, exactly as
    // `add_parents_to_list()` feeds git's frontier.
    let mut seq: u64 = 0;
    for (idx, tip) in tips.iter().enumerate() {
        if seen.insert(*tip) {
            let mut node = reader.read(repo, *tip)?;
            // Every tip carries the name it was pended under, the way
            // `prepare_revision_walk()` fills `revs->sources` from the pending
            // array's own names — whether or not `--source` was given, since
            // `%S` in a user format turns the display on after the command line
            // has already been parsed. Parents inherit below.
            if let Some(src) = tip_sources.get(idx) {
                node.source = src.clone();
            }
            node.seq = seq;
            seq += 1;
            pending.push(node);
        }
    }

    // `--no-walk`: git sets `revs->no_walk` and `get_revision()` returns the pending
    // objects themselves without ever calling `add_parents_to_list()`. `sorted` (the
    // default) hands them back newest-first, which is the heap's own order;
    // `unsorted` keeps the order they were named in.
    if let Some(mode) = no_walk {
        let mut out: Vec<Node> = std::iter::from_fn(|| pending.pop()).collect();
        if mode == NoWalk::Unsorted {
            out.sort_by_key(|n| n.seq);
        }
        return Ok((out, None));
    }

    let mut out: Vec<Node> = Vec::new();
    while let Some(mut node) = pending.pop() {
        // `budget` is `skip + max-count` when the caller has established that
        // nothing downstream can drop a commit (no pathspec, no parent/date/grep
        // filter, default order). Stopping there turns `log -n 100` on a
        // 6000-commit history from a full-history read into 100 object reads.
        if budget.is_some_and(|b| out.len() >= b) {
            break;
        }
        // `try_to_simplify_commit()` runs ahead of `process_parents()`' parent loop
        // (revision.c:1182): it parses a merge's parents in order and stops at the
        // first one the commit is TREESAME to, rewriting `commit->parents` to that
        // parent alone (revision.c:1014-1054), so the parents after it are never
        // read and the walk follows only it. A parent it cannot parse dies with
        // `cannot simplify commit` (revision.c:1034-1037), which is the caller's to
        // raise as with any abort.
        if let Some(same) = treesame.as_deref_mut() {
            if node.parents.len() > 1 && !shallow.contains(&node.id) {
                for (nth, &p) in node.parents.clone().iter().enumerate() {
                    if nth == 1 && first_parent {
                        break;
                    }
                    match gix::odb::store::defer_die(|| reader.read_parent(repo, p)) {
                        Ok(Ok(_)) => {}
                        Ok(Err(_)) => {
                            let abort = WalkAbort::rediagnose(repo, p, node.id).unwrap_or(WalkAbort {
                                missing: p,
                                child: node.id,
                                cause: ParentReadFailure::Unreadable,
                            });
                            return Ok((out, Some(abort)));
                        }
                        Err(fatal) => return Ok((out, Some(WalkAbort::died(node.id, fatal)))),
                    }
                    if same(node.id, p)? {
                        node.parents = vec![p];
                        break;
                    }
                }
            }
        }
        let parents: &[ObjectId] = if shallow.contains(&node.id) {
            &[] // grafted: a shallow commit's parents are outside the clone
        } else if first_parent {
            &node.parents[..node.parents.len().min(1)]
        } else {
            &node.parents
        };
        for parent in parents {
            if seen.insert(*parent) {
                // `repo_parse_commit_gently(revs->repo, p, 0)` inside
                // `process_parents()` (revision.c:1194): a parent that cannot be
                // read stops the walk here, with `node` never emitted. A graft
                // line naming an object this repository does not have is the way
                // to reach it without a corrupt odb — `lookup_commit_graft()`
                // (commit.c:332-340) hands back whatever the file said.
                //
                // A read that dies (a replacement cycle, replace-object.c:82) dies
                // here too, after `out` was streamed, so the die is held until the
                // caller has printed it.
                let mut pnode = match gix::odb::store::defer_die(|| reader.read_parent(repo, *parent)) {
                    Ok(Ok(pnode)) => pnode,
                    Ok(Err(_)) => {
                        let abort = WalkAbort::rediagnose(repo, *parent, node.id).unwrap_or(WalkAbort {
                            missing: *parent,
                            child: node.id,
                            cause: ParentReadFailure::Unreadable,
                        });
                        return Ok((out, Some(abort)));
                    }
                    Err(fatal) => return Ok((out, Some(WalkAbort::died(node.id, fatal)))),
                };
                // git's `add_parents_to_list`: a parent inherits the source of the
                // commit that first reaches it (an empty-string clone when off).
                pnode.source = node.source.clone();
                pnode.seq = seq;
                seq += 1;
                pending.push(pnode);
            }
        }
        out.push(node);
    }
    Ok((out, None))
}

/// git's `sort_in_topological_order`: an indegree count over the already-walked
/// set, drained through a queue that is date-ordered for `--date-order` and a
/// LIFO stack for `--topo-order`.
pub(crate) fn topo_sort(nodes: Vec<Node>, by_date: bool, first_parent: bool) -> Vec<Node> {
    let keys = by_date.then(|| nodes.iter().map(|n| (n.id, n.time)).collect());
    topo_sort_keyed(nodes, keys.as_ref(), first_parent)
}

/// [`topo_sort`] driven by an [`Order`] rather than a bool, which is what
/// `sort_in_topological_order(&revs->commits, revs->sort_order)` takes.
///
/// ```c
/// switch (sort_order) {
/// default: /* REV_SORT_IN_GRAPH_ORDER */ queue.compare = NULL; break;
/// case REV_SORT_BY_COMMIT_DATE: queue.compare = compare_commits_by_commit_date; break;
/// case REV_SORT_BY_AUTHOR_DATE:
///         init_author_date_slab(&author_date);
///         queue.compare = compare_commits_by_author_date;
///         queue.cb_data = &author_date;
///         break;
/// }
/// …
/// for (next = orig; next; next = next->next) {
///         …
///         if (sort_order == REV_SORT_BY_AUTHOR_DATE)
///                 record_author_date(&author_date, commit);
/// }
/// ```
///
/// (`commit.c:961-982`.) `record_author_date()` reads the `author` header of each
/// listed commit up front and stores its timestamp in a slab; a commit with no
/// author line, or one whose date does not parse, keeps the slab's zero — so it
/// sorts as the epoch rather than being dropped.
pub(crate) fn topo_sort_ordered(
    repo: &gix::Repository,
    nodes: Vec<Node>,
    order: Order,
    first_parent: bool,
) -> Vec<Node> {
    let keys: Option<std::collections::HashMap<ObjectId, i64>> = match order {
        Order::Default | Order::Topo => None,
        Order::Date => Some(nodes.iter().map(|n| (n.id, n.time)).collect()),
        Order::AuthorDate => Some(
            nodes
                .iter()
                .map(|n| (n.id, author_date_of(repo, n.id).unwrap_or(0)))
                .collect(),
        ),
    };
    topo_sort_keyed(nodes, keys.as_ref(), first_parent)
}

/// `record_author_date()` (`commit.c:866-891`): the `author` header's timestamp, or
/// `None` when the commit has no author line or its date is malformed.
fn author_date_of(repo: &gix::Repository, id: ObjectId) -> Option<i64> {
    let commit = repo.find_object(id).ok()?.try_into_commit().ok()?;
    let author = commit_ident(&commit.data, "author", HeaderPick::First)?;
    // `parse_timestamp()` must end where `split_ident_line()`'s date span does,
    // which the all-digit span always does.
    let (date, _tz) = ident_date_spans(author.time)?;
    Some(parse_timestamp(date) as i64)
}

/// The shared drain: `keys` is the priority the frontier is ordered by (highest
/// first, earliest-queued breaking ties), or `None` for the LIFO stack that keeps
/// `--topo-order`'s graph order.
fn topo_sort_keyed(
    nodes: Vec<Node>,
    keys: Option<&std::collections::HashMap<ObjectId, i64>>,
    first_parent: bool,
) -> Vec<Node> {
    let by_date = keys.is_some();
    let key_of = |id: &ObjectId| keys.and_then(|k| k.get(id)).copied().unwrap_or(0);
    let mut indegree: std::collections::HashMap<ObjectId, usize> =
        nodes.iter().map(|n| (n.id, 1usize)).collect();
    // ```c
    // if (revs->topo_order && !generation_numbers_enabled(the_repository))
    //         sort_in_topological_order(&revs->commits, revs->sort_order);
    // else if (revs->topo_order)
    //         init_topo_walk(revs);
    // ```
    //
    // (`prepare_revision_walk()`, revision.c.) The two sorts differ on
    // `--first-parent`: `init_topo_walk()`/`expand_topo_walk()` walk each commit's
    // parents with `if (revs->first_parent_only) break;`, while
    // `sort_in_topological_order()` (commit.c) has no `rev_info` and counts every
    // parent. So the narrowing applies only where a commit-graph with generation
    // numbers picks the first sort — which is why `--first-parent --topo-order`
    // orders one repository differently from the same history without a graph.
    let follow = if first_parent { 1 } else { usize::MAX };
    for node in &nodes {
        for parent in node.parents.iter().take(follow) {
            if let Some(d) = indegree.get_mut(parent) {
                *d += 1;
            }
        }
    }

    let index: std::collections::HashMap<ObjectId, usize> =
        nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();

    // Tips are queued in list order. A LIFO stack is reversed first so that
    // popping still yields them in that order, exactly as git does.
    let mut queue: Vec<usize> = (0..nodes.len())
        .filter(|&i| indegree.get(&nodes[i].id) == Some(&1))
        .collect();
    if !by_date {
        queue.reverse();
    }

    let mut out: Vec<usize> = Vec::with_capacity(nodes.len());
    while !queue.is_empty() {
        let at = if by_date {
            // Highest key wins; the earliest-queued entry breaks ties.
            let mut best = 0usize;
            for (k, &i) in queue.iter().enumerate() {
                if key_of(&nodes[i].id) > key_of(&nodes[queue[best]].id) {
                    best = k;
                }
            }
            best
        } else {
            queue.len() - 1
        };
        let i = queue.remove(at);

        for parent in nodes[i].parents.iter().take(follow) {
            if let Some(d) = indegree.get_mut(parent) {
                if *d == 0 {
                    continue;
                }
                *d -= 1;
                if *d == 1 {
                    if let Some(&pi) = index.get(parent) {
                        queue.push(pi);
                    }
                }
            }
        }
        // `*(indegree_slab_at(&indegree, commit)) = 0;` (commit.c:1032-1036): an
        // emitted commit counts no more children, so an edge back to it is skipped.
        indegree.insert(nodes[i].id, 0);
        out.push(i);
    }
    // A commit the drain never reaches is dropped: only a cycle (a replacement
    // that makes a commit its own ancestor) keeps its indegree above 1, and
    // `sort_in_topological_order()` rebuilds the list from the queue alone
    // (commit.c:1011-1038).

    let mut slots: Vec<Option<Node>> = nodes.into_iter().map(Some).collect();
    out.into_iter()
        .filter_map(|i| slots[i].take())
        .collect()
}

// ---------------------------------------------------------------------------
// Pretty formats
// ---------------------------------------------------------------------------

pub(crate) enum Pretty {
    /// git's default: `commit`/`Merge`/`Author`/`Date` and an indented message.
    Medium,
    /// `medium` without the `Date` line, and only the subject.
    Short,
    /// `commit`/`Merge`/`Author`/`Commit` and the full indented message.
    Full,
    /// `full` plus `AuthorDate`/`CommitDate` lines.
    Fuller,
    /// The raw object header: `tree`/`parent`/`author`/`committer`.
    Raw,
    /// `<abbrev> (<subject>, <short-date>)` on one line.
    Reference,
    /// `<hash> <subject>` on one line.
    Oneline,
    /// `CMIT_FMT_EMAIL`: the mail message `format-patch` sends, without any of
    /// the options that decorate it.
    Email,
    /// `CMIT_FMT_MBOXRD`: [`Pretty::Email`] whose body escapes `/^>*From /` with
    /// one more `>`, so a reader splitting an mbox on `From ` cannot mistake a
    /// body line for a message separator. `pretty.c` models it as its own format
    /// because the escaping lives in `pp_remainder()`.
    MboxRd,
    /// A `--format=`/`format:` string with `%` placeholders.
    User(String),
}

/// The two halves of `pp_title_line()` that differ between the commands sharing
/// [`Pretty::Email`], both of which come from `pretty_print_context` fields that
/// `log-tree.c`'s `show_log()` fills in and `builtin/rev-list.c`'s zeroed context
/// leaves at their `0` defaults.
///
/// ```c
/// if (pp->print_email_subject) {
///         if (pp->rev)
///                 fmt_output_email_subject(sb, pp->rev);
///         if (pp->encode_email_headers &&
///             needs_rfc2047_encoding(title.buf, title.len))
///                 add_rfc2047(sb, title.buf, title.len, encoding, RFC2047_SUBJECT);
///         else
///                 strbuf_add_wrapped_bytes(sb, title.buf, title.len,
///                                  -last_line_length(sb), 1, max_length);
/// }
/// ```
///
/// (pretty.c:1968-1977.) So `git log --pretty=email` gets `pp->rev`, whose
/// `subject_prefix` `repo_init_revisions()` seeded with `PATCH`, and gets the
/// RFC2047 encoding; `git rev-list --pretty=email` gets neither, which is why it
/// prints a bare `Subject:` and a raw UTF-8 `From:`.
#[derive(Clone, Copy)]
pub(crate) struct EmailStyle<'a> {
    /// `opt->subject_prefix` through `fmt_output_email_subject()`. Empty is
    /// `rev-list`, which never reaches that function at all — the two spell the
    /// same `Subject: ` and are kept as one case for that reason.
    ///
    /// `format.subjectPrefix` is read by `git_log_config()` itself
    /// (builtin/log.c:560-561) into the `fmt_patch_subject_prefix` that
    /// `init_log_defaults()` copies into `rev->subject_prefix`, so `git log
    /// --pretty=email` honours it; `--subject-prefix` is `format-patch`'s alone.
    pub(crate) subject_prefix: &'a str,
    /// `pp->encode_email_headers`. `init_log_defaults()` seeds it from
    /// `default_encode_email_headers`, which starts at 1 and which
    /// `git_log_config()` moves for `format.encodeEmailHeaders` (builtin/log.c:
    /// 50, 172, 566-569); `--[no-]encode-email-headers` is `setup_revisions()`'s
    /// own option (revision.c:2526-2529), so the last spelling wins.
    pub(crate) encode_headers: bool,
    /// `get_log_output_encoding()`, which `pretty_print_commit()` hands to
    /// `pp_user_info()` and `pp_email_subject()` (pretty.c:2298-2320): the
    /// charset the RFC2047 words and the 8-bit `Content-Type:` name. The
    /// commit itself was already re-coded into it.
    pub(crate) output_encoding: &'a str,
}

impl EmailStyle<'_> {
    /// `builtin/rev-list.c`'s `struct pretty_print_context ctx = {0}`: no `rev`,
    /// so `fmt_output_email_subject()` is never reached and neither the config
    /// nor the command-line switch behind these two fields is visible to it.
    pub(crate) const REV_LIST: EmailStyle<'static> =
        EmailStyle { subject_prefix: "", encode_headers: false, output_encoding: "UTF-8" };
}

/// The two keys `git_log_config()` reads for [`EmailStyle`], as
/// `(format.subjectPrefix, format.encodeEmailHeaders)`:
///
/// ```c
/// if (!strcmp(var, "format.subjectprefix"))
///         return git_config_string(&fmt_patch_subject_prefix, var, value);
/// …
/// if (!strcmp(var, "format.encodeemailheaders")) {
///         default_encode_email_headers = git_config_bool(var, value);
///         return 0;
/// }
/// ```
///
/// (builtin/log.c:560-561 and 566-569.) `git_log_config()` is `cmd_log`'s *and*
/// `cmd_show`'s, so both honour these even though the options that set them
/// belong to `format-patch`. `fmt_patch_subject_prefix` starts at `"PATCH"`,
/// which is the bracketed word an unconfigured repository prints; an empty value
/// drops the brackets entirely, as `fmt_output_email_subject()`'s
/// `*opt->subject_prefix` test does.
pub(super) fn email_config(repo: &gix::Repository) -> (String, bool) {
    let snap = repo.config_snapshot();
    (
        snap.string("format.subjectPrefix")
            .map_or_else(|| "PATCH".to_string(), |v| v.to_str_lossy().into_owned()),
        snap.boolean("format.encodeEmailHeaders").unwrap_or(true),
    )
}

/// `pretty_print_commit()` for `CMIT_FMT_EMAIL`/`CMIT_FMT_MBOXRD`, minus the
/// magic `From <oid> Mon Sep 17 00:00:00 2001` line — that one is
/// `log_write_email_headers()`'s (log-tree.c:440) and therefore belongs to the
/// caller that has a `struct rev_info`.
///
/// The trailing shape is `pretty_print_commit()`'s last four statements
/// (pretty.c:2206-2221):
///
/// ```c
/// beginning_of_body = sb->len;
/// if (pp->fmt != CMIT_FMT_ONELINE)
///         pp_remainder(pp, &msg, sb, indent);
/// strbuf_rtrim(sb);
/// if (pp->fmt != CMIT_FMT_ONELINE)
///         strbuf_addch(sb, '\n');
/// if (cmit_fmt_is_mail(pp->fmt) && sb->len <= beginning_of_body)
///         strbuf_addch(sb, '\n');
/// ```
///
/// The `strbuf_rtrim()` reaches back into the headers, so a commit with no body
/// loses the blank line the header block ended with and the last `if` puts one
/// back — which is why an empty-bodied record ends in exactly two newlines and a
/// full one in a single newline.
/// `pp_user_info()`'s mail branch for one identity (pretty.c:516-595): the
/// `From:` line, RFC2047-encoded when `encode` is on and the name needs it, and
/// the RFC2822 `Date:` line under it — a date `--date=` never reaches, because
/// the switch hard-codes `DATE_MODE(RFC2822)` for the mail formats.
///
/// Shared by `--pretty=email`'s author block and `git show`'s annotated-tag
/// header, which `show_tag_object()` puts through the same `pp_user_info()`.
///
/// `pp_user_info()` runs `map_user()` over the identity first when the context
/// carries a mailmap (pretty.c:539-540).
pub(super) fn write_identity_headers_for(
    sb: &mut Vec<u8>,
    who: &gix::actor::SignatureRef<'_>,
    encode: bool,
    encoding: &str,
    mailmap: Option<&Mailmap>,
) -> Result<()> {
    let date = show_ident_date(who.time, DateMode::Rfc, now_secs());
    let (name, mail) = mapped_ident(who.name, who.email, mailmap);
    super::format_patch::write_identity_headers(sb, &name, &mail, &date, encode, encoding);
    Ok(())
}

pub(super) fn email_body(
    out: &mut Vec<u8>,
    commit: &gix::Commit<'_>,
    pretty: &Pretty,
    style: EmailStyle,
    mailmap: Option<&Mailmap>,
) -> Result<()> {
    let raw = commit_message(&commit.data);
    let mut sb: Vec<u8> = Vec::new();
    // `pp_header()` → `pp_user_info(pp, "Author", …)`, whose mail branch writes
    // `From:` and then the RFC2822 `Date:` (pretty.c:516-595). `add_merge_info()`
    // returns early for a mail format, so a merge has no `Merge:` line here.
    // It runs once per `author` line, and writes nothing for one that does not
    // split (pretty.c:531-532).
    for author in header_lines(&commit.data).filter_map(|line| header_value(line, "author")) {
        if let Some(author) = split_ident(author) {
            write_identity_headers_for(&mut sb, &author, style.encode_headers, style.output_encoding, mailmap)?;
        }
    }

    let msg = super::format_patch::skip_blank_lines(raw);
    let (title, rest) = super::format_patch::format_subject(msg);
    if style.subject_prefix.is_empty() {
        sb.extend_from_slice(b"Subject: ");
    } else {
        sb.extend_from_slice(format!("Subject: [{}] ", style.subject_prefix).as_bytes());
    }
    if style.encode_headers && super::format_patch::needs_rfc2047_encoding(&title) {
        super::format_patch::add_rfc2047(&mut sb, &title, style.output_encoding, false);
    } else {
        let consumed = -super::format_patch::last_line_length(&sb);
        super::format_patch::wrap_text(
            &mut sb,
            &title,
            consumed,
            1,
            super::format_patch::HEADER_MAX_LENGTH,
        );
    }
    sb.push(b'\n');

    // `pretty_print_commit()`'s `need_8bit_cte` scan (pretty.c:2175-2192) looks
    // only at the *body*: the author line may be non-ASCII while the log is not.
    // It runs on the reencoded message, which — with no `encoding` header and
    // `i18n.commitEncoding` unset — is the raw one.
    let body_is_8bit = super::format_patch::has_non_ascii(raw);
    if body_is_8bit {
        sb.extend_from_slice(b"MIME-Version: 1.0\n");
        sb.extend_from_slice(b"Content-Type: text/plain; charset=");
        sb.extend_from_slice(style.output_encoding.as_bytes());
        sb.extend_from_slice(b"\nContent-Transfer-Encoding: 8bit\n");
    }
    // `if (cmit_fmt_is_mail(pp->fmt)) strbuf_addch(sb, '\n');` (pretty.c:2003-2005).
    sb.push(b'\n');

    out.extend_from_slice(&sb);
    let beginning_of_body = out.len();
    let mut body: Vec<u8> = Vec::new();
    super::format_patch::pp_remainder(rest, &mut body);
    if matches!(pretty, Pretty::MboxRd) {
        let mut escaped = Vec::with_capacity(body.len());
        for line in body.split_inclusive(|&b| b == b'\n') {
            if super::format_patch::is_mboxrd_from(line) {
                escaped.push(b'>');
            }
            escaped.extend_from_slice(line);
        }
        body = escaped;
    }
    out.extend_from_slice(&body);
    while out.last().is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r')) {
        out.pop();
    }
    out.push(b'\n');
    if out.len() <= beginning_of_body {
        out.push(b'\n');
    }
    Ok(())
}

/// git's `get_commit_format` (pretty.c:190-222), the shared parser behind
/// `--pretty=` and `--format=`. Returns the format and whether it terminates
/// (rather than separates) records:
///   * `Ok(Some(..))` — a valid, supported format.
///   * `Ok(None)`     — a value git itself rejects (`fatal: invalid --pretty
///     format: <arg>`, exit 128): non-empty, no `%`, not a `format:`/`tformat:`
///     prefix, and naming no entry in the format table.
///   * `Err(..)`      — either a value git accepts but this port does not yet
///     render (an unsupported `%` placeholder), surfaced terse rather than faked,
///     or the [`Fatal`](crate::fatal::Fatal) git dies with when a `pretty.<name>`
///     alias chain loops back on itself.
///
/// ```c
/// rev->use_terminator = 0;
/// if (!arg) { rev->commit_format = CMIT_FMT_DEFAULT; return; }
/// if (skip_prefix(arg, "format:", &arg)) { save_user_format(rev, arg, 0); return; }
/// if (!*arg || skip_prefix(arg, "tformat:", &arg) || strchr(arg, '%')) {
///         save_user_format(rev, arg, 1);
///         return;
/// }
/// commit_format = find_commit_format(arg);
/// if (!commit_format)
///         die("invalid --pretty format: %s", arg);
/// ```
///
/// The three shortcuts are tried in that order and never consult config; only a
/// value that survives them reaches [`super::pretty_formats::resolve`], which is
/// where the built-in table and the `pretty.<name>` keys both live. `repo` is
/// git's `the_repository`, whose config the table is built from; `None` lets the
/// resolver discover it, for the option parsers that run before their command has
/// opened one.
///
/// An empty value is git's empty user format: it renders nothing per commit and,
/// as a terminator format, drops even the trailing newline.
pub(crate) fn get_commit_format(
    repo: Option<&gix::Repository>,
    spec: &str,
) -> Result<Option<(Pretty, bool)>> {
    // `skip_prefix(arg, "format:", &arg)` comes first, so a `pretty.<name>` can
    // never shadow the `format:` shortcut.
    if let Some(fmt) = spec.strip_prefix("format:") {
        return Ok(Some((Pretty::User(fmt.to_string()), false)));
    }
    if spec.is_empty() {
        return Ok(Some((Pretty::User(String::new()), true)));
    }
    if let Some(fmt) = spec.strip_prefix("tformat:") {
        return Ok(Some((Pretty::User(fmt.to_string()), true)));
    }
    if spec.contains('%') {
        return Ok(Some((Pretty::User(spec.to_string()), true)));
    }
    match super::pretty_formats::resolve(repo, spec)? {
        None => Ok(None),
        Some(super::pretty_formats::Resolved::Builtin(b)) => Ok(Some(builtin_pretty(b))),
        // `if (commit_format->format == CMIT_FMT_USERFORMAT) save_user_format(…)`
        // (pretty.c:218-221): a `pretty.<name>` entry renders as its stored format
        // string, with the entry's own terminator/separator answer.
        Some(super::pretty_formats::Resolved::User { format, is_tformat }) => {
            Ok(Some((Pretty::User(format), is_tformat)))
        }
    }
}

/// `rev->commit_format = commit_format->format; rev->use_terminator =
/// commit_format->is_tformat` (pretty.c:213-214) for the nine `builtin_formats[]`
/// entries, in this port's own `Pretty` spelling.
pub(crate) fn builtin_pretty(b: super::pretty_formats::Builtin) -> (Pretty, bool) {
    use super::pretty_formats::Builtin;
    match b {
        Builtin::Oneline => (Pretty::Oneline, true),
        Builtin::Medium => (Pretty::Medium, false),
        Builtin::Short => (Pretty::Short, false),
        Builtin::Full => (Pretty::Full, false),
        Builtin::Fuller => (Pretty::Fuller, false),
        Builtin::Raw => (Pretty::Raw, false),
        Builtin::Reference => (Pretty::Reference, true),
        // `cmit_fmt_is_mail()`: the two mail formats terminate rather than
        // separate their records, since `pp_title_line()` already ended the
        // header block with the blank line a reader splits on.
        Builtin::Email => (Pretty::Email, false),
        Builtin::MboxRd => (Pretty::MboxRd, false),
    }
}

/// Render one commit through a bare user format string, uncolored, undecorated
/// and with the default date mode — git's `pretty_print_commit()` over a
/// `pretty_print_context` that carries nothing but the format.
///
/// This is the entry point `git rebase -i` needs: `sequencer_make_script()`
/// prints each instruction's oneline through `rebase.instructionFormat`, which
/// is an ordinary `--pretty=format:` string.
pub(crate) fn format_commit(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    fmt: &str,
) -> Result<Vec<u8>> {
    let abbrev = std::cell::RefCell::new(AbbrevCache::new(repo));
    let colors = super::color::DecorateColors::disabled();
    // `%P`/`%p` walk `commit->parents` (pretty.c:1586-1599): with no revision
    // walk to rewrite them, those are the parents the commit object records.
    let parents: Vec<ObjectId> = commit.parent_ids().map(|p| p.detach()).collect();
    let ctx = RenderCtx {
        abbrev_commit: false,
        abbrev: &abbrev,
        // Neither caller is `git log`: `--show-signature` is a `rev_info` field and
        // these two render through `pretty_print_commit()` with a bare context.
        show_signature: false,
        date_mode: DateMode::Default,
        extra: Vec::new(),
        want_color: false,
        colors: &colors,
        now: now_secs(),
        decorations: lazy_decorations(repo, pretty_uses_decoration(&Pretty::User(fmt.to_string()))),
        decorate: DecorateStyle::Off,
        source: None,
        mailmap: None,
        // `rebase -i` renders its instruction lines with no notes; `%N` in an
        // instruction format expands to nothing, as it does under git.
        notes: &[],
        notes_shown: false,
        notes_fence_shown: false,
        repo,
        mark: "",
        revision_mark: ">",
        parents: &parents,
        // No `--graph` behind either of these callers.
        graph_width: 0,
        expand_tabs: None,
        // Neither caller is a reflog walk, so every `%g…` expands to nothing.
        reflog: None,
        date_explicit: false,
        log_size: false,
        // Only a user format reaches this caller, and no `%` placeholder reads it.
        email: EmailStyle::REV_LIST,
    };
    let mut out = Vec::new();
    expand_format(&mut out, commit, &unabbreviated(fmt), &ctx)?;
    Ok(out)
}

/// The abbreviating placeholders rewritten to their full-length twins.
///
/// `pretty_print_context pp = {0}` leaves `pp.abbrev` at 0, and
/// `repo_find_unique_abbrev_r()` answers a request for length 0 with the full
/// hash — so `%h`, `%p` and `%t` render exactly what `%H`, `%P` and `%T` do
/// under a zeroed context. `git rebase -i` is one such caller, which is why a
/// `rebase.instructionFormat` of `%h %s` puts a *full* object id in the sheet.
///
/// `%%h` is an escaped percent followed by a literal `h` and is left alone.
fn unabbreviated(fmt: &str) -> String {
    let chars: Vec<char> = fmt.chars().collect();
    let mut out = String::with_capacity(fmt.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' || i + 1 >= chars.len() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        out.push('%');
        out.push(match chars[i + 1] {
            'h' => 'H',
            'p' => 'P',
            't' => 'T',
            other => other,
        });
        i += 2;
    }
    out
}

/// Expand the placeholders of a user format for `commit`, using the
/// render knobs in `ctx` (`--date=`, color enablement, decorations, and the clock
/// for relative dates).
/// A `%(trailers...)` placeholder starting at `chars[i] == '('`: its option text
/// and the index just past the closing paren. `None` for anything else that opens
/// with `%(`, which is `%C(...)`'s territory or a malformed placeholder.
/// A `%(<name>[:<body>])` placeholder starting at `chars[i] == '('`: the option
/// text between the `:` and the `)`, and the index just past the `)`. `None` when
/// this is a different placeholder — `skip_prefix(placeholder, "(<name>", &arg)`
/// followed by the `*arg == ':'` / `*arg == ')'` test.
fn parenthesised(chars: &[char], i: usize, name: &str) -> Option<(String, usize)> {
    let close = chars[i..].iter().position(|&c| c == ')')? + i;
    let inner: String = chars[i + 1..close].iter().collect();
    let body = match inner.strip_prefix(name) {
        Some("") => String::new(),
        Some(rest) => rest.strip_prefix(':')?.to_string(),
        None => return None,
    };
    Some((body, close + 1))
}

/// `%(decorate:…)`'s options, owned because each value is expanded before use.
struct DecorationOptsOwned {
    prefix: String,
    suffix: String,
    separator: String,
    pointer: String,
    tag: String,
}

impl DecorationOptsOwned {
    /// `parse_decoration_options()`: try the five names in order, over and over,
    /// until none matches; anything left over then fails the `*arg == ')'` test in
    /// the caller, which is why an unknown option prints the placeholder as typed.
    fn parse(body: &str) -> Option<Self> {
        let d = DecorationOpts::default();
        let mut out = DecorationOptsOwned {
            prefix: d.prefix.to_owned(),
            suffix: d.suffix.to_owned(),
            separator: d.separator.to_owned(),
            pointer: d.pointer.to_owned(),
            tag: d.tag.to_owned(),
        };
        let mut rest = body;
        while !rest.is_empty() {
            let mut matched = false;
            for (name, which) in [
                ("prefix", 0usize),
                ("suffix", 1),
                ("separator", 2),
                ("pointer", 3),
                ("tag", 4),
            ] {
                let Some((value, next)) = placeholder_arg_value(rest, name) else {
                    continue;
                };
                let expanded = expand_string_arg(&value);
                match which {
                    0 => out.prefix = expanded,
                    1 => out.suffix = expanded,
                    2 => out.separator = expanded,
                    3 => out.pointer = expanded,
                    _ => out.tag = expanded,
                }
                rest = next;
                matched = true;
                break;
            }
            if !matched {
                return None;
            }
        }
        Some(out)
    }

    fn borrow(&self) -> DecorationOpts<'_> {
        DecorationOpts {
            prefix: &self.prefix,
            suffix: &self.suffix,
            separator: &self.separator,
            pointer: &self.pointer,
            tag: &self.tag,
        }
    }
}

/// `match_placeholder_arg_value()`: `<name>=<value>` up to the next `,` or the end
/// of the option list, or a bare `<name>` (empty value). Returns the value and the
/// remaining option text.
fn placeholder_arg_value<'a>(body: &'a str, name: &str) -> Option<(String, &'a str)> {
    let rest = body.strip_prefix(name)?;
    let (value, rest) = match rest.strip_prefix('=') {
        Some(v) => {
            let end = v.find(',').unwrap_or(v.len());
            (v[..end].to_string(), &v[end..])
        }
        None => (String::new(), rest),
    };
    match rest.strip_prefix(',') {
        Some(next) => Some((value, next)),
        None if rest.is_empty() => Some((value, rest)),
        None => None,
    }
}

/// `expand_string_arg()`: an option value is expanded through
/// `strbuf_expand_literal()`, which knows `%n`, `%xNN` and `%%` — the escapes a
/// comma or a closing parenthesis has to be written as, since both end the value.
fn expand_string_arg(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        i += 1;
        match chars.get(i) {
            Some('%') => {
                out.push('%');
                i += 1;
            }
            Some('n') => {
                out.push('\n');
                i += 1;
            }
            Some('x') => match hex_byte(chars.get(i + 1).copied(), chars.get(i + 2).copied()) {
                Some(byte) => {
                    out.push(byte as char);
                    i += 3;
                }
                None => out.push('%'),
            },
            // Anything else is not a literal placeholder: the `%` stands for
            // itself and the scan resumes after it.
            _ => out.push('%'),
        }
    }
    out
}

/// `parse_describe_args()`: the four options `%(describe:…)` understands, turned
/// into the `git describe` command line git builds. `None` for an option it does
/// not know or a value it refuses, which makes the placeholder print as typed.
fn describe_args(body: &str) -> Option<Vec<String>> {
    let mut args: Vec<String> = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        if let Some((value, next)) = placeholder_arg_value(rest, "tags") {
            // `match_placeholder_bool_arg`: a bare `tags` is true, and a value
            // must be one `git_parse_maybe_bool()` accepts.
            let on = match value.as_str() {
                "" => true,
                v => crate::optint::maybe_bool(v)?,
            };
            args.push(if on { "--tags".to_owned() } else { "--no-tags".to_owned() });
            rest = next;
            continue;
        }
        if let Some((value, next)) = placeholder_arg_value(rest, "abbrev") {
            if value.is_empty() || value.parse::<i64>().is_err() {
                return None;
            }
            args.push(format!("--abbrev={value}"));
            rest = next;
            continue;
        }
        if let Some((value, next)) = placeholder_arg_value(rest, "exclude") {
            if value.is_empty() {
                return None;
            }
            args.push(format!("--exclude={value}"));
            rest = next;
            continue;
        }
        if let Some((value, next)) = placeholder_arg_value(rest, "match") {
            if value.is_empty() {
                return None;
            }
            args.push(format!("--match={value}"));
            rest = next;
            continue;
        }
        return None;
    }
    Some(args)
}

/// Run `git describe <args> <oid>` the way `%(describe)` does — as a child
/// process, so the placeholder answers exactly what the command answers — and
/// return its output with the trailing whitespace trimmed. A failure prints
/// nothing, which is git's `pipe_command()` result being used unchecked.
fn run_describe(args: &[String], oid: &str) -> Vec<u8> {
    use std::os::unix::process::CommandExt as _;
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let mut cmd = std::process::Command::new(exe);
    // This binary dispatches on its own name, so the child has to be told it is
    // `git` rather than whatever path it was installed under.
    cmd.arg0("git");
    cmd.arg("describe");
    cmd.args(args);
    cmd.arg(oid);
    cmd.stderr(std::process::Stdio::null());
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    let mut text = out.stdout;
    while text.last().is_some_and(|b| b.is_ascii_whitespace()) {
        text.pop();
    }
    text
}

fn trailers_placeholder(chars: &[char], i: usize) -> Option<(String, usize)> {
    let close = chars[i..].iter().position(|&c| c == ')')? + i;
    let inner: String = chars[i + 1..close].iter().collect();
    let spec = inner
        .strip_prefix("trailers:")
        .or_else(|| (inner == "trailers").then_some(""))?;
    Some((spec.to_string(), close + 1))
}

/// git's `repo_format_commit_message()` driver loop: literal text is copied,
/// `%%` is expanded here (which is why it never consumes a pending padding
/// request), and every other `%` placeholder goes through
/// [`expand_one`] — directly, or through the padding machinery when a `%<`/`%>`
/// atom left a field pending.
fn expand_format(
    out: &mut Vec<u8>,
    commit: &gix::Commit<'_>,
    fmt: &str,
    ctx: &RenderCtx<'_>,
) -> Result<()> {
    // Where this commit's message starts: `%-` strips line feeds back to here
    // and no further.
    let start = out.len();
    // `%C(auto)` latches auto-coloring on for the placeholders that follow it —
    // notably `%d`/`%D`, which stay uncolored until it appears (matching git).
    let mut auto = false;
    // Signature evaluation (gpg/ssh) is lazy and computed at most once per commit,
    // shared between %G? and %GK.
    let mut gsig: Option<crate::gitsig::SigCheck> = None;
    let chars: Vec<char> = fmt.chars().collect();
    // The deferred state `struct format_commit_context` carries: a column field a
    // `%<`/`%>` atom is holding open, and the `%w()` wrap parameters.
    let mut pad = PadState::default();
    let mut wrap = WrapState::default();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if c != '%' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        let Some(&p) = chars.get(i) else {
            // A `%` with nothing after it: `format_commit_one()` switches on the
            // NUL and returns 0, so the driver prints the `%`.
            out.push(b'%');
            break;
        };
        // `strbuf_expand_step()` handles `%%` before `format_commit_item()` is
        // reached, so it is neither padded nor does it spend a pending field.
        if p == '%' {
            out.push(b'%');
            i += 1;
            continue;
        }
        i += 1;
        // `format_commit_item()` (pretty.c:1906-1965): a `-`, `+` or ` ` ahead of
        // the placeholder is magic applied to whatever the placeholder expands to.
        // `%+w(…)` could only ever reflow text already written, so git refuses the
        // pair (`return 0`) and the driver prints it literally.
        let magic = FormatMagic::of(p);
        let mut p = p;
        if magic != FormatMagic::None {
            match chars.get(i) {
                Some('w') => {
                    out.push(b'%');
                    i -= 1;
                    continue;
                }
                Some(&next) => {
                    p = next;
                    i += 1;
                }
                // `format_commit_one()` meets the NUL and consumes nothing; the
                // item still answers `consumed + 1`, the magic character alone.
                None => continue,
            }
        }
        let orig_len = out.len();
        let (consumed, chained) = if pad.flush == FlushType::None {
            let consumed =
                expand_one(out, commit, &chars, &mut i, p, ctx, &mut auto, &mut gsig, &mut pad, &mut wrap)?;
            (consumed, false)
        } else {
            // `format_and_pad_commit()`: the placeholder renders into a buffer of its
            // own so its *display* width can be measured, and a `%C…` color keeps
            // pulling the following placeholder into the same field — the escape adds
            // bytes but no columns, so the field measures the text.
            let padding = pad.padding;
            let mut local: Vec<u8> = Vec::new();
            // Whether the chain has already swallowed a `%`. `format_and_pad_commit()`
            // counts it in `total_consumed`, so a *later* placeholder that expands to
            // nothing still leaves the driver with a non-zero count — and the driver
            // only prints a bare `%` when the count is zero.
            let mut chained = false;
            let consumed = loop {
                let modifier = p == 'C';
                let consumed =
                    expand_one(&mut local, commit, &chars, &mut i, p, ctx, &mut auto, &mut gsig, &mut pad, &mut wrap)?;
                if !modifier || !consumed {
                    break consumed;
                }
                if chars.get(i) != Some(&'%') {
                    break consumed;
                }
                i += 1;
                match chars.get(i) {
                    Some(&next) => {
                        chained = true;
                        p = next;
                        i += 1;
                    }
                    None => break consumed,
                }
            };
            pad.apply(out, local, padding, ctx.graph_width);
            (consumed, chained)
        };
        if !consumed {
            // The scan resumes at the placeholder character itself. The driver
            // prints the `%` only when the item's count is zero, and a magic
            // item's count never is: it answers `consumed + 1`.
            i -= 1;
            if !chained && magic == FormatMagic::None {
                out.push(b'%');
            }
        }
        magic.apply(out, orig_len, start);
    }
    // `repo_format_commit_message()` closes with a rewrap to width 0, which wraps
    // whatever a trailing `%w()` was still governing.
    wrap.rewrap_message_tail(out, 0, 0, 0);
    Ok(())
}

/// `format_commit_one()`: expand the single placeholder `p`, whose following
/// character is at `chars[*i]`, advancing `*i` past whatever it consumes.
///
/// `false` is git's "consumed 0 bytes" — the placeholder is not one git knows how
/// to expand, nothing was written, and the caller prints the `%` literally.
#[allow(clippy::too_many_arguments)]
fn expand_one(
    out: &mut Vec<u8>,
    commit: &gix::Commit<'_>,
    chars: &[char],
    i: &mut usize,
    p: char,
    ctx: &RenderCtx<'_>,
    auto: &mut bool,
    gsig: &mut Option<crate::gitsig::SigCheck>,
    pad: &mut PadState,
    wrap: &mut WrapState,
) -> Result<bool> {
    let date_mode = ctx.date_mode.clone();
    // `%(trailers[:<options>])` — the one parenthesised placeholder that is not
    // a colour request. `format_trailers_from_commit()` renders the message's
    // trailer block; an unparsable option list makes git print the placeholder
    // literally rather than fail.
    if p == '(' {
        // `%(decorate[:<options>])`: the same list `%d` prints, punctuated by the
        // five strings the options name.
        if let Some((body, next)) = parenthesised(chars, *i - 1, "decorate") {
            let Some(opts) = DecorationOptsOwned::parse(&body) else {
                return Ok(false);
            };
            expand_decoration(
                out,
                commit,
                ctx,
                *auto,
                &opts.borrow(),
                ctx.decorate == DecorateStyle::Full,
            );
            *i = next;
            return Ok(true);
        }
        // `%(describe[:<options>])`: git runs `git describe [<args>] <oid>` as a
        // child process and appends its trimmed stdout, printing nothing when it
        // fails. This does the same, so every `describe` option and every one of
        // its answers reaches the format unchanged.
        if let Some((body, next)) = parenthesised(chars, *i - 1, "describe") {
            let Some(args) = describe_args(&body) else {
                return Ok(false);
            };
            out.extend_from_slice(&run_describe(&args, &commit.id().detach().to_string()));
            *i = next;
            return Ok(true);
        }
        let Some((spec, next)) = trailers_placeholder(chars, *i - 1) else {
            return Ok(false);
        };
        let Some(opts) = super::interpret_trailers::PrettyOpts::parse(spec.as_bytes()) else {
            return Ok(false);
        };
        out.extend_from_slice(&super::interpret_trailers::format_pretty(
            commit_message(&commit.data),
            &opts,
        ));
        *i = next;
        return Ok(true);
    }
    // The column atoms `%<(<N>)`, `%>(<N>)`, `%><(<N>)`, `%>>(<N>)` and their
    // `|`/`trunc`/`ltrunc`/`mtrunc` forms: they expand to nothing and leave the
    // field pending for the next placeholder.
    if p == '<' || p == '>' {
        return Ok(match pad.parse(chars, *i - 1) {
            Some(consumed) => {
                *i = *i - 1 + consumed;
                true
            }
            None => false,
        });
    }
    // `%w(<width>,<indent1>,<indent2>)`: everything emitted after it is
    // re-wrapped to that width when the parameters next change.
    if p == 'w' {
        return Ok(match wrap.parse_and_apply(out, chars, *i - 1) {
            Some(consumed) => {
                *i = *i - 1 + consumed;
                true
            }
            None => false,
        });
    }
    match p {
        // Under `%C(auto)`, git paints the commit hash with `color.diff.commit`.
        'H' => push_maybe_auto(out, &commit.id().to_string(), auto_commit_color(ctx, *auto)),
        'h' => push_maybe_auto(
            out,
            &ctx.abbrev.borrow_mut().get(commit.id()),
            auto_commit_color(ctx, *auto),
        ),
        // `get_commit_tree_oid(commit)` (pretty.c:1578-1585): the parsed object's
        // tree, whatever the re-coded message buffer holds — a commit whose
        // `encoding` header misnames its bytes re-codes into text with no `tree`
        // line at all.
        'T' => out.extend_from_slice(stored_tree_id(ctx.repo, commit)?.to_string().as_bytes()),
        't' => {
            let tree = stored_tree_id(ctx.repo, commit)?;
            out.extend_from_slice(ctx.abbrev.borrow_mut().get(tree.attach(ctx.repo)).as_bytes());
        }
        'P' => write_parents(out, false, ctx.abbrev, ctx.parents, ctx.repo),
        'p' => write_parents(out, true, ctx.abbrev, ctx.parents, ctx.repo),
        's' => out.extend_from_slice(&subject(commit_message(&commit.data))),
        'b' => out.extend_from_slice(&body(commit_message(&commit.data))),
        'B' => out.extend_from_slice(commit_message(&commit.data)),
        // `%N`: the raw note text — no header, no indent — which is the only
        // way a user format shows notes at all.
        //
        // ```c
        // case 'N':
        //         if (c->pretty_ctx->notes_message) {
        //                 strbuf_addstr(sb, c->pretty_ctx->notes_message);
        //                 return 1;
        //         }
        //         return 0;
        // ```
        //
        // (pretty.c:1650-1655.) `show_log()` fills `notes_message` only under
        // `opt->show_notes`, so with notes off the placeholder consumes nothing
        // and `%N` prints literally — it is not the same as a commit that simply
        // has no note, which yields an empty (but present) message.
        'N' => {
            // ```c
            // case 'N':
            //         if (c->pretty_ctx->notes_message) {
            //                 strbuf_addstr(sb, c->pretty_ctx->notes_message);
            //                 return 1;
            //         }
            //         return 0;
            // ```
            //
            // (pretty.c.) `notes_message` is set — possibly to the empty string —
            // whenever the display is on, so `%N` expands to nothing under
            // `--no-standard-notes` and prints *itself* only when notes are off
            // entirely.
            if !ctx.notes_shown {
                return Ok(false);
            }
            if ctx.notes.is_empty() {
                return Ok(true);
            }
            // `show_log()` formats `notes_message` in the log output encoding
            // (log-tree.c:857-863), and the record holding it is converted again
            // afterwards, as if it were UTF-8 (pretty.c:2026-2046).
            out.extend_from_slice(&super::notes::format_display_encoded(
                ctx.repo,
                ctx.notes,
                commit.id().detach(),
                true,
                ctx.email.output_encoding,
            )?);
        }
        // `case 'f'` (pretty.c:1765-1767) sanitizes only the subject's first
        // line, up to `strchrnul(msg + c->subject_off, '\n')`, not the folded
        // subject `%s` prints.
        'f' => {
            let subject = super::format_patch::skip_blank_lines(commit_message(&commit.data));
            let eol = subject.iter().position(|&b| b == b'\n').unwrap_or(subject.len());
            out.extend_from_slice(&sanitized_subject(&subject[..eol]));
        }
        // ```c
        // case 'e':	/* encoding */
        //         if (c->commit_encoding)
        //                 strbuf_addstr(sb, c->commit_encoding);
        //         return 1;
        // ```
        //
        // (`pretty.c:1747-1751`.) The `encoding` header verbatim, and nothing at
        // all for a commit without one. `c->commit_encoding` is the header of the
        // *stored* commit — `repo_logmsg_reencode()` hands it back before it
        // re-codes (pretty.c:724-726) — while the buffer rendered here has already
        // been re-coded to UTF-8, which drops the header. So it is read from the
        // object as stored.
        'e' => {
            let stored = ctx.repo.find_object(commit.id)?;
            let header = stored.data.split(|&b| b == b'\n').take_while(|line| !line.is_empty());
            if let Some(encoding) = header.filter_map(|line| line.strip_prefix(b"encoding ")).next() {
                out.extend_from_slice(encoding);
            }
        }
        'n' => out.push(b'\n'),
        // `%xNN`: the byte with that hex code, which is how a format asks for
        // a literal tab, NUL or any byte the shell would eat. Two hex digits
        // are required; `strbuf_expand_literal()` answers 0 for anything else,
        // and git then prints the text as typed.
        'x' => match hex_byte(chars.get(*i).copied(), chars.get(*i + 1).copied()) {
            Some(byte) => {
                out.push(byte);
                *i += 2;
            }
            None => return Ok(false),
        },
        'C' => {
            if !expand_color(out, chars, i, ctx.want_color, auto)? {
                return Ok(false);
            }
        }
        // `%d`/`%D` are always shown (short by default); `log.decorate=full`
        // / `--decorate=full` switches them to full ref names.
        'd' => expand_decoration(
            out,
            commit,
            ctx,
            *auto,
            &DecorationOpts::default(),
            ctx.decorate == DecorateStyle::Full,
        ),
        'D' => expand_decoration(
            out,
            commit,
            ctx,
            *auto,
            &DecorationOpts::bare(),
            ctx.decorate == DecorateStyle::Full,
        ),
        // `case 'S': if (!(c->pretty_ctx->rev && c->pretty_ctx->rev->sources)) return 0;`
        // (pretty.c) — the `--source` ref this commit was reached from. Without a
        // source map (a `--walk-reflogs` walk, or `rev-list`, which never builds
        // one) the placeholder is *not* git's, so the driver prints it as typed.
        'S' => match ctx.source {
            Some(src) => out.extend_from_slice(src),
            None => return Ok(false),
        },
        // `case 'm': strbuf_addstr(sb, get_revision_mark(NULL, commit));` — note
        // the NULL `rev_info`: with no revision walk to ask, the `!revs ||
        // revs->left_right` arm is always taken, so a commit that is neither a
        // boundary nor patch-equivalent prints `>` (or `<` for the symmetric
        // left side) whether or not `--left-right` was given.
        'm' => out.extend_from_slice(ctx.revision_mark.as_bytes()),
        'a' | 'c' => {
            // `parse_commit_header()` keeps the last `author`/`committer` line
            // (pretty.c:915-939); `format_person_part()` splits it itself.
            let who = commit_ident(&commit.data, if p == 'a' { "author" } else { "committer" }, HeaderPick::Last);
            if !expand_person(out, who.as_ref(), chars.get(*i).copied(), date_mode, ctx)? {
                // `return 0; /* unknown placeholder */` (pretty.c:866): the
                // letter was not consumed, so the driver prints `%a<x>` as typed.
                return Ok(false);
            }
            *i += 1;
        }
        // The reflog placeholders. `format_reflog_person()` and the selector both
        // read `pretty_ctx->reflog_info`, which is only set under `--walk-reflogs`;
        // without one every `%g…` expands to nothing at all. A letter the switch
        // does not name is `return 0;	/* unknown %g placeholder */`
        // (pretty.c:1626-1649), walk or not, so it prints as typed.
        'g' => {
            let which = chars.get(*i).copied();
            if !matches!(which, Some('d' | 'D' | 'n' | 'N' | 'e' | 'E' | 's')) {
                return Ok(false);
            }
            if let Some(rl) = ctx.reflog {
                match which {
                    Some('d') => write_reflog_selector(out, rl, ctx, true),
                    Some('D') => write_reflog_selector(out, rl, ctx, false),
                    Some('n') => out.extend_from_slice(&rl.who_name),
                    Some('e') => out.extend_from_slice(&rl.who_email),
                    Some('N') => out.extend_from_slice(
                        mapped_ident(&rl.who_name, &rl.who_email, Some(Mailmap::for_pretty(ctx.repo))).0,
                    ),
                    Some('E') => out.extend_from_slice(
                        mapped_ident(&rl.who_name, &rl.who_email, Some(Mailmap::for_pretty(ctx.repo))).1,
                    ),
                    Some('s') => out.extend_from_slice(&rl.message),
                    _ => unreachable!("the unknown letters returned above"),
                }
            }
            *i += 1;
        }
        'G' => {
            // `if (!c->signature_check.result) check_commit_signature(...)` — one
            // verification per commit, shared by all seven placeholders.
            let sig = match gsig {
                Some(sig) => sig,
                // Over the stored buffer, as `parse_signed_commit()` reads it
                // (commit.c:1184-1195), not the re-coded copy.
                None => gsig.insert(
                    checked_signature(ctx.repo, &ctx.repo.find_object(commit.id)?.data)?
                        .map(|(check, _)| check)
                        .unwrap_or_default(),
                ),
            };
            match chars.get(*i).copied() {
                // `sigc->output`, the checker's own human-readable report.
                Some('G') => out.extend_from_slice(&sig.output),
                // `sigc->result` with the `TRUST_UNDEFINED`/`TRUST_NEVER` fold to `U`,
                // which is what `pretty_status()` carries. A result the switch does not
                // name adds nothing at all — `NoSignature` is `'N'`, which it does name.
                Some('?') => out.push(sig.pretty_status().code() as u8),
                Some('S') => out.extend_from_slice(sig.signer.as_bytes()),
                Some('K') => out.extend_from_slice(sig.key.as_bytes()),
                Some('F') => out.extend_from_slice(sig.fingerprint.as_bytes()),
                Some('P') => out.extend_from_slice(sig.primary_key_fingerprint.as_bytes()),
                // `gpg_trust_level_to_str()` (gpg-interface.c:963) over
                // `sigcheck_gpg_trust_level[]`'s `display_key` column — printed even
                // for an unsigned commit, whose level is the `TRUST_UNDEFINED` that
                // `check_signature()` starts from.
                Some('T') => out.extend_from_slice(trust_display(sig.trust).as_bytes()),
                // `default: return 0;` (pretty.c:1707-1708): printed as typed.
                _ => return Ok(false),
            }
            *i += 1;
        }
        // A `%` reaches `format_commit_one()` when `format_and_pad_commit()`'s
        // `%C…` chain swallows the `%` of a `%%` (pretty.c:1828-1831) and hands
        // it the second one. git falls off the end of the switch and returns 0
        // (pretty.c:1799), which breaks the chain without printing a bare `%`,
        // and the driver rescans from this `%`.
        '%' => return Ok(false),
        // Not a placeholder at all: `format_commit_item()` falls off the end of
        // its switch and returns 0, which makes the driver print the `%` and
        // rescan from here.
        _ => return Ok(false),
    }
    Ok(true)
}

/// `gpg_trust_level_to_str()` (gpg-interface.c:963): the `display_key` column of
/// `sigcheck_gpg_trust_level[]` (gpg-interface.c:204-210), which is what `%GT`
/// prints. Lower-case, unlike the `TRUST_*` status-line keys the same table parses.
fn trust_display(level: crate::gitsig::Trust) -> &'static str {
    use crate::gitsig::Trust;
    match level {
        Trust::Undefined => "undefined",
        Trust::Never => "never",
        Trust::Marginal => "marginal",
        Trust::Fully => "fully",
        Trust::Ultimate => "ultimate",
    }
}

/// Expand a `%C…` color placeholder starting just past the `C` (index `i` points
/// at the first following char). Advances `i` over whatever the placeholder
/// consumes. Recognizes git's `%Cred`/`%Cgreen`/`%Cblue`/`%Creset` shortcuts and
/// the general `%C(<spec>)` form; anything else is `parse_color()` answering 0,
/// reported as `false` so the caller renders the `%C` literally.
fn expand_color(
    out: &mut Vec<u8>,
    chars: &[char],
    i: &mut usize,
    want_color: bool,
    auto: &mut bool,
) -> Result<bool> {
    // git suppresses the `%C(auto)` reset when nothing has been emitted yet for
    // this commit's format, so record that before appending anything.
    let out_empty = out.is_empty();
    let rest: String = chars[*i..].iter().collect();
    // `%C(<spec>)`
    if rest.starts_with('(') {
        if let Some(close) = rest.find(')') {
            let spec = &rest[1..close];
            out.extend_from_slice(parse_color_spec(spec, want_color, auto, out_empty)?.as_bytes());
            // Consume through the `)`. `find` answered in bytes and `i` indexes
            // characters, so a non-ASCII byte in the spec would otherwise push the
            // cursor past it — `%C(café)%s` swallowed the `%` of the `%s`.
            *i += rest[..=close].chars().count();
            return Ok(true);
        }
        // No closing paren: git prints the rest verbatim. Fall through to literal.
    }
    // Shortcuts.
    for (name, ansi) in [
        ("red", "\x1b[31m"),
        ("green", "\x1b[32m"),
        ("blue", "\x1b[34m"),
        ("reset", "\x1b[m"),
    ] {
        if rest.starts_with(name) {
            if want_color {
                out.extend_from_slice(ansi.as_bytes());
            }
            *i += name.len();
            return Ok(true);
        }
    }
    // Unrecognized: git renders the `%C` literally and continues.
    Ok(false)
}

/// Parse a `%C(<spec>)` color specification into an ANSI escape (empty when color
/// is disabled). Handles `reset`, `auto`/`auto,<colors>` (which also latches the
/// auto-color flag on), attribute words (`bold`, `dim`, `ul`, …), and up to two
/// color names (foreground then background).
fn parse_color_spec(
    spec: &str,
    want_color: bool,
    auto: &mut bool,
    out_empty: bool,
) -> Result<String> {
    // ```c
    // if (skip_prefix(begin, "auto,", &begin)) {
    //         if (!want_color(c->pretty_ctx->color))
    //                 return end - placeholder + 1;
    // } else if (skip_prefix(begin, "always,", &begin)) {
    //         /* nothing to do; we do not respect want_color at all */
    // } else {
    //         /* the default is the same as "auto" */
    //         if (!want_color(c->pretty_ctx->color))
    //                 return end - placeholder + 1;
    // }
    //
    // if (color_parse_mem(begin, end - begin, color) < 0)
    //         die(_("unable to parse --pretty format"));
    // ```
    //
    // (`pretty.c:1078-1090`.) A bare `%C(auto)` never reaches this: it is
    // `format_commit_one()`'s own case, which latches auto-coloring on and emits a
    // reset — omitted at the very start of a commit's output, where there is
    // nothing yet to reset.
    if spec == "auto" {
        *auto = true;
        return Ok(match want_color && !out_empty {
            true => "\x1b[m".to_string(),
            false => String::new(),
        });
    }
    let colors = match spec.strip_prefix("auto,") {
        // Only the bare `%C(auto)` latches auto-coloring on — `c->auto_color` is
        // set in `format_commit_one()`'s own case for it, and the `auto,` prefix
        // here means nothing more than "obey `want_color`".
        Some(rest) => {
            if !want_color {
                return Ok(String::new());
            }
            rest
        }
        None => match spec.strip_prefix("always,") {
            // `always,` does not consult `want_color` at all.
            Some(rest) => rest,
            None if !want_color => return Ok(String::new()),
            None => spec,
        },
    };
    // `color_parse_mem()` is the same parser the `color.*` config slots go
    // through, so a spec is spelled identically wherever it appears — including
    // `bright<name>`, `#rrggbb`, a 0..=255 palette index and the attribute
    // negations. A spec it refuses is fatal here rather than rendered as
    // something plausible.
    match super::color::parse_color_spec(colors) {
        Some(rendered) => Ok(rendered),
        None => {
            eprintln!("error: invalid color value: {colors}");
            Err(crate::fatal::Fatal("unable to parse --pretty format".to_owned()).into())
        }
    }
}

/// Write a built-in format's commit object name — `<hash>` for `oneline`, the
/// `commit <hash>` header otherwise — in `color.diff.commit`. git's span runs
/// from the prefix through the `--parents`/`--children` ids and the `-m`
/// ` (from <oid>)` insert ([`RenderCtx::extra`]), and resets before `--source`
/// and the decorations, which `show_decorations()` writes afterwards:
///
/// ```c
/// fputs(diff_get_color_opt(&opt->diffopt, DIFF_COMMIT), opt->diffopt.file);
/// ...
/// if (opt->print_parents)
///         show_parents(commit, abbrev_commit, opt->diffopt.file);
/// if (opt->children.name)
///         show_children(opt, commit, abbrev_commit);
/// if (parent)
///         fprintf(opt->diffopt.file, " (from %s)", ...);
/// fputs(diff_get_color_opt(&opt->diffopt, DIFF_RESET), opt->diffopt.file);
/// show_decorations(opt, commit);
/// ```
///
/// (log-tree.c:811-828.)
fn write_commit_name(out: &mut Vec<u8>, prefix: &[u8], id: &str, ctx: &RenderCtx<'_>) {
    let color = &ctx.colors.commit;
    if !color.is_empty() {
        out.extend_from_slice(color.as_bytes());
    }
    out.extend_from_slice(prefix);
    // `get_revision_mark()`: `--boundary` puts a `-` in front of the object name,
    // after the `commit ` the header formats print.
    out.extend_from_slice(ctx.mark.as_bytes());
    out.extend_from_slice(id.as_bytes());
    out.extend_from_slice(&ctx.extra);
    if !color.is_empty() {
        out.extend_from_slice(b"\x1b[m");
    }
}

/// The `color.diff.commit` sequence for a `%C(auto)`-gated placeholder: the
/// configured color when this run colors and a `%C(auto)` has been seen, else
/// the empty string (which paints nothing).
fn auto_commit_color<'a>(ctx: &'a RenderCtx<'_>, auto: bool) -> &'a str {
    if auto && ctx.want_color {
        &ctx.colors.commit
    } else {
        ""
    }
}

/// Emit `text` in `commit` — git's `color.diff.commit`, which is the color
/// `%C(auto)` gives the commit hash `%h`/`%H`. An empty `commit` (coloring off, or
/// a spec that selects nothing) emits the text bare, with no reset.
fn push_maybe_auto(out: &mut Vec<u8>, text: &str, commit: &str) {
    if commit.is_empty() {
        out.extend_from_slice(text.as_bytes());
    } else {
        out.extend_from_slice(commit.as_bytes());
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(b"\x1b[m");
    }
}

/// Map a color name to its SGR foreground base code (background is `+10`).
fn color_base(name: &str) -> Option<u8> {
    Some(match name {
        "black" => 30,
        "red" => 31,
        "green" => 32,
        "yellow" => 33,
        "blue" => 34,
        "magenta" => 35,
        "cyan" => 36,
        "white" => 37,
        "default" | "normal" => 39,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Decorations (%d / %D)
// ---------------------------------------------------------------------------

/// The kinds of ref a commit can be decorated with, in git's color scheme —
/// `log-tree.c`'s `decoration_colors[]` indexed by `enum decoration_type`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DecoKind {
    /// `HEAD` itself (bold cyan), the entry the `HEAD -> <branch>` fold hangs off.
    Head,
    Tag,
    LocalBranch,
    RemoteBranch,
    /// The single `refs/stash` ref (bold magenta).
    Stash,
    /// `DECORATION_GRAFTED` — not a ref at all but the pseudo-decoration
    /// `add_graft_decoration()` (log-tree.c:211-219) hangs on every commit the
    /// graft table names, rendered as the literal word `grafted`. A `--depth`
    /// clone registers its boundary commits as grafts, which is the form this
    /// port reaches; `refs/replace/*`'s `replaced` entry shares the slot.
    Grafted,
    /// Any other ref, reachable only once the default namespace filter is
    /// relaxed by `--clear-decorations` / `log.initialDecorationSet=all`.
    /// git's `DECORATION_NONE`, whose color slot is a bare reset.
    Other,
}

/// One ref pointing at a commit, stored under its full name
/// (`refs/remotes/origin/main`); `--decorate=short` prettifies it at render time.
struct Deco {
    kind: DecoKind,
    full: String,
    /// The refname this entry was added under, where that differs from `full`.
    ///
    /// `add_name_decoration` prepends, so display order is the reverse of the
    /// order entries were added — for a ref, descending refname. A
    /// `refs/replace/<oid>` ref is added at its own place in that walk while
    /// displaying the fixed word `replaced`, so it needs the refname kept for
    /// ordering. `None` everywhere else, where the two coincide.
    added_as: Option<String>,
}

/// The ref→commit map plus HEAD state needed to render `%d`/`%D`.
pub(crate) struct Decorations {
    /// Commit oid → the refs pointing at it (annotated tags peeled through to
    /// their commit), including `HEAD` itself when it survived the filter.
    map: HashMap<ObjectId, Vec<Deco>>,
    /// The full refname HEAD symbolically points at (`refs/heads/main`), for the
    /// `HEAD -> <branch>` fold. `None` when HEAD is detached or unborn.
    head_branch: Option<String>,
}

impl Decorations {
    /// `get_name_decoration()`: whether any ref points at this commit, which is
    /// the whole of `--simplify-by-decoration`s interest in them.
    pub(crate) fn decorates(&self, id: &ObjectId) -> bool {
        self.map.contains_key(id)
    }
}

/// git's `prettify_refname`: strip the three namespaces whose short form is
/// unambiguous. Everything else (`refs/stash`, `refs/custom/thing`) is shown in
/// full even under `--decorate=short`.
fn prettify_refname(full: &str) -> &str {
    full.strip_prefix("refs/heads/")
        .or_else(|| full.strip_prefix("refs/tags/"))
        .or_else(|| full.strip_prefix("refs/remotes/"))
        .unwrap_or(full)
}

/// One normalized decoration-filter pattern — the product of git's
/// `refs.c:normalize_glob_ref`.
struct RefPattern {
    /// The pattern with `refs/` prepended unless it already started with `refs/`
    /// or was the literal `HEAD`, and any trailing `/` stripped.
    text: String,
    /// git's `item->util`: set when the *original* pattern held no glob
    /// metacharacter (`has_glob_specials` = `strpbrk(pattern, "?*[")`), which
    /// turns matching into a `/`-bounded prefix test instead of a wildmatch.
    literal: bool,
}

impl RefPattern {
    /// git's `refs.c:normalize_glob_ref` with a `NULL` prefix.
    fn new(pattern: &str) -> RefPattern {
        let mut text = String::new();
        if !pattern.starts_with("refs/") && pattern != "HEAD" {
            text.push_str("refs/");
        }
        text.push_str(pattern);
        if text.ends_with('/') {
            text.pop();
        }
        RefPattern {
            text,
            literal: !pattern.contains(['?', '*', '[']),
        }
    }

    /// git's `log-tree.c:match_ref_pattern`: a literal pattern matches a whole
    /// path prefix (`refs/heads` matches `refs/heads/main` but not
    /// `refs/headsfoo`), a glob pattern goes through `wildmatch(…, 0)`.
    fn matches(&self, refname: &str) -> bool {
        if self.literal {
            match refname.strip_prefix(&self.text) {
                Some(rest) => rest.is_empty() || rest.starts_with('/'),
                None => false,
            }
        } else {
            wildmatch(self.text.as_bytes(), refname.as_bytes())
        }
    }
}

/// git's `struct decoration_filter`: which refs are allowed to decorate a commit.
///
/// The three lists are consulted in git's order (`log-tree.c:ref_filter_match`):
/// a `--decorate-refs-exclude` hit rejects outright; otherwise, when
/// `--decorate-refs` was given at all, only a hit there is kept; otherwise a
/// `log.excludeDecoration` hit rejects. Anything else is decorated.
pub(crate) struct DecorationFilter {
    include: Vec<RefPattern>,
    exclude: Vec<RefPattern>,
    exclude_config: Vec<RefPattern>,
}

/// The refs git decorates by default — `refs.c:ref_namespace[]` filtered to the
/// entries that carry a `decoration` type, in declaration order. Used verbatim
/// as the default `include` list, which is why an unknown namespace such as
/// `refs/bisect/` is invisible until `--clear-decorations` drops this list.
const DEFAULT_DECORATION_NAMESPACES: [&str; 6] = [
    "HEAD",
    "refs/heads/",
    "refs/tags/",
    "refs/remotes/",
    "refs/stash",
    "refs/replace/",
];

impl DecorationFilter {
    /// No filter at all: `load_ref_decorations(NULL, …)`, which is what
    /// `get_name_decoration()` asks for (log-tree.c:94-98) whenever no command set
    /// up a filter first. `add_ref_decoration()` then skips `ref_filter_match()`
    /// entirely (log-tree.c:159-160), so every ref decorates — `refs/bisect/*`,
    /// `refs/notes/*` and refs outside any namespace included — and
    /// `log.excludeDecoration`, which only `set_default_decoration_filter()` reads,
    /// plays no part. `rev-list` never builds a filter.
    pub(crate) fn unfiltered() -> DecorationFilter {
        DecorationFilter {
            include: Vec::new(),
            exclude: Vec::new(),
            exclude_config: Vec::new(),
        }
    }

    /// git's `builtin/log.c:set_default_decoration_filter` followed by the
    /// normalization `load_ref_decorations` performs on all three lists.
    ///
    /// `use_default` is git's `use_default_decoration_filter`, which starts set
    /// and is cleared by `--clear-decorations`. `log.excludeDecoration` is read
    /// unconditionally — and because a non-empty list of any kind suppresses the
    /// namespace defaults, configuring it alone also exposes refs outside the
    /// known namespaces.
    pub(crate) fn build(
        repo: &gix::Repository,
        include_cli: &[String],
        exclude_cli: &[String],
        mut use_default: bool,
    ) -> DecorationFilter {
        let snap = repo.config_snapshot();
        let mut include: Vec<RefPattern> = include_cli.iter().map(|p| RefPattern::new(p)).collect();
        let exclude: Vec<RefPattern> = exclude_cli.iter().map(|p| RefPattern::new(p)).collect();
        // ```c
        // if (!repo_config_get_string_multi(the_repository, "log.excludeDecoration",
        //                                  &config_exclude)) {
        //         struct string_list_item *item;
        //         for_each_string_list_item(item, config_exclude)
        //                 string_list_append(decoration_filter->exclude_ref_config_pattern,
        //                                    item->string);
        // }
        // ```
        //
        // (`set_default_decoration_filter()`, builtin/log.c:229-235.) Multi-valued:
        // every occurrence across the whole hierarchy is appended rather than the
        // last one winning. A *valueless* occurrence makes the reader return
        // non-zero after writing `error: missing value for 'log.excludeDecoration'`
        // (config.c:3554), and the `if` above then skips the whole list — so the key
        // excludes nothing and the command still exits 0. Reading it as an empty
        // pattern instead excluded every ref, which is how a stray `[log]
        // excludeDecoration` silently stripped the decorations it was asked to keep.
        let exclude_config: Vec<RefPattern> =
            match crate::config::multi_values_checked(repo, "log.excludeDecoration") {
                Ok(values) => values.iter().map(|v| RefPattern::new(v)).collect(),
                Err(message) => {
                    eprintln!("error: {message}");
                    Vec::new()
                }
            };

        // `log.initialDecorationSet=all` relaxes the filter exactly as
        // `--clear-decorations` does. `repo_config_get_string()` (builtin/log.c:242-245)
        // dies through `git_die_config()` on a valueless key.
        if use_default
            && crate::config::config_get_string(Some(repo), "log.initialdecorationset")
                .is_some_and(|v| v == "all")
        {
            use_default = false;
        }
        if use_default
            && include.is_empty()
            && exclude.is_empty()
            && exclude_config.is_empty()
        {
            include.extend(DEFAULT_DECORATION_NAMESPACES.iter().map(|n| RefPattern::new(n)));
        }

        DecorationFilter {
            include,
            exclude,
            exclude_config,
        }
    }

    /// Port of `log-tree.c:ref_filter_match`.
    fn matches(&self, refname: &str) -> bool {
        if self.exclude.iter().any(|p| p.matches(refname)) {
            return false;
        }
        if !self.include.is_empty() {
            return self.include.iter().any(|p| p.matches(refname));
        }
        if self.exclude_config.iter().any(|p| p.matches(refname)) {
            return false;
        }
        true
    }
}

/// Does this format use a decoration placeholder, so the ref map is worth
/// building? `%%d` (an escaped percent then a literal `d`) does not count.
pub(crate) fn pretty_uses_decoration(pretty: &Pretty) -> bool {
    userformat_wants(pretty, &['d', 'D']) || userformat_wants_paren(pretty, "decorate")
}

/// The `case '(':` arm of `userformat_want_item()`:
///
/// ```c
/// case '(':
///         if (starts_with(placeholder + 1, "decorate"))
///                 w->decorate = 1;
///         break;
/// ```
///
/// so `%(decorate:…)` asks for the ref map exactly as `%d` does.
fn userformat_wants_paren(pretty: &Pretty, name: &str) -> bool {
    let Pretty::User(fmt) = pretty else {
        return false;
    };
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' {
            i += 1;
            continue;
        }
        i += 1;
        if matches!(chars.get(i), Some('+' | '-' | ' ')) {
            i += 1;
        }
        if chars.get(i) == Some(&'(') && chars[i + 1..].starts_with(&name.chars().collect::<Vec<_>>()[..])
        {
            return true;
        }
        i += 1;
    }
    false
}

/// `save_user_format()` runs for this selection: `get_commit_format()` saves a
/// format string, and a `cmt_fmt_map` entry whose format is `CMIT_FMT_USERFORMAT`
/// — `reference` or a `pretty.<name>` holding a format string (pretty.c:199-221).
fn saves_user_format(pretty: &Pretty) -> bool {
    matches!(pretty, Pretty::User(_) | Pretty::Reference)
}

/// Does this format use `%S`? git's `userformat_find_requirements()` answers the
/// same question and `cmd_log_init_finish()` turns `rev->show_source` on for it,
/// which is why `git log --format=%S` names the tip without `--source` on the
/// command line.
pub(crate) fn pretty_uses_source(pretty: &Pretty) -> bool {
    userformat_wants(pretty, &['S'])
}

/// Port of `userformat_want_item()` (pretty.c): walk the user format's
/// placeholders and answer whether any of `atoms` is among them. The magic
/// prefixes `%+`/`%-`/`% ` are skipped exactly as that function skips them, and
/// `%%` is a literal percent rather than a placeholder introducer.
fn userformat_wants(pretty: &Pretty, atoms: &[char]) -> bool {
    let Pretty::User(fmt) = pretty else {
        return false;
    };
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' {
            i += 1;
            continue;
        }
        i += 1;
        if matches!(chars.get(i), Some('+' | '-' | ' ')) {
            i += 1;
        }
        match chars.get(i) {
            Some(&c) if atoms.contains(&c) => return true,
            // `%%` is consumed whole, so `%%d` is a literal `d`.
            Some(_) | None => i += 1,
        }
    }
    false
}

/// Build the commit→refs decoration map — git's `load_ref_decorations`: every
/// ref that survives `filter` (peeled through annotated tags to its commit),
/// then `HEAD`, which git adds last and therefore renders first.
///
/// git's `replace_refs_enabled()`: the replacement map is on unless
/// `GIT_NO_REPLACE_OBJECTS` is set (which is what `git --no-replace-objects`
/// exports) or `core.useReplaceRefs` is false.
fn replace_refs_enabled(repo: &gix::Repository) -> bool {
    if std::env::var_os("GIT_NO_REPLACE_OBJECTS").is_some() {
        return false;
    }
    repo.config_snapshot().boolean("core.useReplaceRefs").unwrap_or(true)
}

/// A `refs/replace/<oid>` ref does not decorate its own target. git reads the
/// *replaced* object name out of the refname and hangs the literal word
/// `replaced` on that object instead:
///
/// ```c
/// if (starts_with(ref->name, git_replace_ref_base)) {
///         struct object_id original_oid;
///         if (!replace_refs_enabled(the_repository))
///                 return 0;
///         if (get_oid_hex(ref->name + strlen(git_replace_ref_base),
///                         &original_oid)) {
///                 warning("invalid replace ref %s", ref->name);
///                 return 0;
///         }
///         obj = parse_object(the_repository, &original_oid);
///         if (obj)
///                 add_name_decoration(DECORATION_GRAFTED, "replaced", obj);
///         return 0;
/// }
/// ```
///
/// (`add_ref_decoration`, log-tree.c:162-175.) It shares `DECORATION_GRAFTED`
/// with the graft decoration below, and is skipped entirely when replacement is
/// switched off by `--no-replace-objects`, `GIT_NO_REPLACE_OBJECTS` or
/// `core.useReplaceRefs=false`.
pub(crate) fn build_decorations(repo: &gix::Repository, filter: &DecorationFilter) -> Result<Decorations> {
    let mut map: HashMap<ObjectId, Vec<Deco>> = HashMap::new();
    let replace_enabled = replace_refs_enabled(repo);
    for r in repo.references()?.all()? {
        // A broken ref carries a null id, which `add_ref_decoration()` cannot parse: no decoration.
        let crate::fatal::RefWalkEntry::Ref(r) = crate::fatal::ref_walk_entry(r)? else {
            continue;
        };
        let Ok(full) = r.name().as_bstr().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some(hex) = full.strip_prefix("refs/replace/") {
            // The `ref_filter_match()` test runs *before* this arm in the C, so a
            // `--decorate-refs` that excludes the ref excludes the decoration.
            if !filter.matches(&full) || !replace_enabled {
                continue;
            }
            if let Ok(original) = ObjectId::from_hex(hex.as_bytes()) {
                if repo.find_object(original).is_ok() {
                    map.entry(original).or_default().push(Deco {
                        kind: DecoKind::Grafted,
                        full: "replaced".to_string(),
                        added_as: Some(full.clone()),
                    });
                }
            }
            continue;
        }
        if !filter.matches(&full) {
            continue;
        }
        // git's `add_ref_decoration` classifies by the first `ref_namespace[]`
        // entry the refname matches; anything unclaimed is `DECORATION_NONE`.
        let kind = if full.starts_with("refs/heads/") {
            DecoKind::LocalBranch
        } else if full.starts_with("refs/tags/") {
            DecoKind::Tag
        } else if full.starts_with("refs/remotes/") {
            DecoKind::RemoteBranch
        } else if full == "refs/stash" {
            DecoKind::Stash
        } else {
            DecoKind::Other
        };
        // Peel through annotated tags so a tag ref decorates its target commit.
        let Ok(id) = r.into_fully_peeled_id() else {
            continue;
        };
        map.entry(id.detach()).or_default().push(Deco { kind, full, added_as: None });
    }

    let mut head_branch = None;
    if filter.matches("HEAD") {
        if let Ok(head) = repo.head() {
            if let Some(name) = head.referent_name() {
                if let Ok(full) = name.as_bstr().to_str() {
                    if full.starts_with("refs/") {
                        head_branch = Some(full.to_string());
                    }
                }
            }
            if let Some(id) = head.id() {
                map.entry(id.detach()).or_default().push(Deco {
                    kind: DecoKind::Head,
                    full: "HEAD".to_string(),
                    added_as: None,
                });
            }
        }
    }

    // `for_each_commit_graft(add_graft_decoration, NULL)` (log-tree.c:242): every
    // commit the graft table names gets the literal `grafted` decoration, and it
    // is added last so it renders first. The table is `.git/info/grafts` (or
    // `$GIT_GRAFT_FILE`) plus `.git/shallow`, walked in its sorted order
    // (commit.c:342-350). No `ref_filter_match()` runs over these — they are not
    // refs, so `--decorate-refs` cannot exclude them.
    for (id, _) in repo.commit_grafts().iter() {
        map.entry(*id).or_default().push(Deco {
            kind: DecoKind::Grafted,
            full: "grafted".to_string(),
            added_as: None,
        });
    }

    Ok(Decorations { map, head_branch })
}

/// The ref map a pretty-print context with no `rev_info` decorates from.
///
/// `format_decorations()` reaches `get_name_decoration()` (log-tree.c:94-98),
/// which calls `load_ref_decorations(NULL, DECORATE_SHORT_REFS)` the first time
/// any caller asks. A command that never set up decorations of its own —
/// `rev-list --format`, `shortlog --format`, `rebase -i`'s instruction format —
/// therefore loads every ref, unfiltered (`add_ref_decoration()` skips
/// `ref_filter_match()` for a NULL filter, :153-154), exactly once per process.
/// `wanted` gates the load the way git's laziness does: a format that never
/// asks for a decoration never reads the refs.
fn lazy_decorations(repo: &gix::Repository, wanted: bool) -> Option<&'static Decorations> {
    static LOADED: std::sync::OnceLock<Option<Decorations>> = std::sync::OnceLock::new();
    if !wanted {
        return None;
    }
    let unfiltered = DecorationFilter { include: Vec::new(), exclude: Vec::new(), exclude_config: Vec::new() };
    LOADED.get_or_init(|| build_decorations(repo, &unfiltered).ok()).as_ref()
}

/// Expand `%d` (`wrap` true: ` (…)`) or `%D` (`wrap` false: bare) for `commit`.
/// Colored only when `auto` (set by a preceding `%C(auto)`) and color is enabled,
/// matching git, whose decorations stay plain until `%C(auto)` appears.
fn expand_decoration(
    out: &mut Vec<u8>,
    commit: &gix::Commit<'_>,
    ctx: &RenderCtx<'_>,
    auto: bool,
    opts: &DecorationOpts<'_>,
    full_refs: bool,
) {
    let Some(decos) = ctx.decorations else {
        return;
    };
    // git's decorations stay plain until a `%C(auto)` turns coloring on for the
    // rest of the format, so an un-auto'd run gets the disabled table.
    let disabled;
    let colors = if auto && ctx.want_color {
        ctx.colors
    } else {
        disabled = super::color::DecorateColors::disabled();
        &disabled
    };
    format_decorations(out, decos, &commit.id().detach(), full_refs, colors, opts);
}

/// Port of `log-tree.c:format_decorations`: the ` (HEAD -> main, tag: v1)` list
/// for one commit. `wrap` picks `%d`'s parenthesised form over `%D`'s bare one,
/// `full_refs` picks `--decorate=full` over `short`, and `colors` supplies git's
/// `decoration_colors[]` as configured by `color.decorate.<slot>` (the disabled
/// table renders the list uncolored). Emits nothing when the commit carries no
/// surviving decoration.
pub(crate) fn format_decorations(
    out: &mut Vec<u8>,
    decos: &Decorations,
    id: &ObjectId,
    full_refs: bool,
    colors: &super::color::DecorateColors,
    opts: &DecorationOpts<'_>,
) {
    let Some(refs) = decos.map.get(id) else {
        return;
    };
    if refs.is_empty() {
        return;
    }

    // `format_decorations()` (log-tree.c:399-401, :387-391) writes the slot color,
    // the text, then `color_reset` — **unconditionally**, never conditioned on the
    // slot having produced a sequence. `color_reset` is
    // `decorate_get_color(use_color, DECORATION_NONE)`, i.e. `\e[m` while coloring
    // is on and `""` while it is off, which is exactly `colors.none`. Skipping the
    // reset for an empty slot dropped a byte stock emits: `color.decorate.branch =
    // normal` parses to an empty sequence but still closes with `\e[m`.
    let paint = |text: &str, code: &str| -> String { format!("{code}{text}{}", colors.none) };
    // git's slot defaults: HEAD bold cyan, local branch bold green, remote bold
    // red, tag bold yellow, stash bold magenta, anything else a bare reset. The
    // punctuation between and around the entries takes `color.diff.commit`, the
    // same color the commit object name it follows is painted with.
    let punct = |text: &str| paint(text, &colors.commit);
    let color_of = |kind: DecoKind| match kind {
        DecoKind::Head => colors.head.as_str(),
        DecoKind::LocalBranch => colors.branch.as_str(),
        DecoKind::RemoteBranch => colors.remote_branch.as_str(),
        DecoKind::Tag => colors.tag.as_str(),
        DecoKind::Stash => colors.stash.as_str(),
        DecoKind::Grafted => colors.grafted.as_str(),
        DecoKind::Other => colors.none.as_str(),
    };
    let show = |d: &Deco| -> String {
        // `--decorate=full` / `log.decorate=full` renders the full ref name
        // (`refs/heads/main`) in place of the prettified one (`main`).
        if full_refs {
            d.full.clone()
        } else {
            prettify_refname(&d.full).to_string()
        }
    };

    // git's `current_pointed_by_HEAD`: the `HEAD -> <branch>` fold happens only
    // when BOTH the `HEAD` decoration and the local branch it resolves to are on
    // this commit and survived the filter. The branch is then not listed twice.
    let head_here = refs.iter().any(|d| d.kind == DecoKind::Head);
    let folded: Option<&Deco> = head_here.then(|| decos.head_branch.as_deref()).flatten().and_then(
        |branch| {
            refs.iter()
                .find(|d| d.kind == DecoKind::LocalBranch && d.full == branch)
        },
    );

    // git prepends each decoration as it iterates refs in ascending full-refname
    // order and adds `HEAD` last, so the display order is `HEAD` first and then
    // DESCENDING full refname: refs/heads/dev, refs/heads/feature, refs/tags/v1
    // -> (tag: v1, feature, dev).
    let mut ordered: Vec<&Deco> = refs
        .iter()
        .filter(|d| folded.is_none_or(|f| !std::ptr::eq(*d, f)))
        .collect();
    // `for_each_commit_graft(add_graft_decoration)` runs *after* the ref walk and
    // after `HEAD` (log-tree.c:221-243), and `add_name_decoration` prepends, so a
    // graft decoration renders ahead of even `HEAD`.
    // A `replaced` entry is the exception: `add_ref_decoration()` adds it inside
    // the ref walk (log-tree.c:162-175) rather than after it, so it takes its
    // place among the refs by the `refs/replace/<oid>` name it came from.
    ordered.sort_by_key(|d| {
        let graft_first = d.kind != DecoKind::Grafted || d.added_as.is_some();
        (
            graft_first,
            d.kind != DecoKind::Head,
            std::cmp::Reverse(d.added_as.clone().unwrap_or_else(|| d.full.clone())),
        )
    });

    let mut entries: Vec<String> = Vec::new();
    for d in ordered {
        let mut entry = String::new();
        // git colors the `tag: ` prefix and the tag name as two separate
        // bold-yellow spans.
        if d.kind == DecoKind::Tag && !opts.tag.is_empty() {
            entry.push_str(&paint(opts.tag, color_of(d.kind)));
        }
        entry.push_str(&paint(&show(d), color_of(d.kind)));
        if d.kind == DecoKind::Head {
            if let Some(f) = folded {
                entry.push_str(&punct(opts.pointer));
                entry.push_str(&paint(&show(f), color_of(f.kind)));
            }
        }
        entries.push(entry);
    }

    // `format_decorations()` writes `prefix` before the first entry and
    // `separator` before every later one (`prefix = separator;` at the end of each
    // iteration), then `suffix` — and skips each of the three when it is empty, so
    // `%D`'s empty prefix/suffix emit no color codes either.
    for (i, e) in entries.iter().enumerate() {
        let lead = if i == 0 { opts.prefix } else { opts.separator };
        if !lead.is_empty() {
            out.extend_from_slice(punct(lead).as_bytes());
        }
        out.extend_from_slice(e.as_bytes());
    }
    if !opts.suffix.is_empty() {
        out.extend_from_slice(punct(opts.suffix).as_bytes());
    }
}

/// `struct decoration_options` (log-tree.h): the five strings
/// `format_decorations()` punctuates a decoration list with. The defaults are
/// `%d`'s; `%D` clears the prefix and suffix, and `%(decorate:…)` may set any of
/// them.
pub(crate) struct DecorationOpts<'a> {
    /// Written before the first entry. Default ` (`.
    pub(crate) prefix: &'a str,
    /// Written after the last entry. Default `)`.
    pub(crate) suffix: &'a str,
    /// Written before every entry but the first. Default `, `.
    pub(crate) separator: &'a str,
    /// Written between `HEAD` and the branch it points at. Default ` -> `.
    pub(crate) pointer: &'a str,
    /// Written before a tag's name. Default `tag: `.
    pub(crate) tag: &'a str,
}

impl Default for DecorationOpts<'_> {
    /// `%d`, and every caller that passes git's `NULL` options.
    fn default() -> Self {
        DecorationOpts { prefix: " (", suffix: ")", separator: ", ", pointer: " -> ", tag: "tag: " }
    }
}

impl DecorationOpts<'_> {
    /// `%D`: `{ .prefix = "", .suffix = "" }` over the same defaults.
    fn bare() -> Self {
        DecorationOpts { prefix: "", suffix: "", ..Default::default() }
    }
}

/// Current time in epoch seconds, for relative dates. Delegates to the shared
/// resolver so `%cr`/`%ar`/`--date=relative` honor `GIT_TEST_DATE_NOW` like git.
pub(crate) fn now_secs() -> i64 {
    crate::date::now_seconds()
}

/// `-S<string>` / `--find-object=<id>` over a set of commits, keeping those whose
/// first-parent diff contains a pair `diffcore_pickaxe()` would have kept.
///
/// This is git's `has_changes` (diffcore-pickaxe.c): for each changed path, count the
/// needle in the whole old blob and the whole new blob, and keep the commit as soon as
/// one pair's counts differ. No patch is built and no line diff is run — the needle's
/// position is irrelevant, only how many times it appears, and a blob whose id is
/// unchanged cannot change its own count. `--find-object` is cheaper still: it compares
/// the recorded ids and never reads a blob at all.
///
/// The commits are independent, so the scan runs across the thread pool. Each
/// worker owns a repository handle, which is not `Sync`.
fn pickaxe_by_count(
    repo: &gix::Repository,
    nodes: Vec<Node>,
    kind: &super::diff_pairs::PickaxeKind,
    // `-- <pathspec>`: `diff_tree_oid()` prunes the tree walk before
    // `diffcore_std()` runs `diffcore_rename()` and then `diffcore_pickaxe()`, so
    // the search only ever sees the entries the pathspec kept. Each worker parses
    // its own matcher, which holds a `RefCell` and is therefore not shareable.
    pathspecs: &[String],
    // The rename settings the exact pass detects with, so a pathspec-limited queue
    // is paired the way `git log`'s own `diffcore_rename()` would pair it.
    detect: &super::diff::PatchOpts,
) -> Result<Vec<Node>> {
    let empty_needle = match kind {
        super::diff_pairs::PickaxeKind::Occurrences(super::diff_pairs::Needle::Literal(n)) => {
            n.is_empty()
        }
        _ => false,
    };
    if empty_needle || nodes.is_empty() {
        return Ok(nodes);
    }
    // Two commits per worker: a single commit's scan can read many blobs, so
    // there is real work in each unit.
    let workers = crate::threads::count(nodes.len(), 2);
    if workers <= 1 {
        let mut limit = match pathspecs.is_empty() {
            true => None,
            false => Some(PathspecMatcher::new(repo, pathspecs)?),
        };
        let mut kept = Vec::new();
        for node in nodes {
            if commit_changes_count(repo, &node, kind, limit.as_mut(), detect)? {
                kept.push(node);
            }
        }
        return Ok(kept);
    }

    let cursor = std::sync::atomic::AtomicUsize::new(0);
    let mut hits: Vec<usize> = Vec::new();
    let mut failure: Option<anyhow::Error> = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        let nodes = &nodes;
        for _ in 0..workers {
            let proto = repo.clone();
            let cursor = &cursor;
            handles.push(scope.spawn(move || -> Result<Vec<usize>> {
                let repo = proto;
                let mut limit = match pathspecs.is_empty() {
                    true => None,
                    false => Some(PathspecMatcher::new(&repo, pathspecs)?),
                };
                let mut mine = Vec::new();
                loop {
                    let i = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(node) = nodes.get(i) else { break };
                    if commit_changes_count(&repo, node, kind, limit.as_mut(), detect)? {
                        mine.push(i);
                    }
                }
                Ok(mine)
            }));
        }
        for h in handles {
            match h.join() {
                Ok(Ok(mine)) => hits.extend(mine),
                Ok(Err(e)) => {
                    failure.get_or_insert(e);
                }
                Err(_) => {
                    failure.get_or_insert_with(|| anyhow::anyhow!("pickaxe worker panicked"));
                }
            }
        }
    });
    if let Some(e) = failure {
        return Err(e);
    }

    hits.sort_unstable();
    let mut keep = vec![false; nodes.len()];
    for i in hits {
        keep[i] = true;
    }
    Ok(nodes.into_iter().zip(keep).filter(|(_, k)| *k).map(|(n, _)| n).collect())
}

/// `true` when this commit's first-parent diff holds a pair `diffcore_pickaxe()` keeps.
fn commit_changes_count(
    repo: &gix::Repository,
    node: &Node,
    kind: &super::diff_pairs::PickaxeKind,
    limit: Option<&mut PathspecMatcher>,
    detect: &super::diff::PatchOpts,
) -> Result<bool> {
    let mut limit = limit;
    let new_tree = repo.find_object(node.id)?.try_into_commit()?.tree()?;
    let old_tree = match node.parents.first() {
        // `--diff-merges=remerge` substitutes the re-merged tree for the merge's
        // first parent while the pickaxe reads it, so this side is a tree or a
        // commit; peeling is the same step for both.
        Some(pid) => Some(repo.find_object(*pid)?.peel_to_tree()?),
        None => None,
    };
    // Counting a blob means reading it, so the count is memoized per blob id
    // within the commit: a file that appears on both sides of several changes
    // (or a tree that reuses a blob) is read once. `--find-object` reads nothing.
    let mut counted: std::collections::HashMap<ObjectId, i64> = std::collections::HashMap::new();
    let mut count_of = |repo: &gix::Repository, id: Option<ObjectId>| -> Result<i64> {
        let Some(id) = id else { return Ok(0) };
        if let Some(n) = counted.get(&id) {
            return Ok(*n);
        }
        // A gitlink or a missing object counts as absent, exactly as git's
        // pickaxe treats a side it cannot read as an empty buffer.
        let n = match repo.find_object(id) {
            Ok(obj) if obj.kind == gix::object::Kind::Blob => match kind {
                super::diff_pairs::PickaxeKind::Occurrences(needle) => {
                    needle.count(&obj.data) as i64
                }
                // Neither reads content; `objfind` short-circuits before this runs and
                // `-G` never reaches this scan.
                _ => 0,
            },
            _ => 0,
        };
        counted.insert(id, n);
        Ok(n)
    };

    // Two passes, because rename detection is expensive and almost never
    // changes the answer.
    //
    // git runs diffcore's rename pass BEFORE the pickaxe, so content moved from
    // one path to another arrives as a single pair whose two sides hold the
    // needle the same number of times — no change, no match. Pairing can only
    // ever CANCEL a difference, never create one: an unpaired deletion and
    // addition compare against nothing, and joining them can only bring the two
    // counts closer. So a first pass with no rename tracking is a strict
    // over-approximation, and only a commit it flags needs the second, exact
    // pass. Most commits are not flagged, and the history's renames are paid for
    // only where they might matter.
    if !any_count_changed(
        repo,
        old_tree.as_ref(),
        &new_tree,
        kind,
        &mut count_of,
        false,
        limit.as_deref(),
    )? {
        return Ok(false);
    }
    // Under a pathspec the exact pass cannot lean on the tree differ's own rename
    // tracking: gitoxide pairs before anything is filtered, while git prunes the
    // walk first (`tree-diff.c`) and only then runs `diffcore_rename()`. Pairing a
    // kept deletion with a pruned addition would cancel a difference git never
    // cancels, so the queue is built the way every other pathspec-limited format in
    // this file builds it — limit, then detect — and each surviving pair is asked
    // the same `has_changes` question.
    let Some(m) = limit else {
        return any_count_changed(
            repo,
            old_tree.as_ref(),
            &new_tree,
            kind,
            &mut count_of,
            true,
            None,
        );
    };
    let commit = repo.find_object(node.id)?.try_into_commit()?;
    let files = collect_changes(
        repo,
        &commit,
        node.parents.first().copied(),
        false,
        &super::diff::PatchOpts::default(),
        Some(detect),
        Some(m),
        None,
    )?;
    for f in &files {
        if pickaxe_file_hit(repo, kind, f)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether any changed pair between the two trees holds the needle a different
/// number of times, with git's rename tracking (50% similarity, no copies)
/// either on or off.
fn any_count_changed(
    repo: &gix::Repository,
    old_tree: Option<&gix::Tree<'_>>,
    new_tree: &gix::Tree<'_>,
    kind: &super::diff_pairs::PickaxeKind,
    count_of: &mut impl FnMut(&gix::Repository, Option<ObjectId>) -> Result<i64>,
    rename_tracking: bool,
    // `-- <pathspec>`: applied to the raw tree changes, which is where
    // `diff_tree_oid()` applies it — ahead of every diffcore pass.
    limit: Option<&PathspecMatcher>,
) -> Result<bool> {
    let mut options = gix::diff::Options::default();
    if rename_tracking {
        options.track_rewrites(Some(Default::default()));
    }
    let changes = repo.diff_tree_to_tree(old_tree, Some(new_tree), Some(options))?;
    for change in changes {
        if limit.is_some_and(|m| !m.matches(change_path(&change))) {
            continue;
        }
        let (old_id, new_id) = change_blob_ids(&change);
        // `o->objfind`: a pair is kept when either side *is* one of the named objects,
        // which is decided before the unmodified-pair short circuit below.
        if let super::diff_pairs::PickaxeKind::ObjFind(ids) = kind {
            if old_id.is_some_and(|i| ids.contains(&i)) || new_id.is_some_and(|i| ids.contains(&i))
            {
                return Ok(true);
            }
            continue;
        }
        // An unchanged blob id on both sides cannot change its own count.
        if old_id == new_id {
            continue;
        }
        if count_of(repo, old_id)? != count_of(repo, new_id)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The path limit and header a combined merge renders with once the pickaxe has
/// narrowed its path set (`survivors`). Under `find_paths_generic()` the pickaxe
/// narrows each parent's queue after the tree walk and the rename pass
/// (combine-diff.c:1403-1405, diff.c:7489-7498), so the walk keeps the command's
/// own pathspec and the survivors ride in the scan. The multitree scan
/// (`--find-object` alone) is narrowed after the walk by `combined_objfind()`
/// (combine-diff.c:1555-1556), which a path limit reproduces.
fn combined_scope<'a>(
    hdr: &super::diff::CombinedHeaderOpts,
    survivors: Option<&'a [String]>,
    pathspecs: &'a [String],
) -> (&'a [String], super::diff::CombinedHeaderOpts) {
    let mut hdr = hdr.clone();
    match (&mut hdr.scan, survivors) {
        (Some(scan), Some(keep)) => {
            scan.keep = Some(keep.iter().map(|p| p.as_bytes().to_vec()).collect());
            (pathspecs, hdr)
        }
        (_, limit) => (limit.unwrap_or(pathspecs), hdr),
    }
}

/// `pickaxe()` (diffcore-pickaxe.c) over one commit's change list.
///
/// Without `--pickaxe-all` only the matching pairs survive. With it the whole list
/// survives as soon as one pair matches ("do not munge the queue") and is cleared
/// outright when none does.
///
/// `-G` is absent because it is decided from patch text rather than the blobs, and
/// reaches the commit through [`pickaxe_hit`] instead.
fn pickaxe_filter_files(
    repo: &gix::Repository,
    px: &super::diff_pairs::Pickaxe,
    files: &mut Vec<FileChange>,
) -> Result<()> {
    let mut hit = Vec::with_capacity(files.len());
    for f in files.iter() {
        hit.push(pickaxe_file_hit(repo, &px.kind, f)?);
    }
    if px.all {
        if !hit.iter().any(|h| *h) {
            files.clear();
        }
        return Ok(());
    }
    let mut it = hit.into_iter();
    files.retain(|_| it.next().unwrap_or(false));
    Ok(())
}

/// `diff_grep()` (diffcore-pickaxe.c) over one commit's change list: a pair is kept
/// when any line its own diff adds or removes matches the regex. `--pickaxe-all`
/// widens that to the whole list once anything matched, exactly as it does for `-S`.
fn grep_filter_files(
    repo: &gix::Repository,
    re: &regex::bytes::Regex,
    all: bool,
    // `--text` (`o->flags.text`), which lets `-G` read a binary side.
    text: bool,
    files: &mut Vec<FileChange>,
) -> Result<()> {
    let mut drivers = match text {
        true => None,
        false => Some(super::cat_file::Textconv::new(repo)?),
    };
    let blob = |side: Option<(u32, ObjectId)>| -> Vec<u8> {
        let Some((_, id)) = side else { return Vec::new() };
        repo.find_object(id).map(|o| o.data.clone()).unwrap_or_default()
    };
    let mut hit = Vec::with_capacity(files.len());
    for f in files.iter() {
        // `diff_grep()` runs its own zero-context diff over the two blobs rather
        // than reusing whatever patch the command is about to print, so `-U<n>`,
        // the whitespace flags and `--diff-algorithm` do not reach it.
        let (old, new) = (blob(f.old_side), blob(f.new_side));
        // `pickaxe_match()` (diffcore-pickaxe.c:162-167): without `--text`, `-G`
        // passes over a pair either of whose sides `diff_filespec_is_binary()`
        // (diff.c:3712-3734) calls binary, the path's diff driver first.
        if let Some(drivers) = drivers.as_mut() {
            let old_path = f.source.as_deref().unwrap_or(&f.path);
            if drivers.filespec_is_binary(old_path.as_bstr(), &old, f.judged.0 || f.old_side.is_none())?
                || drivers.filespec_is_binary(f.path.as_bstr(), &new, f.judged.1 || f.new_side.is_none())?
            {
                hit.push(false);
                continue;
            }
        }
        let before = super::diff_pickaxe::split_lines(&old);
        let after = super::diff_pickaxe::split_lines(&new);
        let mut found = false;
        super::diff_pickaxe::for_each_changed_line(&before, &after, |line| {
            found |= re.is_match(line.strip_suffix(b"\n").unwrap_or(line));
        });
        hit.push(found);
    }
    if all {
        if !hit.iter().any(|h| *h) {
            files.clear();
        }
        return Ok(());
    }
    let mut it = hit.into_iter();
    files.retain(|_| it.next().unwrap_or(false));
    Ok(())
}

/// `pickaxe_match()` for one change: `objfind` compares the recorded ids, `-S` compares
/// the needle's occurrence count in each side's whole blob.
fn pickaxe_file_hit(
    repo: &gix::Repository,
    kind: &super::diff_pairs::PickaxeKind,
    f: &FileChange,
) -> Result<bool> {
    let old = f.old_side.map(|(_, id)| id);
    let new = f.new_side.map(|(_, id)| id);
    match kind {
        super::diff_pairs::PickaxeKind::ObjFind(ids) => {
            Ok(old.is_some_and(|i| ids.contains(&i)) || new.is_some_and(|i| ids.contains(&i)))
        }
        super::diff_pairs::PickaxeKind::Occurrences(needle) => {
            // `diff_unmodified_pair()`: identical ids hold identical content.
            if old == new {
                return Ok(false);
            }
            let count = |id: Option<ObjectId>| -> Result<usize> {
                let Some(id) = id else { return Ok(0) };
                Ok(match repo.find_object(id) {
                    Ok(obj) if obj.kind == gix::object::Kind::Blob => needle.count(&obj.data),
                    // A gitlink or an unreadable object is an empty buffer to the pickaxe.
                    _ => 0,
                })
            };
            Ok(count(old)? != count(new)?)
        }
        // Reached only if a `-G` needle were ever routed here; it is not.
        super::diff_pairs::PickaxeKind::Grep(_) => Ok(true),
    }
}

/// The old and new blob ids of a tree change, or `None` for a side that does not
/// exist (an addition has no old side, a deletion no new one).
fn change_blob_ids(change: &gix::object::tree::diff::ChangeDetached) -> (Option<ObjectId>, Option<ObjectId>) {
    use gix::object::tree::diff::ChangeDetached as C;
    match change {
        C::Addition { id, .. } => (None, Some(*id)),
        C::Deletion { id, .. } => (Some(*id), None),
        C::Modification { previous_id, id, .. } => (Some(*previous_id), Some(*id)),
        C::Rewrite { source_id, id, .. } => (Some(*source_id), Some(*id)),
    }
}

/// Whether a commit's patch satisfies the pickaxe filter, scanning only the
/// added/removed content lines (git's `-S`/`-G` operate on the change text).
///
/// * `-S<string>`: the net occurrence count changed — occurrences on `+` lines
///   minus occurrences on `-` lines is non-zero. This equals git's
///   count-after − count-before, because only changed lines move the total.
/// * `-G<regex>`: some added or removed line matches the regex.
pub(crate) fn pickaxe_hit(
    patch: &[u8],
    needle: Option<&str>,
    re: Option<&regex::bytes::Regex>,
) -> bool {
    let literal = needle.map(|n| super::diff_pickaxe::Needle::Literal(n.as_bytes().to_vec()));
    pickaxe_hit_needle(patch, literal.as_ref(), re)
}

/// [`pickaxe_hit`] with `-S`'s needle already compiled, so `--pickaxe-regex` can
/// hand it the regular-expression form `pickaxe_match()` counts under
/// `DIFF_PICKAXE_REGEX`.
pub(crate) fn pickaxe_hit_needle(
    patch: &[u8],
    needle: Option<&super::diff_pickaxe::Needle>,
    re: Option<&regex::bytes::Regex>,
) -> bool {
    let mut net: i64 = 0;
    for line in patch.split(|&b| b == b'\n') {
        // Only real content changes; skip the `+++`/`---` file headers.
        let (sign, content) = match line.first() {
            Some(b'+') if !line.starts_with(b"+++") => (1i64, &line[1..]),
            Some(b'-') if !line.starts_with(b"---") => (-1i64, &line[1..]),
            _ => continue,
        };
        if let Some(re) = re {
            if re.is_match(content) {
                return true;
            }
        }
        if let Some(needle) = needle {
            net += sign * needle.count(content) as i64;
        }
    }
    // `-G` reached here without matching (or was absent); `-S` hits on net != 0.
    needle.is_some() && net != 0
}


/// git's `approxidate()` for `--since`/`--until`, shared with every other verb that takes a date
/// argument. Re-exported so `rev-list`/`whatchanged`/`show` can keep importing it from here.
pub(crate) use crate::date::approxidate;

/// git's `show_date_relative`, via the shared port (exact thresholds + the
/// `(diff*24+365)/730` years/months rounding).
fn format_relative(then: i64, now: i64) -> String {
    crate::date::show_date_relative(then, now)
}

/// Format a timestamp, routing the clock-relative `relative` mode (which needs
/// `now`) to [`format_relative`] and everything else to [`format_date`].
pub(crate) fn fmt_time(seconds: i64, offset: i32, mode: DateMode, now: i64) -> String {
    match mode {
        DateMode::Relative => format_relative(seconds, now),
        other => format_date(seconds, offset, other),
    }
}

/// `format_person_part()` (pretty.c:788-867) for one identity and one part
/// letter.
///
/// The mailmap is consulted for `N`/`E`/`L` alone (:806-807), so `%an` and `%aN`
/// can disagree; the local part is everything before the first `@` of whichever
/// address that left (:816-822); and `%at` prints the recorded seconds
/// unformatted while the seven date letters each pin their own mode.
fn expand_person(
    out: &mut Vec<u8>,
    who: Option<&gix::actor::SignatureRef<'_>>,
    part: Option<char>,
    date_mode: DateMode,
    ctx: &RenderCtx<'_>,
) -> Result<bool> {
    // `if (split_ident_line(&s, msg, len) < 0) goto skip;` (pretty.c:798-799):
    // `skip:` consumes `n e t d D r i` and prints nothing, and leaves every
    // other letter unconsumed (pretty.c:856-866).
    let Some(who) = who else {
        return Ok(matches!(part, Some('n' | 'e' | 't' | 'd' | 'D' | 'r' | 'i')));
    };
    let local_part = |mail: &[u8]| -> Vec<u8> {
        match mail.iter().position(|b| *b == b'@') {
            Some(at) => mail[..at].to_vec(),
            None => mail.to_vec(),
        }
    };
    match part {
        Some('n') => out.extend_from_slice(who.name),
        Some('e') => out.extend_from_slice(who.email),
        Some('N') => out.extend_from_slice(mapped_name(who, Some(Mailmap::for_pretty(ctx.repo)))),
        Some('E') => out.extend_from_slice(mapped_email(who, Some(Mailmap::for_pretty(ctx.repo)))),
        Some('l') => out.extend_from_slice(&local_part(who.email)),
        Some('L') => out.extend_from_slice(&local_part(mapped_email(
            who,
            Some(Mailmap::for_pretty(ctx.repo)),
        ))),
        // Every remaining letter is a date, and all of them are behind
        // `if (!s.date_begin) goto skip;` (pretty.c:824). What `skip:` does then
        // depends on the letter: it returns `placeholder_len` for `t d D r i`,
        // which consumes the placeholder and prints nothing, but falls through to
        // `return 0` for `I h s`, which leaves `%aI`/`%ah`/`%as` on the line
        // *verbatim*. An ident with no readable date is the only way to reach
        // either arm, and the two are visibly different (pretty.c:862-866).
        Some(part @ ('d' | 'D' | 'i' | 'I' | 'r' | 's' | 'h' | 't')) => {
            if !ident_has_date(who.time) {
                return Ok(matches!(part, 't' | 'd' | 'D' | 'r' | 'i'));
            }
            let mode = match part {
                'd' => date_mode,
                'D' => DateMode::Rfc,
                'i' => DateMode::Iso,
                'I' => DateMode::IsoStrict,
                'r' => DateMode::Relative,
                's' => DateMode::Short,
                _ => DateMode::Show(crate::showdate::DateMode::new(
                    crate::showdate::DateType::Human,
                )),
            };
            if part == 't' {
                out.extend_from_slice(ident_date_raw(who.time).as_bytes());
            } else {
                out.extend_from_slice(show_ident_date(who.time, mode, ctx.now).as_bytes());
            }
        }
        // A letter `format_person_part()` does not know reaches `skip:` and its
        // `return 0; /* unknown placeholder */` (pretty.c:856-866).
        _ => return Ok(false),
    }
    Ok(true)
}

/// git's `%b`: the message from `c->body_off` on (pretty.c:1769-1770).
///
/// `parse_commit_message()` (pretty.c:1000-1010) skips the blank lines ahead of
/// the subject, the subject paragraph, and then every blank line after it, where
/// a blank line is one `is_blank_line()` trims to nothing, whitespace included.
fn body(msg: &[u8]) -> Vec<u8> {
    use super::format_patch::skip_blank_lines;
    let mut rest = skip_blank_lines(msg);
    // `format_subject(NULL, msg, NULL)`: past each line up to the first blank one.
    while !rest.is_empty() {
        let linelen = rest.iter().position(|&b| b == b'\n').map_or(rest.len(), |p| p + 1);
        let blank = trim_end_ws(&rest[..linelen]).is_empty();
        rest = &rest[linelen..];
        if blank {
            break;
        }
    }
    skip_blank_lines(rest).to_vec()
}

/// git's `%f`: the subject sanitised into a filename — `istitlechar` bytes
/// (alphanumeric, `.`, `_`) kept, every other run folded to a single `-`, runs of
/// `.` collapsed, and trailing `.` trimmed.
fn sanitized_subject(subj: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    // 2 = at start, 1 = a separator run is pending, 0 = mid-word.
    let mut space: u8 = 2;
    let mut i = 0;
    while i < subj.len() {
        let c = subj[i];
        if c.is_ascii_alphanumeric() || c == b'.' || c == b'_' {
            if space == 1 {
                out.push(b'-');
            }
            space = 0;
            out.push(c);
            if c == b'.' {
                while i + 1 < subj.len() && subj[i + 1] == b'.' {
                    i += 1;
                }
            }
        } else {
            space |= 1;
        }
        i += 1;
    }
    while out.last() == Some(&b'.') {
        out.pop();
    }
    out
}

/// Space-separated parent ids, abbreviated for `%p` and full for `%P`.
/// `%p`/`%P`: the commit's *effective* parents.
///
/// git rewrites `commit->parents` in place under history simplification, so these
/// placeholders print the simplified ancestry — a merge that `--simplify-merges`
/// replaced is named by what it became, not by itself. Reading the commit object
/// here instead would print the real ancestry and disagree with `--parents`.
fn write_parents(
    out: &mut Vec<u8>,
    abbrev: bool,
    cache: &std::cell::RefCell<AbbrevCache>,
    parents: &[ObjectId],
    repo: &gix::Repository,
) {
    for (i, p) in parents.iter().copied().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        let text = if abbrev {
            cache.borrow_mut().get(p.attach(repo))
        } else {
            p.to_string()
        };
        out.extend_from_slice(text.as_bytes());
    }
}

/// git's subject: the first paragraph of the message, folded onto one line.
pub(super) fn subject(msg: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for line in msg.split(|&b| b == b'\n') {
        let line = trim_end_ws(line);
        if line.is_empty() {
            if out.is_empty() {
                continue;
            }
            break;
        }
        if !out.is_empty() {
            out.push(b' ');
        }
        out.extend_from_slice(line);
    }
    out
}

/// The `pretty_print_commit()` body alone, without the `commit <oid>` line.
///
/// `git log` prints that line from `show_log()` (log-tree.c) and the body from
/// `pretty_print_commit()` (pretty.c); [`render_entry`] fuses the two because
/// every `log` caller wants both. `git rev-list`'s `show_commit()` prints the
/// object name itself — with its own `"commit "` prefix, revision mark and
/// `--parents`/`--children` ids in front — and then calls `pretty_print_commit()`
/// for the rest, so it needs the halves separated the way upstream has them.
///
/// The render knobs are the ones `rev-list` leaves at their defaults: no
/// decoration, no color, no `--date=`, and `revs->abbrev` at `DEFAULT_ABBREV` so
/// `%h` shortens while the object name stays full length.
pub(crate) fn rev_list_pretty_body(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    pretty: &Pretty,
    date_mode: &DateMode,
    parents: &[ObjectId],
    expand_tabs: Option<usize>,
    revision_mark: &'static str,
    output_encoding: &str,
) -> Result<Vec<u8>> {
    // Each caller sets `ctx.output_encoding = get_log_output_encoding()`, and
    // `pretty_print_commit()` renders from `repo_logmsg_reencode(commit, NULL,
    // encoding)` (pretty.c:2315-2316) — except for a user format (and `reference`,
    // which is one), which `repo_format_commit_message()` expands against the
    // commit re-coded to UTF-8 and converts afterwards (pretty.c:1734, 2026-2046).
    let user_format = matches!(pretty, Pretty::User(_) | Pretty::Reference);
    let mut recoded = repo.find_object(commit.id)?.try_into_commit()?;
    // `add_merge_info()` lists `commit->parents`, the parsed object's, whatever
    // the re-coded buffer holds.
    let stored_parents: Vec<ObjectId> = recoded.parent_ids().map(|p| p.detach()).collect();
    logmsg_reencode(&mut recoded.data, if user_format { "UTF-8" } else { output_encoding });
    logmsg_c_string(&mut recoded.data);
    let commit = &recoded;
    let abbrev = std::cell::RefCell::new(AbbrevCache::new(repo));
    let colors = super::color::DecorateColors::disabled();
    let ctx = RenderCtx {
        abbrev_commit: false,
        abbrev: &abbrev,
        // Neither caller is `git log`: `--show-signature` is a `rev_info` field and
        // these two render through `pretty_print_commit()` with a bare context.
        show_signature: false,
        // `--date=<mode>` is `revs->date_mode`, which the pretty printer reads for
        // `%ad`/`%cd` and the header lines. `diff-tree` has no `--date` of its own
        // and passes the default.
        date_mode: date_mode.clone(),
        extra: Vec::new(),
        want_color: false,
        colors: &colors,
        now: now_secs(),
        decorations: lazy_decorations(repo, pretty_uses_decoration(pretty)),
        decorate: DecorateStyle::Off,
        source: None,
        mailmap: None,
        // `cmd_rev_list` never calls `init_display_notes`, so `rev-list --pretty`
        // prints no notes even where `log` would.
        notes: &[],
        notes_shown: false,
        notes_fence_shown: false,
        repo,
        mark: "",
        // `%m`: `get_revision_mark(NULL, commit)`, which the caller answers from
        // the commit's flags.
        revision_mark,
        // `%P` / `%p` read `commit->parents` (pretty.c's `'P'` and `'p'` arms) —
        // the commit's own parent list. The caller passes the list it would print
        // for `--parents`, so a pathspec-simplified walk renders the rewritten
        // parents exactly as `format_commit_one()` sees them.
        parents,
        // No `--graph` behind either of these callers.
        graph_width: 0,
        // `ctx.expand_tabs_in_log`: `rev-list`'s `show_commit()` builds its
        // context by hand and leaves it at 0 (builtin/rev-list.c:310-320), so its
        // indented formats keep their tabs; the `show_log()` callers pass `None`
        // for each format's own default.
        expand_tabs,
        // `rev-list` has no reflog walk, so every `%g…` expands to nothing.
        reflog: None,
        date_explicit: false,
        log_size: false,
        email: EmailStyle { output_encoding, ..EmailStyle::REV_LIST },
    };
    let mut out = Vec::new();
    match pretty {
        // `pp_title_line()` only: `pretty_print_commit()` skips `pp_remainder()`
        // for oneline, so the body is the subject with no trailing newline.
        Pretty::Oneline => out.extend_from_slice(&subject(commit_message(&commit.data))),
        // `builtin/rev-list.c` builds its `pretty_print_context` from scratch and
        // leaves `rev`/`print_email_subject`/`encode_email_headers` at zero, so
        // the mail formats come out with a bare `Subject:` and unencoded headers.
        // The magic `From <oid> …` line is `log_write_email_headers()`'s, which
        // only `show_log()` calls — `rev-list` prints its own `commit <oid>`
        // header instead, above this body.
        Pretty::Email | Pretty::MboxRd => {
            email_body(&mut out, commit, pretty, EmailStyle { output_encoding, ..EmailStyle::REV_LIST }, None)?;
        }
        Pretty::User(fmt) => expand_format(&mut out, commit, fmt, &ctx)?,
        Pretty::Reference => {
            // `%ad` of an ident that does not split is empty (pretty.c:798-799).
            let author = commit_ident(&commit.data, "author", HeaderPick::Last);
            out.extend_from_slice(abbrev.borrow_mut().get(commit.id()).as_bytes());
            out.extend_from_slice(b" (");
            out.extend_from_slice(&subject(commit_message(&commit.data)));
            out.extend_from_slice(b", ");
            if let Some(author) = author.filter(|a| ident_has_date(a.time)) {
                out.extend_from_slice(show_ident_date(author.time, DateMode::Short, ctx.now).as_bytes());
            }
            out.push(b')');
        }
        Pretty::Raw => {
            // `pp_header()` copies every header line of the object through
            // unchanged under `CMIT_FMT_RAW` — including `gpgsig`, `encoding` and
            // `mergetag`, which a reconstruction from the parsed fields would
            // drop — and stops at the blank line without emitting it
            // (pretty.c:2061-2076). A wide re-coding leaves only the stub before
            // its first NUL, copied as it is.
            let (header, rest) = pp_header_lines(&commit.data);
            for line in header {
                out.extend_from_slice(line);
            }
            // `pretty_print_commit()` adds the blank line, then `pp_remainder()`
            // indents the message four spaces with no tab expansion for `raw`.
            out.push(b'\n');
            indent_message(&mut out, 0, rest, false, ctx.expand_tabs.unwrap_or(0));
        }
        Pretty::Medium | Pretty::Short | Pretty::Full | Pretty::Fuller => {
            // `pp_header()` folds the `parent` lines of a merge into one `Merge:`
            // line of abbreviated ids, at the first header line that is not a
            // `parent` line (pretty.c:2084-2090): a wide re-coding that ends
            // before one has none.
            let header_seen = pp_header_lines(&commit.data).0.iter().any(|l| !l.starts_with(b"parent "));
            if stored_parents.len() > 1 && header_seen {
                out.extend_from_slice(b"Merge:");
                for pid in &stored_parents {
                    out.push(b' ');
                    out.extend_from_slice(abbrev.borrow_mut().get(pid.attach(repo)).as_bytes());
                }
                out.push(b'\n');
            }
            write_pp_idents(&mut out, &commit.data, pretty, None, &ctx.date_mode, ctx.now)?;
            out.push(b'\n');
            // `short` stops at the first blank line; its table entry has no tab
            // width, unlike `medium`, `full` and `fuller` (pretty.c:124-129).
            let short = matches!(pretty, Pretty::Short);
            let tabs = ctx.expand_tabs.unwrap_or(if short { 0 } else { 8 });
            indent_message(&mut out, 0, commit_message(&commit.data), short, tabs);
        }
    }
    abbrev.into_inner().flush();
    if user_format {
        user_format_to_output_encoding(&mut out, output_encoding);
    }
    Ok(out)
}

/// The knobs `git show` fills its [`RenderCtx`] from.
///
/// `cmd_show` runs the same `cmd_log_init` as `cmd_log` and prints each record
/// through the same `show_log()`/`pretty_print_commit()` pair, so every pretty
/// format `git log` renders is a format `git show` renders identically. The
/// fields left out here are the ones `cmd_show` never sets: it has no `--graph`,
/// no `--parents`/`--children`, no `--boundary` mark, and no reflog walk, and it
/// never colors its output.
pub(crate) struct ShowEntry<'a> {
    /// `--abbrev-commit` / `log.abbrevCommit`.
    pub(crate) abbrev_commit: bool,
    /// `--date=` / `log.date`.
    pub(crate) date_mode: DateMode,
    /// `--decorate` / `log.decorate`.
    pub(crate) decorate: DecorateStyle,
    /// The commit→refs map behind `decorate` and `%d`/`%D`.
    pub(crate) decorations: Option<&'a Decorations>,
    /// `--use-mailmap` / `log.mailmap`, for the `Author:`/`Commit:` lines.
    pub(crate) mailmap: Option<&'a Mailmap>,
    /// The notes trees whose `Notes[ (<ref>)]:` blocks follow the message.
    pub(crate) notes: &'a [super::notes::Tree],
    /// Whether the notes display is on at all — see [`RenderCtx::notes_shown`].
    pub(crate) notes_shown: bool,
    /// `--expand-tabs[=<n>]` / `--no-expand-tabs`.
    pub(crate) expand_tabs: Option<usize>,
    /// The two `pretty_print_context` fields the mail formats read.
    pub(crate) email: EmailStyle<'a>,
    /// `--source`: the argument this commit was reached from.
    pub(crate) source: Option<&'a [u8]>,
    /// `--show-signature`: print the signature checker's report above the header.
    pub(crate) show_signature: bool,
    /// `log->parent` (log-tree.c:1149): the parent this record's diff was taken
    /// against, which `show_log()` prints as ` (from <oid>)` after the commit id
    /// and before the decorations (log-tree.c:824-826). Only the per-parent
    /// records of `--diff-merges=separate`/`-m` carry one.
    pub(crate) from: Option<ObjectId>,
    /// `-g`: the reflog entry this record stands for, which the header's
    /// `Reflog:` lines, the oneline selector and every `%g…` read.
    pub(crate) reflog: Option<&'a ReflogEntry>,
    /// `revs->date_mode_explicit`, which the reflog selector consults.
    pub(crate) date_explicit: bool,
    /// `--log-size`: see [`RenderCtx::log_size`].
    pub(crate) log_size: bool,
    /// See [`RenderCtx::notes_fence_shown`].
    pub(crate) notes_fence_shown: bool,
}

/// A reusable [`render_entry`] driver for the commands that render one record at
/// a time rather than through [`log`]'s windowed walk.
///
/// It owns the two things a `RenderCtx` borrows and a single call cannot: the
/// memoised abbreviation cache (so a multi-commit `git show A..B` shortens each
/// id once) and the disabled color table.
pub(crate) struct EntryRenderer<'r> {
    repo: &'r gix::Repository,
    abbrev: std::cell::RefCell<AbbrevCache>,
    colors: super::color::DecorateColors,
    /// `o->use_color`: whether `%C…` and the header's own coloring emit ANSI.
    want_color: bool,
    now: i64,
}

impl<'r> EntryRenderer<'r> {
    pub(crate) fn new(repo: &'r gix::Repository) -> Self {
        Self::with_color(repo, false)
    }

    /// The same renderer with `o->use_color` set, which is what
    /// `diff_opt_word_diff()`'s `GIT_COLOR_ALWAYS` turns on for the whole record:
    /// `log_tree_commit()` hands the header the run's own color setting, so the
    /// `commit <id>` line and the decorations are painted exactly when the patch is.
    pub(crate) fn with_color(repo: &'r gix::Repository, want_color: bool) -> Self {
        EntryRenderer {
            repo,
            abbrev: std::cell::RefCell::new(AbbrevCache::new(repo)),
            colors: match want_color {
                true => super::color::DecorateColors::resolve(repo),
                false => super::color::DecorateColors::disabled(),
            },
            want_color,
            now: now_secs(),
        }
    }

    /// Render one commit's header in `pretty`, exactly as `git log` would.
    pub(crate) fn render(
        &self,
        out: &mut Vec<u8>,
        commit: &gix::Commit<'_>,
        pretty: &Pretty,
        opts: &ShowEntry<'_>,
    ) -> Result<()> {
        // `cmd_show` never simplifies history, so the effective parent list the
        // `Merge:` line prints is the commit's own: `commit->parents`, parsed from
        // the stored object, not from the re-coded copy handed in here.
        let stored = self.repo.find_object(commit.id)?.try_into_commit()?;
        let parents: Vec<ObjectId> = stored.parent_ids().map(|p| p.detach()).collect();
        let ctx = RenderCtx {
            abbrev_commit: opts.abbrev_commit,
            abbrev: &self.abbrev,
            show_signature: opts.show_signature,
            date_mode: opts.date_mode.clone(),
            // No `--parents`/`--children` in `cmd_show`; the one thing that can
            // stand in this slot is `show_log()`'s ` (from <oid>)` insert, printed
            // at the abbreviation width the header itself uses (log-tree.c:824-826).
            extra: match opts.from {
                None => Vec::new(),
                Some(parent) => {
                    let attached = parent.attach(self.repo);
                    let id = if opts.abbrev_commit {
                        self.abbrev.borrow_mut().get(attached)
                    } else {
                        attached.to_string()
                    };
                    format!(" (from {id})").into_bytes()
                }
            },
            want_color: self.want_color,
            colors: &self.colors,
            now: self.now,
            decorations: opts.decorations,
            decorate: opts.decorate,
            source: opts.source,
            mailmap: opts.mailmap,
            notes: opts.notes,
            notes_shown: opts.notes_shown,
            notes_fence_shown: opts.notes_fence_shown,
            repo: self.repo,
            // No `--boundary` mark and no `--graph` columns.
            mark: "",
            revision_mark: ">",
            parents: &parents,
            graph_width: 0,
            expand_tabs: opts.expand_tabs,
            reflog: opts.reflog,
            date_explicit: opts.date_explicit,
            log_size: opts.log_size,
            email: opts.email,
        };
        // `pretty_print_commit()` fills a `struct strbuf msgbuf` of its own, which
        // `show_log()` then writes out. Rendering into a fresh buffer here is that
        // separation: `%w(…)`'s `rewrap_message_tail()` re-wraps everything from
        // `wrap_start`, and with `wrap_start` at 0 of a shared output buffer it
        // would re-wrap — and swallow the record separator of — whatever this
        // command already printed.
        let mut rec = Vec::new();
        render_entry(&mut rec, commit, pretty, &ctx)?;
        out.extend_from_slice(&rec);
        Ok(())
    }

    /// Persist whatever abbreviations this renderer computed, as [`log`] does at
    /// the end of its walk.
    pub(crate) fn finish(self) {
        self.abbrev.into_inner().flush();
    }
}

/// The per-commit rendering knobs threaded down from [`log`].
struct RenderCtx<'a> {
    /// `--abbrev-commit`: shorten the commit id on the header/oneline.
    abbrev_commit: bool,
    /// Memoised abbreviations (see [`AbbrevCache`]); shared, so a `&RenderCtx`
    /// can still record what it computed.
    abbrev: &'a std::cell::RefCell<AbbrevCache>,
    /// `--date=`: the format `%ad`/`%cd` and the `Date`/`*Date` lines follow.
    date_mode: DateMode,
    /// `--parents`: the commit's own parent ids, decorating the header/oneline.
    /// Empty when the flag is off. Full-length ids unless `abbrev_commit`.
    extra: Vec<u8>,
    /// Whether `%C`/`%C(...)` color placeholders and `%C(auto)`-gated decoration
    /// emit ANSI escapes (git's `want_color`).
    want_color: bool,
    /// The `color.decorate.*` slots and `color.diff.commit`, resolved from config;
    /// the disabled table when coloring is off.
    colors: &'a super::color::DecorateColors,
    /// Current time in epoch seconds, for relative dates (`%cr`/`%ar`).
    now: i64,
    /// Commit→refs map plus HEAD info for `%d`/`%D`; `None` when the format has no
    /// decoration placeholder.
    decorations: Option<&'a Decorations>,
    /// `--decorate` / `log.decorate`: the decoration style for the oneline/header
    /// formats. `Off` appends nothing; `Short`/`Full` append ` (refs)` with short
    /// or full ref names. Also selects short-vs-full for the `%d`/`%D`
    /// placeholders (which are shown regardless of `Off`, in short form).
    decorate: DecorateStyle,
    /// `--source`: the ref/argument this commit was reached from, rendered as
    /// `\t<source>` after the hash on the built-in header formats. `None` when
    /// `--source` is off (and for user/`reference` formats, which git leaves bare).
    source: Option<&'a [u8]>,
    /// `--show-signature`: `show_signature()` (log-tree.c:580, called at :851) prints
    /// the signature checker's own report between the commit-name line and the
    /// pretty-printed header — for every format, `oneline` and the user formats
    /// included, because the call sits outside the format switch.
    show_signature: bool,
    /// `--use-mailmap` / `log.mailmap`: rewrites the `Author:`/`Commit:` lines of
    /// the built-in header formats through `.mailmap`. `None` leaves the
    /// identities as the commit recorded them. git applies it in `pp_user_info`
    /// only, so `oneline`, `raw` and user formats are unaffected — `%aN`/`%aE`
    /// read [`Mailmap::for_pretty`] on their own, independent of this flag.
    mailmap: Option<&'a Mailmap>,
    /// The notes trees whose `Notes[ (<ref>)]:` blocks follow the message. Empty
    /// when notes are off; a user format reaches them only through `%N`.
    notes: &'a [super::notes::Tree],
    /// `pretty_ctx->notes_message != NULL`: whether the notes display is on at
    /// all, which is what `%N` distinguishes from "on, but no tree had a note".
    notes_shown: bool,
    /// `opt->shown_dashes` as `show_log()` finds it: raised by the last
    /// `next_commentary_block()` and lowered only by `log_tree_diff_flush()`
    /// (log-tree.c:685-693, :929), so a record that is not diffed inherits it
    /// from the one before.
    notes_fence_shown: bool,
    /// Rendering a note means reading its blob.
    repo: &'a gix::Repository,
    /// `get_revision_mark()`: `- ` for a `--boundary` commit, empty otherwise.
    mark: &'static str,
    /// The same mark as `%m` asks for, which is a *different* answer: git calls
    /// `get_revision_mark(NULL, commit)` there, and the NULL `rev_info` makes the
    /// symmetric-side arm unconditional. So this is `-`/`^`/`=` for a boundary,
    /// uninteresting or patch-equivalent commit and `<`/`>` for everything else,
    /// with no trailing space and regardless of `--left-right`, `--graph` or
    /// `--cherry-mark`.
    revision_mark: &'static str,
    /// The commit's effective parents — its own, or the rewritten list a history
    /// simplification left behind. What `Merge:` and `--parents` print.
    parents: &'a [ObjectId],
    /// `pretty_ctx->graph_width`: the columns `--graph` prefixes this commit's row
    /// with, which count against a `%<|(<N>)` column target. Zero without `--graph`.
    graph_width: i32,
    /// `revs->expand_tabs_in_log`, when `--expand-tabs[=<n>]`/`--no-expand-tabs`
    /// set one. `None` leaves each format on its own default —
    /// `expand_tabs_in_log_default` (8) for the indented headers, and none for
    /// `raw`, which prints the message unindented by git's own reckoning.
    expand_tabs: Option<usize>,
    /// `-g`: the reflog entry this record stands for. `Some` puts the `Reflog:` /
    /// `Reflog message:` pair in the built-in headers, replaces `oneline`'s subject
    /// with `<selector>: <message>`, and fills the `%g…` placeholders.
    reflog: Option<&'a ReflogEntry>,
    /// `revs->date_mode_explicit` — set only by a `--date=` on the command line,
    /// never by `log.date`. It is `get_reflog_selector()`'s `force_date`: the
    /// selector prints `HEAD@{<date>}` instead of `HEAD@{<n>}`.
    date_explicit: bool,
    /// `revs->show_log_size` (`--log-size`): `show_log()` prints `log size <n>`
    /// ahead of the pretty-printed message, `<n>` being that message's length in
    /// bytes (log-tree.c:900-903).
    log_size: bool,
    /// The two `pretty_print_context` fields [`Pretty::Email`] reads.
    email: EmailStyle<'a>,
}

/// The `Notes[ (<ref>)]:` blocks for `commit`, or empty.
///
/// git appends these to the message buffer, so the leading newline
/// `format_display_notes()` emits lands differently per format: after a
/// `medium` message (which already ends in a newline) it renders as the blank
/// line above the block, and after a `oneline` subject it just ends that line.
fn notes_block(commit: &gix::Commit<'_>, ctx: &RenderCtx<'_>) -> Result<Vec<u8>> {
    if ctx.notes.is_empty() {
        return Ok(Vec::new());
    }
    // `format_display_notes(&commit->object.oid, &notebuf, get_log_output_encoding(), raw)`
    // (log-tree.c:857-863): each note is re-coded into the log output encoding.
    super::notes::format_display_encoded(ctx.repo, ctx.notes, commit.id().detach(), false, ctx.email.output_encoding)
}

/// `show_signature()` (log-tree.c:580) plus `show_sig_lines()` (log-tree.c:564).
///
/// ```c
/// if (parse_signed_commit(commit, &payload, &signature, the_hash_algo) <= 0)
///         goto out;
/// status = check_signature(&sigc, payload.buf, payload.len, signature.buf, signature.len);
/// if (status && !sigc.output)
///         show_sig_lines(opt, status, "No signature\n");
/// else
///         show_sig_lines(opt, status, sigc.output);
/// ```
///
/// An unsigned commit prints nothing at all — `parse_signed_commit()` answers 0 and
/// the function returns before the checker runs. `show_sig_lines()` copies the report
/// verbatim, adding a newline only where one was already there, so a report without a
/// trailing newline runs into the line that follows; that is reproduced rather than
/// tidied.
///
/// The two colours it would wrap each line in (`DIFF_FRAGINFO` when the check passed,
/// `DIFF_WHITESPACE` when it did not) are empty unless colour is on, which this
/// renderer does not paint — the same standing gap as the patch body.
fn write_signature_block(
    out: &mut Vec<u8>,
    commit: &gix::Commit<'_>,
    ctx: &RenderCtx<'_>,
) -> Result<()> {
    if !ctx.show_signature {
        return Ok(());
    }
    // `parse_signed_commit()` reads the stored buffer through
    // `repo_get_commit_buffer()` (commit.c:1184-1195), not the re-coded copy the
    // message is rendered from.
    let stored = ctx.repo.find_object(commit.id)?;
    let Some((check, min_trust)) = checked_signature(ctx.repo, &stored.data)? else {
        return Ok(());
    };
    // `status` is `check_signature()`'s return value: 0 only for a signature that both
    // verified and cleared `gpg.minTrustLevel`.
    if !check.verified(min_trust) && check.output.is_empty() {
        out.extend_from_slice(b"No signature\n");
    } else {
        out.extend_from_slice(&check.output);
    }
    Ok(())
}

/// Check a raw commit object's signature the way `check_commit_signature()` does,
/// with `gpg_interface_lazy_init()`'s config validation in front of it.
///
/// `Ok(None)` is an unsigned commit: `parse_signed_commit()` answers 0 and neither
/// the checker nor the config check is reached, which is why `git log` in a
/// repository with an invalid `gpg.format` prints `N` for `%G?` and says nothing —
/// right up until it meets a signed commit, where the same command dies. The
/// validation itself is [`super::verify_commit::min_trust_level`], so the wording and
/// the `error:`-then-fatal shape are the ones the verify verbs already emit.
fn checked_signature(
    repo: &gix::Repository,
    raw: &[u8],
) -> Result<Option<(crate::gitsig::SigCheck, crate::gitsig::Trust)>> {
    let Some((sig, payload)) = crate::gitsig::split_signed(raw) else {
        return Ok(None);
    };
    let min_trust = super::verify_commit::min_trust_level(repo)?;
    Ok(Some((crate::gitsig::verify_full(&sig, &payload), min_trust)))
}

/// Render one commit's header in the selected format. Built-in formats end with
/// a newline; user formats, `oneline`, and `reference` do not, because their
/// record ending is supplied by the separator/terminator rule in [`log`].
///
/// Returns where `pretty_print_commit()`'s `msgbuf` begins in `out`: what comes
/// before it — the `commit` line, the signature report, `log size <n>` — is
/// written by `show_log()` itself, which draws a `--graph` row after each of its
/// lines unconditionally (`graph_show_oneline()`, log-tree.c:576, :834, :903).
fn render_entry(
    out: &mut Vec<u8>,
    commit: &gix::Commit<'_>,
    pretty: &Pretty,
    ctx: &RenderCtx<'_>,
) -> Result<usize> {
    let id = if ctx.abbrev_commit {
        ctx.abbrev.borrow_mut().get(commit.id())
    } else {
        commit.id().to_string()
    };

    // Where `pretty_print_commit()`'s `msgbuf` begins: everything before it —
    // the `commit` line, the `Reflog:` header, the signature report — is written
    // by `show_log()` itself (log-tree.c:805-852), and `--log-size` counts only
    // what follows.
    let mut msg_start = out.len();
    match pretty {
        Pretty::Oneline => {
            write_commit_name(out, b"", &id, ctx);
            write_source(out, ctx);
            // `--decorate`: ` (HEAD -> main, tag: v1)` between the hash and subject.
            if ctx.decorate != DecorateStyle::Off {
                expand_decoration(
                    out,
                    commit,
                    ctx,
                    ctx.want_color,
                    &DecorationOpts::default(),
                    ctx.decorate == DecorateStyle::Full,
                );
            }
            out.push(b' ');
            write_signature_block(out, commit, ctx)?;
            msg_start = out.len();
            // `show_log()`: under `-g` the oneline record is the reflog selector and
            // the entry's own message, and it `return`s there — the commit's subject
            // and its notes are never reached, and neither is the record
            // terminator. `show_reflog_message()` prints `"%s: %s"` with the
            // message as the reflog stored it, newline included (reflog-walk.c:
            // 324-326), so the line ends in `\n` even under `-z`.
            if let Some(rl) = ctx.reflog {
                write_reflog_selector(out, rl, ctx, false);
                out.extend_from_slice(b": ");
                out.extend_from_slice(&rl.message);
                out.push(b'\n');
                return Ok(msg_start);
            }
            out.extend_from_slice(&subject(commit_message(&commit.data)));
            out.extend_from_slice(&notes_block(commit, ctx)?);
        }
        Pretty::Reference => {
            // ```c
            // if (!rev->date_mode_explicit && commit_format->default_date_mode_type)
            //         rev->date_mode.type = commit_format->default_date_mode_type;
            // ```
            //
            // (`get_commit_format()`, pretty.c:216-217, over the `reference` row
            // `{ "reference", CMIT_FMT_USERFORMAT, 1, 0, 0, DATE_SHORT,
            // "%C(auto)%h (%s, %ad)" }`, pretty.c:131-132.) The guard is
            // `date_mode_explicit`, which only `--date=` sets (revision.c) — so
            // `log.date` does *not* keep the format from imposing `short`, while
            // `--date=` does. Testing the mode for "still the default" instead read
            // a configured `log.date` as an override and printed an RFC date where
            // stock prints `2005-04-07`.
            let date_mode = match ctx.date_explicit {
                true => ctx.date_mode.clone(),
                false => DateMode::Short,
            };
            // `%ad` of an ident that does not split is empty (pretty.c:798-799).
            let author = commit_ident(&commit.data, "author", HeaderPick::Last);
            // `show_signature()` sits outside `show_log()`'s format switch
            // (log-tree.c:851-854), so `reference` gets the report too.
            write_signature_block(out, commit, ctx)?;
            msg_start = out.len();
            out.extend_from_slice(ctx.abbrev.borrow_mut().get(commit.id()).as_bytes());
            out.extend_from_slice(b" (");
            out.extend_from_slice(&subject(commit_message(&commit.data)));
            out.extend_from_slice(b", ");
            if let Some(author) = author.filter(|a| ident_has_date(a.time)) {
                out.extend_from_slice(show_ident_date(author.time, date_mode, ctx.now).as_bytes());
            }
            out.push(b')');
            user_record_to_output_encoding(out, msg_start, ctx);
        }
        // ```c
        // if (cmit_fmt_is_mail(opt->commit_format)) {
        //         log_write_email_headers(opt, commit, &extra_headers,
        //                                 &ctx.need_8bit_cte, 1);
        //         ctx.rev = opt;
        //         ctx.print_email_subject = 1;
        // } else if (opt->commit_format != CMIT_FMT_USERFORMAT) {
        //         … fputs("commit ", …) …
        // ```
        //
        // (log-tree.c:697-705.) The mail formats take the `From <oid> Mon Sep 17
        // 00:00:00 2001` line *instead of* the `commit <oid>` line, so none of
        // what decorates that one — `--abbrev-commit`, `--decorate`, `--source`,
        // `--parents`, the `Reflog:` header — is reached. The name is
        // `oid_to_hex()`, never the abbreviation.
        Pretty::Email | Pretty::MboxRd => {
            writeln!(out, "From {} Mon Sep 17 00:00:00 2001", commit.id())?;
            write_signature_block(out, commit, ctx)?;
            msg_start = out.len();
            email_body(out, commit, pretty, ctx.email, ctx.mailmap)?;
            // ```c
            // if ((ctx.fmt != CMIT_FMT_USERFORMAT) &&
            //     ctx.notes_message && *ctx.notes_message) {
            //         if (cmit_fmt_is_mail(ctx.fmt))
            //                 next_commentary_block(opt, &msgbuf);
            //         strbuf_addstr(&msgbuf, ctx.notes_message);
            // }
            // ```
            //
            // (log-tree.c:893-898.) The mail formats fence the notes off from the
            // commit message with the `---` line `next_commentary_block()` writes,
            // since everything past it is commentary a patch applier drops.
            let notes = notes_block(commit, ctx)?;
            if !notes.is_empty() {
                // `next_commentary_block()`: `x = opt->shown_dashes ? "\n" : "---\n"`.
                out.extend_from_slice(if ctx.notes_fence_shown { b"\n" } else { b"---\n" });
                out.extend_from_slice(&notes);
            }
        }
        Pretty::User(fmt) => {
            write_signature_block(out, commit, ctx)?;
            msg_start = out.len();
            expand_format(out, commit, fmt, ctx)?;
            user_record_to_output_encoding(out, msg_start, ctx);
        }
        Pretty::Raw => {
            // `show_log()` prints one `commit <name>` line for every non-mail,
            // non-user format (log-tree.c:810-834), so `raw` gets exactly what
            // `medium` gets: the `--abbrev-commit` name, `--parents`/`--children`
            // ids, `--source`, and the `--decorate` suffix.
            write_commit_name(out, b"commit ", &id, ctx);
            write_source(out, ctx);
            if ctx.decorate != DecorateStyle::Off {
                expand_decoration(
                    out,
                    commit,
                    ctx,
                    ctx.want_color,
                    &DecorationOpts::default(),
                    ctx.decorate == DecorateStyle::Full,
                );
            }
            out.push(b'\n');
            write_reflog_header(out, ctx);
            write_signature_block(out, commit, ctx)?;
            msg_start = out.len();
            // ```c
            // if (pp->fmt == CMIT_FMT_RAW) {
            //         strbuf_add(sb, line, linelen);
            //         continue;
            // }
            // ```
            //
            // (`pp_header()`, pretty.c:2073-2076.) `raw` copies **every** header line
            // of the re-coded commit through as `get_one_line()` hands it out —
            // `tree`, `parent`, `author` and `committer` as stored, a malformed one
            // included, `encoding`, `gpgsig`, `mergetag` — and a buffer a wide
            // encoding cut short at its first NUL gives up its stub, newline or not.
            let (header, rest) = pp_header_lines(&commit.data);
            for line in header {
                out.extend_from_slice(line);
            }
            out.push(b'\n');
            // `raw` prints the message as stored: its table entry has no tab width.
            indent_message(out, msg_start, rest, false, ctx.expand_tabs.unwrap_or(0));
            out.extend_from_slice(&notes_block(commit, ctx)?);
        }
        Pretty::Medium | Pretty::Short | Pretty::Full | Pretty::Fuller => {
            write_commit_name(out, b"commit ", &id, ctx);
            write_source(out, ctx);
            // `--decorate`: ` (HEAD -> main, tag: v1)` after the commit id.
            if ctx.decorate != DecorateStyle::Off {
                expand_decoration(
                    out,
                    commit,
                    ctx,
                    ctx.want_color,
                    &DecorationOpts::default(),
                    ctx.decorate == DecorateStyle::Full,
                );
            }
            out.push(b'\n');
            write_reflog_header(out, ctx);
            write_signature_block(out, commit, ctx)?;
            msg_start = out.len();

            // A merge commit lists its abbreviated parents right after `commit`.
            // The list is the *effective* one: history simplification rewrites
            // parents before anything is printed, so a merge whose sides
            // collapsed onto one line is no longer shown as a merge.
            // `pp_header()` calls `add_merge_info()` at the first header line that
            // is not a `parent` line (pretty.c:2084-2090), so a re-coded buffer
            // that ends before such a line — a UTF-16LE `t`, the bare `00 00 FE FF`
            // of a UTF-32 one — has no `Merge:` line.
            let header_seen = pp_header_lines(&commit.data).0.iter().any(|l| !l.starts_with(b"parent "));
            if ctx.parents.len() > 1 && header_seen {
                out.extend_from_slice(b"Merge:");
                for pid in ctx.parents {
                    out.push(b' ');
                    out.extend_from_slice(ctx.abbrev.borrow_mut().get(pid.attach(ctx.repo)).as_bytes());
                }
                out.push(b'\n');
            }

            write_pp_idents(out, &commit.data, pretty, ctx.mailmap, &ctx.date_mode, ctx.now)?;
            out.push(b'\n');

            // `short` stops at the first blank line; its table entry has no tab
            // width, unlike `medium`, `full` and `fuller` (pretty.c:124-129).
            let short = matches!(pretty, Pretty::Short);
            let tabs = ctx.expand_tabs.unwrap_or(if short { 0 } else { 8 });
            indent_message(out, msg_start, commit_message(&commit.data), short, tabs);
            out.extend_from_slice(&notes_block(commit, ctx)?);
        }
    }
    if ctx.log_size {
        let size = format!("log size {}\n", out.len() - msg_start).into_bytes();
        let size_len = size.len();
        out.splice(msg_start..msg_start, size);
        msg_start += size_len;
    }
    Ok(msg_start)
}

/// `repo_format_commit_message()` converts the record it expanded, `msgbuf`, out
/// of UTF-8 before `show_log()` sees it (pretty.c:2026-2046), so `--log-size`
/// counts the converted bytes and `--graph` lays out the converted lines
/// (log-tree.c:901-915); the signature block in front of it is not part of it.
fn user_record_to_output_encoding(out: &mut Vec<u8>, msg_start: usize, ctx: &RenderCtx<'_>) {
    let mut record = out.split_off(msg_start);
    user_format_to_output_encoding(&mut record, ctx.email.output_encoding);
    out.extend_from_slice(&record);
}

/// `next_commentary_block()`'s side effect, `opt->shown_dashes`: the mail formats
/// print a `---` line above their notes block, and having shown it there is what
/// suppresses the second one a `--stat`-plus-`-p` pair would otherwise put between
/// the message and the diff.
///
/// ```c
/// if (!opt->shown_dashes &&
///     (pch & opt->diffopt.output_format) == pch)
///         fprintf(opt->diffopt.file, "---");
/// putc('\n', opt->diffopt.file);
/// ```
///
/// (log-tree.c:965-968.)
pub(crate) fn mail_notes_shown_dashes(
    repo: &gix::Repository,
    notes: &[super::notes::Tree],
    pretty: &Pretty,
    id: ObjectId,
) -> Result<bool> {
    if notes.is_empty() || !matches!(pretty, Pretty::Email | Pretty::MboxRd) {
        return Ok(false);
    }
    Ok(!super::notes::format_display(repo, notes, id, false)?.is_empty())
}

/// `--source`: git's `show_log` prints `\t<source>` right after the commit hash
/// (and any `--parents` ids) on the built-in header formats. A no-op when `--source`
/// is off. User and `reference` formats never call this, matching git.
fn write_source(out: &mut Vec<u8>, ctx: &RenderCtx<'_>) {
    if let Some(src) = ctx.source {
        out.push(b'\t');
        out.extend_from_slice(src);
    }
}

/// `get_reflog_selector()`: `<ref>@{<n>}` — or `<ref>@{<date>}` when `--date=` was
/// given explicitly. `shorten` picks `%gd`'s canonical short ref; the `Reflog:`
/// header line and `%gD` print the ref as the walk was asked for it.
fn write_reflog_selector(
    out: &mut Vec<u8>,
    entry: &ReflogEntry,
    ctx: &RenderCtx<'_>,
    shorten: bool,
) {
    let sel = entry.selector(ctx.repo, shorten, ctx.date_mode.clone(), ctx.date_explicit, ctx.now);
    out.extend_from_slice(sel.as_bytes());
}

/// `show_reflog_message()` for a header format: the `Reflog:` / `Reflog message:`
/// pair `show_log()` prints between the `commit <id>` line and whatever
/// `pretty_print_commit()` writes next (`Merge:` for the built-in headers, `tree`
/// for `raw`). A no-op outside a `-g` walk.
fn write_reflog_header(out: &mut Vec<u8>, ctx: &RenderCtx<'_>) {
    let Some(rl) = ctx.reflog else { return };
    out.extend_from_slice(b"Reflog: ");
    write_reflog_selector(out, rl, ctx, false);
    out.extend_from_slice(b" (");
    out.extend_from_slice(&rl.who_name);
    out.extend_from_slice(b" <");
    out.extend_from_slice(&rl.who_email);
    out.extend_from_slice(b">)\nReflog message: ");
    out.extend_from_slice(&rl.message);
    out.push(b'\n');
}

/// `format_person_part()`'s `N`: the mailmap's name for an identity, or the one the
/// commit recorded when nothing maps it.
fn mapped_name<'a>(sig: &'a gix::actor::SignatureRef<'a>, mailmap: Option<&'a Mailmap>) -> &'a [u8] {
    mapped_ident(sig.name, sig.email, mailmap).0
}

/// `format_person_part()`'s `E`: the same for the address.
fn mapped_email<'a>(
    sig: &'a gix::actor::SignatureRef<'a>,
    mailmap: Option<&'a Mailmap>,
) -> &'a [u8] {
    mapped_ident(sig.name, sig.email, mailmap).1
}

/// `(name, email)` after `map_user()` (mailmap.c:300-336) when a mailmap is in
/// effect, as recorded otherwise.
pub(crate) fn mapped_ident<'a>(
    name: &'a [u8],
    email: &'a [u8],
    mailmap: Option<&'a Mailmap>,
) -> (&'a [u8], &'a [u8]) {
    let (mut name, mut email) = (name, email);
    if let Some(map) = mailmap {
        map.map_user(&mut email, &mut name);
    }
    (name, email)
}

/// `pp_user_info()` (pretty.c:539-540): the `Author:`/`Commit:` header line, run
/// through `map_user()` when the pretty context carries a mailmap.
pub(crate) fn write_person(
    out: &mut Vec<u8>,
    label: &[u8],
    sig: &gix::actor::SignatureRef<'_>,
    mailmap: Option<&Mailmap>,
) {
    let (name, email) = mapped_ident(sig.name, sig.email, mailmap);
    out.extend_from_slice(label);
    out.extend_from_slice(name);
    out.extend_from_slice(b" <");
    out.extend_from_slice(email);
    out.extend_from_slice(b">\n");
}

/// The shared port of `mailmap.c`.
pub(crate) use crate::mailmap::Mailmap;


/// The ident lines `pp_header()` writes for `medium`, `short`, `full` and
/// `fuller` (pretty.c:2053-2107): `pp_user_info()` per `author` line, and per
/// `committer` line under `full`/`fuller`, in the order the lines are stored.
/// `pp_user_info()` returns without a word when `split_ident_line()` fails
/// (pretty.c:531-532), so a malformed or missing ident drops its own lines,
/// date included, and nothing else.
fn write_pp_idents(
    out: &mut Vec<u8>,
    data: &[u8],
    pretty: &Pretty,
    mailmap: Option<&Mailmap>,
    date_mode: &DateMode,
    now: i64,
) -> Result<()> {
    let both = matches!(pretty, Pretty::Full | Pretty::Fuller);
    for line in header_lines(data) {
        let (who, label, date_label) = if let Some(value) = header_value(line, "author") {
            (value, "Author", "AuthorDate")
        } else if let Some(value) = header_value(line, "committer").filter(|_| both) {
            (value, "Commit", "CommitDate")
        } else {
            continue;
        };
        let Some(who) = split_ident(who) else { continue };
        match pretty {
            Pretty::Fuller => {
                write_person(out, format!("{label}:     ").as_bytes(), &who, mailmap);
                writeln!(out, "{date_label}: {}", show_ident_date(who.time, date_mode.clone(), now))?;
            }
            Pretty::Full => write_person(out, format!("{label}: ").as_bytes(), &who, mailmap),
            _ => {
                write_person(out, b"Author: ", &who, mailmap);
                if matches!(pretty, Pretty::Medium) {
                    writeln!(out, "Date:   {}", show_ident_date(who.time, date_mode.clone(), now))?;
                }
            }
        }
    }
    Ok(())
}

/// The message half of `pretty_print_commit()` for the indented formats
/// (pretty.c:2351-2367): `skip_blank_lines()`, then `pp_remainder()` with a
/// four-space indent, then `strbuf_rtrim()` of the whole buffer and one `'\n'`.
///
/// `pp_remainder()` (pretty.c:2254-2296) has no notion of a subject: a subject
/// paragraph of several lines keeps them, one per line. Each line goes through
/// `is_blank_line()`, which leaves `linelen` right-trimmed, so trailing
/// whitespace never reaches the output; `short` stops at the first blank line
/// after the first one it printed. The final `strbuf_rtrim()` runs over `sb`,
/// which begins with the `pp_header()` lines at `sb_start`, so an empty message
/// also loses the blank line that separates it from the header.
///
/// `tab_width` is `pp->expand_tabs_in_log`; 0 copies tabs through (`raw`).
pub(super) fn indent_message(
    out: &mut Vec<u8>,
    sb_start: usize,
    msg: &[u8],
    short: bool,
    tab_width: usize,
) {
    let mut msg = super::format_patch::skip_blank_lines(msg);
    let mut first = true;
    while !msg.is_empty() {
        let linelen = msg.iter().position(|&b| b == b'\n').map_or(msg.len(), |p| p + 1);
        let line = trim_end_ws(&msg[..linelen]);
        msg = &msg[linelen..];
        if line.is_empty() {
            if first {
                continue;
            }
            if short {
                break;
            }
        }
        first = false;
        // `pp_handle_indent()` (pretty.c:2228-2242).
        out.extend_from_slice(b"    ");
        if tab_width == 0 {
            out.extend_from_slice(line);
        } else {
            super::format_patch::add_tabexpand(out, line, tab_width);
        }
        out.push(b'\n');
    }
    // `strbuf_rtrim(sb)` and the EOLN for the non-oneline case (pretty.c:2363-2367).
    let mut end = out.len();
    while end > sb_start && matches!(out[end - 1], b' ' | b'\t' | b'\n' | b'\r') {
        end -= 1;
    }
    out.truncate(end);
    out.push(b'\n');
}

// ---------------------------------------------------------------------------
// Per-commit diff
// ---------------------------------------------------------------------------

/// One changed path, with the line counts `--stat` needs.
#[derive(Clone)]
struct FileChange {
    path: Vec<u8>,
    status: u8,
    added: usize,
    deleted: usize,
    is_binary: bool,
    old_size: usize,
    new_size: usize,
    /// The path the content came from, for a rename; `None` for everything else.
    source: Option<Vec<u8>>,
    /// `similarity_index()` in percent, meaningless without `source`.
    score: u32,
    /// `(mode, object id)` of each side, kept for the rename pass; `None` where the
    /// path does not exist. Not part of the cached record — by the time a change list
    /// is cached the renames are already resolved.
    old_side: Option<(u32, ObjectId)>,
    new_side: Option<(u32, ObjectId)>,
    /// Whether `diffcore_rename()` settled each side's `is_binary` from its content, so that
    /// `core.bigFileThreshold` is not asked about it ([`super::diffcore_rename::FileSpec::judged`]).
    judged: (bool, bool),
}

/// Diff `commit`'s tree against `parent`'s (or the empty tree for a root commit),
/// dropping the directory entries gix reports alongside the files it recurses into.
/// Blob contents are only read when `with_counts` is set, which is the only case
/// that needs them.
/// Fill the ledger's log caches for the newest `limit` commits reachable from
/// `HEAD`, and report how many commits were covered.
///
/// This is what the daemon calls after a watched repo's refs move. Everything it
/// computes is a pure function of immutable objects — an abbreviation is fixed
/// once the object exists, and a tree pair's change list and line tallies never
/// expire — so the work is valid forever and can be done before anyone asks for
/// it. That is the part git has no way to do: it has no process alive between
/// commands, so the first `log --stat` after a pull always pays full price.
///
/// Bounded by `limit` because only the recent end of a history is ever read
/// interactively, and each pass is a fresh walk from the new tip. Failures are
/// silent by design: a warmed cache is an optimization, and the verb that missed
/// it simply computes the value itself.
pub fn warm_caches(repo: &gix::Repository, limit: usize) -> usize {
    let Ok(head) = repo.head_commit() else { return 0 };
    let mut abbrev = AbbrevCache::new(repo);
    let mut warmed = 0usize;
    let Ok(walk) = repo.rev_walk([head.id]).all() else { return 0 };
    for info in walk.take(limit).flatten() {
        let Ok(commit) = repo.find_commit(info.id) else { continue };
        abbrev.get(commit.id());
        let parents: Vec<ObjectId> = commit.parent_ids().map(|p| p.detach()).collect();
        for parent in &parents {
            abbrev.get(parent.attach(repo));
        }
        // git shows no diff for a merge, so nothing would ever read its tallies.
        if parents.len() < 2 {
            // Stores into the tree-diff cache as a side effect (see
            // `collect_changes`), with the counts every `--stat`-style format
            // needs — the expensive half, one blob read per changed file.
            let _ = collect_changes(repo, &commit, parents.first().copied(), true, &super::diff::PatchOpts::default(), None, None, None);
        }
        warmed += 1;
    }
    abbrev.flush();
    warmed
}

/// Record what a commit's rename pass reported into the command-wide slot
/// `diff_result_code()` will read.
///
/// `cmd_log_walk_no_free()` does not report what the *last* commit's rename pass
/// left in `rev->diffopt`; it accumulates across the walk into two locals and
/// writes them back once the walk is over (builtin/log.c:402-403, 435-441):
///
/// ```c
/// int saved_nrl = 0, saved_dcctc = 0;
/// ...
///     if (saved_nrl < rev->diffopt.needed_rename_limit)
///             saved_nrl = rev->diffopt.needed_rename_limit;
///     if (rev->diffopt.degraded_cc_to_c)
///             saved_dcctc = 1;
/// }
/// rev->diffopt.degraded_cc_to_c = saved_dcctc;
/// rev->diffopt.needed_rename_limit = saved_nrl;
/// ```
///
/// So the reported limit is the **maximum** any commit in the walk needed, and
/// `degraded_cc_to_c` is a sticky OR. That aggregation is also what makes the
/// per-commit bookkeeping unobservable: `too_many_rename_candidates()` zeroes
/// `needed_rename_limit` on entry (diffcore-rename.c:1092) and is only reached when
/// the pass still has both sources and destinations, so a commit that skipped the
/// check leaves the previous commit's value in the field — but that value is
/// already in `saved_nrl`, so re-reading it cannot raise the maximum. A commit that
/// reached the check and came in under the limit contributes 0, which cannot raise
/// it either. Both cases are therefore indistinguishable *and* correct, which is
/// why no "the check ran" flag on `Warnings` is needed to reproduce git here.
fn record_rename_warnings(
    slot: &mut super::diffcore_rename::Warnings,
    reported: super::diffcore_rename::Warnings,
) {
    slot.needed_rename_limit = slot.needed_rename_limit.max(reported.needed_rename_limit);
    slot.degraded_cc_to_c |= reported.degraded_cc_to_c;
}

/// `diff_queued_diff_prefetch()` (diff.c:6963-6980), the batch `diffcore_std()`
/// makes on behalf of a partial clone before any format reads a blob:
///
/// ```c
/// for (i = 0; i < q->nr; i++) {
///         add_if_missing(repo, &to_fetch, q->queue[i]->one);
///         add_if_missing(repo, &to_fetch, q->queue[i]->two);
/// }
/// /* NEEDSWORK: Consider deduplicating the OIDs sent. */
/// promisor_remote_get_direct(repo, to_fetch.oid, to_fetch.nr);
/// ```
///
/// `add_if_missing()` (diff.c:6952-6961) skips a side with no valid id — the
/// absent half of a creation or a deletion — and skips a gitlink, whose id names
/// a commit in another repository that this one was never going to hold. The
/// survey itself must not fetch: `OBJECT_INFO_FOR_PREFETCH` is
/// `OBJECT_INFO_SKIP_FETCH_OBJECT | OBJECT_INFO_QUICK` (odb.h:339), because one
/// round trip per object is exactly what the batch exists to avoid. The order is
/// the queue's, pre-image before post-image, and git does not deduplicate — the
/// `NEEDSWORK` above is still there — so neither does this.
///
/// `promisor_remote_get_direct()` reads no `fetch_if_missing` flag of its own: a
/// caller that named these objects gets a request even where an incidental read
/// would not, which is why `fetch_objects()` gets as far as printing
/// `warning: lazy fetching disabled; some objects may not be available` under
/// `git --no-lazy-fetch` before refusing. What the request did not produce ends
/// the command:
///
/// ```c
/// for (i = 0; i < remaining_nr; i++) {
///         if (is_promisor_object(repo, &remaining_oids[i]))
///                 die(_("could not fetch %s from promisor remote"),
///                     oid_to_hex(&remaining_oids[i]));
/// }
/// ```
///
/// (promisor-remote.c:320-324.) The first *promised* id in queue order is the one
/// named; an object that was merely absent and never promised is left to the
/// reader that wanted it, which reports it itself. `remove_fetched_oids()`
/// (:279-303) preserves the order while it drops what did arrive, so the id git
/// names is the first of the batch that is still missing.
///
/// The same shape as [`super::pack_objects`]'s `prefetch_to_pack()`, which is the
/// other explicit `promisor_remote_get_direct()` caller in the port.
pub(super) fn prefetch_diff_pairs(
    repo: &gix::Repository,
    id: ObjectId,
    parent: Option<ObjectId>,
    // `-- <pathspec>`: git limits the *tree diff*, so the queue this walks is
    // already narrowed to the paths the command asked about.
    limit: Option<&mut PathspecMatcher>,
) -> Result<()> {
    let commit = repo.find_object(id)?.try_into_commit()?;
    // The raw pair list, before any diffcore pass — `diffcore_std()` prefetches
    // first and only then breaks, renames and pickaxes. No blob counts: reading
    // them is the very thing the missing objects would fail at.
    let files = collect_changes(
        repo,
        &commit,
        parent,
        false,
        &super::diff::PatchOpts::default(),
        None,
        limit,
        None,
    )?;
    let restore = gix::odb::store::fetch_if_missing();
    gix::odb::store::set_fetch_if_missing(false);
    let mut to_fetch: Vec<ObjectId> = Vec::new();
    for f in &files {
        for side in [f.old_side, f.new_side] {
            let Some((mode, oid)) = side else { continue };
            if mode & 0o170000 == 0o160000 {
                continue;
            }
            if !repo.has_object(oid) {
                to_fetch.push(oid);
            }
        }
    }
    if to_fetch.is_empty() {
        gix::odb::store::set_fetch_if_missing(restore);
        return Ok(());
    }
    gix::odb::store::set_fetch_if_missing(true);
    repo.objects.store_ref().fetch_from_promisor(&to_fetch);
    gix::odb::store::set_fetch_if_missing(false);
    for oid in &to_fetch {
        if repo.has_object(oid) {
            continue;
        }
        if super::rev_list::promisor_objects(repo).contains(oid) {
            gix::odb::store::set_fetch_if_missing(restore);
            // The `git fetch` child said why on its own stderr before the parent died.
            if let Some(gix::promisor::Error::Connect(err)) = gix::promisor::take_last_fetch_error() {
                crate::transport_err::file_url_fatal(&err);
            }
            crate::git_fatal!("could not fetch {oid} from promisor remote");
        }
    }
    gix::odb::store::set_fetch_if_missing(restore);
    Ok(())
}

/// The tree `diff_tree_oid()` is handed for `id`: a commit's tree, which
/// `log_tree_diff()` passes as `get_commit_tree_oid()` (log-tree.c:1171-1172, :1251), or
/// `id` itself when it is a tree. `fill_tree_descriptor()` reads it peeled to a
/// tree and dies naming it when it is not one (tree-walk.c:85-99).
pub(crate) fn diff_tree_side(repo: &gix::Repository, id: ObjectId) -> Result<gix::Tree<'_>> {
    let object = repo.find_object(id)?;
    let tree_id = match object.kind {
        gix::object::Kind::Commit => object.into_commit().tree_id()?.detach(),
        _ => id,
    };
    repo.find_object(tree_id)
        .ok()
        .and_then(|object| object.peel_to_tree().ok())
        .ok_or_else(|| crate::fatal::die(format!("unable to read tree ({tree_id})")))
}

fn collect_changes(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    parent: Option<ObjectId>,
    with_counts: bool,
    // `-w`/`-b`/`--ignore-space-at-eol`: the tallies are computed the way the patch
    // would compute them, and the cache is bypassed so a whitespace-insensitive run
    // never stores its counts under the plain key.
    xdl: &super::diff::PatchOpts,
    // `diffcore_rename()`: `None` for `--follow`, which runs its own rename search
    // over the raw change list; otherwise the settings the command was given.
    detect: Option<&super::diff::PatchOpts>,
    // `-- <pathspec>`: git limits the *tree diff* to it, so `diffcore_rename()` only
    // ever sees the entries that matched. Filtering afterwards instead lets a rename
    // pair a matched deletion with an unmatched addition and then drop the pair for
    // its destination, which is how `log --name-status -- a.txt` lost the `D a.txt`
    // of the commit that renamed the file away.
    limit: Option<&mut PathspecMatcher>,
    // `opt->diffopt.needed_rename_limit` / `degraded_cc_to_c`: fields of the one
    // `diff_options` the command owns, so each commit's rename pass overwrites the
    // last and `diff_result_code()` reports what the final one left behind.
    warn: Option<&mut super::diffcore_rename::Warnings>,
) -> Result<Vec<FileChange>> {
    let mut warn = warn;
    let new_tree = diff_tree_side(repo, commit.id)?;
    let old_tree = match parent {
        // A commit id in every caller but one: `--diff-merges=remerge` hands the
        // re-merged *tree* here, which is what `diff_tree_oid()` is given in
        // `do_remerge_diff()` (log-tree.c:1076). Peeling accepts both and is the same
        // step for a commit.
        Some(pid) => Some(diff_tree_side(repo, pid)?),
        None => None,
    };
    // `-R` swaps every pair as the queue is built (`diff_change()`,
    // `diff_addremove()`), which is the queue of the swapped trees.
    let (old_tree, new_tree) = match detect.is_some_and(|o| o.reverse) {
        false => (old_tree, Some(new_tree)),
        true => (Some(new_tree), old_tree),
    };

    // A tree-to-tree diff is a pure function of two immutable trees, so the file
    // list — and the per-file line tallies, which cost a blob read each — are
    // memoised exactly as blame is. `--stat` over a range re-diffs the same
    // parent/child pairs on every invocation; git does too, but this sidesteps
    // the work instead of racing it.
    let old_key = old_tree.as_ref().map(|t| t.id.to_string()).unwrap_or_default();
    let new_key = new_tree.as_ref().map(|t| t.id.to_string()).unwrap_or_default();
    // The cached list is the raw one the tree walk produced; rename detection runs on
    // the way out, so `--follow` (which does its own rename search on the raw list) and
    // the reporting formats can share one cache entry.
    let cacheable = xdl.plain_counts();
    if let Some(text) = cacheable
        .then(|| crate::rcache::treediff_load(&old_key, &new_key, with_counts))
        .flatten()
    {
        if let Some(mut files) = decode_changes(text) {
            let mut limit = limit;
            drop_ignored_submodules(repo, detect.unwrap_or(xdl), &mut files)?;
            if let Some(m) = limit.as_deref_mut() {
                files.retain(|f| m.matches(&f.path));
            }
            if let Some(opts) = detect {
                let w = detect_renames(
                    repo,
                    &mut files,
                    with_counts,
                    opts,
                    old_tree.as_ref(),
                    limit.as_deref_mut(),
                )?;
                if let Some(slot) = warn.as_deref_mut() {
                    record_rename_warnings(slot, w);
                }
            }
            order_changes(detect, &mut files);
            return Ok(files);
        }
    }

    let mut changes = repo.diff_tree_to_tree(
        old_tree.as_ref(),
        new_tree.as_ref(),
        gix::diff::Options::default(),
    )?;
    changes.sort_by(|a, b| change_path(a).cmp(change_path(b)));

    // The tallies are `diff_flush()`'s diffstat, read after `show_log()` (log-tree.c:939-967),
    // unless `diffcore_rename()` reads the blob first, which it does only with a source and a
    // destination to pair, or with copies or `-B` making every modification a source
    // (diffcore-rename.c:1416-1462).
    let renames_read = detect.is_some_and(|o| {
        let paired = changes.iter().any(|c| matches!(c, ChangeDetached::Addition { .. }))
            && changes.iter().any(|c| matches!(c, ChangeDetached::Deletion { .. }));
        o.renames != Some(0) && (paired || o.find_copies_harder || o.break_opt != -1)
            || o.renames == Some(super::diffcore_rename::DETECT_COPY)
    });
    let mut out = Vec::with_capacity(changes.len());
    let mut null_read = false;
    for change in &changes {
        let f = prepare_change(repo, change, with_counts, xdl, &mut null_read).map_err(|e| match with_counts && !renames_read {
            true => super::diff::died_in_flush(e, Vec::new()),
            false => e,
        })?;
        if let Some(f) = f {
            out.push(f);
        }
    }
    // Off-thread: the answer is already in `out`, so the row is bookkeeping and
    // the caller must not wait for a transaction to reach the disk. A list with a side read that
    // came back with no content is not kept: git reads that side, and prints its errors, each run.
    if cacheable && !null_read {
        crate::rcache::cache_write(crate::rcache::CacheWrite::TreeDiff {
            old_tree: old_key,
            new_tree: new_key,
            counts: with_counts,
            files: encode_changes(&out),
        });
    }
    let mut limit = limit;
    drop_ignored_submodules(repo, detect.unwrap_or(xdl), &mut out)?;
    if let Some(m) = limit.as_deref_mut() {
        out.retain(|f| m.matches(&f.path));
    }
    if let Some(opts) = detect {
        let w = detect_renames(
            repo,
            &mut out,
            with_counts,
            opts,
            old_tree.as_ref(),
            limit.as_deref_mut(),
        )?;
        if let Some(slot) = warn.as_deref_mut() {
            record_rename_warnings(slot, w);
        }
    }
    order_changes(detect, &mut out);
    Ok(out)
}

/// Leave out the pairs `diff_queue_addremove()` and `diff_queue_change()` refuse: a gitlink on
/// every side, of a submodule to be ignored (diff.c:7590, 7643-7645).
fn drop_ignored_submodules(repo: &gix::Repository, opts: &super::diff::PatchOpts, files: &mut Vec<FileChange>) -> Result<()> {
    let mut failed = None;
    files.retain(|f| {
        let mut sides = [f.old_side, f.new_side].into_iter().flatten().map(|(mode, _)| mode);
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

/// The names of the pairs a check looks at.
fn listed_names(files: &[FileChange]) -> HashSet<Vec<u8>> {
    files.iter().map(|f| f.path.clone()).collect()
}

/// `diffcore_order()` over a history command's change list, when `-O<file>` or
/// `diff.orderFile` put patterns in the options. See
/// [`super::diff_files::order_queue`].
fn order_changes(opts: Option<&super::diff::PatchOpts>, files: &mut [FileChange]) {
    if let Some(order) = opts.and_then(|o| o.order.as_ref()) {
        super::diff_files::order_queue(order, files, |f| f.path.as_slice());
    }
}

/// `builtin_diffstat()`'s binary test (diff.c:4213-4223) is
/// `diff_filespec_is_binary()` on each side, and that asks the side's diff
/// driver first (diff.c:3712-3734): `-diff` makes a path binary whatever its
/// bytes, and `diff` or a driver's `binary` setting can make it text. The change
/// list — cached, as a pure function of two trees — only sniffed the bytes, so
/// every path an attribute speaks for, or whose size `core.bigFileThreshold` calls
/// binary, is recounted here. A threshold that does not parse is a
/// [`super::diff::DiedInFlush`]. A rename asks the old side under its old name.
fn apply_diff_drivers(
    repo: &gix::Repository,
    drivers: &mut super::cat_file::Textconv<'_>,
    files: &mut [FileChange],
    xdl: &super::diff::PatchOpts,
) -> Result<()> {
    let side_content = |side: Option<(u32, ObjectId)>| -> Result<Vec<u8>> {
        match side {
            Some((mode, id)) => content_of(repo, id, mode & 0o170000 == 0o160000),
            None => Ok(Vec::new()),
        }
    };
    for f in files {
        let old_path = f.source.as_deref().unwrap_or(&f.path);
        let old_driver = drivers.binary_attr(old_path.as_bstr())?;
        let new_driver = drivers.binary_attr(f.path.as_bstr())?;
        let sized = |side: Option<(u32, ObjectId)>, size: usize, judged: bool| -> Result<bool> {
            // A side that is not there, and a gitlink, have nothing to measure (diff.c:3703, :4502).
            Ok(match side.filter(|(mode, _)| !judged && mode & 0o170000 != 0o160000) {
                Some(_) => size as u64 > drivers.big_file_threshold().map_err(|e| super::diff::died_in_flush(e, Vec::new()))?,
                None => false,
            })
        };
        let large = old_driver.is_none() && sized(f.old_side, f.old_size, f.judged.0)?
            || old_driver != Some(true) && new_driver.is_none() && sized(f.new_side, f.new_size, f.judged.1)?;
        if large {
            (f.is_binary, f.added, f.deleted) = (true, 0, 0);
            continue;
        }
        if old_driver.is_none() && new_driver.is_none() {
            continue;
        }
        let old_content = side_content(f.old_side)?;
        let new_content = side_content(f.new_side)?;
        f.is_binary = filespec_is_binary(old_driver, &old_content)
            || filespec_is_binary(new_driver, &new_content);
        let may_differ = f.old_side.map(|(_, id)| id) != f.new_side.map(|(_, id)| id);
        (f.added, f.deleted) = if f.is_binary || !may_differ {
            (0, 0)
        } else {
            xdl.changed_lines(&old_content, &new_content)?
        };
    }
    Ok(())
}

/// `diffcore_rename()`: pair each deletion with an addition carrying the same (or
/// similar enough) content, so a moved file is one `R` entry instead of a `D` and an
/// `A`. `git log` is a porcelain, so detection is on unless `diff.renames` says
/// otherwise, at git's default 50% similarity.
///
/// This is the same port `git diff` runs, so the pairing and the similarity indices
/// agree across the commands.
fn detect_renames(
    repo: &gix::Repository,
    files: &mut Vec<FileChange>,
    with_counts: bool,
    opts: &super::diff::PatchOpts,
    // The pre-image tree, needed only by `--find-copies-harder`, which takes copy
    // sources from files this commit did not touch.
    old_tree: Option<&gix::Tree<'_>>,
    // The command's pathspec, so an unmodified copy source is admitted only where
    // git's pathspec-limited tree walk would have emitted it.
    limit: Option<&mut PathspecMatcher>,
) -> Result<super::diffcore_rename::Warnings> {
    let cfg = repo.config_snapshot();
    let mut detect = opts.renames.unwrap_or_else(|| super::diffcore_rename::config_rename(
        cfg.string("diff.renames").as_deref().map(|v| v.as_bstr()),
    ));
    // `diff_setup_done()` (diff.c:5288): `--find-copies-harder` on its own turns copy
    // detection on. `-C -C` arrives here with `renames` already at `DETECT_COPY`
    // through its first `-C`, but a lone `--find-copies-harder` sets only the flag,
    // and without this `git log --find-copies-harder --raw` would run a plain rename
    // pass and report the copy as an addition.
    if opts.find_copies_harder {
        detect = super::diffcore_rename::DETECT_COPY;
    }
    // `-B` runs on its own: `diffcore_std()` breaks rewrites whether or not a rename
    // pass follows, so the early exit only applies when neither is asked for.
    let wants_break = opts.break_opt != -1;
    if (detect == 0 && !wants_break)
        || (!wants_break && !files.iter().any(|f| f.status == b'A' || f.status == b'D'))
    {
        return Ok(super::diffcore_rename::Warnings::default());
    }
    let xdl = opts;
    let opts = super::diffcore_rename::Options {
        detect_rename: detect,
        rename_score: opts.rename_score,
        find_copies_harder: opts.find_copies_harder,
        break_opt: opts.break_opt,
        rename_empty: opts.rename_empty,
        rename_limit: match opts.rename_limit {
            n if n >= 0 => n,
            _ => cfg.integer("diff.renameLimit").unwrap_or(super::diffcore_rename::DEFAULT_RENAME_LIMIT),
        },
        hash_kind: repo.object_hash(),
        ..Default::default()
    };

    // The queue needs object ids, which the change list does not keep; they are read
    // back from the two trees by path, which is what the ids were taken from.
    let mut q = super::diffcore_rename::Queue::default();
    for f in files.iter() {
        let (old_mode, old_id) = f.old_side.unwrap_or((0, ObjectId::null(repo.object_hash())));
        let (new_mode, new_id) = f.new_side.unwrap_or((0, ObjectId::null(repo.object_hash())));
        let one = q.add_spec(super::diffcore_rename::FileSpec::new(
            f.path.clone().into(),
            old_mode,
            old_id,
            old_mode != 0,
        ));
        let two = q.add_spec(super::diffcore_rename::FileSpec::new(
            f.path.clone().into(),
            new_mode,
            new_id,
            new_mode != 0,
        ));
        let idx = q.add_pair(one, two);
        q.pairs[idx].status = f.status;
    }

    // `--find-copies-harder` asks for copies whose source this commit did not touch.
    // git supplies those in the tree walk itself: `tree-diff.c:517-532` skips
    // emitting a path whose entry is identical on both sides only
    // `if (!opt->flags.find_copies_harder)`, so with the flag set every unchanged
    // path is queued as an unmodified pair and `diffcore_rename()` can take it as a
    // rename source. Reproduce that by appending one unmodified pair per pre-image
    // blob the change list does not already cover; `diffcore_rename()`'s write-back
    // drops every unmodified pair that did not become a copy source, so they cannot
    // reach the output on their own — the rebuild loop below finds no `files` entry
    // for them and skips them.
    if opts.find_copies_harder && detect == super::diffcore_rename::DETECT_COPY {
        let mut limit = limit;
        if let Some(tree) = old_tree {
            let seen: std::collections::BTreeSet<Vec<u8>> = files
                .iter()
                .filter(|f| f.old_side.is_some())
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
                if let Some(m) = limit.as_deref_mut() {
                    if !m.matches(&path) {
                        continue;
                    }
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
    // `too_many_rename_candidates()` records the limit this pass would have needed
    // in `opt->diffopt`; `diff_result_code()` prints it once when the walk ends.
    let warnings = super::diffcore_rename::run(&mut q, &opts, &mut content);
    super::diffcore_rename::resolve_rename_copy(&mut q);

    let mut rebuilt: Vec<FileChange> = Vec::with_capacity(q.pairs.len());
    for pair in &q.pairs {
        let source = &q.specs[pair.one];
        let dest = &q.specs[pair.two];
        let status = if pair.status == 0 { b'M' } else { pair.status };
        if !matches!(status, b'R' | b'C') {
            // Not a rename: the entry this pair was built from already has its
            // contents and counts, and both of its sides carry that one path.
            // A `-B` rewrite that stayed a modification carries a score, which
            // `--summary` prints as its ` rewrite ... (n%)` line.
            if let Some(at) = files.iter().position(|f| f.path == dest.path.as_slice()) {
                let mut kept = files.swap_remove(at);
                kept.score = super::diffcore_rename::similarity_index(pair.score);
                kept.judged = (source.judged, dest.judged);
                rebuilt.push(kept);
            }
            continue;
        }
        let mut f = FileChange {
            path: dest.path.to_vec(),
            status,
            added: 0,
            deleted: 0,
            is_binary: false,
            old_size: 0,
            new_size: 0,
            source: Some(source.path.to_vec()),
            score: super::diffcore_rename::similarity_index(pair.score),
            old_side: Some((source.mode, source.oid)),
            judged: (source.judged, dest.judged),
            new_side: Some((dest.mode, dest.oid)),
        };
        if with_counts {
            let old_is_sub = source.mode & 0o170000 == 0o160000;
            let new_is_sub = dest.mode & 0o170000 == 0o160000;
            let old_content = content_of(repo, source.oid, old_is_sub)?;
            let new_content = content_of(repo, dest.oid, new_is_sub)?;
            f.old_size = old_content.len();
            f.new_size = new_content.len();
            f.is_binary = is_binary(&old_content) || is_binary(&new_content);
            if !f.is_binary && source.oid != dest.oid {
                let (added, deleted) =
                    xdl.changed_lines(&old_content, &new_content)?;
                f.added = added;
                f.deleted = deleted;
            }
        }
        rebuilt.push(f);
    }
    rebuilt.sort_by(|a, b| a.path.cmp(&b.path));
    *files = rebuilt;
    Ok(warnings)
}

/// Encode a change list for the ledger: one record per file,
/// `status,added,deleted,binary,old_size,new_size,path`, NUL-separated so a path
/// containing any printable byte survives the round trip.
fn encode_changes(files: &[FileChange]) -> String {
    files
        .iter()
        .map(|f| {
            format!(
                "{},{},{},{},{},{},{},{},{},{},{}",
                f.status as char,
                f.added,
                f.deleted,
                u8::from(f.is_binary),
                f.old_size,
                f.new_size,
                f.old_side.map(|(mode, _)| mode).unwrap_or(0),
                f.old_side.map(|(_, id)| id.to_hex().to_string()).unwrap_or_default(),
                f.new_side.map(|(mode, _)| mode).unwrap_or(0),
                f.new_side.map(|(_, id)| id.to_hex().to_string()).unwrap_or_default(),
                String::from_utf8_lossy(&f.path)
            )
        })
        .collect::<Vec<_>>()
        .join("\0")
}

/// Decode what [`encode_changes`] wrote. `None` for a malformed record, so a
/// damaged row falls back to a real diff rather than a wrong answer.
fn decode_changes(text: &str) -> Option<Vec<FileChange>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for rec in text.split('\0') {
        let mut f = rec.splitn(11, ',');
        let status = f.next()?.bytes().next()?;
        let added: usize = f.next()?.parse().ok()?;
        let deleted: usize = f.next()?.parse().ok()?;
        let is_binary = f.next()? == "1";
        let old_size: usize = f.next()?.parse().ok()?;
        let new_size: usize = f.next()?.parse().ok()?;
        // The two sides feed the rename pass, which runs after the cache is consulted.
        // A record written before they were stored has too few fields and is rejected
        // here, which sends the caller back to a real diff.
        let side = |mode: &str, id: &str| -> Option<Option<(u32, ObjectId)>> {
            let mode: u32 = mode.parse().ok()?;
            if mode == 0 {
                return Some(None);
            }
            Some(Some((mode, ObjectId::from_hex(id.as_bytes()).ok()?)))
        };
        let old_side = side(f.next()?, f.next()?)?;
        let new_side = side(f.next()?, f.next()?)?;
        let path = f.next()?.as_bytes().to_vec();
        out.push(FileChange {
            path,
            status,
            added,
            deleted,
            is_binary,
            old_size,
            new_size,
            source: None,
            score: 0,
            old_side,
            judged: (false, false),
            new_side,
        });
    }
    Some(out)
}

/// Whether the diff between `commit` and `parent` (the empty tree when `None`)
/// touches any of the pathspecs — git's TREESAME test, negated.
/// The name the followed path arrived from, when this commit renamed or copied it.
///
/// `try_to_follow_renames()` (tree-diff.c:600-696) re-runs the whole tree diff with
/// its own `diff_options`:
///
/// ```c
/// diff_opts.flags.recursive = 1;
/// diff_opts.flags.find_copies_harder = 1;
/// diff_opts.single_follow = opt->pathspec.items[0].match;
/// diff_opts.break_opt = opt->break_opt;
/// diff_opts.rename_score = opt->rename_score;
/// diff_setup_done(&diff_opts);
/// ll_diff_tree_oid(old_oid, new_oid, base, &diff_opts);
/// diffcore_std(&diff_opts);
/// ```
///
/// then takes the pair whose destination is the followed path and whose status is
/// `R` or `C`, and follows `p->one->path` from there. So this is the command's own
/// `-M<n>`/`-B` over a full `diffcore_std()` with copy detection widened to the
/// parent's untouched files — which is what lets `--follow` walk back through a copy
/// whose source the commit left in place, the case a pass restricted to the changed
/// paths cannot even form a pair for.
fn follow_source(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    parent: ObjectId,
    path: &gix::bstr::BString,
    popts: &super::diff::PatchOpts,
) -> Result<Option<gix::bstr::BString>> {
    let opts = super::diff::PatchOpts {
        find_copies_harder: true,
        renames: Some(super::diffcore_rename::DETECT_COPY),
        // `diff.renameLimit`, not `-l<n>`: `repo_diff_setup()` leaves `rename_limit` at -1
        // (diff.c:5128, :5317-5318).
        rename_limit: -1,
        ..popts.clone()
    };
    let files = collect_changes(
        repo,
        commit,
        Some(parent),
        false,
        &super::diff::PatchOpts::default(),
        Some(&opts),
        None,
        None,
    )?;
    for f in &files {
        // `!strcmp(p->two->path, opt->pathspec.items[0].match)` over the `R`/`C`
        // pairs, which is `single_follow` restated on the result.
        if f.path.as_slice() == path.as_slice() && matches!(f.status, b'R' | b'C') {
            return Ok(f.source.clone().map(std::convert::Into::into));
        }
    }
    Ok(None)
}

/// git's `rev_same_tree_as_empty()` under a pathspec: whether `id`'s tree carries
/// nothing the pathspec matches, which is what makes `--remove-empty` treat that
/// commit as a root.
fn pathspec_view_is_empty(
    repo: &gix::Repository,
    id: ObjectId,
    matcher: &mut PathspecMatcher,
) -> Result<bool> {
    let commit = repo.find_object(id)?.try_into_commit()?;
    Ok(!changes_match(repo, &commit, None, matcher)?)
}


/// Whether `commit` changed any path the pathspec selects, against `parent` (or against
/// the empty tree for a root commit). This is the comparison `try_to_simplify_commit()`
/// makes when a pathspec is in force, so `TREESAME` is its negation.
pub(crate) fn changes_match(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    parent: Option<ObjectId>,
    specs: &mut PathspecMatcher,
) -> Result<bool> {
    let files = collect_changes(repo, commit, parent, false, &super::diff::PatchOpts::default(), None, None, None)?;
    Ok(files.iter().any(|f| specs.matches(&f.path)))
}

/// A parsed `-- <pathspec>...` set, matched by git's real pathspec engine.
///
/// Built once per spec list and then asked about one path at a time. A set is not
/// the same thing as a list of independent patterns, which is why this is a type
/// and not a `matches(spec, path)` function: `:(exclude)`/`:!` *subtracts* from
/// what the positive specs select, and a set of nothing but exclusions selects
/// everything they do not name — neither is expressible as "does any one spec
/// match". The rest of the magic grammar (`:(glob)`, `:(icase)`, `:(literal)`,
/// `:(top)`, `:(attr:…)`) comes along with it.
///
/// This is `repo.pathspec()`, the same engine `add`, `grep`, `rm`, `ls-files`,
/// `stage` and `status` match with, so a pathspec means one thing across the whole
/// binary. Specs are resolved against the repository prefix, so they are relative
/// to the current directory exactly as git's are.
///
/// Matching takes `&self`: gix wants `&mut` for the attribute stack a `:(attr:…)`
/// spec consults, but a pathspec set is logically a predicate, and half the callers
/// ask from inside a `retain`/`remove_entries` closure that cannot hold a mutable
/// borrow. The cell keeps that detail here instead of spreading it over every one
/// of them.
pub(crate) struct PathspecMatcher {
    inner: std::cell::RefCell<gix::PathspecDetached>,
}

impl PathspecMatcher {
    /// Parse `specs` for `repo`. Callers skip matching altogether for an empty
    /// list — git treats "no pathspec" as "no limiting", not as a set that matches
    /// nothing — so this is only ever handed a non-empty one.
    pub(crate) fn new<S: AsRef<[u8]>>(repo: &gix::Repository, specs: &[S]) -> Result<Self> {
        // `init_pathspec_magic()`: contradictory global settings die at the first element parsed.
        if let Some(msg) = crate::pathspec::global_magic_fatal() {
            return Err(crate::fatal::die(msg));
        }
        // git's `parse_pathspec()` runs over the whole list before the command does
        // anything, and every way it can fail is a `die()`. gitoxide raises the same
        // failures from inside the constructor below, where `?` would render them in
        // this port's voice at exit 1 — so the list is parsed here first, and the
        // first bad element reported as git reports it. Same `Defaults` as the real
        // matcher (`inherit_ignore_case: false` below), so acceptance cannot diverge.
        let defaults = repo.pathspec_defaults_inherit_ignore_case(false)?;
        if let Some(msg) = crate::pathspec::first_magic_fatal(specs, defaults) {
            return Err(crate::fatal::die(msg));
        }
        // `init_pathspec_item()`'s second `die()`, once the magic is off and the
        // path itself is normalized against the prefix. gitoxide raises it from
        // inside the constructor below, where `?` would render it in this port's
        // voice at exit 1 — `git log -- ..` is `fatal: ..: '..' is outside
        // repository at '<worktree>'` and exit 128.
        //
        // A *rooted* element is exempt: `:(top)` and `:(prefix:<n>)` take
        // `copyfrom` verbatim and never reach `prefix_path_gently()`
        // (pathspec.c:482-487), so `git log -- ':(top)../x'` is a no-match, not
        // a fatal. Testing every element alike answered it with a die git never
        // prints.
        for spec in specs {
            let elem = gix::bstr::BStr::new(spec.as_ref());
            if crate::pathspec::parse_element_magic(elem).is_ok_and(|e| e.rooted()) {
                continue;
            }
            if let Some(msg) = crate::pathspec::first_outside_repository_fatal(
                repo,
                std::slice::from_ref(spec),
                defaults,
            ) {
                return Err(crate::fatal::die(msg));
            }
        }
        // `IdMapping` reads `.gitattributes` from the index, and is only consulted
        // at all when a spec carries `:(attr:…)`.
        let index = repo.index_or_empty()?;
        let inner = repo
            .pathspec(
                true,
                specs.iter().map(|s| gix::bstr::BStr::new(s.as_ref())),
                false,
                &index,
                gix::worktree::stack::state::attributes::Source::IdMapping,
            )?
            .detach()?;
        Ok(Self { inner: std::cell::RefCell::new(inner) })
    }

    /// Is this repo-relative file path in the set?
    pub(crate) fn matches(&self, path: &[u8]) -> bool {
        self.inner.borrow_mut().is_included(path.as_bstr(), Some(false))
    }

    /// Is this repo-relative *directory* itself selected, or could something under
    /// it be? This is git's `tree_entry_interesting()` for a tree entry: a walk has
    /// to descend into `src` to reach `src/gen/table.rs`, and `ls-tree` without
    /// `-r` reports the tree itself for a spec that lives below it. A wildcard has
    /// no literal prefix to test, so `can_match_relative_path` answers on the
    /// shortest shared prefix and errs towards descending.
    pub(crate) fn may_contain_match(&self, dir: &[u8]) -> bool {
        let mut inner = self.inner.borrow_mut();
        inner.is_included(dir.as_bstr(), Some(true))
            || inner.search.can_match_relative_path(dir.as_bstr(), Some(true))
    }

    /// Should this directory be *reported* as an entry in its own right?
    ///
    /// Narrower than [`Self::may_contain_match`], which answers "is it worth
    /// descending". git reports a tree for a spec that names it, and for one that
    /// points at a literal path inside it — `diff-tree -- d1/sub` without `-r`
    /// still lists `d1`. A wildcard names no such path, so `-- '*.rs'` lists no
    /// trees at all even though the walk has to descend through them.
    pub(crate) fn selects_dir(&self, dir: &[u8]) -> bool {
        if self.inner.borrow_mut().is_included(dir.as_bstr(), Some(true)) {
            return true;
        }
        let inner = self.inner.borrow();
        let named_below = inner.search.patterns().any(|p| {
            let path = p.path();
            !p.is_excluded()
                && path.len() > dir.len()
                && path.starts_with(dir)
                && path[dir.len()] == b'/'
        });
        named_below
    }
}

/// Glob match for a plain (non-magic) pathspec, delegating to the faithful
/// `wildmatch.c:dowild` port below. Only git's `WM_MATCH` counts as a match, so a
/// malformed pattern (`WM_ABORT_ALL`) is reported as no-match, exactly as git's
/// pathspec callers treat `wildmatch(...) != 0`.
pub(crate) fn wildmatch(pat: &[u8], text: &[u8]) -> bool {
    matches!(dowild(pat, text), Wm::Match)
}

/// Return states of git's `wildmatch.c:dowild`, specialised to the `flags == 0`
/// case a non-magic ("plain") git pathspec uses: `dir.c:git_fnmatch` calls
/// `wildmatch(pattern, string, 0)` for a pathspec without `:(glob)`/`:(icase)`
/// magic (dir.c: "wildmatch has not learned no FNM_PATHNAME mode yet"). With
/// `flags == 0` there is no `WM_PATHNAME` (so `*`/`?`/`[…]` all span `/`) and no
/// `WM_CASEFOLD`; that also means the `WM_ABORT_TO_STARSTAR` state cannot arise
/// (it needs `match_slash == 0`, but here `*` behaves as `**`), so only these
/// three outcomes remain.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wm {
    /// `WM_MATCH`.
    Match,
    /// `WM_NOMATCH`.
    NoMatch,
    /// `WM_ABORT_ALL`: text ended with the pattern still expecting a literal, or a
    /// malformed bracket expression. A no-match at the top level.
    AbortAll,
}

/// The ref-selecting pseudo-option `a` spells, together with its `=<glob>`.
///
/// `--glob` is the one spelling whose value may also stand as the next argv
/// element (`parse_long_opt()`), which the caller resolves; the rest take their
/// pattern attached or not at all.
pub(crate) fn ref_selector(a: &str) -> Option<(RefSelector, Option<&str>)> {
    let (name, pattern) = match a.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (a, None),
    };
    let selector = match name {
        "--all" if pattern.is_none() => RefSelector::All,
        "--branches" => RefSelector::Branches,
        "--tags" => RefSelector::Tags,
        "--remotes" => RefSelector::Remotes,
        "--glob" => RefSelector::Glob,
        _ => return None,
    };
    Some((selector, pattern))
}

/// Which ref-selecting pseudo-option a [`RefSelection`] came from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefSelector {
    /// `--all`: every ref under `refs/`, then `HEAD`.
    All,
    /// `--branches[=<glob>]`.
    Branches,
    /// `--tags[=<glob>]`.
    Tags,
    /// `--remotes[=<glob>]`.
    Remotes,
    /// `--glob=<glob>`: no namespace of its own, the pattern carries it.
    Glob,
}

/// One ref-selecting pseudo-option, resolved to the shape
/// `refs_for_each_ref_ext()` iterates with.
///
/// `handle_revision_pseudo_opt()` (revision.c) turns each of `--all`,
/// `--branches`, `--tags`, `--remotes` and `--glob` into one such iteration and
/// pends every ref it yields. The command-line position is part of the record
/// because `setup_revisions()` appends to a single `pending` list as it reads:
/// that order is what `--no-walk=unsorted` prints and what breaks a commit-date
/// tie between two tips.
pub(crate) struct RefSelection {
    /// How many revision arguments preceded it — its slot in the pending list.
    pub(crate) at: usize,
    /// `refs_for_each_ref_options.prefix`: the namespace iterated. Empty for
    /// `--all` and `--glob`, which see every ref.
    prefix: &'static str,
    /// `refs_for_each_ref_options.trim_prefix`: how much of the front of a
    /// refname `handle_one_ref()` never sees. The trimmed name is what
    /// `--source` prints and what an `--exclude` pattern is matched against.
    trim: usize,
    /// `real_pattern` exactly as `refs_for_each_ref_ext()` builds it
    /// (`refs.c:1903-1930`). `None` selects the whole namespace.
    pattern: Option<String>,
    /// `--all` alone also pends `HEAD`, after the ref list (`refs_head_ref`).
    pub(crate) head: bool,
    /// The `--exclude` patterns in force when this selection consumed them.
    /// `handle_one_ref()` drops a ref whose (trimmed) name any of them matches.
    excludes: Vec<String>,
    /// `--not` in force, which hands `handle_refs()` the `UNINTERESTING` flag.
    pub(crate) negated: bool,
}

impl RefSelection {
    /// Build the selection `handle_revision_pseudo_opt()` would install.
    ///
    /// The pattern construction is `refs.c:1903-1930`: the namespace prefix (or
    /// a bare `refs/` for a `--glob` pattern that lacks one) is prepended, and a
    /// pattern holding none of `?`, `*` or `[` gains a trailing `/` (if it has
    /// none) plus `*` — which is why `--branches=topic` selects the branches
    /// *below* `topic/` rather than `topic` itself.
    pub(crate) fn new(
        at: usize,
        selector: RefSelector,
        pattern: Option<&str>,
        excludes: Vec<String>,
        negated: bool,
    ) -> Self {
        let prefix = match selector {
            RefSelector::All | RefSelector::Glob => "",
            RefSelector::Branches => "refs/heads/",
            RefSelector::Tags => "refs/tags/",
            RefSelector::Remotes => "refs/remotes/",
        };
        let pattern = pattern.map(|p| {
            let mut real = String::new();
            if prefix.is_empty() {
                if !p.starts_with("refs/") {
                    real.push_str("refs/");
                }
            } else {
                real.push_str(prefix);
            }
            real.push_str(p);
            // `if (!has_glob_specials(opts->pattern))` — tested against the
            // pattern as written, not against the prefixed form.
            if !p.contains(['?', '*', '[']) {
                if !real.ends_with('/') {
                    real.push('/');
                }
                real.push('*');
            }
            real
        });
        RefSelection {
            at,
            prefix,
            trim: prefix.len(),
            pattern,
            head: selector == RefSelector::All,
            excludes,
            negated,
        }
    }

    /// The name `handle_one_ref()` would be handed for `full`, or `None` when
    /// this selection does not yield that ref.
    ///
    /// The pattern is matched against the *whole* refname with `wildmatch(…, 0)`
    /// (`refs.c:475-490`) — no `WM_PATHNAME`, so a `*` crosses `/` and
    /// `--remotes=origin*` really does reach `origin/main`. Trimming happens
    /// after the match, and `ref_excluded()` (revision.c:1551-1566) then tests
    /// the trimmed name, full-string, with no implicit `/*` of its own.
    pub(crate) fn selects<'a>(&self, full: &'a str) -> Option<&'a str> {
        if !full.starts_with(self.prefix) {
            return None;
        }
        if let Some(pattern) = &self.pattern {
            if !wildmatch(pattern.as_bytes(), full.as_bytes()) {
                return None;
            }
        }
        let name = &full[self.trim..];
        if self.excluded(name) {
            return None;
        }
        Some(name)
    }

    /// `ref_excluded()` for a name already trimmed by [`Self::selects`]. `--all`
    /// pends `HEAD` through the same test, under that literal name.
    pub(crate) fn excluded(&self, name: &str) -> bool {
        self.excludes
            .iter()
            .any(|p| wildmatch(p.as_bytes(), name.as_bytes()))
    }
}

/// git's `is_glob_special`: the bytes `wildmatch` treats as metacharacters.
fn is_glob_special(c: u8) -> bool {
    matches!(c, b'*' | b'?' | b'[' | b'\\')
}

/// `pat.get(i)` as a byte, using `0` (git's NUL terminator) past the end.
fn at(pat: &[u8], i: usize) -> u8 {
    pat.get(i).copied().unwrap_or(0)
}

/// Faithful port of `wildmatch.c:dowild` for `flags == 0` (see [`Wm`]). Matches
/// pattern `pat` against `text`.
fn dowild(pat: &[u8], text: &[u8]) -> Wm {
    let mut p = 0usize;
    let mut t = 0usize;
    while p < pat.len() {
        let mut p_ch = pat[p];
        let t_ch = if t < text.len() { text[t] } else { 0 };
        // `if ((t_ch = *text) == '\0' && p_ch != '*') return WM_ABORT_ALL;`
        if t_ch == 0 && p_ch != b'*' {
            return Wm::AbortAll;
        }
        match p_ch {
            // `case '?'`: flags=0 matches any char, `/` included.
            b'?' => {}
            b'*' => {
                // Collapse a run of `*`; with flags=0, `*` behaves as `**`
                // (`match_slash` is always true).
                p += 1;
                while p < pat.len() && pat[p] == b'*' {
                    p += 1;
                }
                // Trailing `*`/`**` matches the remaining text unconditionally.
                if p >= pat.len() {
                    return Wm::Match;
                }
                loop {
                    if t >= text.len() {
                        break;
                    }
                    // When the char after `*` is a literal, fast-forward the text to
                    // it: everything skipped must belong to the `*`.
                    if !is_glob_special(pat[p]) {
                        let lit = pat[p];
                        while t < text.len() && text[t] != lit {
                            t += 1;
                        }
                        if t >= text.len() {
                            return Wm::NoMatch;
                        }
                    }
                    match dowild(&pat[p..], &text[t..]) {
                        Wm::NoMatch => {}
                        other => return other,
                    }
                    t += 1;
                }
                return Wm::AbortAll;
            }
            b'[' => match bracket(pat, &mut p, t_ch) {
                // On a match `p` is left on the `]`; the advance below steps past it.
                Wm::Match => {}
                nonmatch => return nonmatch,
            },
            b'\\' => {
                // Literal match with the following char. `p[1] == '\0'` falls out as
                // `p_ch == 0`, which the `t_ch != p_ch` test rejects (t_ch != 0
                // here), exactly as git's `default` arm handles it.
                p += 1;
                p_ch = at(pat, p);
                if t_ch != p_ch {
                    return Wm::NoMatch;
                }
            }
            _ => {
                if t_ch != p_ch {
                    return Wm::NoMatch;
                }
            }
        }
        p += 1;
        t += 1;
    }
    if t < text.len() {
        Wm::NoMatch
    } else {
        Wm::Match
    }
}

/// Port of the `case '['` block of `wildmatch.c:dowild` (flags=0). `*p` enters on
/// the `[` and, on a match/no-match decision, is left on the closing `]` so the
/// caller's single advance steps past it. Returns [`Wm::AbortAll`] for a malformed
/// class (missing `]`), matching git.
fn bracket(pat: &[u8], p: &mut usize, t_ch: u8) -> Wm {
    // `p_ch = *++p`
    *p += 1;
    let mut p_ch = at(pat, *p);
    // NEGATE_CLASS2 `^` is normalised to NEGATE_CLASS `!`.
    if p_ch == b'^' {
        p_ch = b'!';
    }
    let negated = p_ch == b'!';
    if negated {
        *p += 1;
        p_ch = at(pat, *p);
    }
    let mut prev_ch: u8 = 0;
    let mut matched = false;
    loop {
        if p_ch == 0 {
            return Wm::AbortAll;
        }
        if p_ch == b'\\' {
            *p += 1;
            p_ch = at(pat, *p);
            if p_ch == 0 {
                return Wm::AbortAll;
            }
            if t_ch == p_ch {
                matched = true;
            }
        } else if p_ch == b'-' && prev_ch != 0 && at(pat, *p + 1) != 0 && at(pat, *p + 1) != b']' {
            // `prev_ch`..`p_ch` inclusive range.
            *p += 1;
            p_ch = at(pat, *p);
            if p_ch == b'\\' {
                *p += 1;
                p_ch = at(pat, *p);
                if p_ch == 0 {
                    return Wm::AbortAll;
                }
            }
            if t_ch <= p_ch && t_ch >= prev_ch {
                matched = true;
            }
            p_ch = 0; // makes prev_ch get set to 0 next iteration
        } else if p_ch == b'[' && at(pat, *p + 1) == b':' {
            // POSIX `[:class:]`.
            *p += 2;
            let s = *p;
            while at(pat, *p) != 0 && at(pat, *p) != b']' {
                *p += 1;
            }
            if at(pat, *p) == 0 {
                return Wm::AbortAll;
            }
            // `*p` is now on `]`; the class name is `pat[s..*p-1]` and `pat[*p-1]`
            // must be `:`. `i < 0` in git corresponds to `*p <= s` here.
            if *p <= s || pat[*p - 1] != b':' {
                // Not a real `[:class:]`: treat the inner `[` as a literal member.
                *p = s - 2;
                p_ch = b'[';
                if t_ch == p_ch {
                    matched = true;
                }
            } else {
                match class_matches(&pat[s..*p - 1], t_ch) {
                    Some(true) => matched = true,
                    Some(false) => {}
                    // Malformed `[:class:]` string.
                    None => return Wm::AbortAll,
                }
                p_ch = 0;
            }
        } else if t_ch == p_ch {
            matched = true;
        }
        // git's do-while tail: `prev_ch = p_ch, (p_ch = *++p) != ']'`.
        prev_ch = p_ch;
        *p += 1;
        p_ch = at(pat, *p);
        if p_ch == b']' {
            break;
        }
    }
    // `if (matched == negated) return WM_NOMATCH;` (the `WM_PATHNAME`/`'/'` guard
    // is inert at flags=0).
    if matched == negated {
        Wm::NoMatch
    } else {
        Wm::Match
    }
}

/// git's `wildmatch.c` POSIX character classes (`[:alpha:]`, `[:digit:]`, …),
/// evaluated for ASCII byte `c`. `None` marks a class name git rejects as a
/// malformed `[:class:]` string.
fn class_matches(name: &[u8], c: u8) -> Option<bool> {
    let m = match name {
        b"alnum" => c.is_ascii_alphanumeric(),
        b"alpha" => c.is_ascii_alphabetic(),
        b"blank" => c == b' ' || c == b'\t',
        b"cntrl" => c.is_ascii_control(),
        b"digit" => c.is_ascii_digit(),
        b"graph" => c.is_ascii_graphic(),
        b"lower" => c.is_ascii_lowercase(),
        // `isprint`: printable, space included.
        b"print" => (0x20..=0x7e).contains(&c),
        b"punct" => c.is_ascii_punctuation(),
        // C's `isspace`: space, `\t`, `\n`, `\v`, `\f`, `\r`.
        b"space" => matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'),
        b"upper" => c.is_ascii_uppercase(),
        b"xdigit" => c.is_ascii_hexdigit(),
        _ => return None,
    };
    Some(m)
}

/// Turn one gix change into a [`FileChange`], or `None` for the directory entries
/// git does not report (gix emits those *and* recurses into them). `null_read` is set when a side
/// read came back with no content, whose `error()` lines a later run must print again.
fn prepare_change(
    repo: &gix::Repository,
    change: &ChangeDetached,
    with_counts: bool,
    xdl: &super::diff::PatchOpts,
    null_read: &mut bool,
) -> Result<Option<FileChange>> {
    let (path, status, old, new) = match change {
        ChangeDetached::Addition {
            location,
            entry_mode,
            id,
            ..
        } => {
            if entry_mode.is_tree() {
                return Ok(None);
            }
            (
                location.to_vec(),
                b'A',
                None,
                Some((*id, u32::from(entry_mode.value()))),
            )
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
            (
                location.to_vec(),
                b'D',
                Some((*id, u32::from(entry_mode.value()))),
                None,
            )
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
            let status = if type_class(previous_entry_mode.kind()) == type_class(entry_mode.kind()) {
                b'M'
            } else {
                b'T'
            };
            (
                location.to_vec(),
                status,
                Some((*previous_id, u32::from(previous_entry_mode.value()))),
                Some((*id, u32::from(entry_mode.value()))),
            )
        }
        // Never produced: rewrite tracking is disabled via Options::default().
        ChangeDetached::Rewrite { .. } => bail!("rename/copy detection is not supported"),
    };

    let mut f = FileChange {
        path,
        status,
        added: 0,
        deleted: 0,
        is_binary: false,
        old_size: 0,
        new_size: 0,
        source: None,
        score: 0,
        old_side: old.map(|(id, mode)| (mode, id)),
        judged: (false, false),
        new_side: new.map(|(id, mode)| (mode, id)),
    };

    if with_counts {
        let is_sub = |mode: u32| mode & 0o170000 == 0o160000;
        // `None` inside is a side `diff_populate_filespec()` left `NULL`.
        let old_data = old.map(|(id, mode)| populate(repo, id, is_sub(mode))).transpose()?;
        let new_data = new.map(|(id, mode)| populate(repo, id, is_sub(mode))).transpose()?;
        let old_null = matches!(old_data, Some(None));
        let new_null = matches!(new_data, Some(None));
        *null_read |= old_null || new_null;
        let old_content = old_data.flatten().unwrap_or_default();
        let new_content = new_data.flatten().unwrap_or_default();
        f.old_size = old_content.len();
        f.new_size = new_content.len();
        f.is_binary = is_binary(&old_content) || is_binary(&new_content);
        let mode_only = matches!((old, new), (Some((a, _)), Some((b, _))) if a == b);
        if !f.is_binary && !mode_only {
            let null_sides = [old.filter(|_| old_null), new.filter(|_| new_null)];
            fill_mmfile_again(repo, null_sides.into_iter().flatten().map(|(id, _)| id))?;
            let (added, deleted) = xdl.changed_lines(&old_content, &new_content)?;
            f.added = added;
            f.deleted = deleted;
        }
    }
    Ok(Some(f))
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

/// The path of a change, for stable diff ordering.
/// Is this change a *directory* entry rather than a file?
///
/// A recursive tree diff reports each containing directory alongside the files
/// inside it. Every pathspec test in git is file-granular, so a directory must
/// never be offered to one: under `:(exclude)src/gen` the parent `src` is not
/// excluded, and a commit whose only real change is `src/gen/table.rs` would be
/// kept on the strength of the `src` entry alone. [`prepare_change`] drops these
/// for the same reason.
pub(crate) fn change_is_tree(change: &ChangeDetached) -> bool {
    match change {
        ChangeDetached::Addition { entry_mode, .. }
        | ChangeDetached::Deletion { entry_mode, .. }
        | ChangeDetached::Modification { entry_mode, .. }
        | ChangeDetached::Rewrite { entry_mode, .. } => entry_mode.is_tree(),
    }
}

pub(crate) fn change_path(change: &ChangeDetached) -> &[u8] {
    match change {
        ChangeDetached::Addition { location, .. }
        | ChangeDetached::Deletion { location, .. }
        | ChangeDetached::Modification { location, .. }
        | ChangeDetached::Rewrite { location, .. } => location,
    }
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
        && matches!((f.old_side, f.new_side), (Some((a, x)), Some((b, y))) if a == b && x != y))
}

/// The rows [`super::diffstat::show_stats`] renders. A binary file's "counts" are
/// the two byte sizes, which is what `builtin_diffstat()` puts in `added`/`deleted`
/// for one.
fn stat_rows(files: &[FileChange], compact: bool, rel: &str) -> Vec<diffstat::StatFile> {
    files
        .iter()
        .filter(in_diffstat)
        .map(|f| diffstat::StatFile {
            print_name: stat_name(f, compact, rel),
            added: match f.is_binary {
                // A binary pair with equal ids counts nothing (diff.c:4195-4197).
                true if f.old_side.map(|s| s.1) == f.new_side.map(|s| s.1) => 0,
                true => f.new_size as u64,
                false => f.added as u64,
            },
            deleted: match f.is_binary {
                true if f.old_side.map(|s| s.1) == f.new_side.map(|s| s.1) => 0,
                true => f.old_size as u64,
                false => f.deleted as u64,
            },
            binary: f.is_binary,
            // `log` walks committed trees, so no pair is ever unmerged.
            is_unmerged: false,
        })
        .collect()
}

/// git's `--stat` (`show_stats()`), rendered by the shared port.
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

/// `diff_flush_raw()`: `:<old mode> <new mode> <old sha> <new sha> <status>\t<path>`,
/// with a rename's similarity index after the status letter and its source path first.
/// An absent side is mode `000000` and an all-zero id padded to the same width.
fn emit_raw(
    repo: &gix::Repository,
    out: &mut Vec<u8>,
    files: &[FileChange],
    z: bool,
    rel: &str,
) -> Result<()> {
    // `-z`: the field and record separators are NUL and paths go out unquoted.
    let sep = if z { 0u8 } else { b'\t' };
    let end = if z { 0u8 } else { b'\n' };
    // `diff_aligned_abbrev()` abbreviates to `revs->abbrev`, which `--abbrev[=<n>]`
    // and `--no-abbrev` already wrote into this repository's `core.abbrev`.
    let abbrev =
        crate::abbrev::configured_abbrev(repo, repo.object_hash().len_in_hex()).max(MINIMUM_ABBREV);
    for f in files {
        let side = |s: Option<(u32, ObjectId)>| -> Result<(u32, String)> {
            let Some((mode, id)) = s else {
                return Ok((0, "0".repeat(abbrev)));
            };
            // A gitlink names a commit this odb does not have, so it cannot be
            // disambiguated against — git truncates it as-is.
            if mode & 0o170000 == 0o160000 {
                return Ok((mode, id.to_hex_with_len(abbrev).to_string()));
            }
            Ok((mode, id.attach(repo).shorten()?.to_string()))
        };
        // `diff_flush_raw()` (diff.c:6477-6479) renders both ids through
        // `diff_aligned_abbrev()`, whose dot padding `GIT_PRINT_SHA1_ELLIPSIS=yes`
        // turns on for this column and for nothing else.
        let (old_mode, old_hex) = side(f.old_side)?;
        let (new_mode, new_hex) = side(f.new_side)?;
        let pad = |hex: String, s: Option<(u32, ObjectId)>| {
            let full = s.map_or_else(
                || repo.object_hash().null().to_hex().to_string(),
                |(_, id)| id.to_hex().to_string(),
            );
            crate::abbrev::aligned_ellipsis(hex, abbrev, &full)
        };
        let old_hex = pad(old_hex, f.old_side);
        let new_hex = pad(new_hex, f.new_side);
        write!(out, ":{old_mode:06o} {new_mode:06o} {old_hex} {new_hex} ")?;
        out.push(f.status);
        if let Some(source) = &f.source {
            write!(out, "{:03}", f.score)?;
            out.push(sep);
            out.extend_from_slice(&name_field(shorten_path(source, rel), z));
        }
        out.push(sep);
        out.extend_from_slice(&name_field(shorten_path(&f.path, rel), z));
        out.push(end);
    }
    Ok(())
}

/// Whether a pair still has something to report once a whitespace rule has been
/// applied — `diff_flush_patch_quietly()`'s test, stated over the change list: a
/// creation, deletion, mode change, rename or binary difference always prints a
/// header, and everything else survives only if lines actually differ.
fn reports_change(f: &FileChange) -> bool {
    let old_mode = f.old_side.map(|(m, _)| m);
    let new_mode = f.new_side.map(|(m, _)| m);
    old_mode.is_none()
        || new_mode.is_none()
        || old_mode != new_mode
        || f.source.is_some()
        || (f.is_binary && f.old_side.map(|(_, id)| id) != f.new_side.map(|(_, id)| id))
        || f.added != 0
        || f.deleted != 0
}

/// `diff_summary()`: one line per created, deleted, renamed or mode-changed file.
fn emit_summary(out: &mut Vec<u8>, files: &[FileChange]) {
    for f in files {
        let old_mode = f.old_side.map(|(m, _)| m);
        let new_mode = f.new_side.map(|(m, _)| m);
        match (old_mode, new_mode, &f.source) {
            // `show_rename_copy()`: the paired name, then a mode-change line whose
            // own name is suppressed because the line above already carried one.
            (_, _, Some(source)) => {
                out.extend_from_slice(b" ");
                out.extend_from_slice(if f.status == b'C' { b"copy " } else { b"rename " });
                out.extend_from_slice(&super::diff_pairs::pprint_rename(source, &f.path));
                out.extend_from_slice(format!(" ({}%)\n", f.score).as_bytes());
                summary_mode_change(out, old_mode, new_mode, None);
            }
            (None, Some(mode), None) => summary_mode_name(out, "create", mode, &f.path),
            (Some(mode), None, None) => summary_mode_name(out, "delete", mode, &f.path),
            // `diff_summary()`'s default arm: a `-B` rewrite that stayed a
            // modification announces itself and suppresses the mode-change name.
            _ if f.score != 0 => {
                out.extend_from_slice(b" rewrite ");
                out.extend_from_slice(&super::diff_files::quoted_name_bytes(&f.path));
                out.extend_from_slice(format!(" ({}%)\n", f.score).as_bytes());
                summary_mode_change(out, old_mode, new_mode, None);
            }
            _ => summary_mode_change(out, old_mode, new_mode, Some(&f.path)),
        }
    }
}

/// `show_file_mode_name()`: ` create mode <mode> <path>` / ` delete mode …`.
fn summary_mode_name(out: &mut Vec<u8>, verb: &str, mode: u32, path: &[u8]) {
    out.extend_from_slice(format!(" {verb} mode {mode:06o} ").as_bytes());
    out.extend_from_slice(&super::diff_files::quoted_name_bytes(path));
    out.push(b'\n');
}

/// `show_mode_change()`: the ` mode change <old> => <new>` line, named only when no
/// other summary line for the same pair printed the path.
fn summary_mode_change(out: &mut Vec<u8>, old: Option<u32>, new: Option<u32>, name: Option<&[u8]>) {
    let (Some(old), Some(new)) = (old, new) else {
        return;
    };
    if old == new {
        return;
    }
    out.extend_from_slice(format!(" mode change {old:06o} => {new:06o}").as_bytes());
    if let Some(path) = name {
        out.push(b' ');
        out.extend_from_slice(&super::diff_files::quoted_name_bytes(path));
    }
    out.push(b'\n');
}

/// A path as a raw/name record field: the bytes themselves under `-z`, C-quoted
/// otherwise — `write_name_quoted()`.
fn name_field(path: &[u8], z: bool) -> Vec<u8> {
    if z {
        path.to_vec()
    } else {
        super::diff_files::quoted_name_bytes(path)
    }
}

/// git's `--numstat`: `<added>\t<deleted>\t<path>` per file, with `-\t-` for a
/// binary file whose line counts are undefined. Under `-z` the record is
/// `<added>\t<deleted>\t\0<path>\0`, with a rename naming both sides.
fn emit_numstat(out: &mut Vec<u8>, files: &[FileChange], z: bool, rel: &str) {
    for f in files.iter().filter(in_diffstat) {
        if f.is_binary {
            out.extend_from_slice(b"-\t-\t");
        } else {
            out.extend_from_slice(format!("{}\t{}\t", f.added, f.deleted).as_bytes());
        }
        if z {
            // `show_numstat()`'s `-z` arm: the raw path, NUL-terminated. A rename
            // prefixes an empty field and names its source first.
            if let Some(source) = &f.source {
                out.push(0);
                out.extend_from_slice(shorten_path(source, rel));
                out.push(0);
            }
            out.extend_from_slice(shorten_path(&f.path, rel));
            out.push(0);
            continue;
        }
        out.extend_from_slice(&stat_name(f, false, rel));
        out.push(b'\n');
    }
}

/// The name the stat formats print for a file: a rename goes through
/// `pprint_rename()`, which factors out a shared prefix and suffix
/// (`pkg/{a.txt => b.txt}`) and otherwise prints `old => new`.
/// `strip_prefix()` (diff.c:5009): advance a reported name past `--relative`'s
/// prefix. The queue was already narrowed to it, so a name that does not start with
/// it can only be a `--summary`/`--dirstat` caller passing an empty prefix.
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
    // `--compact-summary`'s ` (<comment>)` suffix (`fill_print_name()`), derived
    // from the two sides' mode words exactly as `git diff` derives it.
    if compact {
        if let Some(c) = super::diff::compact_comment_for_modes(
            f.old_side.map(|(m, _)| m),
            f.new_side.map(|(m, _)| m),
        ) {
            name.push(b' ');
            name.push(b'(');
            name.extend_from_slice(c.as_bytes());
            name.push(b')');
        }
    }
    name
}

/// git's `--shortstat` (`show_shortstats()`): the summary line only.
fn emit_shortstat(out: &mut Vec<u8>, files: &[FileChange]) -> Result<()> {
    diffstat::show_shortstats(out, &stat_rows(files, false, ""));
    Ok(())
}

// ---------------------------------------------------------------------------
// --graph
// ---------------------------------------------------------------------------

/// The palette `--graph` paints its branch lines with, in git's `column_colors`
/// layout: the drawing colors followed by the reset that terminates each of them,
/// so the last entry is both "the reset" and the sentinel index meaning "uncolored".
///
/// `git help config` calls the knob `log.graphColors`; git's `parse_graph_colors_config`
/// splits it on commas, keeps the specs it can parse, and warns about the rest.
pub(super) fn graph_colors(repo: &gix::Repository) -> Vec<String> {
    const RESET: &str = "\x1b[m";
    // `repo_config_get_string(opt->repo, "log.graphcolors", &string)` (graph.c:362),
    // which dies through `git_die_config()` on a valueless key.
    let Some(spec) = crate::config::config_get_string(Some(repo), "log.graphcolors") else {
        // git's `column_colors_ansi`.
        return [
            "\x1b[31m", "\x1b[32m", "\x1b[33m", "\x1b[34m", "\x1b[35m", "\x1b[36m", "\x1b[1;31m",
            "\x1b[1;32m", "\x1b[1;33m", "\x1b[1;34m", "\x1b[1;35m", "\x1b[1;36m", RESET,
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    };
    let spec = spec.to_string();
    let mut colors: Vec<String> = Vec::new();
    // `parse_graph_colors_config()` walks `start` to the end of the string rather
    // than splitting it: an empty value has nothing between `start` and `end`, so
    // the loop never runs, and a trailing comma leaves `start == end` and yields
    // no final chunk. Rust's `split(',')` disagrees with both — it hands back one
    // empty word for `""` and a trailing empty word for `"red,"`, each of which
    // parses as a valid (empty) color and so adds a column color git does not have.
    let bytes = spec.as_bytes();
    let mut start = 0usize;
    while start < bytes.len() {
        let comma = bytes[start..].iter().position(|&b| b == b',').map_or(bytes.len(), |i| start + i);
        let word = &spec[start..comma];
        match super::color::parse_color_spec(word) {
            Some(code) => colors.push(code),
            None => {
                // `color_parse_mem()` reports the value itself before
                // `parse_graph_colors_config()` reports what it did about it.
                eprintln!("error: invalid color value: {word}");
                eprintln!("warning: ignored invalid color '{word}' in log.graphColors");
            }
        }
        start = comma + 1;
    }
    colors.push(RESET.to_string());
    colors
}

/// Record each commit's `graph_width(opt->graph)` — the width of the `--graph`
/// prefix its commit row will carry — in `Node::graph_width`.
///
/// `graph->width` is set entirely by `graph_update()`/`graph_update_columns()`
/// (graph.c:651-718); drawing the rows never changes it. Running the state
/// machine over the node list therefore yields the same widths `show_log()` reads
/// one commit at a time, and costs a pass over the columns rather than a second
/// render. The colors are irrelevant to the width, so the cheapest palette is used.
fn measure_graph_widths(
    nodes: &mut [Node],
    first_parent: bool,
    interest: &GraphInterest,
    max_lanes: i64,
    no_graph_indent: bool,
) {
    let mut graph = Graph::new(vec![String::new()], false, max_lanes, no_graph_indent);
    for i in 0..nodes.len() {
        let drawn_parents = interest.drawn_parents(&nodes[i], first_parent);
        let candidate = interest.is_visual_root_candidate(&nodes[i]);
        let lookahead = interest.lookahead(nodes, i);
        // The glyph does not change the row's width, so the cheapest one will do.
        graph.update(nodes[i].id, &drawn_parents, nodes[i].boundary, b'*', candidate, &lookahead);
        // `show_log()` draws the commit row (log-tree.c:801) before it reads the
        // width (log-tree.c:888), and that row adds a visual root's indentation.
        nodes[i].graph_width = (graph.width + graph.visual_root_padding()) as i32;
    }
}

/// git's `graph_is_interesting()` (graph.c:457): which commits the graph draws a
/// lane for.
///
/// A parent that the run will never print is not one of them — `--merges` and the
/// other parent-count limits, `--since`/`--until`, `--grep`/`--author`/`--committer`
/// and a `^rev` exclusion all drop commits through `get_commit_action()`, and
/// `graph_is_interesting()` asks that same function. The merge naming such a
/// parent therefore draws no edge towards it and is rendered as an ordinary
/// commit, even though its `Merge:` header and `%P` still list the parent.
///
/// The two halves of the function are held as two sets.
pub(super) struct GraphInterest {
    /// `revs->boundary` together with the CHILD_SHOWN flag: before returning a
    /// commit git marks each of its parents CHILD_SHOWN (revision.c:4583-4590), and
    /// under `--boundary` `graph_is_interesting()` accepts that flag on its own —
    /// which is how an excluded parent still gets the lane its `o` row sits in.
    /// Empty when `--boundary` is off.
    ///
    /// Only the commits git *returned* fill it, so one dropped by a filter
    /// contributes nothing — and neither does a boundary commit, which
    /// `create_boundary_commit_list()` (revision.c:4470) hands out from below the
    /// marking loop. That is what closes the column under the last `o` of a branch.
    pub(super) child_shown: HashSet<ObjectId>,
    /// The commits that survived the filters `get_commit_action()` applies. git
    /// decides one commit at a time as the walk reaches it, and the walk that feeds
    /// `--graph` is never cut short (`--no-walk` is refused, and the early-exit
    /// budget is not taken), so running the filters over the whole walk gives the
    /// same answer. `--skip`/`--max-count` are deliberately not among them — they
    /// stop the walk rather than judge a commit, which is why `log --graph -1` still
    /// draws a merge's `|\` with neither parent below it.
    pub(super) shown: HashSet<ObjectId>,
}

impl GraphInterest {
    fn is_interesting(&self, id: &ObjectId) -> bool {
        self.child_shown.contains(id) || self.shown.contains(id)
    }

    /// The parents `graph_update()` counts — `first_interesting_parent()` followed
    /// by `next_interesting_parent()` (graph.c:476-519).
    ///
    /// `--first-parent` makes `next_interesting_parent()` return nothing, which
    /// leaves the first parent alone — and nothing at all when that parent is
    /// itself uninteresting.
    fn drawn_parents(&self, node: &Node, first_parent: bool) -> Vec<ObjectId> {
        let parents: &[ObjectId] =
            if first_parent { &node.parents[..node.parents.len().min(1)] } else { &node.parents };
        parents.iter().copied().filter(|p| self.is_interesting(p)).collect()
    }

    /// `graph_is_visual_root_candidate()` (graph.c:930-941): a commit none of whose
    /// parents the graph draws — a root, one whose parents were all simplified
    /// away, or one whose parents the filters drop. A boundary commit never is:
    /// it hangs off the child that reached it.
    fn is_visual_root_candidate(&self, node: &Node) -> bool {
        !node.boundary && !node.parents.iter().any(|p| self.is_interesting(p))
    }

    /// The graph's lookahead buffer while `nodes[i]` is drawn: `get_revision()`
    /// prefetches up to two commits behind the one it returns (revision.c:4777-4793).
    fn lookahead(&self, nodes: &[Node], i: usize) -> Vec<GraphPeek> {
        nodes
            .iter()
            .skip(i + 1)
            .take(2)
            .map(|n| GraphPeek { id: n.id, visual_root_candidate: self.is_visual_root_candidate(n) })
            .collect()
    }
}

/// Prefix every line of every commit's block with git's ASCII graph, flushing the
/// merge and collapse rows that fall between commits.
///
/// `separator` is the byte a separator format (`format:` and the built-in pretties)
/// puts between records, and `None` for a terminator format whose blocks already
/// carry it. `first_parent` mirrors `revs->first_parent_only`, which makes
/// `next_interesting_parent()` return nothing so only the first parent is drawn.
///
/// A `None` block is a commit the walk reached but printed nothing for — a
/// `-S`/`-G` miss, or a `whatchanged` record whose diff came out empty. git calls
/// `graph_update()` from `get_revision()` and draws the rows from
/// `log_tree_commit()`, so such a commit still moves the columns on while
/// emitting no row at all; the next commit that does print then opens with the
/// `...` skip row, since the graph never reached padding.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_graph(
    nodes: &[Node],
    blocks: &[Option<GraphBlock>],
    colors: Vec<String>,
    want_color: bool,
    separator: Option<u8>,
    first_parent: bool,
    left_right: bool,
    interest: &GraphInterest,
    max_lanes: i64,
    no_graph_indent: bool,
    // Filled with the spans of the result that are a combined patch's bare
    // `printf()` lines ([`GraphBlock::bare`]), which the caller's `--line-prefix`
    // pass must skip as well.
    bare_out: &mut Vec<(usize, usize)>,
) -> Result<Vec<u8>> {
    let mut graph = Graph::new(colors, want_color, max_lanes, no_graph_indent);
    let mut out: Vec<u8> = Vec::new();
    // `opt->shown_one` together with `opt->missing_newline`: whether a record has
    // printed yet, and whether the last one's *message* ended in a newline
    // (log-tree.c:906-912 reads `msgbuf`, so a diff below it does not count). A
    // commit that printed nothing leaves both as the record before it left them.
    let mut prev_message: Option<&[u8]> = None;

    for (i, node) in nodes.iter().enumerate() {
        // `get_revision_mark(graph->revs, graph->commit)[0]`: the graph's own `*`
        // loses to a patch-equivalence `=` and to `--left-right`'s `<`/`>`, but
        // wins over `--cherry-mark`'s `+` — the `revs->graph` arm is tested first.
        let commit_char = match () {
            _ if node.patch_same => b'=',
            _ if left_right => {
                if node.symmetric_left {
                    b'<'
                } else {
                    b'>'
                }
            }
            _ => b'*',
        };
        graph.update(
            node.id,
            &interest.drawn_parents(node, first_parent),
            node.boundary,
            commit_char,
            interest.is_visual_root_candidate(node),
            &interest.lookahead(nodes, i),
        );

        let Some(first) = blocks[i].as_ref() else {
            continue;
        };
        // `log_tree_diff()`'s `for (;;)` loop under `-m` (log-tree.c:1146-1172) runs
        // `show_log()` once per parent with no `graph_update()` in between, so the
        // records after the first find the graph already padded, and
        // `graph_show_commit()` draws them a padding row instead of the commit row
        // (graph.c:1864-1872); the separator in front of each is `show_log()`'s own.
        for record in std::iter::once(first).chain(first.more.iter()) {
            let text: &[u8] = &record.text;
            // `show_log()`'s own lines, `msgbuf`, the terminator, and the diff
            // `log_tree_diff_flush()` writes after them.
            let msg_end = record.msg_len.min(text.len());
            let head = &text[..record.head_len.min(msg_end)];
            let msg = &text[head.len()..msg_end];
            let term = text.get(msg_end).filter(|_| record.term);
            let diff = &text[(msg_end + usize::from(term.is_some())).min(text.len())..];

            // `show_log()` prints the record separator *after* the next commit has been
            // through `graph_update()`, and puts that commit's padding row in front of
            // it whenever the previous record ended in a newline — otherwise the gap
            // would read as a hole in the graph. The row is git's `graph_padding_line()`,
            // which also marks the state as padded so the commit row below it does not
            // mistake the collapse it interrupted for its own.
            if let (Some(prev), Some(sep)) = (prev_message, separator) {
                if sep == b'\n' && prev.ends_with(b"\n") {
                    out.extend_from_slice(&graph.padding_line_before_record());
                }
                out.push(sep);
            }
            prev_message = Some(msg);

            // `graph_show_commit()` drains every row that comes *before* the commit
            // row onto lines of its own — the `...` skip row, and the expansion rows
            // an octopus merge needs — so that the commit's text lands on the row
            // carrying its `*`.
            while matches!(graph.state, GraphState::Skip | GraphState::PreCommit | GraphState::PreRoot) {
                out.extend_from_slice(&graph.next_line());
                out.push(b'\n');
            }

            // `show_log()` hands only `msgbuf` to `graph_show_commit_msg()`;
            // everything after it — the blank line fencing the diff off, and the diff
            // itself — is written by `log_tree_diff_flush()` through the diff prefix
            // callback, which is `graph_padding_line()` (graph.c:329-342). The graph's
            // remaining rows are therefore drained *between* the two, not after the
            // whole record: a commit under a collapse prints `|/` on a row of its own
            // and its diff on the padded rows below it.
            let msg_nl = msg.ends_with(b"\n");
            if !head.is_empty() || !msg.is_empty() {
                out.extend_from_slice(&record.lead);
            }
            graph_write_message(&mut out, &mut graph, head, msg);

            // Rows the commit's message did not consume: the `|\` of a merge and the
            // `|/` of a collapse both appear on lines of their own. `graph_show_commit_msg()`
            // opens a line for them when the message did not end in one, then
            // `graph_show_remainder()` puts a newline *between* the rows only — the
            // trailing one comes back at the end, and only for a message that was newline
            // terminated (graph.c:1989-2010). A collapse needs at most one row per column,
            // so the bound below can only trip on a bug here — failing beats hanging the
            // caller.
            if graph.state != GraphState::Padding {
                if !msg_nl {
                    out.push(b'\n');
                }
                let mut guard = graph.columns.len() + graph.new_columns.len() + graph.num_parents + 8;
                loop {
                    out.extend_from_slice(&graph.next_line());
                    if graph.state == GraphState::Padding {
                        break;
                    }
                    out.push(b'\n');
                    guard -= 1;
                    if guard == 0 {
                        crate::git_fatal!("--graph failed to settle the commit graph");
                    }
                }
                if msg_nl {
                    out.push(b'\n');
                }
            }

            // ```c
            // if (opt->use_terminator && !commit_format_is_empty(opt->commit_format)) {
            //         if (!opt->missing_newline)
            //                 graph_show_padding(opt->graph);
            //         putc(opt->diffopt.line_termination, opt->diffopt.file);
            // }
            // ```
            //
            // (log-tree.c:916-920.) A terminator format closes the record ahead of
            // the diff, with a padding row in front of the terminator when `msgbuf`
            // ended in a newline: an empty line would read as a hole in the graph.
            if let Some(&term) = term {
                if msg_nl {
                    out.extend_from_slice(&graph.next_line());
                }
                out.push(term);
            }

            if !diff.is_empty() {
                let split = text.len() - diff.len();
                let bare: Vec<(usize, usize)> =
                    record.bare.iter().map(|&(s, e)| (s - split, e - split)).collect();
                graph_write_lines(&mut out, &mut graph, diff, &bare, bare_out);
            }
        }
    }
    Ok(out)
}

/// One record's text, split where `show_log()` hands over to `log_tree_diff_flush()`.
pub(super) struct GraphBlock {
    /// Everything the record prints, message and diff together.
    text: Vec<u8>,
    /// Where `msgbuf` begins: the lines before it are `show_log()`'s own, each
    /// followed by a graph row whatever comes next (see [`graph_write_message`]).
    head_len: usize,
    /// Where `msgbuf` ends — what `graph_show_commit_msg()` receives, and after
    /// which the graph's remaining rows are drained. The rest is the terminator
    /// and diff output, which git prefixes with `graph_padding_line()` instead.
    msg_len: usize,
    /// Whether `text[msg_len]` is the record terminator `show_log()` prints
    /// before the diff (log-tree.c:916-920).
    term: bool,
    /// The spans of `text`, all past `msg_len`, holding a combined patch's bare
    /// `printf()` lines (combine-diff.c:971, :1150): git writes them without
    /// `diff_line_prefix()`, so no padding row is drawn in front of them and the
    /// graph does not advance.
    bare: Vec<(usize, usize)>,
    /// The per-parent records `-m` prints after this one for the same merge
    /// (log-tree.c:1146-1172), drawn under the one `graph_update()` the commit got.
    more: Vec<GraphBlock>,
    /// What a `-m` record after the first prints ahead of its padding row: the
    /// `--line-prefix` `graph_show_commit()` writes before it calls
    /// `graph_show_padding()`, which writes its own (graph.c:1859, 1869-1871).
    lead: Vec<u8>,
}

impl GraphBlock {
    /// A record with no diff and no head lines, so only its terminator, when
    /// `term` says its last byte is one, follows the message.
    pub(super) fn message_only(text: Vec<u8>, term: bool) -> Self {
        GraphBlock {
            head_len: 0,
            msg_len: text.len() - usize::from(term),
            term,
            text,
            bare: Vec::new(),
            more: Vec::new(),
            lead: Vec::new(),
        }
    }
}

/// File `block`, a record of `nodes[ni]` or `None` for one that printed nothing,
/// in that node's slot of `blocks`. A per-parent `-m` record after the merge's
/// first printed one joins it as [`GraphBlock::more`], and a node that reached no
/// record at all (every parent rejected by `-S`/`-G`) is a slot that printed nothing.
fn push_graph_block(
    blocks: &mut Vec<Option<GraphBlock>>,
    ni: usize,
    block: Option<GraphBlock>,
    line_prefix: &[u8],
) {
    while blocks.len() < ni {
        blocks.push(None);
    }
    match blocks.get_mut(ni) {
        None => blocks.push(block),
        Some(slot) => match (slot.as_mut(), block) {
            (Some(shown), Some(mut block)) => {
                block.lead = line_prefix.to_vec();
                shown.more.push(block);
            }
            (None, block @ Some(_)) => *slot = block,
            (_, None) => {}
        },
    }
}

/// Write `buf` line by line, each line behind the graph row that belongs in front
/// of it — `graph_show_strbuf()` (graph.c:1622) for a message, the diff prefix
/// callback for everything after it. Both draw one row per line and neither adds a
/// newline the buffer did not already carry.
///
/// A line that opens one of the `bare` spans of `buf` gets no row: the diff
/// prefix callback is never asked for it. Its span in `out` goes to `bare_out`.
/// `graph_show_commit()`'s row, then `show_log()`'s own lines (`head`) and
/// `graph_show_strbuf()` (graph.c:1948-1973) over `msgbuf` (`msg`).
///
/// Each line of `head` — the `commit` line, a signature report line, `log size
/// <n>` — is followed by `graph_show_oneline()` whatever comes next (log-tree.c:576,
/// :834, :903). `msgbuf` is walked with `strchr()`, so a line break past a NUL is
/// never found and everything from that line to the end is written in one piece,
/// and no graph row is drawn in front of a line that begins with a NUL — a record
/// converted into UTF-16 or UTF-32 is laid out by its newline bytes only up to its
/// first NUL.
fn graph_write_message(out: &mut Vec<u8>, graph: &mut Graph, head: &[u8], msg: &[u8]) {
    out.extend_from_slice(&graph.next_line());
    let mut rest = head;
    while let Some(nl) = rest.iter().position(|&b| b == b'\n') {
        out.extend_from_slice(&rest[..=nl]);
        out.extend_from_slice(&graph.next_line());
        rest = &rest[nl + 1..];
    }
    out.extend_from_slice(rest);
    let mut p = 0;
    while p < msg.len() {
        let rest = &msg[p..];
        let c_str = &rest[..rest.iter().position(|&b| b == 0).unwrap_or(rest.len())];
        let Some(nl) = c_str.iter().position(|&b| b == b'\n') else {
            out.extend_from_slice(rest);
            break;
        };
        out.extend_from_slice(&rest[..=nl]);
        p += nl + 1;
        if msg.get(p).is_some_and(|&b| b != 0) {
            out.extend_from_slice(&graph.next_line());
        }
    }
}

fn graph_write_lines(
    out: &mut Vec<u8>,
    graph: &mut Graph,
    buf: &[u8],
    bare: &[(usize, usize)],
    bare_out: &mut Vec<(usize, usize)>,
) {
    let ends_nl = buf.ends_with(b"\n");
    let mut lines: Vec<&[u8]> = buf.split(|&b| b == b'\n').collect();
    if ends_nl {
        lines.pop();
    }
    let mut at = 0;
    for (j, line) in lines.iter().enumerate() {
        let is_bare = bare.iter().any(|&(s, _)| s == at);
        let start = out.len();
        if !is_bare {
            out.extend_from_slice(&graph.next_line());
        }
        out.extend_from_slice(line);
        if ends_nl || j + 1 < lines.len() {
            out.push(b'\n');
        }
        if is_bare {
            bare_out.push((start, out.len()));
        }
        at += line.len() + 1;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GraphState {
    Padding,
    /// The previous commit's rows were cut short, so git marks the gap with `...`.
    Skip,
    /// An expansion row that opens space around an octopus merge.
    PreCommit,
    /// The ` \` row joining an indented visual root to the column above it.
    PreRoot,
    Commit,
    PostMerge,
    Collapsing,
}

/// A branch line and the palette index it is drawn in — git's `struct column`.
#[derive(Clone, Copy)]
struct GraphColumn {
    id: ObjectId,
    color: usize,
    /// `column::is_merge_parent` (graph.c:63-72): the column was opened for a
    /// non-first parent of a merge, so the commit it leads to is already joined
    /// to that merge by an edge and is never indented as a visual root. The first
    /// parent inherits the merge's own column and is not marked.
    is_merge_parent: bool,
}

/// What `graph_peek_next_visible()` (graph.c:986-1004) learns from the lookahead
/// buffer `get_revision()` fills with the next commits it will return: whether
/// a commit follows, whether that commit already owns a column, and whether it
/// is itself a visual-root candidate with yet another commit after it.
#[derive(Default)]
struct GraphLookaheadFlags {
    is_next_visible: bool,
    is_next_visual_root: bool,
    next_has_column: bool,
}

/// One entry of git's graph lookahead buffer (`git_graph::lookahead`,
/// graph.c:330-336): a commit `get_revision()` has already fetched and will
/// return next, with the answer `graph_is_visual_root_candidate()` gives for it.
#[derive(Clone, Copy)]
pub(super) struct GraphPeek {
    pub(super) id: ObjectId,
    pub(super) visual_root_candidate: bool,
}

/// A row under construction. The visible width is tracked separately from the
/// buffer because the color escapes occupy bytes but no columns, and every row of
/// a commit is padded to the same *visible* width so the text to its right aligns.
struct GraphLine {
    buf: Vec<u8>,
    width: usize,
}

impl GraphLine {
    fn new() -> Self {
        GraphLine { buf: Vec::new(), width: 0 }
    }

    fn addch(&mut self, c: u8) {
        self.buf.push(c);
        self.width += 1;
    }

    /// Every graph row for one commit is the same width, so text to its right lines up.
    fn pad_to(&mut self, width: usize) {
        while self.width < width {
            self.addch(b' ');
        }
    }
}

/// git's `graph.c` column state machine, ported for any number of parents —
/// two-way merges, octopus merges, and the left/right-skewed layouts alike.
///
/// The port follows `graph.c` function for function: [`Graph::update`] is
/// `graph_update()`, [`Graph::update_columns`] is `graph_update_columns()`, and
/// each `*_line` method is the matching `graph_output_*_line()`, truncation
/// under `--graph-lane-limit=<n>` included.
struct Graph {
    /// `revs->graph_max_lanes`: `--graph-lane-limit=<n>`, 0 (or less) for none.
    max_lanes: i64,
    /// Columns as of the previous commit.
    columns: Vec<GraphColumn>,
    /// Columns as of the current commit.
    new_columns: Vec<GraphColumn>,
    /// Screen-slot to new-column index, `-1` for an empty slot. Sized at
    /// `2 * column_capacity` like git's array, with `mapping_size` the live
    /// prefix — the slots past it keep their stale values, which the commit row
    /// reads back out of `old_mapping`.
    mapping: Vec<i32>,
    old_mapping: Vec<i32>,
    mapping_size: usize,
    column_capacity: usize,
    commit: ObjectId,
    /// `--boundary`: the current commit is an excluded ancestor, drawn `o`.
    boundary: bool,
    /// `graph_output_commit_char()`'s glyph for the current commit: `o` for a
    /// boundary, else `get_revision_mark(revs, commit)[0]` — `=` for a
    /// patch-equivalent commit, `<`/`>` under `--left-right`, and otherwise the
    /// `*` that `revs->graph` itself answers.
    commit_char: u8,
    /// The current commit's parents, in order — the post-merge row draws one edge
    /// per parent and takes each edge's color from that parent's column.
    parents: Vec<ObjectId>,
    num_parents: usize,
    width: usize,
    /// The next expansion row to print while in [`GraphState::PreCommit`].
    expansion_row: usize,
    state: GraphState,
    prev_state: GraphState,
    /// The column this commit sits in, or `columns.len()` when no column was
    /// following it yet.
    commit_index: usize,
    prev_commit_index: usize,
    /// Which merge layout to draw: 0 when the first parent is already in a column
    /// left of the merge (the left-skewed `|/| | |` form), 1 otherwise. `-1` while
    /// the layout for the current commit has not been chosen yet.
    merge_layout: i32,
    /// Columns this commit added, which is what decides whether the edges right of
    /// a merge are drawn `\` or `|`.
    edges_added: i32,
    prev_edges_added: i32,
    /// `log.graphColors`, with the reset appended; the last index means "uncolored".
    colors: Vec<String>,
    /// The color the next column to be opened is assigned, cycling through `colors`.
    default_column_color: usize,
    want_color: bool,
    /// `revs->no_graph_indent`: `--no-graph-indent` or `log.graphIndent=false`.
    no_graph_indent: bool,
    /// `git_graph::is_visual_root` (graph.c:339-343): the current commit has no
    /// interesting parent and something unrelated follows it, so its row is
    /// indented to keep the two from reading as parent and child.
    is_visual_root: bool,
    /// `git_graph::visual_root_depth` (graph.c:345-349): how many visual roots
    /// in a row ended with this one; each is indented one lane further.
    visual_root_depth: u32,
    /// `git_graph::visual_root_cascade` (graph.c:351-356): the run of adjacent
    /// visual roots started unindented, so every depth is one lane less.
    visual_root_cascade: bool,
    /// `git_graph::commit_in_columns` (graph.c:358-362): the current commit was
    /// already following a column when it was reached.
    commit_in_columns: bool,
}

/// `graph_init()`'s starting column capacity; grown by doubling.
const GRAPH_COLUMN_CAPACITY: usize = 30;

impl Graph {
    fn new(colors: Vec<String>, want_color: bool, max_lanes: i64, no_graph_indent: bool) -> Self {
        // git starts one short of the wrap point, because the first column opened
        // always increments first — which lands the first branch line on index 0.
        let default_column_color = colors.len().saturating_sub(2);
        Graph {
            max_lanes,
            boundary: false,
            commit_char: b'*',
            columns: Vec::new(),
            new_columns: Vec::new(),
            mapping: vec![-1; 2 * GRAPH_COLUMN_CAPACITY],
            old_mapping: vec![-1; 2 * GRAPH_COLUMN_CAPACITY],
            mapping_size: 0,
            column_capacity: GRAPH_COLUMN_CAPACITY,
            commit: ObjectId::null(gix::hash::Kind::Sha1),
            parents: Vec::new(),
            num_parents: 0,
            width: 0,
            expansion_row: 0,
            state: GraphState::Padding,
            prev_state: GraphState::Padding,
            commit_index: 0,
            prev_commit_index: 0,
            merge_layout: 0,
            edges_added: 0,
            prev_edges_added: 0,
            colors,
            default_column_color,
            want_color,
            no_graph_indent,
            is_visual_root: false,
            visual_root_depth: 0,
            visual_root_cascade: false,
            commit_in_columns: false,
        }
    }

    /// `graph_needs_truncation()` (graph.c:320-327): whether `lane` lies past
    /// `--graph-lane-limit`. A value of 0 or less is no limit; a lane of -1 (git's
    /// "not found" from `graph_find_new_column_by_commit()`) never is.
    fn needs_truncation(&self, lane: isize) -> bool {
        self.max_lanes > 0 && lane as i64 >= self.max_lanes
    }

    /// Append `s` — git's `graph_line_addstr()`.
    fn addstr(line: &mut GraphLine, s: &[u8]) {
        for ch in s {
            line.addch(*ch);
        }
    }

    /// The index that means "emit no escapes" — git's `column_colors_max`, which is
    /// also where the reset lives.
    fn uncolored(&self) -> usize {
        self.colors.len() - 1
    }

    /// git's `graph_get_current_column_color`: the color a newly opened column takes,
    /// or the uncolored sentinel when this run is not coloring at all.
    fn current_column_color(&self) -> usize {
        if self.want_color {
            self.default_column_color
        } else {
            self.uncolored()
        }
    }

    /// git's `graph_increment_column_color`: `(default + 1) % column_colors_max`.
    ///
    /// A `log.graphColors` whose every entry was rejected (or that is empty)
    /// leaves the parse holding only the reset, so `column_colors_max` is 0 and
    /// git's modulo is a division by zero — C's undefined behaviour, which the
    /// counter's value never escapes anyway: `graph_line_write_column` paints a
    /// column only when `color < column_colors_max`, and nothing is below zero.
    /// Leave the counter alone in that case rather than divide; the graph comes
    /// out uncolored either way, which is what git prints.
    fn increment_column_color(&mut self) {
        let max = self.uncolored();
        if max > 0 {
            self.default_column_color = (self.default_column_color + 1) % max;
        }
    }

    /// git's `graph_find_commit_color`: a commit that already owns a column keeps its
    /// color across the row, so a branch line does not change color as it descends.
    fn commit_color(&self, id: ObjectId) -> usize {
        self.columns
            .iter()
            .find(|c| c.id == id)
            .map_or_else(|| self.current_column_color(), |c| c.color)
    }

    /// Draw one branch-line character in its column's color — git's
    /// `graph_line_write_column`.
    fn write_column(&self, line: &mut GraphLine, col: &GraphColumn, ch: u8) {
        let uncolored = self.uncolored();
        if col.color < uncolored {
            line.buf.extend_from_slice(self.colors[col.color].as_bytes());
        }
        line.addch(ch);
        if col.color < uncolored {
            line.buf.extend_from_slice(self.colors[uncolored].as_bytes());
        }
    }

    /// `graph_update_state()`: remember the row that was just drawn, since the next
    /// row's shape depends on it.
    fn update_state(&mut self, s: GraphState) {
        self.prev_state = self.state;
        self.state = s;
    }

    /// `graph_ensure_capacity()`: the mapping arrays are twice the column capacity,
    /// which doubles until it covers the columns the next commit can need.
    fn ensure_capacity(&mut self, num_columns: usize) {
        if self.column_capacity >= num_columns {
            return;
        }
        while self.column_capacity < num_columns {
            self.column_capacity *= 2;
        }
        self.mapping.resize(2 * self.column_capacity, -1);
        self.old_mapping.resize(2 * self.column_capacity, -1);
    }

    fn find_new_column_by_commit(&self, id: ObjectId) -> Option<usize> {
        self.new_columns.iter().position(|c| c.id == id)
    }

    /// `graph_num_dashed_parents()`: the parents an octopus merge reaches with a
    /// horizontal `-` run, which is one less when the merge skews left.
    fn num_dashed_parents(&self) -> i32 {
        self.num_parents as i32 + self.merge_layout - 3
    }

    /// `graph_num_expansion_rows()`: two rows per dashed parent, to open the space
    /// the octopus merge's edges need.
    fn num_expansion_rows(&self) -> i32 {
        self.num_dashed_parents() * 2
    }

    /// `graph_needs_pre_commit_line()`: an octopus merge with a branch line to its
    /// right needs its expansion rows drawn before the commit row.
    fn needs_pre_commit_line(&self) -> bool {
        self.num_parents >= 3
            && (self.commit_index as isize) < self.columns.len() as isize - 1
            && (self.expansion_row as i32) < self.num_expansion_rows()
    }

    /// `graph_is_mapping_correct()`: every branch line is at its target column, so
    /// nothing is left to collapse.
    fn mapping_correct(&self) -> bool {
        self.mapping[..self.mapping_size]
            .iter()
            .enumerate()
            .all(|(i, &t)| t < 0 || t == (i as i32) / 2)
    }

    /// `graph_peek_next_visible()` (graph.c:986-1004): read the lookahead buffer.
    /// `lookahead` holds at most the two commits `get_revision()` prefetched.
    fn peek_next_visible(&self, lookahead: &[GraphPeek]) -> GraphLookaheadFlags {
        let mut flags = GraphLookaheadFlags::default();
        let Some(next) = lookahead.first() else {
            return flags;
        };
        flags.is_next_visible = true;
        flags.next_has_column = self.find_new_column_by_commit(next.id).is_some();
        if next.visual_root_candidate && lookahead.len() >= 2 {
            flags.is_next_visual_root = true;
        }
        flags
    }

    /// `graph_is_visual_root()` (graph.c:943-981): a candidate is a real visual
    /// root unless a merge already reaches it by an edge, unless nothing follows
    /// it, and unless the next commit has a column of its own (so it is drawn
    /// beside this one rather than under it) — the last only while no run of
    /// visual roots is in progress.
    fn is_visual_root_now(&self, candidate: bool, flags: &GraphLookaheadFlags) -> bool {
        candidate
            && !(self.commit_in_columns && self.columns[self.commit_index].is_merge_parent)
            && flags.is_next_visible
            && (!flags.next_has_column || self.visual_root_depth > 0)
    }

    /// `graph_needs_pre_root_line()` (graph.c:1006-1011): an indented visual root
    /// that a column was already leading to needs a `\` row joining the two.
    fn needs_pre_root_line(&self) -> bool {
        self.commit_in_columns
            && self.is_visual_root
            && !self.columns.is_empty()
            && !self.visual_root_cascade
            && !self.no_graph_indent
    }

    /// The indentation `graph_output_commit_line()` (graph.c:1353-1366) puts in
    /// front of a visual root's commit character: one lane per depth, less the
    /// unindented first root of a cascade, wrapping after four lanes.
    fn visual_root_padding(&self) -> usize {
        if !self.is_visual_root || self.no_graph_indent {
            return 0;
        }
        let depth = self.visual_root_depth - u32::from(self.visual_root_cascade);
        (depth % 4) as usize * 2
    }

    /// `graph_update()` (graph.c:1011-1110). `visual_root_candidate` is
    /// `graph_is_visual_root_candidate()` (graph.c:930-941) for this commit, and
    /// `lookahead` the commits `get_revision()` prefetched behind it
    /// (revision.c:4777-4793).
    fn update(
        &mut self,
        id: ObjectId,
        parents: &[ObjectId],
        boundary: bool,
        commit_char: u8,
        visual_root_candidate: bool,
        lookahead: &[GraphPeek],
    ) {
        self.commit = id;
        self.boundary = boundary;
        self.commit_char = commit_char;
        self.parents = parents.to_vec();
        self.num_parents = parents.len();
        self.prev_commit_index = self.commit_index;
        self.update_columns();

        let flags = self.peek_next_visible(lookahead);
        self.is_visual_root = self.is_visual_root_now(visual_root_candidate, &flags);
        if self.is_visual_root {
            // A visual root followed by another one is left unindented and
            // starts the cascade.
            if self.visual_root_depth == 0 && flags.is_next_visual_root {
                self.visual_root_cascade = true;
            }
            // The cascade wraps after four lanes. When it wraps back to the first
            // lane and the next commit is not a visual root, stop cascading so
            // this one is indented rather than lined up above it.
            if !flags.is_next_visual_root
                && self.visual_root_depth != 0
                && self.visual_root_depth % 4 == 0
            {
                self.visual_root_cascade = false;
            }
            self.visual_root_depth += 1;
        } else {
            self.visual_root_depth = 0;
            self.visual_root_cascade = false;
        }

        self.expansion_row = 0;
        // `graph_update()` assigns the state directly rather than through
        // `graph_update_state()`: no line was drawn for the state being left, so
        // `prev_state` must keep describing the last row actually printed.
        self.state = if self.state != GraphState::Padding {
            // The previous commit never reached padding, so part of the graph is
            // missing and git marks the gap.
            GraphState::Skip
        } else if self.needs_pre_root_line() {
            GraphState::PreRoot
        } else if self.needs_pre_commit_line() {
            GraphState::PreCommit
        } else {
            GraphState::Commit
        };
    }

    /// `graph_insert_into_new_columns()`: record `id` in the new column list
    /// (reusing its column when it is already there) and point a screen slot at it.
    /// `idx` is the column the current commit occupies when `id` is one of its
    /// parents, and `-1` for a column merely passing through.
    fn insert_into_new_columns(&mut self, id: ObjectId, idx: i32) {
        // The layout before the first parent picks it: `-1` while inserting the
        // first parent of a merge, set for every later one (graph.c:652-656).
        let initial_merge_layout = self.merge_layout;
        let i = match self.find_new_column_by_commit(id) {
            Some(i) => i,
            None => {
                let color = self.commit_color(id);
                self.new_columns.push(GraphColumn { id, color, is_merge_parent: false });
                self.new_columns.len() - 1
            }
        };

        let mapping_idx: isize;
        if self.num_parents > 1 && idx > -1 && self.merge_layout == -1 {
            // The first parent of a merge picks the layout: 0 when that parent
            // already sits in a column left of the merge (the edges fuse and one
            // less column is added), 1 when it does not.
            let dist = idx - i as i32;
            let shift = if dist > 1 { 2 * dist - 3 } else { 1 };
            self.merge_layout = i32::from(dist <= 0);
            self.edges_added = self.num_parents as i32 + self.merge_layout - 2;
            mapping_idx = self.width as isize + (self.merge_layout as isize - 1) * shift as isize;
            self.width += 2 * self.merge_layout as usize;
        } else if self.edges_added > 0
            && self.width >= 2
            && i as i32 == self.mapping[self.width - 2]
        {
            // Columns were added by a merge but this one was found in the last
            // existing column, so the two edges join immediately.
            mapping_idx = self.width as isize - 2;
            self.edges_added = -1;
        } else {
            mapping_idx = self.width as isize;
            self.width += 2;
        }

        if let Some(slot) = usize::try_from(mapping_idx).ok().and_then(|k| self.mapping.get_mut(k)) {
            *slot = i as i32;
        }

        // A non-first parent of a merge (graph.c:708-712).
        if self.num_parents > 1 && initial_merge_layout >= 0 && idx > -1 {
            self.new_columns[i].is_merge_parent = true;
        }
    }

    /// `graph_update_columns()`: roll the column state forward one commit, deciding
    /// which lanes the next row carries and where each of them is heading.
    fn update_columns(&mut self) {
        std::mem::swap(&mut self.columns, &mut self.new_columns);
        self.new_columns.clear();

        let num_columns = self.columns.len();
        let max_new_columns = num_columns + self.num_parents;
        self.ensure_capacity(max_new_columns);

        self.mapping_size = 2 * max_new_columns;
        for slot in self.mapping.iter_mut().take(self.mapping_size) {
            *slot = -1;
        }

        self.width = 0;
        self.prev_edges_added = self.edges_added;
        self.edges_added = 0;

        let mut seen_this = false;
        let mut is_commit_in_columns = true;
        for i in 0..=num_columns {
            let col_commit = if i == num_columns {
                if seen_this {
                    break;
                }
                is_commit_in_columns = false;
                self.commit
            } else {
                self.columns[i].id
            };

            if col_commit == self.commit {
                seen_this = true;
                self.commit_index = i;
                self.merge_layout = -1;
                for parent in self.parents.clone() {
                    // A merge fans out, and a commit no column was following starts a
                    // fresh line: both open a lane that gets the next color in the cycle.
                    if self.num_parents > 1 || !is_commit_in_columns {
                        self.increment_column_color();
                    }
                    self.insert_into_new_columns(parent, i as i32);
                }
                // A commit occupies at least two screen slots even with no parents.
                if self.num_parents == 0 {
                    self.width += 2;
                }
            } else {
                self.insert_into_new_columns(col_commit, -1);
                // A column passing through keeps its merge-parent mark until the
                // commit it leads to is reached (graph.c:804-812).
                if self.columns[i].is_merge_parent {
                    if let Some(j) = self.find_new_column_by_commit(col_commit) {
                        self.new_columns[j].is_merge_parent = true;
                    }
                }
            }
        }
        self.commit_in_columns = is_commit_in_columns;

        // "If graph_max_lanes is set, cap the width": `| ` per lane plus the `~ `
        // truncation mark (graph.c:708-718).
        if self.max_lanes > 0 {
            let max_width = (self.max_lanes * 2 + 2) as usize;
            if self.width > max_width {
                self.width = max_width;
            }
        }

        while self.mapping_size > 1 && self.mapping[self.mapping_size - 1] < 0 {
            self.mapping_size -= 1;
        }
    }

    fn next_line(&mut self) -> Vec<u8> {
        let mut line = GraphLine::new();
        match self.state {
            GraphState::Padding => self.padding_line(&mut line),
            GraphState::Skip => self.skip_line(&mut line),
            GraphState::PreCommit => self.pre_commit_line(&mut line),
            GraphState::PreRoot => self.pre_root_line(&mut line),
            GraphState::Commit => self.commit_line(&mut line),
            GraphState::PostMerge => self.post_merge_line(&mut line),
            GraphState::Collapsing => self.collapsing_line(&mut line),
        }
        line.pad_to(self.width);
        line.buf
    }

    /// `graph_padding_line()` (graph.c:1480): the row printed in front of the
    /// newline separating two records. It runs after the next commit's
    /// `graph_update()`, so while that commit still waits in
    /// [`GraphState::Commit`] the row draws the columns as they stood *before* it,
    /// widening the octopus merge's own column to cover the dashes its commit row
    /// is about to carry. In any other state git falls through to that state's
    /// ordinary row, which advances the state machine as usual.
    fn padding_line_before_record(&mut self) -> Vec<u8> {
        if self.state != GraphState::Commit {
            return self.next_line();
        }
        let mut line = GraphLine::new();
        for (i, col) in self.columns.iter().enumerate() {
            if self.needs_truncation(i as isize) {
                Self::addstr(&mut line, b"~ ");
                break;
            }
            self.write_column(&mut line, col, b'|');
            if col.id == self.commit && self.num_parents > 2 {
                for _ in 0..(self.num_parents - 2) * 2 {
                    line.addch(b' ');
                }
            } else {
                line.addch(b' ');
            }
        }
        line.pad_to(self.width);
        // git records the padded row so the commit row below it is not read as the
        // continuation of a collapse.
        self.prev_state = GraphState::Padding;
        line.buf
    }

    /// `graph_output_padding_line()`: every branch line carries straight down.
    fn padding_line(&mut self, line: &mut GraphLine) {
        for (i, col) in self.new_columns.iter().enumerate() {
            if self.needs_truncation(i as isize) {
                Self::addstr(line, b"~ ");
                break;
            }
            self.write_column(line, col, b'|');
            line.addch(b' ');
        }
    }

    /// `graph_output_skip_line()`: the previous commit never finished its rows, so
    /// git marks the gap and picks up where the new commit needs to start.
    fn skip_line(&mut self, line: &mut GraphLine) {
        for ch in b"..." {
            line.addch(*ch);
        }
        if self.needs_pre_commit_line() {
            self.update_state(GraphState::PreCommit);
        } else {
            self.update_state(GraphState::Commit);
        }
    }

    /// `graph_output_pre_commit_line()`: widen the space around an octopus merge,
    /// one row at a time, so its dashed edges have room. Only reached with three or
    /// more parents.
    fn pre_commit_line(&mut self, line: &mut GraphLine) {
        let mut seen_this = false;
        for i in 0..self.columns.len() {
            let col = self.columns[i];
            if col.id == self.commit {
                seen_this = true;
                self.write_column(line, &col, b'|');
                for _ in 0..self.expansion_row {
                    line.addch(b' ');
                }
            } else if seen_this && self.needs_truncation(i as isize) {
                Self::addstr(line, b"~ ");
                break;
            } else if seen_this && self.expansion_row == 0 {
                // First expansion row: a branch line that the previous commit's
                // post-merge row drew as `\` keeps going as `\` here.
                if self.prev_state == GraphState::PostMerge && self.prev_commit_index < i {
                    self.write_column(line, &col, b'\\');
                } else {
                    self.write_column(line, &col, b'|');
                }
            } else if seen_this {
                self.write_column(line, &col, b'\\');
            } else {
                self.write_column(line, &col, b'|');
            }
            line.addch(b' ');
        }

        self.expansion_row += 1;
        if !self.needs_pre_commit_line() {
            self.update_state(GraphState::Commit);
        }
    }

    /// `graph_output_pre_root_line()` (graph.c:1738-1760): the row above an
    /// indented visual root, bending the column that leads to it one place right
    /// with ` \` while every other column carries straight down.
    fn pre_root_line(&mut self, line: &mut GraphLine) {
        for i in 0..self.columns.len() {
            let col = self.columns[i];
            if col.id == self.commit {
                line.addch(b' ');
                self.write_column(line, &col, b'\\');
            } else {
                self.write_column(line, &col, b'|');
            }
            line.addch(b' ');
        }
        self.update_state(GraphState::Commit);
    }

    /// `graph_draw_octopus_merge()`: the horizontal `-`…`.` run that reaches the
    /// parents beyond the first two. Each dash takes the color of the lane the edge
    /// under it will collapse to, which the mapping — not `new_columns` order —
    /// knows.
    fn draw_octopus_merge(&self, line: &mut GraphLine) {
        let dashed_parents = self.num_dashed_parents();
        for i in 0..dashed_parents {
            let slot = (self.commit_index + i as usize + 2) * 2;
            let Some(col) = self
                .mapping
                .get(slot)
                .and_then(|&j| usize::try_from(j).ok())
                .and_then(|j| self.new_columns.get(j))
                .copied()
            else {
                continue;
            };
            self.write_column(line, &col, b'-');
            // The commit is at `commit_index`; each dash pair is one lane further.
            if self.needs_truncation((self.commit_index + 1 + i as usize) as isize) {
                Self::addstr(line, b"~ ");
                break;
            }
            self.write_column(line, &col, if i == dashed_parents - 1 { b'.' } else { b'-' });
        }
    }

    /// `graph_output_commit_line()`: the row carrying the commit's mark.
    fn commit_line(&mut self, line: &mut GraphLine) {
        let mut seen_this = false;
        let num_columns = self.columns.len();
        for i in 0..=num_columns {
            let col_commit = if i == num_columns {
                if seen_this {
                    break;
                }
                self.commit
            } else {
                self.columns[i].id
            };

            if col_commit == self.commit {
                seen_this = true;
                // An indented visual root: the padding widens every later row of
                // this commit too (graph.c:1353-1366).
                let padding = self.visual_root_padding();
                for _ in 0..padding {
                    line.addch(b' ');
                }
                self.width += padding;
                // `graph_output_commit_char()`: a boundary commit is drawn as a
                // hollow `o`, and every other commit as the character
                // `get_revision_mark()` answers for it.
                line.addch(if self.boundary { b'o' } else { self.commit_char });
                if self.needs_truncation(i as isize) {
                    line.addch(b' ');
                    break;
                }
                if self.num_parents > 2 {
                    self.draw_octopus_merge(line);
                }
            } else if self.needs_truncation(i as isize) {
                Self::addstr(line, b"~ ");
                break;
            } else if seen_this && self.edges_added > 1 {
                self.write_column(line, &self.columns[i], b'\\');
            } else if seen_this && self.edges_added == 1 {
                // A right-skewed two-way merge or a left-skewed three-way one:
                // there is no expansion row, so this is the commit's first row and
                // a `\` coming out of the previous post-merge row keeps its shape.
                if self.prev_state == GraphState::PostMerge
                    && self.prev_edges_added > 0
                    && self.prev_commit_index < i
                {
                    self.write_column(line, &self.columns[i], b'\\');
                } else {
                    self.write_column(line, &self.columns[i], b'|');
                }
            } else if self.prev_state == GraphState::Collapsing
                && self.old_mapping.get(2 * i + 1).copied().unwrap_or(-1) == i as i32
                && self.mapping.get(2 * i).copied().unwrap_or(-1) < i as i32
            {
                self.write_column(line, &self.columns[i], b'/');
            } else {
                self.write_column(line, &self.columns[i], b'|');
            }
            line.addch(b' ');
        }

        // A merge over the limit still needs its post-merge row when the first
        // parent's lane is visible; with that lane truncated too, the row would only
        // be padding (graph.c:1117-1151).
        if self.num_parents > 1 {
            let first_lane = self
                .parents
                .first()
                .and_then(|p| self.find_new_column_by_commit(*p))
                .map_or(-1, |lane| lane as isize);
            if !self.needs_truncation(self.commit_index as isize)
                || !self.needs_truncation(first_lane)
            {
                self.update_state(GraphState::PostMerge);
            } else if self.mapping_correct() {
                self.update_state(GraphState::Padding);
            } else {
                self.update_state(GraphState::Collapsing);
            }
        } else if self.mapping_correct() {
            self.update_state(GraphState::Padding);
        } else {
            self.update_state(GraphState::Collapsing);
        }
    }

    /// `graph_output_post_merge_line()`: the `|\`, `|\ \`, `/|\` … row under a merge,
    /// one character per parent in the color of the lane that parent took.
    fn post_merge_line(&mut self, line: &mut GraphLine) {
        /// git's `merge_chars`, indexed by how far along the merge fan the edge is.
        const MERGE_CHARS: [u8; 3] = [b'/', b'|', b'\\'];

        let first_parent = self.parents.first().copied();
        let mut parent_col: Option<GraphColumn> = None;
        let mut seen_this = false;
        let num_columns = self.columns.len();

        for i in 0..=num_columns {
            let col_commit = if i == num_columns {
                if seen_this {
                    break;
                }
                self.commit
            } else {
                self.columns[i].id
            };

            if col_commit == self.commit {
                seen_this = true;
                // The merge's own edges: one per parent, drawn from the column each
                // parent just took. `merge_layout` picks where in `merge_chars` the
                // run starts, so a left-skewed merge opens with `/`.
                let mut idx = self.merge_layout.clamp(0, 2) as usize;
                let mut truncated = false;
                for (j, parent) in self.parents.clone().into_iter().enumerate() {
                    let ch = MERGE_CHARS[idx];
                    match self.find_new_column_by_commit(parent) {
                        Some(p) => {
                            let col = self.new_columns[p];
                            self.write_column(line, &col, ch);
                        }
                        None => line.addch(ch),
                    }
                    // `j` counts parents, two to a lane, so it is halved to compare
                    // with `i`; past the last lane there is nothing to truncate.
                    if self.needs_truncation((j / 2 + i) as isize) && j / 2 + i <= num_columns {
                        if (j + i * 2) % 2 != 0 {
                            line.addch(b' ');
                        }
                        Self::addstr(line, b"~ ");
                        truncated = true;
                        break;
                    }
                    if idx == 2 {
                        // A truncated next lane would double the padding.
                        if self.needs_truncation(((j + 1) / 2 + i) as isize)
                            && j < self.num_parents - 1
                        {
                            Self::addstr(line, b"~ ");
                            truncated = true;
                            break;
                        } else if self.edges_added > 0 || j < self.num_parents - 1 {
                            line.addch(b' ');
                        }
                    } else {
                        idx += 1;
                    }
                }
                if truncated {
                    break;
                }
                if self.edges_added == 0 {
                    line.addch(b' ');
                }
            } else if self.needs_truncation(i as isize) {
                Self::addstr(line, b"~ ");
                break;
            } else if seen_this {
                if self.edges_added > 0 {
                    self.write_column(line, &self.columns[i], b'\\');
                } else {
                    self.write_column(line, &self.columns[i], b'|');
                }
                // Between two lanes with the next one truncated: no padding.
                if !self.needs_truncation(i as isize + 1) {
                    line.addch(b' ');
                }
            } else {
                self.write_column(line, &self.columns[i], b'|');
                // The gap left of a left-skewed merge is filled with the first
                // parent's `_` run once that parent's column has been passed.
                if self.merge_layout != 0 || i as isize != self.commit_index as isize - 1 {
                    match parent_col {
                        Some(col) => self.write_column(line, &col, b'_'),
                        None => line.addch(b' '),
                    }
                }
            }

            if Some(col_commit) == first_parent && i < num_columns {
                parent_col = Some(self.columns[i]);
            }
        }

        if self.mapping_correct() {
            self.update_state(GraphState::Padding);
        } else {
            self.update_state(GraphState::Collapsing);
        }
    }

    /// `graph_output_collapsing_line()`: move every branch line one step towards its
    /// target column, drawing `/` for a diagonal step and `_` for a horizontal run.
    fn collapsing_line(&mut self, line: &mut GraphLine) {
        std::mem::swap(&mut self.mapping, &mut self.old_mapping);
        for slot in self.mapping.iter_mut().take(self.mapping_size) {
            *slot = -1;
        }

        let mut horizontal_edge: i32 = -1;
        let mut horizontal_edge_target: i32 = -1;

        for i in 0..self.mapping_size {
            let target = self.old_mapping[i];
            if target < 0 {
                continue;
            }
            // `update_columns()` always inserts the leftmost column first, so a
            // branch's target is never to the right of where it is now.
            if (target as usize) * 2 == i {
                self.mapping[i] = target;
            } else if i >= 1 && self.mapping[i - 1] < 0 {
                // Nothing to the left: step one slot over.
                self.mapping[i - 1] = target;
                if horizontal_edge == -1 {
                    horizontal_edge = i as i32;
                    horizontal_edge_target = target;
                    // `target * 2 + 3` is the screen column the horizontal run starts at.
                    let mut j = (target as usize) * 2 + 3;
                    while (j as isize) < i as isize - 2 {
                        self.mapping[j] = target;
                        j += 2;
                    }
                }
            } else if i >= 1 && self.mapping[i - 1] == target {
                // Shares a parent with the line to its left; already drawn.
            } else if i >= 2 {
                // Cross over the unrelated line to the left, and claim the
                // horizontal edge so no other line moves sideways this row.
                self.mapping[i - 2] = target;
                if horizontal_edge == -1 {
                    horizontal_edge_target = target;
                    horizontal_edge = i as i32 - 1;
                    let mut j = (target as usize) * 2 + 3;
                    while (j as isize) < i as isize - 2 {
                        self.mapping[j] = target;
                        j += 2;
                    }
                }
            }
        }

        // The commit row of the *next* commit reads this row's mapping back out of
        // `old_mapping`, so it is copied before the drawing loop clears the spans
        // that must not continue.
        self.old_mapping[..self.mapping_size].copy_from_slice(&self.mapping[..self.mapping_size]);

        if self.mapping_size > 0 && self.mapping[self.mapping_size - 1] < 0 {
            self.mapping_size -= 1;
        }

        let mut used_horizontal = false;
        // Past the lane limit the row ends in `~ `, but the mapping keeps being
        // updated so the next row still knows where every line is heading.
        let mut truncated = false;
        for i in 0..self.mapping_size {
            if !truncated && self.needs_truncation((i / 2) as isize) {
                Self::addstr(line, b"~ ");
                truncated = true;
            }
            let target = self.mapping[i];
            // A collapsing edge is drawn in the color of the lane it is heading for,
            // which is the new column the mapping points at.
            let col = usize::try_from(target).ok().and_then(|t| self.new_columns.get(t)).copied();
            let Some(col) = col else {
                if !truncated {
                    line.addch(b' ');
                }
                continue;
            };
            if (target as usize) * 2 == i {
                if !truncated {
                    self.write_column(line, &col, b'|');
                }
            } else if target == horizontal_edge_target && i as i32 != horizontal_edge - 1 {
                // Only the first segment of a horizontal run continues onto the
                // next row.
                if i != (target as usize) * 2 + 3 {
                    self.mapping[i] = -1;
                }
                used_horizontal = true;
                if !truncated {
                    self.write_column(line, &col, b'_');
                }
            } else {
                if used_horizontal && (i as i32) < horizontal_edge {
                    self.mapping[i] = -1;
                }
                if !truncated {
                    self.write_column(line, &col, b'/');
                }
            }
        }

        // Only the row that finishes the collapse advances `prev_state`: git leaves
        // both fields alone while more collapsing rows are still to come.
        if self.mapping_correct() {
            self.update_state(GraphState::Padding);
        }
    }
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// The `--date=` output modes this port renders byte-for-byte, plus `relative`,
/// which is measured against the current wall clock. The remaining process-time /
/// zone-dependent modes (`human`, `local`) are still rejected rather than faked.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum DateMode {
    /// git's `DATE_NORMAL`: `Www Mmm D HH:MM:SS YYYY +ZZZZ`.
    Default,
    /// `short`: `YYYY-MM-DD`.
    Short,
    /// `iso`/`iso8601`: `YYYY-MM-DD HH:MM:SS +ZZZZ`.
    Iso,
    /// `iso-strict`/`iso8601-strict`: `YYYY-MM-DDTHH:MM:SS+ZZ:ZZ`.
    IsoStrict,
    /// `rfc`/`rfc2822`: `Www, D Mmm YYYY HH:MM:SS +ZZZZ`.
    Rfc,
    /// `unix`: the raw epoch seconds, no timezone.
    Unix,
    /// `raw`: `<seconds> +ZZZZ`.
    Raw,
    /// `relative`: `N <unit> ago`, measured against the current time.
    Relative,
    /// A mode this file does not render itself — `human`, `format:<strftime>`,
    /// `format-local:<strftime>` and every `-local` spelling — carried as `show_date()`'s own
    /// mode and rendered by [`crate::showdate`], which is the full port of `date.c`.
    ///
    /// One renderer rather than a second copy of the calendar: `format:` has to reach the
    /// platform `strftime(3)` git calls, and `-local`/`human` read the process's zone through
    /// `localtime_r()`, neither of which this file's arithmetic can stand in for.
    Show(crate::showdate::DateMode),
}

/// The empty-argument refusal `-S`/`-G` share (`diff_opt_pickaxe_string()`,
/// `diff.c`): ``error: -<c> requires a non-empty argument``, exit 129, with no
/// usage block. Measured against git 2.55.0 — `git log -S "" --oneline` writes
/// exactly that one line to stderr, nothing to stdout, and exits 129.
///
/// Only the *detached* spelling can be empty: `-S` with nothing attached takes
/// the next argv slot, and `-S""` is the same empty string arriving the same way,
/// so both reach this. An attached non-empty value never does.
fn pickaxe_non_empty(short: char, value: &str) -> Result<Option<ExitCode>> {
    if !value.is_empty() {
        return Ok(None);
    }
    let mut err = std::io::stderr().lock();
    writeln!(err, "error: -{short} requires a non-empty argument")?;
    err.flush()?;
    Ok(Some(ExitCode::from(129)))
}

/// Map a `--date=` value to a [`DateMode`]. `None` for a value git accepts but
/// this port renders time/zone-dependently (surfaced terse) or does not know.
pub(crate) fn parse_date_mode(spec: &str) -> Option<DateMode> {
    Some(match spec {
        // `parse_date_type()` (date.c:990-1019) spells `DATE_NORMAL` `default` and
        // nothing else: `--date=normal` is `die("unknown date format normal")`, the
        // same as any other unrecognized word. Accepting it here rendered a date
        // where git refuses to run at all.
        "default" => DateMode::Default,
        "short" => DateMode::Short,
        "iso" | "iso8601" => DateMode::Iso,
        "iso-strict" | "iso8601-strict" => DateMode::IsoStrict,
        "rfc" | "rfc2822" => DateMode::Rfc,
        "unix" => DateMode::Unix,
        "raw" => DateMode::Raw,
        "relative" => DateMode::Relative,
        // Everything else `parse_date_format()` accepts: `human`, `format:<strftime>`, and the
        // `-local` variant of any mode. An unknown spelling still comes back `None`, which is the
        // caller's `unknown date format <s>`.
        other => DateMode::Show(crate::showdate::parse_date_format(other).ok()?),
    })
}

/// `show_date(…, DATE_MODE(RFC2822))`, which is the one date mode git hardcodes
/// outside the `--date=` machinery: `refs.c`'s
/// `warning(_("log for '%.*s' only goes back to %s"), …)` renders its timestamp
/// that way regardless of the caller's date settings.
///
/// Exposed so [`crate::objname::reflog_reach`] can build that warning without
/// reaching for [`DateMode`] itself.
pub(crate) fn show_date_rfc2822(seconds: i64, offset: i32) -> String {
    format_date(seconds, offset, DateMode::Rfc)
}

/// Format a timestamp in the requested [`DateMode`], matching git byte-for-byte.
///
/// The offset arrives in *seconds* — what `gix` normalises an object header's
/// `[-+]HHMM` field into — so it is converted back to git's own `tz` integer on
/// the way in. Callers that still hold the recorded field go straight to
/// [`format_date_tz`], which keeps a zone `gix` cannot round-trip (`+9999`)
/// exactly as git prints it.
fn format_date(seconds: i64, offset: i32, mode: DateMode) -> String {
    let tz = (offset / 3600) * 100 + (offset % 3600) / 60;
    format_date_tz(seconds, tz, mode)
}

/// `show_date()` (date.c:288-370) with git's own `tz`: the `[-+]HHMM` *integer*
/// read off the object header — `+0530` is `530`, `-0030` is `-30` — not an
/// offset in seconds.
///
/// Every mode goes through [`crate::showdate::show_date`], which is the port of
/// that function. A second hand-rolled calendar lived here and disagreed with it
/// wherever `gmtime_r()` refuses the timestamp: date.c:330-333 falls back to the
/// epoch with a zero zone,
///
/// ```c
/// if (!tm) {
///         tm = time_to_tm(0, 0, &tmbuf);
///         tz = 0;
/// }
/// ```
///
/// while the arithmetic here happily extrapolated, printing
/// `31688740476-10-22` where git prints `1970-01-01` (t4212's "absurdly
/// far-in-future date").
fn format_date_tz(seconds: i64, tz: i32, mode: DateMode) -> String {
    use crate::showdate::{DateMode as ShowMode, DateType};
    let show = match mode {
        DateMode::Show(m) => m,
        DateMode::Default => ShowMode::new(DateType::Normal),
        DateMode::Short => ShowMode::new(DateType::Short),
        DateMode::Iso => ShowMode::new(DateType::Iso8601),
        DateMode::IsoStrict => ShowMode::new(DateType::Iso8601Strict),
        DateMode::Rfc => ShowMode::new(DateType::Rfc2822),
        DateMode::Unix => ShowMode::new(DateType::Unix),
        DateMode::Raw => ShowMode::new(DateType::Raw),
        // Relative dates need the current time; callers route them through
        // `fmt_time`, but keep this arm self-contained rather than unreachable.
        DateMode::Relative => ShowMode::new(DateType::Relative),
    };
    crate::showdate::show_date(seconds, tz, &show, now_secs())
}

/// `parse_commit_date()` (commit.c:128-186): the clock a revision walk sorts and
/// range-limits by, read off the *committer* line.
///
/// Every failure arm in the C is `return 0` — a missing header, a line with no
/// `>`, a date that is whitespace or a non-numeric token. None of them abort the
/// parse, which is why `git rev-list --until=1980-01-01` lists a commit whose
/// committer date is a lone vertical tab instead of erroring out.
fn commit_date(commit: &gix::Commit<'_>) -> i64 {
    gix::objs::commit::walk::WalkInfo::from_bytes(&commit.data, commit.id().kind()).map_or(0, |info| info.date)
}

/// The `isspace()` C reads bytes with. Rust's `u8::is_ascii_whitespace` leaves
/// out the vertical tab, and t4212 pins that difference on purpose: a committer
/// date of a single `\013` is whitespace to `split_ident_line()`, so the date is
/// dropped rather than parsed as a timestamp.
fn c_isspace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// `split_ident_line()`'s date and timezone spans (ident.c:328-342), scanned
/// over the text `gix` hands back as `SignatureRef::time` — everything after the
/// closing `>` of the email.
///
/// ```c
/// for (cp = cp + 1; cp < line + len && isspace(*cp); cp++)
///         ;
/// if (line + len <= cp)
///         goto person_only;
/// split->date_begin = cp;
/// span = strspn(cp, "0123456789");
/// if (!span)
///         goto person_only;
/// ```
///
/// The date is `strspn(…, "0123456789")` — *digits only*. A leading `-` ends
/// that scan at zero length, so a negative timestamp is not a small number to
/// git: it is no date at all, and every date placeholder on that commit renders
/// empty. `None` here is the C's `person_only` label.
fn ident_date_spans(raw: &str) -> Option<(&str, &str)> {
    let b = raw.as_bytes();
    let digits = |from: usize| {
        let mut i = from;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        i
    };
    let space = |from: usize| {
        let mut i = from;
        while i < b.len() && c_isspace(b[i]) {
            i += 1;
        }
        i
    };

    let date_begin = space(0);
    let date_end = digits(date_begin);
    if date_end == date_begin {
        return None;
    }
    let tz_begin = space(date_end);
    if tz_begin >= b.len() || (b[tz_begin] != b'+' && b[tz_begin] != b'-') {
        return None;
    }
    let tz_end = digits(tz_begin + 1);
    if tz_end == tz_begin + 1 {
        return None;
    }
    Some((&raw[date_begin..date_end], &raw[tz_begin..tz_end]))
}

/// Which of several `author`/`committer` header lines a reader takes:
/// `find_commit_header()` stops at the first (commit.c:1918-1937),
/// `parse_commit_header()` keeps overwriting and ends on the last
/// (pretty.c:915-939).
#[derive(Clone, Copy)]
pub(crate) enum HeaderPick {
    First,
    Last,
}

/// The ident of the commit's `field` header line, split as
/// `split_ident_line()` splits it (ident.c:275-346), read off the raw object
/// rather than a decoded commit: git never decodes an ident before printing
/// it, so a malformed author line costs only its own placeholders, never the
/// commit. `None` where the header is absent (`find_commit_header()` returns
/// NULL, `parse_commit_header()` leaves `len` at 0) or split fails for want
/// of a `<` or a `>` after it.
///
/// The name runs from the start of the line to the last non-space before
/// `<`, the mail from past the first `<` to the first `>` after it, and
/// `time` is everything after the *last* `>` of the line, the span
/// [`ident_date_spans`] scans for the date and zone. Bytes from the first
/// non-ASCII one on are left out of `time`: they could never be a digit, a
/// sign or a space, so the date read is the same.
pub(crate) fn commit_ident<'a>(
    data: &'a [u8],
    field: &str,
    pick: HeaderPick,
) -> Option<gix::actor::SignatureRef<'a>> {
    let mut values = header_lines(data).filter_map(|line| header_value(line, field));
    let line = match pick {
        HeaderPick::First => values.next()?,
        HeaderPick::Last => values.last()?,
    };
    split_ident(line)
}

/// `pp_header()`'s walk over the re-coded buffer (pretty.c:2061-2071): each line
/// `get_one_line()` hands out, newline included, up to the one-byte line that
/// ends the header, and the rest of the buffer after it. `get_one_line()` stops
/// at a NUL (pretty.c:227-240), and a stub one byte long ends the header whether
/// or not it is a newline.
pub(crate) fn pp_header_lines(data: &[u8]) -> (Vec<&[u8]>, &[u8]) {
    let c_str = &data[..data.iter().position(|&b| b == 0).unwrap_or(data.len())];
    let mut lines = Vec::new();
    let mut msg = c_str;
    loop {
        let linelen = msg.iter().position(|&b| b == b'\n').map_or(msg.len(), |p| p + 1);
        if linelen == 0 {
            break;
        }
        let (line, rest) = msg.split_at(linelen);
        msg = rest;
        if linelen == 1 {
            break;
        }
        lines.push(line);
    }
    (lines, msg)
}

/// The header lines of a commit object, up to the blank line that ends them.
fn header_lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|&b| b == b'\n').take_while(|line| !line.is_empty())
}

/// The value of `line` when it is a `<field> ` header line (`skip_prefix(line,
/// "author ", &name)`).
fn header_value<'a>(line: &'a [u8], field: &str) -> Option<&'a [u8]> {
    line.strip_prefix(field.as_bytes())?.strip_prefix(b" ")
}

/// `split_ident_line()` (ident.c:275-346) over one ident value; see
/// [`commit_ident`].
pub(crate) fn split_ident(line: &[u8]) -> Option<gix::actor::SignatureRef<'_>> {
    use gix::bstr::ByteSlice;
    // `for (cp = line; *cp && cp < line + len; cp++) if (*cp == '<')`: a NUL
    // ends the scan.
    let lt = line.iter().take_while(|&&b| b != 0).position(|&b| b == b'<')?;
    let mail_begin = lt + 1;
    // git's isspace() (ctype.c): space, '\t', '\n', '\r'.
    let name_end = line[..lt]
        .iter()
        .rposition(|&b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        .map_or(0, |at| at + 1);
    let mail_end = mail_begin + line[mail_begin..].iter().position(|&b| b == b'>')?;
    let last_gt = line.iter().rposition(|&b| b == b'>').expect("mail_end is a '>'");
    let after = &line[last_gt + 1..];
    let ascii = after.iter().position(|b| !b.is_ascii()).unwrap_or(after.len());
    Some(gix::actor::SignatureRef {
        name: line[..name_end].as_bstr(),
        email: line[mail_begin..mail_end].as_bstr(),
        time: std::str::from_utf8(&after[..ascii]).expect("ASCII is UTF-8"),
    })
}

/// The commit message as `pp_remainder()` and the `%s`/`%b`/`%B` placeholders
/// see it: everything after the blank line that ends the header
/// (pretty.c:915-939, `message_off`), and nothing when there is none. Unlike
/// a decoded commit's message this does not depend on the idents above it.
pub(crate) fn commit_message(data: &[u8]) -> &gix::bstr::BStr {
    use gix::bstr::ByteSlice;
    match data.find(b"\n\n") {
        Some(at) => data[at + 2..].as_bstr(),
        None => b"".as_bstr(),
    }
}

/// `parse_timestamp` is `strtoumax` (compat/posix.h:266), which *saturates* at
/// `UINTMAX_MAX` rather than failing — which is how a 2^64+1 timestamp becomes
/// `TIME_MAX` and then trips [`date_overflows`].
fn parse_timestamp(digits: &str) -> u64 {
    digits.parse::<u64>().unwrap_or(u64::MAX)
}

/// `date_overflows()` (date.c:1431-1446) on git's `timestamp_t`, which is
/// `uintmax_t`:
///
/// ```c
/// if ((uintmax_t)t >= TIME_MAX)
///         return 1;
/// sys = t;
/// return t != sys || (t < 1) != (sys < 1);
/// ```
///
/// With a 64-bit signed `time_t` both halves reduce to "does not fit in a
/// non-negative `i64`".
fn date_overflows(date: u64) -> bool {
    date >= u64::MAX || i64::try_from(date).is_err()
}

/// `show_ident_date()` (pretty.c:442-459): render the date recorded in one
/// ident line, reading the timestamp and the zone out of the raw field rather
/// than a decoded one.
///
/// ```c
/// if (ident->date_begin && ident->date_end)
///         date = parse_timestamp(ident->date_begin, NULL, 10);
/// if (date_overflows(date))
///         date = 0;
/// else {
///         if (ident->tz_begin && ident->tz_end)
///                 tz = strtol(ident->tz_begin, NULL, 10);
///         if (tz >= INT_MAX || tz <= INT_MIN)
///                 tz = 0;
/// }
/// return show_date(date, tz, mode);
/// ```
///
/// Note that the zone is only read when the timestamp did *not* overflow, so an
/// out-of-range date prints as the epoch in `+0000` even when the ident carried
/// a real zone. This never fails: a commit git can show is one this can render.
pub(crate) fn show_ident_date(raw: &str, mode: DateMode, now: i64) -> String {
    let mut date: u64 = 0;
    let mut tz: i32 = 0;
    if let Some((d, t)) = ident_date_spans(raw) {
        date = parse_timestamp(d);
        if !date_overflows(date) {
            tz = t.parse::<i64>().map_or(0, |v| {
                if v >= i64::from(i32::MAX) || v <= i64::from(i32::MIN) {
                    0
                } else {
                    v as i32
                }
            });
        }
    }
    if date_overflows(date) {
        date = 0;
    }
    let seconds = date as i64;
    match mode {
        DateMode::Relative => format_relative(seconds, now),
        other => format_date_tz(seconds, tz, other),
    }
}

/// The raw digit span `%at`/`%ct` print (pretty.c:827-829):
///
/// ```c
/// if (part == 't') {	/* date, UNIX timestamp */
///         strbuf_add(sb, s.date_begin, s.date_end - s.date_begin);
///         return placeholder_len;
/// }
/// ```
///
/// Verbatim, not re-rendered — a timestamp too large for any integer type still
/// prints back exactly as recorded — and empty when the ident carries no date.
pub(crate) fn ident_date_raw(raw: &str) -> &str {
    ident_date_spans(raw).map_or("", |(d, _)| d)
}

/// Whether an ident line carries a date at all; `%ad` and friends render empty
/// when it does not (pretty.c:824, `if (!s.date_begin) goto skip`).
pub(crate) fn ident_has_date(raw: &str) -> bool {
    ident_date_spans(raw).is_some()
}

/// Strip trailing whitespace (git trims a subject line this way).
fn trim_end_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&last) = s.last() {
        if last == b'\n' || last == b'\r' || last == b' ' || last == b'\t' {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

#[cfg(test)]
mod option_surface_tests {
    use super::{git_log_knows, GIT_LOG_LONG_OPTS};

    /// The table has to stay sorted, because [`git_log_knows`] binary-searches it.
    #[test]
    fn the_long_option_table_is_sorted_and_bare() {
        let mut sorted = GIT_LOG_LONG_OPTS.to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted.as_slice(), GIT_LOG_LONG_OPTS);
        assert!(GIT_LOG_LONG_OPTS.iter().all(|n| !n.starts_with("--")));
    }

    /// The whole point of the table: a name git has keeps this port's own
    /// "unsupported flag" gap message, while a name git does not have gets git's
    /// `unrecognized argument`. Answering both the same way means either lying about
    /// git rejecting an option it accepts, or hiding an unported one behind git's
    /// wording. Each expectation below was run against stock git 2.55.0.
    #[test]
    fn a_real_option_is_known_and_an_invented_one_is_not() {
        // Recognised by `setup_revisions()`/`diff_opt_parse()` but not implemented
        // here, so the honest gap message is the right answer.
        for real in ["--cherry-pick", "--dirstat", "--color-words", "--ita-visible-in-index"] {
            assert!(git_log_knows(real), "{real} is a git log option");
        }
        for invented in ["--zzbogus", "--zzbogus=x", "--cherry-picks", "--no-zzbogus"] {
            assert!(!git_log_knows(invented), "{invented} is not a git log option");
        }
    }

    /// The name is matched with any `=<value>` cut off — git's own granularity, since
    /// `parse_long_opt()` looks the name up before it splits the value — but `--no-`
    /// is part of the name, so a negation git does not have stays unknown.
    #[test]
    fn a_value_and_a_negation_are_two_different_questions() {
        assert!(git_log_knows("--pretty"));
        assert!(git_log_knows("--pretty=oneline"));
        // `--no-pretty` is absent from git's table; stock reports it unrecognized.
        assert!(!git_log_knows("--no-pretty"));
        // `--no-merges` is a table entry in its own right.
        assert!(git_log_knows("--no-merges"));
    }

    /// A short option is looked up on its first letter, because that is what
    /// `parse_options` resolves before it takes an attached value or re-emits the
    /// rest of the cluster. Stock: `git log -Zp` reports `-Zp`, `git log -o5`
    /// reports `-o5`, and `git log -U5` is a context width.
    #[test]
    fn a_short_option_is_judged_by_its_first_letter() {
        assert!(git_log_knows("-U5"));
        assert!(git_log_knows("-p"));
        assert!(!git_log_knows("-Zp"));
        assert!(!git_log_knows("-o5"));
        // Degenerate tokens git also reports as unrecognized arguments.
        assert!(!git_log_knows("-"));
        assert!(!git_log_knows("---"));
        assert!(!git_log_knows("--=x"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `userformat_find_requirements()`'s `w.notes` over the saved user format:
    /// `%%N` is a literal, a magic prefix still counts, and `reference` saves a
    /// format that never asks for notes.
    #[test]
    fn saved_user_format_notes_requirement() {
        let wants = |p: &Pretty| saves_user_format(p) && userformat_wants(p, &['N']);
        assert!(wants(&Pretty::User("%N".into())));
        assert!(wants(&Pretty::User("%+N".into())));
        assert!(!wants(&Pretty::User("%%N".into())));
        assert!(!wants(&Pretty::Reference));
        assert!(saves_user_format(&Pretty::Reference));
        assert!(!saves_user_format(&Pretty::Oneline));
    }

    // Every expectation below was verified against stock `git log -- <spec>` on a
    // real repository with git 2.55.0: a bracket pathspec is a wildcard pathspec,
    // so it never gets the literal leading-directory shortcut, and its `[…]`
    // expression follows git's `wildmatch.c:dowild` (flags=0) rules.

    /// A throwaway repository for the matcher to take its defaults from. Nothing
    /// here reads the worktree or the index — the specs are matched against the
    /// paths given, not against anything on disk — but a pathspec is always parsed
    /// in the context of a repository, so there has to be one.
    fn scratch_repo() -> gix::Repository {
        static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        let root = ROOT.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("zvcs-pathspec-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch dir");
            gix::init(&dir).expect("init scratch repo");
            dir
        });
        gix::open(root).expect("open scratch repo")
    }

    fn m(spec: &str, path: &[u8]) -> bool {
        let repo = scratch_repo();
        PathspecMatcher::new(&repo, &[spec]).expect("parse pathspec").matches(path)
    }

    #[test]
    fn bracket_set_matches_a_listed_char() {
        // `git log -- 'READM[Ee]'` shows the README commit; the set picks `E`.
        assert!(m("READM[Ee]", b"README"));
        assert!(m("f[oi]le", b"file"));
        assert!(m("f[oi]le", b"fole"));
        // `x` is not in the set, so no match.
        assert!(!m("f[oi]le", b"fxle"));
    }

    #[test]
    fn bracket_range() {
        // `READM[A-Z]` matches (E in A-Z); `READM[a-d]` does not (E not in a-d).
        assert!(m("READM[A-Z]", b"README"));
        assert!(!m("READM[a-d]", b"README"));
    }

    #[test]
    fn bracket_negation_both_forms() {
        // `[!x]`/`[^x]` match `E` (not `x`); `[!E]` rejects `E`.
        assert!(m("READM[!x]", b"README"));
        assert!(m("READM[^x]", b"README"));
        assert!(!m("READM[!E]", b"README"));
    }

    #[test]
    fn posix_character_class() {
        // `[[:upper:]]` matches `E`; `[[:digit:]]` does not.
        assert!(m("READM[[:upper:]]", b"README"));
        assert!(!m("READM[[:digit:]]", b"README"));
    }

    #[test]
    fn malformed_bracket_is_no_match() {
        // git prints nothing for an unterminated class (WM_ABORT_ALL → no-match).
        assert!(!m("READM[Ee", b"README"));
    }

    #[test]
    fn star_spans_slashes_and_bracket_dir_needs_full_match() {
        // flags=0: `*` spans `/`, so `builtin*log.c` matches `builtin/log.c`.
        assert!(m("builtin*log.c", b"builtin/log.c"));
        // A wildcard pathspec that names a directory gets no leading-dir shortcut,
        // and wildmatch leaves the trailing `/log.c` unmatched — git shows nothing.
        assert!(!m("buil[dt]in", b"builtin/log.c"));
    }

    #[test]
    fn magic_pathspecs_are_matched_not_refused() {
        // These used to `bail!("magic pathspecs are not ported")`, which took the
        // whole command down. Each one is a real match now.
        assert!(m(":(glob)foo", b"foo"));
        assert!(m(":(literal)f[oi]le", b"f[oi]le"), ":(literal) turns off the wildcards");
        assert!(!m(":(literal)f[oi]le", b"file"));
        assert!(m(":(icase)README", b"readme"));
        assert!(m(":(top)src", b"src/lib.rs"));
        // `:(glob)` gives `*` pathname semantics, so it stops at a `/` where a
        // plain wildcard pathspec would run straight through one.
        assert!(!m(":(glob)builtin*log.c", b"builtin/log.c"));
        assert!(m(":(glob)builtin/**/log.c", b"builtin/sub/log.c"));
    }

    /// An exclusion subtracts from the set rather than matching on its own, so it
    /// cannot be modelled by asking each spec in turn — the whole set answers.
    #[test]
    fn exclusions_subtract_from_the_set() {
        let repo = scratch_repo();
        let mut set = |specs: &[&str], path: &[u8]| {
            PathspecMatcher::new(&repo, specs).expect("parse pathspecs").matches(path)
        };
        // A lone exclusion selects everything it does not name.
        assert!(set(&[":!docs"], b"src/lib.rs"));
        assert!(!set(&[":!docs"], b"docs/guide.md"));
        assert!(!set(&[":(exclude)docs"], b"docs/guide.md"));
        // With a positive spec present, the exclusion carves out of it.
        assert!(set(&["src", ":!src/gen"], b"src/lib.rs"));
        assert!(!set(&["src", ":!src/gen"], b"src/gen/table.rs"));
        // A path outside every positive spec is still not selected.
        assert!(!set(&["src", ":!src/gen"], b"docs/guide.md"));
    }
}

// ---------------------------------------------------------------------------
// `repo_logmsg_reencode()` (pretty.c:708-775)
// ---------------------------------------------------------------------------

/// ```c
/// const char *repo_logmsg_reencode(struct repository *r, const struct commit *commit,
///                                  char **commit_encoding, const char *output_encoding)
/// {
///         static const char *utf8 = "UTF-8";
///         const char *msg = repo_get_commit_buffer(r, commit, NULL);
///
///         if (!output_encoding || !*output_encoding) {
///                 if (commit_encoding)
///                         *commit_encoding = get_header(msg, "encoding");
///                 return msg;
///         }
///         encoding = get_header(msg, "encoding");
///         use_encoding = encoding ? encoding : utf8;
///         if (same_encoding(use_encoding, output_encoding)) {
///                 if (!encoding)
///                         return msg;
///                 out = …msg…;
///         } else {
///                 out = reencode_string(msg, output_encoding, use_encoding);
///         }
///         if (out)
///                 out = replace_encoding_header(out, output_encoding);
///         return out ? out : msg;
/// }
/// ```
///
/// (`pretty.c:708-775`.) Four behaviours fall out of that shape and each one is
/// observable:
///
/// * `--encoding=none` stores the *empty* string, which is the early return: the
///   commit is rendered exactly as it is stored, `encoding` header and all.
/// * a commit with no `encoding` header is assumed to be UTF-8, so
///   `--encoding=ISO-8859-1` re-codes it even though nothing says it is UTF-8.
/// * the header is rewritten to name the encoding the message is now in, and
///   *dropped* when that is UTF-8 — so `git log --encoding=UTF-8 --pretty=raw` shows
///   no `encoding` line even for a commit that carries one.
/// * a conversion `iconv(3)` cannot do — an unknown charset name, or a character
///   the target cannot represent — is not an error: `reencode_string()` returns
///   NULL and the stored bytes are printed unchanged.
///
/// The buffer is rewritten in place, which is where `show_log()` reads it from.
pub(crate) fn logmsg_reencode(data: &mut Vec<u8>, output_encoding: &str) {
    if output_encoding.is_empty() {
        return;
    }
    let header = commit_header(data, b"encoding");
    let use_encoding = header.clone().unwrap_or_else(|| "UTF-8".to_string());
    if super::mailinfo::same_encoding(&use_encoding, output_encoding) {
        // Nothing to convert; only the header still has to be brought in line, and
        // a commit that has none needs even that.
        if header.is_none() {
            return;
        }
    } else {
        let Some(out) = super::mailinfo::reencode(data, &use_encoding, output_encoding) else {
            return;
        };
        *data = out;
    }
    replace_encoding_header(data, output_encoding);
}

/// The tree of the commit as stored, for `%T`/`%t`: `commit` may be the re-coded
/// copy a user format expands against.
fn stored_tree_id(repo: &gix::Repository, commit: &gix::Commit<'_>) -> Result<ObjectId> {
    Ok(repo.find_object(commit.id)?.try_into_commit()?.tree_id()?.detach())
}

/// `repo_logmsg_reencode()` hands its caller a bare `const char *`, and every
/// reader of it in pretty.c walks it as a C string: `get_one_line()` stops at
/// the first NUL (pretty.c:227-240), as do `pp_header()`, `pp_title_line()`,
/// `pp_remainder()` and `format_commit_one()`'s `parse_commit_header()`
/// (pretty.c:2053-2107, :1730-1734, :915-939). A message re-coded into UTF-16 or UTF-32
/// therefore ends at the NUL its first ASCII character carries, and a stored
/// buffer holding a NUL ends there too. This is that read: the re-coded buffer
/// cut at its first NUL.
pub(crate) fn logmsg_c_string(data: &mut Vec<u8>) {
    if let Some(nul) = data.iter().position(|&b| b == 0) {
        data.truncate(nul);
    }
}

/// The tail of `repo_format_commit_message()`: a user format was expanded against
/// the commit re-coded to UTF-8, and the finished record is converted out of UTF-8.
///
/// ```c
/// if (output_enc) {
///         if (same_encoding(utf8, output_enc))
///                 output_enc = NULL;
/// } …
/// if (output_enc) {
///         char *out = reencode_string_len(sb->buf, sb->len, output_enc, utf8, &outsz);
///         if (out)
///                 strbuf_attach(sb, out, outsz, outsz + 1);
/// }
/// ```
///
/// (`pretty.c:2026-2046`.) The conversion is of the *rendered record*, and a
/// conversion that cannot be done leaves the UTF-8 bytes in place. An empty
/// output encoding — `--encoding=none` — reaches `iconv_open("", "UTF-8")`,
/// which is the locale's own charset and changes nothing here.
pub(crate) fn user_format_to_output_encoding(record: &mut Vec<u8>, output_encoding: &str) {
    if output_encoding.is_empty() || super::mailinfo::same_encoding("UTF-8", output_encoding) {
        return;
    }
    if let Some(out) = super::mailinfo::reencode(record, "UTF-8", output_encoding) {
        *record = out;
    }
}

/// `get_header(msg, key)` → `find_commit_header()`: the value of a header line in
/// the commit's header block, which ends at the first empty line.
fn commit_header(data: &[u8], key: &[u8]) -> Option<String> {
    for line in data.split(|b| *b == b'\n') {
        if line.is_empty() {
            return None;
        }
        if let Some(rest) = line.strip_prefix(key) {
            if let Some(value) = rest.strip_prefix(b" ") {
                return Some(String::from_utf8_lossy(value).into_owned());
            }
        }
    }
    None
}

/// ```c
/// static char *replace_encoding_header(char *buf, const char *encoding)
/// {
///         /* guess if there is an encoding header before a \n\n */
///         while (!starts_with(cp, "encoding ")) {
///                 cp = strchr(cp, '\n');
///                 if (!cp || *++cp == '\n')
///                         return buf;
///         }
///         start = cp - buf;
///         cp = strchr(cp, '\n');
///         if (!cp)
///                 return buf; /* should not happen but be defensive */
///         len = cp + 1 - (buf + start);
///
///         if (is_encoding_utf8(encoding)) {
///                 /* we have re-coded to UTF-8; drop the header */
///                 strbuf_remove(&tmp, start, len);
///         } else {
///                 /* just replaces XXXX in 'encoding XXXX\n' */
///                 strbuf_splice(&tmp, start + strlen("encoding "),
///                               len - strlen("encoding \n"), encoding, strlen(encoding));
///         }
/// }
/// ```
///
/// (`pretty.c:677-707`.) The scan stops at the blank line that ends the header
/// block, so a body line beginning `encoding ` is never mistaken for the header.
fn replace_encoding_header(data: &mut Vec<u8>, encoding: &str) {
    let mut at = 0usize;
    let start = loop {
        if data[at..].starts_with(b"encoding ") {
            break at;
        }
        let Some(nl) = data[at..].iter().position(|b| *b == b'\n') else { return };
        at += nl + 1;
        // `*++cp == '\n'`: the blank line that ends the header block.
        if data.get(at) == Some(&b'\n') || at >= data.len() {
            return;
        }
    };
    let Some(nl) = data[start..].iter().position(|b| *b == b'\n') else { return };
    let end = start + nl + 1;
    if super::mailinfo::is_utf8_name(encoding) {
        data.drain(start..end);
    } else {
        let value_at = start + b"encoding ".len();
        data.splice(value_at..end - 1, encoding.bytes());
    }
}

/// Whether `cmd_log_init_finish()`'s `parse_options()` pass claims `a` before
/// `setup_revisions()` runs (builtin/log.c:280-312). That pass scans the whole
/// command line up to `--` (`PARSE_OPT_KEEP_UNKNOWN_OPT | PARSE_OPT_KEEP_DASHDASH`,
/// which also turns abbreviation off), so these options are taken wherever they
/// stand — after a path included. A separate value (`--decorate-refs <p>`,
/// `-L <r>`) is consumed with its option and never reaches this test.
pub(super) fn log_parse_options_word(a: &str) -> bool {
    matches!(
        a,
        "-q" | "--quiet"
            | "--no-quiet"
            | "--source"
            | "--no-source"
            | "--use-mailmap"
            | "--no-use-mailmap"
            | "--mailmap"
            | "--no-mailmap"
            | "--i-still-use-this"
            | "--no-i-still-use-this"
            | "--clear-decorations"
            | "--decorate-refs"
            | "--no-decorate-refs"
            | "--decorate-refs-exclude"
            | "--no-decorate-refs-exclude"
            | "--decorate"
            | "--no-decorate"
    ) || a.starts_with("--decorate=")
        || a.starts_with("--decorate-refs=")
        || a.starts_with("--decorate-refs-exclude=")
        || a.starts_with("-L")
}
