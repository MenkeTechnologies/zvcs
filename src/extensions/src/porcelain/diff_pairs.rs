//! `git diff-pairs` — compare the content and mode of blob pairs read from stdin.
//!
//! The input is the NUL-terminated raw diff format produced by `git diff-tree -z -r --raw`:
//! `:<omode> <nmode> <ooid> <noid> <status>\0<path>\0` with a second path field for
//! rename/copy statuses. A lone NUL where a record header would start closes a *batch*:
//! the diffs accumulated so far are run through `diffcore_std` and emitted, then a NUL is
//! written to delimit them.
//!
//! Backed entirely by the vendored gitoxide (`src/ported`). The blob diff runs through
//! `gix::diff::blob` exactly as [`super::diff`] does; the file headers are assembled here
//! to match `diff.c`'s `fill_metainfo` ordering (mode lines, similarity/rename lines,
//! `index` line, `---`/`+++`).
//!
//! ### Covered (byte-identical stdout, stderr and exit code against stock git)
//!
//! * patch output (the default), including
//!   - `new file mode` / `deleted file mode` / `old mode`+`new mode`
//!   - `similarity index <n>%` with `rename from`/`rename to` and `copy from`/`copy to`
//!   - the `index <old>..<new>[ <mode>]` line, omitted when both sides hash equal
//!   - `Binary files ... differ`, `\ No newline at end of file`
//!   - `@@ -a,b +c,d @@ <function>` hunk headers, using git's built-in `def_ff`
//!     function-name heuristic (a preceding line starting with a letter, `_` or `$`,
//!     truncated to 80 bytes and right-trimmed)
//!   - type changes (`T`), split into a deletion patch followed by a creation patch
//!   - gitlinks (`160000`), rendered as `Subproject commit <oid>` line diffs
//!   - `builtin_diff`'s lazy header: a modification whose content compares equal
//!     (a whitespace-only change under `-w`) and whose mode is unchanged prints nothing
//! * `--raw` (echoes the pair with full object ids), `--name-only`, `--name-status`,
//!   `--numstat`, `--stat`/`--stat=<w>[,<n>[,<c>]]`, `--shortstat`, `--summary`,
//!   `--compact-summary`, `-s`/`--no-patch`
//! * `-p`/`-u`/`--patch`, `--patch-with-raw`, `--patch-with-stat`, `-U<n>`/`--unified[=<n>]`
//! * `--full-index`, `--no-prefix`, `--default-prefix`, `--src-prefix=`, `--dst-prefix=`
//! * `-R` (reverse), `--diff-filter=<letters>` (with `*` and lowercase exclusion)
//! * `-w`/`--ignore-all-space`, `-b`/`--ignore-space-change`, `--ignore-space-at-eol`,
//!   `--ignore-cr-at-eol`, `--ignore-blank-lines`, `-I<re>`/`--ignore-matching-lines` —
//!   the last two mark a change ignorable exactly as `xdl_mark_ignorable_lines` and
//!   `xdl_mark_ignorable_regex` do, so an isolated one drops out of the patch as well as
//!   out of the counts
//! * `-W`/`--function-context` (`XDL_EMIT_FUNCCONTEXT`) and `--inter-hunk-context=<n>`,
//!   both reproduced by the in-tree port of `xdl_emit_diff`/`xdl_get_hunk`
//! * `--indent-heuristic` (the default) / `--no-indent-heuristic`
//! * `--line-prefix=<s>`, `--output=<file>`, `-D`/`--irreversible-delete`,
//!   `-O<file>` (`diffcore_order`)
//! * the pickaxe: `-S<string>` (with `--pickaxe-regex`), `-G<regex>`, `--find-object=<id>`,
//!   `--pickaxe-all`
//! * `--relative[=<prefix>]` / `--no-relative`, `--rotate-to=<p>` / `--skip-to=<p>`
//! * `--output-indicator-new`/`-old`/`-context=<char>` — remap the `+`/`-`/` ` markers on
//!   body lines (a value longer than one byte errors with exit 129, like `diff_opt_char`)
//! * `-a`/`--text` — force a textual diff on content gitoxide flags as binary. The patch
//!   shows hunks instead of `Binary files ... differ`; `--stat`/`--numstat` still report
//!   the file as binary, matching git's diffstat which ignores the TEXT option.
//! * `--minimal`, `--histogram`, `--diff-algorithm=<myers|minimal|histogram>` — choose the
//!   internal blob-diff algorithm (an unknown name errors with exit 129, like git's
//!   `parse_algorithm`)
//! * rename/copy/break detection — `-M`/`--find-renames[=<n>]`, `-C`/`--find-copies[=<n>]`,
//!   `-C -C`/`--find-copies-harder`, `--no-renames`, `--rename-empty`/`--no-rename-empty`,
//!   `-B`/`--break-rewrites[=<n>[/<m>]]` and the `-l<n>` rename limit — through the port of
//!   `diffcore-delta.c`/`diffcore-rename.c`/`diffcore-break.c` in [`super::diffcore_rename`].
//!   Detection is off unless asked for: `diff.renames` is a porcelain default and
//!   `diff-pairs` is plumbing, so the status letters read off stdin survive untouched
//!   (`builtin/diff-pairs.c` sets `skip_resolving_statuses` for exactly that reason).
//!   That flag is specific to reading pairs from stdin; [`render_raw_stream`] clears it
//!   for an in-process caller, which queues raw pairs the way `diff_tree_oid()` does and
//!   needs `diff_resolve_rename_copy()` to assign the letters.
//!
//! ### In-process use
//!
//! [`render_raw_stream`] is this command with the pair stream supplied directly and the
//! bytes appended to a caller-owned buffer. `git diff-tree` is `diff-tree -z -r --raw`
//! piped into this renderer, so [`super::diff_tree`] routes its patch, diffstat, dirstat,
//! whitespace and rename formats here instead of growing a second implementation. The
//! `-z` usage error only applies to the stdin path; for an in-process caller the flag
//! decides how the raw and name records are terminated and which byte
//! `DIFF_SYMBOL_SEPARATOR` writes between two output blocks.
//! * `--color[=<when>]` / `--no-color` and `--ws-error-highlight=<kind>`, with the
//!   `color.diff.*` slots and `core.whitespace` rules the emit layer paints from.
//!   `--ws-error-highlight`, `--color-moved-ws` and `--word-diff-regex` all accept
//!   their value as the next argument as well as glued on with `=`, and report
//!   ``error: option `<name>' requires a value`` (exit 129) when it is missing
//! * `--textconv` / `--no-textconv` (`DIFF_OPT_ALLOW_TEXTCONV`, off by default for
//!   plumbing): each side's `diff.<driver>.textconv` program is resolved through the
//!   `userdiff_find_by_path()` port in [`super::cat_file`] and its stdout is what the
//!   patch body diffs. The substitution is patch-only, matching git: `builtin_diffstat()`
//!   fills its buffers with `fill_mmfile()` rather than `fill_textconv()`, so
//!   `--stat`/`--numstat` keep counting the raw blobs and a raw-binary path still
//!   reports `Bin <a> -> <b> bytes` while its patch shows hunks; `--check` and the
//!   pickaxe read the raw blobs for the same reason
//! * `--ext-diff` / `--no-ext-diff` (`o->flags.allow_external`, off by default for
//!   plumbing). With the flag on, a pair whose path selects a `diff.<driver>.command`
//!   — or, failing that, `GIT_EXTERNAL_DIFF` — is handed to that program instead of
//!   being diffed internally, following `run_external_diff()`'s protocol exactly:
//!   `<cmd> <path> <old-temp> <old-hex> <old-mode> <new-temp> <new-hex> <new-mode>`
//!   with `<new-path>` and the uncoloured `fill_metainfo()` block appended for a
//!   rename or copy, `GIT_DIFF_PATH_COUNTER`/`GIT_DIFF_PATH_TOTAL` in the child's
//!   environment, and `use_shell` argument handling. Each existing side is inflated
//!   into its own `git-blob-XXXXXX` directory under its basename and passed through
//!   the checkout filters, as `prep_temp_blob()` does; the worktree file is never
//!   borrowed, because `builtin/diff-pairs.c` never reads the index and
//!   `reuse_worktree_file()` therefore always declines. The driver's stdout becomes
//!   the patch for that pair verbatim — never re-coloured, never given
//!   `--line-prefix`. `GIT_EXTERNAL_DIFF_TRUST_EXIT_CODE` and
//!   `diff.<driver>.trustExitCode` select which exit statuses mean "no change";
//!   without them any non-zero status is `external diff died, stopping at <path>`
//!   (exit 128). `diff.external` is deliberately *not* read: it is parsed by
//!   `git_diff_ui_config()` and `builtin/diff-pairs.c` registers
//!   `git_diff_basic_config()`, so stock git ignores it here too.
//! * `--ext-diff --exit-code` turns on `diff_from_contents`, so the status reports
//!   what the rendering pass found rather than what was queued — a trusted driver
//!   that answers "equal" for every pair brings the exit code back to 0. That also
//!   brings in `diff_flush_patch_quietly()`: the raw/name loop drops a pair the probe
//!   calls unchanged, and `-s`/`--quiet` render each pair with the output nulled and
//!   stop at the first change
//! * `--submodule[=<format>]`: `short` (the `Subproject commit <oid>` line diff a
//!   gitlink pair renders as by default) and `log` — the bare `--submodule` — which
//!   opens the submodule's own repository and prints
//!   `Submodule <path> <a><..|...><b>[ (rewind)]:` followed by the
//!   `--left-right --first-parent` commit list, `  < <subject>` for the left side and
//!   `  > <subject>` for the right. The `..`/`...` choice, the `(rewind)` suffix and
//!   the `(new submodule)` / `(submodule deleted)` / `(commits not present)` /
//!   `(corrupt repository)` messages all follow `show_submodule_header()`, including
//!   its quirk that a pair whose two commits are *both* unreadable still prints `..`
//!   (`merge_bases_many()`'s `one == twos[i]` short-circuit compares two NULL
//!   pointers). An unchanged gitlink prints nothing at all. `diff` — git's
//!   `DIFF_SUBMODULE_INLINE_DIFF` — prints that same header and then the submodule's
//!   own diff beneath it, which `show_submodule_inline_diff()` produces by starting a
//!   whole second `git diff --submodule=diff --color=<when> --src-prefix=…
//!   --dst-prefix=… <a> <b>` inside the submodule; the port of that child invocation
//!   is shared with `git diff` ([`super::diff::submodule_inline_section`]).
//! * `--exit-code`, `--quiet` (implies `-s` and `--exit-code`)
//! * `--abbrev[=<n>]` — accepted and ignored, which is what stock git does here
//!   (measured against 2.55.0: `git diff-pairs -p --abbrev=12` prints the same
//!   `index` line as without it). `core.abbrev` itself *is* honoured. An *in-process*
//!   caller is the exception: `diff-tree` does widen for `--abbrev=<n>`, so
//!   [`render_raw_stream`] takes the resolved `o->abbrev` as an argument and applies
//!   it to the raw records and the `index` line.
//! * `--binary` — implemented: the `GIT binary patch` payload comes from
//!   [`super::binary_patch`], whose deflate is a transcription of zlib's
//!   `deflate.c`/`trees.c`, so the base85 armour matches stock byte for byte. It sits
//!   inside the same guard as the `Binary files … differ` line, so `-a`/`--text` and a
//!   `--textconv`-rewritten pair still render as text; `PatchSink` line-prefixes every
//!   payload line, which is what `emit_diff_symbol(DIFF_SYMBOL_BINARY_DIFF_BODY)` does.
//! * `-h` (usage on stdout, exit 129); running without `-z` (usage line on stderr, exit 129)
//! * the fatal paths: `invalid raw diff input`, `got EOF while reading path`,
//!   `got EOF while reading destination path`, `unknown diff status: <c>`,
//!   `unable to parse object id: ...`,
//!   `tree objects not supported`, `unable to read <oid>` — all exit 128
//!
//! ### Honest limitations (bailed on with a precise message, never silently ignored)
//!
//! * Tree-object pairs (`040000` on either side) are rejected with `tree objects not
//!   supported`, exit 128 — this matches stock git's `builtin/diff-pairs.c`, which dies
//!   with the same message rather than recursing.
//! * `--find-copies-harder` is parsed and fed to `diffcore_rename`, but a `diff-pairs`
//!   batch only ever contains the pairs stdin listed: git supplies the unmodified pairs
//!   the option needs from a tree walk, and there is none here, so it behaves as plain
//!   `-C` on any input that does not itself list unmodified pairs.
//! * `--ita-invisible-in-index` / `--ita-visible-in-index` are accepted and inert: they
//!   only steer a diff computed against the index, which this command never reads.
//! * `--follow` is fatal (`--follow requires exactly one pathspec`), matching git — the
//!   command takes no pathspec, so the option can never be satisfied.
//! * `gitattributes` diff drivers: a driver's `textconv` is honoured under `--textconv`
//!   and its `command` under `--ext-diff`. Its funcname pattern is not threaded into
//!   `text_analysis` here, so hunk headers use git's built-in `def_ff` heuristic only —
//!   [`crate::userdiff`] has the compiled pattern, and `git diff`, `log` and `show`
//!   read it, but the three plumbing verbs routed through this file do not yet.
//! * `--stat`/`--summary` file names are not C-quoted, so a path containing a byte that
//!   git would escape is emitted verbatim.

use anyhow::{bail, Result};
use std::cmp::Ordering;
use std::io::{Read, Write};
/// The exit status this module computes: the number git would `exit()` with.
///
/// Deliberately *not* `std::process::ExitCode`, which is opaque — nothing can read
/// the value back out of one. `diff-tree` routes its entire render through
/// [`render_raw_stream`], so with an opaque status a fatal there (an invalid `-G`
/// regex, say) arrived as a value the caller's `?` could only discard, and
/// `diff-tree` exited 0 where git exits 128. Keeping the number lets the routed
/// caller propagate it; it becomes a `std::process::ExitCode` at the one place
/// that returns to `main`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Status(u8);

impl Status {
    /// The status for `code`, spelled like `std::process::ExitCode::from`.
    pub(crate) fn from(code: u8) -> Self {
        Status(code)
    }

    /// The number, for a caller that has to carry it further.
    pub(crate) fn code(self) -> u8 {
        self.0
    }
}

impl From<Status> for std::process::ExitCode {
    fn from(s: Status) -> Self {
        std::process::ExitCode::from(s.0)
    }
}


use gix::bstr::{BString, ByteSlice};
use gix::diff::blob::platform::prepare_diff::Operation;
use gix::diff::blob::{InternedInput, ResourceKind};
use gix::hash::ObjectId;
use gix::objs::tree::EntryKind;
use gix::prelude::ObjectIdExt;

use super::{diff_color, Arg, LongOpt};
use super::diff_files;
use super::diffcore_rename;
use super::filespec::Flush;
use super::diff_pickaxe;
use super::diffstat::{self, StatWidths};

/// Stock git's `diff-pairs` usage line. The option block under it is
/// [`DIFF_OPTIONS`]; the two together are what `-h` prints (stdout, exit 0).
const USAGE_LINE: &str = "usage: git diff-pairs -z [<diff-options>]\n\n";

/// Everything `add_diff_options()` contributes to a usage block, byte-for-byte
/// including the trailing blank line — the whole of it, since every command that
/// calls it gets the identical three sections under its own usage line. Shared
/// with `git diff --no-index`, whose block is the same bytes (verified against
/// stock 2.55.0), so the two cannot drift apart.
pub(crate) const DIFF_OPTIONS: &str = r#"Diff output format options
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

/// git's `S_IFMT` mask: `100644` and `100755` share a type, `120000` and `160000` do not.
const IFMT: u32 = 0o170000;

/// `def_ff`'s scratch-buffer size in `xdiff/xutils.c`; the function name is truncated to it.
const FUNCNAME_MAX: usize = 80;

pub(crate) use super::diff::{normalize_line as normalize, Whitespace};

/// Every long option `git diff-pairs` accepts, in `struct option` order. Its own
/// table is `OPT_END()` alone (builtin/diff-pairs.c:45), so the whole table is what
/// `add_diff_options()` appends (diff.c:6041).
///
/// `parse_options()` resolves an argument against this table before anything else
/// happens, so a name no entry claims is `error: unknown option` and 129, not a gap
/// in this port. Order is load-bearing: it decides which two spellings an
/// `ambiguous option:` sentence names, and `--no-patch` / `--no-prefix` /
/// `--no-renames` are entries spelled with their own `no-`, which parse-options
/// reads as the *unset* sense of the stem.
pub(super) const LONG_OPTS: &[LongOpt] = &[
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

/// Every short option the same table accepts.
const KNOWN_SHORT: &[u8] = b"abhlpsuwzBCDGIMORSUWX";

/// Whether `parse_options()` would resolve `arg` against the diff-pairs option table.
///
/// A long option is looked up without its `=<value>`; a short option carries its value
/// attached, so only the letter is looked up.
fn is_known_option(arg: &str) -> bool {
    match arg.strip_prefix("--") {
        // The caller has already run the name through [`super::canonical_long`], so an
        // abbreviation arrives spelled out; the lookup still goes through the resolver
        // rather than a second list, to keep one table as the only statement of what
        // the command accepts.
        Some(body) => matches!(
            super::resolve_long(LONG_OPTS, body),
            super::Resolved::One(..)
        ),
        None => arg.as_bytes().get(1).is_some_and(|c| KNOWN_SHORT.contains(c)),
    }
}

/// Whether `parse_options()` would answer `arg` with `unknown option` / `unknown
/// switch` against the `add_diff_options()` table: a long name no entry claims, even
/// as an abbreviation, or a short letter the table does not carry. An ambiguous
/// abbreviation is not unknown — parse-options reports it differently.
pub(crate) fn is_unknown_diff_option(arg: &str) -> bool {
    match arg.strip_prefix("--") {
        Some(body) => matches!(super::resolve_long(LONG_OPTS, body), super::Resolved::Unknown),
        None => arg.as_bytes().get(1).is_some_and(|c| !KNOWN_SHORT.contains(c)),
    }
}

/// git's unknown-option convention: the complaint, then the usage block, exit 129.
///
/// A long option is quoted in full including any `=<value>`; a short one by its letter
/// alone, the rest of the argument being that option's value.
fn unknown_option(arg: &str) -> Status {
    match arg.strip_prefix("--") {
        Some(rest) => eprintln!("error: unknown option `{rest}'"),
        None => eprintln!("error: unknown switch `{}'", &arg[1..2]),
    }
    eprint!("{USAGE_LINE}{DIFF_OPTIONS}");
    Status::from(129)
}

/// The `--relative[=<p>]` / `--no-relative` selection.
enum Relative {
    /// git's default: paths stay repository-root relative.
    No,
    /// Bare `--relative`: use the current directory's prefix within the worktree.
    Cwd,
    /// `--relative=<p>`: use the given directory as the prefix.
    Path(BString),
}

/// Where the listing should be re-anchored, per `--rotate-to`/`--skip-to`.
enum Anchor {
    /// `--rotate-to=<p>`: move everything before `<p>` to the end.
    Rotate(BString),
    /// `--skip-to=<p>`: drop everything before `<p>`.
    Skip(BString),
}

/// The one pickaxe/`-I` pattern type, [`diff_pickaxe::Needle`], under the name this
/// module's callers already use.
pub(crate) use super::diff_pickaxe::Needle;

/// The one `-G`/`-I`/`-S --pickaxe-regex` compiler, [`diff_pickaxe::compile_regex`],
/// re-exported under the name this module's callers already use.
pub(crate) use super::diff_pickaxe::compile_regex;

fn matches_any(pats: &[Needle], line: &[u8]) -> bool {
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
pub(crate) enum PickaxeKind {
    Occurrences(Needle),
    Grep(Needle),
    ObjFind(Vec<ObjectId>),
}

pub(crate) struct Pickaxe {
    pub(crate) kind: PickaxeKind,
    /// `--pickaxe-all`: keep every pair when any one of them matches.
    pub(crate) all: bool,
}

/// Which output formats are active. git ORs these together and only falls back to a
/// patch when none was requested.
#[derive(Default)]
struct Formats {
    patch: bool,
    raw: bool,
    name_only: bool,
    name_status: bool,
    numstat: bool,
    stat: bool,
    shortstat: bool,
    summary: bool,
    /// `DIFF_FORMAT_DIRSTAT` — `--dirstat`/`-X`/`--cumulative`/`--dirstat-by-file`.
    dirstat: bool,
    /// `DIFF_FORMAT_CHECKDIFF` — `--check`.
    check: bool,
    no_output: bool,
    /// `opt->line_termination == 0`: the raw/name records are NUL-separated and
    /// NUL-terminated instead of TAB/LF. `git diff-pairs` refuses to run without `-z`,
    /// so this is always set on that path; an in-process caller may want the ordinary
    /// line-terminated form.
    nul: bool,
}

impl Formats {
    /// The formats `diff_setup_done()` forces recursion for (diff.c:5318-5325) — the
    /// ones that have to read a blob. `DIFF_FORMAT_RAW`, `DIFF_FORMAT_NAME` and
    /// `DIFF_FORMAT_NAME_STATUS` are deliberately absent: they print modes, ids and
    /// names only.
    fn reads_content(&self) -> bool {
        self.patch
            || self.numstat
            || self.stat
            || self.shortstat
            || self.summary
            || self.dirstat
            || self.check
    }

    /// Whether any format was requested explicitly (so the patch default does not apply).
    fn requested(&self) -> bool {
        self.patch
            || self.raw
            || self.name_only
            || self.name_status
            || self.numstat
            || self.stat
            || self.shortstat
            || self.summary
            || self.dirstat
            || self.check
            || self.no_output
    }

    /// Whether one of the per-pair "name" formats runs before the stat block.
    fn name_group(&self) -> bool {
        self.raw || self.name_only || self.name_status
    }

    /// The clear half of the `OPT_BITOP(..., DIFF_FORMAT_NO_OUTPUT)` entries: every
    /// format bit git ORs in also drops `-s`. The three `OPT_BIT_F` options
    /// (`--check`, `--name-only`, `--name-status`) deliberately do not.
    fn or_patch(&mut self) {
        self.patch = true;
        self.no_output = false;
    }
    fn or_raw(&mut self) {
        self.raw = true;
        self.no_output = false;
    }
    fn or_numstat(&mut self) {
        self.numstat = true;
        self.no_output = false;
    }
    fn or_shortstat(&mut self) {
        self.shortstat = true;
        self.no_output = false;
    }
    fn or_summary(&mut self) {
        self.summary = true;
        self.no_output = false;
    }
    /// `diff_opt_stat()` / `diff_opt_compact_summary()` both clear `-s` as well.
    fn or_stat(&mut self) {
        self.stat = true;
        self.no_output = false;
    }
    /// `parse_dirstat_opt()` clears `-s` and sets `DIFF_FORMAT_DIRSTAT`.
    fn or_dirstat(&mut self) {
        self.dirstat = true;
        self.no_output = false;
    }

    /// `OPT_SET_INT('s', "no-patch", &options->output_format, DIFF_FORMAT_NO_OUTPUT)`:
    /// `-s` *assigns* the format word, so it wipes every bit set before it.
    fn set_no_output(&mut self) {
        *self = Formats {
            no_output: true,
            ..Formats::default()
        };
    }

    /// `diff_setup_done()`'s `check_mask`: the four formats that cannot be combined.
    fn check_mask_bits(&self) -> u32 {
        u32::from(self.name_only)
            + u32::from(self.name_status)
            + u32::from(self.check)
            + u32::from(self.no_output)
    }

    /// `diff_setup_done()`: `--name-only`, `--name-status`, `--check` and `-s` turn
    /// every other output format off.
    fn clear_others(&mut self) {
        self.raw = false;
        self.numstat = false;
        self.stat = false;
        self.shortstat = false;
        self.dirstat = false;
        self.summary = false;
        self.patch = false;
    }
}

/// Parsed command-line options for a single `diff-pairs` invocation.
struct Opts {
    formats: Formats,
    ctx: u32,                  // -U<n>
    full_index: bool,          // --full-index
    src_prefix: BString,       // --src-prefix / --no-prefix
    dst_prefix: BString,       // --dst-prefix / --no-prefix
    exit_code: bool,           // --exit-code / --quiet
    ws: Whitespace,            // -w / -b / --ignore-space-at-eol / --ignore-cr-at-eol
    ignore_lines: Vec<Needle>, // -I<re>
    reverse: bool,             // -R
    /// [`RouteCtx::queue_time_reverse`]: whether `reverse` swaps the queue ahead of
    /// `diffcore_std()` and moves the status letter, which it does for every caller
    /// but `diff-pairs` itself.
    queue_time_reverse: bool,
    filter: Option<super::diff_filter::Filter>, // --diff-filter, every occurrence or-ed in
    pickaxe: Option<Pickaxe>,  // -S / -G / --find-object (finalized after parse)
    relative: Relative,
    anchor: Option<Anchor>, // --rotate-to / --skip-to
    stat: StatWidths,
    /// `--compact-summary`: annotate names with `(gone)`, `(new)`, `(mode +x)`, …
    compact_summary: bool,
    // --output-indicator-new / -old / -context: the character printed at the start of an
    // added / removed / context body line, replacing '+' / '-' / ' '.
    ind_new: u8,
    ind_old: u8,
    ind_context: u8,
    // --diff-algorithm / --minimal / --histogram: overrides the algorithm gitoxide would
    // otherwise pick for the internal blob diff. `None` keeps gitoxide's own default.
    algo: Option<gix::diff::blob::Algorithm>,
    // -a / --text: force a textual diff even for content flagged binary.
    text: bool,
    /// `--line-prefix=<s>`: written at the start of every record git emits.
    line_prefix: Vec<u8>,
    /// `--binary` (`o->flags.binary`): a binary pair's `Binary files … differ` line is
    /// replaced by the `GIT binary patch` payload, and its `index` line widens to full
    /// object names.
    binary: bool,
    /// `o->abbrev` handed down by an in-process caller; see [`render_raw_stream`]'s
    /// `abbrev` argument. Never set by this command's own `--abbrev`, which stock git
    /// ignores here.
    abbrev_explicit: Option<usize>,
    /// `-D`/`--irreversible-delete`: a deletion prints its header and stops, omitting the
    /// pre-image body so the patch cannot be reversed.
    irreversible_delete: bool,
    /// `--indent-heuristic` (git's default) shifts hunk boundaries to indentation-friendly
    /// positions; `--no-indent-heuristic` runs the plain post-processing pass instead.
    indent_heuristic: bool,
    /// `--ignore-blank-lines`: `XDF_IGNORE_BLANK_LINES`, marking an all-blank change
    /// ignorable so an isolated one is dropped from the hunk stream entirely.
    ignore_blank_lines: bool,
    /// `-W`/`--function-context`: `XDL_EMIT_FUNCCONTEXT`, growing each hunk out to the
    /// enclosing function's boundaries.
    func_context: bool,
    /// `--inter-hunk-context=<n>`: `xecfg.interhunkctxlen`, the extra gap two changes may
    /// span and still share one hunk.
    inter_hunk_ctx: usize,
    /// `-O<file>`: `diffcore_order`'s glob list, read lazily so an unreadable file is only
    /// fatal once there is a non-empty queue to sort — exactly `prepare_order`'s timing.
    orderfile: Option<String>,
    /// The `diffcore_std()` rename/copy/break knobs. `diff-pairs` is plumbing, so
    /// detection is off unless `-M`/`-C`/`-B` asks for it (`diff.renames` is a
    /// porcelain-only default and is never read here).
    rename: diffcore_rename::Options,
    /// `--color[=<when>]` / `--no-color`; `None` defers to `color.diff` /
    /// `diff.color` / `color.ui` and the terminal test.
    color_when: Option<diff_color::ColorWhen>,
    /// `--ws-error-highlight=<kind>`, seeded from `diff.wsErrorHighlight`.
    ws_error_highlight: u32,
    /// `--dirstat[=<p>]`/`-X[<p>]`/`--cumulative`/`--dirstat-by-file[=<p>]`. Only
    /// consulted when `formats.dirstat` is on. `diff.dirstat` deliberately does not
    /// seed it: `builtin/diff-pairs.c` calls `repo_init_revisions()` (which copies
    /// `default_diff_options`) *before* `repo_config()`, so the config never reaches
    /// this command's options — it is read only to report its own parse errors.
    dirstat: diff_files::DirStat,
    /// Whether the host command lets `diff.dirstat` seed [`Self::dirstat`]; see
    /// [`RouteCtx::dirstat_config`].
    dirstat_config: bool,
    /// Every parameter list the `--dirstat` family carried, in order. The repository
    /// is not open while the options are scanned, so a host that *does* let
    /// `diff.dirstat` through has to fold the config in underneath these afterwards
    /// — which is the order `repo_diff_setup()` and parse-options run in.
    dirstat_params: Vec<String>,
    /// `--ignore-submodules[=<when>]`: `all` (and the bare form) drops gitlink pairs
    /// outright. `none`/`untracked`/`dirty` only concern a worktree comparison, which
    /// `diff-pairs` never performs, so they leave the pair in place — as in git.
    ignore_submodules: bool,
    /// `o->flags.override_submodule_config`, raised by *any* form of
    /// `--ignore-submodules`. It stops `is_submodule_ignored()` from consulting
    /// `.gitmodules`, which is the only thing that ever reads the index here.
    ignore_submodules_set: bool,
    /// `--submodule[=<format>]` (`parse_submodule_params()`): how a `160000` pair is
    /// rendered in the patch.
    submodule_format: SubmoduleFormat,
    /// `--ext-diff` / `--no-ext-diff` (`o->flags.allow_external`). Off by default:
    /// `diff_setup()` only turns external drivers on for the porcelain commands.
    allow_external: bool,
    /// The caller's `show_log()` output, written ahead of the diff only when the
    /// queue survives `diffcore_std()` — see [`RouteCtx::log_header`].
    log_header: Option<Vec<u8>>,
    /// The inverse of `builtin/diff-pairs.c`s `skip_resolving_statuses`. That flag is
    /// specific to reading pairs off stdin, where the status letters are given; every
    /// other caller of `diffcore_std()` — `diff-tree` routed through here included —
    /// runs `diff_resolve_rename_copy()` and expects it to assign them.
    resolve_statuses: bool,
    /// `r->index` once the command has read it, which is what lets `reuse_worktree_file()` hand
    /// `diff_populate_filespec()` a checked-out file in place of its blob (diff.c:4505-4506).
    istate: Option<super::filespec::Istate>,
    /// `core.bigFileThreshold` does not parse, which the first `diff_filespec_is_binary()` to ask
    /// for it dies on ([`super::filespec::ThresholdRefusal`]).
    bad_threshold: bool,
}

/// git's `enum diff_submodule_format`, restricted to the two this port renders.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SubmoduleFormat {
    /// `DIFF_SUBMODULE_SHORT` — the `Subproject commit <oid>` line diff, which is
    /// what a gitlink pair already renders as.
    Short,
    /// `DIFF_SUBMODULE_LOG` — the `Submodule <path> <a>..<b>:` header and the
    /// `--left-right --first-parent` commit list beneath it. This is what the bare
    /// `--submodule` selects.
    Log,
    /// `DIFF_SUBMODULE_INLINE_DIFF` — the same header, then the submodule's own
    /// `git diff` run inside it with the gitlink path glued onto both prefixes.
    /// Shares [`super::diff::submodule_inline_section`] with `git diff`.
    InlineDiff,
}

/// `--textconv`'s resolved driver machinery, shared by every pair in a batch, or
/// `None` when the flag was never given — plumbing has `DIFF_OPT_ALLOW_TEXTCONV`
/// off by default. The `RefCell` is what lets the `&`-borrowed diff pipeline drive
/// the attribute stack's mutable cursor, which `userdiff_find_by_path()` needs to
/// answer one path at a time.
type TextconvRef<'a, 'repo> = Option<&'a std::cell::RefCell<super::cat_file::Textconv<'repo>>>;

/// One raw-format record: a pre-computed file pair.
#[derive(Clone)]
struct Pair {
    old_mode: u32,
    new_mode: u32,
    old_id: ObjectId,
    new_id: ObjectId,
    /// The status token verbatim, e.g. `M`, `A`, `R100`.
    status: BString,
    old_path: BString,
    /// Equal to `old_path` unless the status carries a second path (rename/copy).
    new_path: BString,
    /// git's `check_pair_status()` case `0`: `diffcore_break()` produced this pair and
    /// no `diff_resolve_rename_copy()` ran to give it a status letter, which is fatal
    /// in every format that consults the status (all of them except `--summary`).
    unresolved: bool,
    /// `pe` in `builtin_diff()` (diff.c:3622-3624): the userdiff driver whose
    /// `funcname`/`xfuncname` pattern supplies this pair's `@@ … @@ <section>`
    /// headings, resolved by [`resolve_funcnames`] after `diffcore_std()` has settled
    /// the queue and before `strip_prefix()` shortens any path. `None` leaves
    /// `xecfg.find_func` NULL, which is xdiff's `def_ff` heuristic.
    ff: Option<std::sync::Arc<crate::userdiff::Driver>>,
    /// Each side's own driver, which `init_diff_words_data()` asks for a word regex
    /// (diff.c:2347-2348).
    drivers: (Option<std::sync::Arc<crate::userdiff::Driver>>, Option<std::sync::Arc<crate::userdiff::Driver>>),
    /// Whether `diffcore_rename()` settled each side's `is_binary` from its content, so that
    /// `core.bigFileThreshold` is not asked about it ([`diffcore_rename::FileSpec::judged`]).
    judged: (bool, bool),
}

impl Pair {
    fn kind(&self) -> u8 {
        self.status[0]
    }

    /// This pair as the shared external-diff engine sees it.
    fn ext(&self) -> ExtPair {
        ExtPair {
            old_path: self.old_path.clone(),
            new_path: self.new_path.clone(),
            old_id: self.old_id,
            new_id: self.new_id,
            old_mode: self.old_mode,
            new_mode: self.new_mode,
            old_oid_valid: true,
            new_oid_valid: true,
            kind: self.kind(),
            score: self.score(),
            dirty: [false, false],
            shown: None,
        }
    }

    /// The similarity/dissimilarity score encoded in the status token, if any.
    fn score(&self) -> u32 {
        std::str::from_utf8(&self.status[1..])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    }

    fn old_valid(&self) -> bool {
        self.old_mode != 0
    }

    fn new_valid(&self) -> bool {
        self.new_mode != 0
    }

    /// git's `DIFF_PAIR_TYPE_CHANGED`: both sides exist but their `S_IFMT` differs.
    fn type_changed(&self) -> bool {
        self.old_valid() && self.new_valid() && (self.old_mode & IFMT) != (self.new_mode & IFMT)
    }
}

/// Per-pair blob analysis: line counts, whether the content is binary, the two raw
/// blob buffers (used by the pickaxe) and the rendered hunks (empty when the two sides
/// compare equal under the active whitespace rules).
struct Analysis {
    add: u32,
    del: u32,
    binary: bool,
    old_data: Vec<u8>,
    new_data: Vec<u8>,
    /// The buffers `builtin_diff()` actually fed to xdiff when `--textconv` replaced a
    /// side: `fill_textconv()`'s output. `None` whenever the raw blobs were diffed.
    /// Only the hunk stream and `check_blank_at_eof()` read these — the pickaxe,
    /// `--check`, `--dirstat` and the `Bin <a> -> <b>` stat sizes all read the raw
    /// blobs, since none of those paths calls `fill_textconv()` in git either.
    converted: Option<(Vec<u8>, Vec<u8>)>,
    hunks: Vec<u8>,
}

/// `git diff-pairs` — see the module documentation for the covered surface.
pub fn diff_pairs(args: &[String]) -> Result<std::process::ExitCode> {
    Ok(render_raw_stream(args, None, None, RouteCtx::default())?.into())
}

/// The body of [`diff_pairs`], with the raw-pair stream supplied instead of read from
/// stdin and the rendered bytes appended to `sink` instead of written to stdout.
/// `git diff-tree` is `diff-tree -z -r --raw` piped into this exact renderer, so
/// [`super::diff_tree`] hands its own walk output here rather than growing a second
/// patch/stat/rename implementation.
/// What an *in-process* caller knows that a shell caller cannot express, because
/// stock `git diff-pairs` has no spelling for either.
#[derive(Default, Clone, Copy)]
pub(crate) struct RouteCtx<'a> {
    /// A per-commit header (`show_log()`) that `log_tree_diff_flush()` prints only
    /// once `diffcore_std()` has left the queue non-empty (log-tree.c:929-940):
    ///
    /// ```c
    /// diffcore_std(&opt->diffopt);
    /// if (diff_queue_is_empty(&opt->diffopt)) {
    ///         …
    ///         return 0;
    /// }
    /// ```
    ///
    /// A routed `diff-tree` hands its header here instead of printing it, so a
    /// pickaxe or `--diff-filter` that drops every pair drops the header too.
    pub log_header: Option<&'a [u8]>,
    /// `o->abbrev` as the calling command resolved it (`fill_metainfo()`, diff.c:4915:
    /// `int abbrev = o->abbrev ? o->abbrev : DEFAULT_ABBREV`). Stock `git diff-pairs
    /// --abbrev=<n>` leaves its `index` lines at `core.abbrev` (measured against
    /// 2.55.0) while `git diff-tree -p --abbrev=12` widens them, so a routed run hands
    /// its own value down instead of losing it at the boundary.
    pub abbrev: Option<usize>,
    /// Accept `040000` entries in the pair stream. `builtin/diff-pairs.c` dies on them
    /// and so does this command, but a *tree* diff legitimately queues them: git only
    /// forces recursion for the content formats (`diff_setup_done()`, diff.c:5318), so
    /// `git diff-tree <commit> -M --name-status` reports the two changed top-level
    /// trees. `diffcore_rename()` never considers them — `S_ISREG` gates every
    /// candidate — and only the raw and name emitters ever see one.
    pub allow_trees: bool,
    /// Whether `diff.dirstat` seeds the `--dirstat` parameter block. `diff-pairs`
    /// itself never lets it: `builtin/diff-pairs.c` calls `repo_init_revisions()`
    /// — which copies `default_diff_options` (diff.c:5138) — *before* it reads the
    /// repository config, so `git -c diff.dirstat=files diff-pairs -z --dirstat`
    /// answers exactly as the unset config does (measured against 2.55.0). Every
    /// other command reaches `repo_diff_setup()` the ordinary way round, so a
    /// routed `diff-tree` says yes here.
    pub dirstat_config: bool,
    /// Whether this caller's `-R` is git's `flags.reverse_diff`, applied while the
    /// queue is *built* rather than while it is emitted.
    ///
    /// `diff_addremove()` flips the record itself under that flag —
    ///
    /// ```c
    /// if (options->flags.reverse_diff)
    ///         addremove = (addremove == '+' ? '-' :
    ///                      addremove == '-' ? '+' : addremove);
    /// ```
    ///
    /// — so `diff_resolve_rename_copy()` later reads the swapped filespecs and calls
    /// an addition a deletion. `builtin/diff-pairs.c` has no such stage: it is handed
    /// finished records and swaps only what it prints, which is why stock `git
    /// diff-pairs -R --raw` still reports `A` for a record it reversed (measured
    /// against 2.55.0). A routed `diff-tree` is the first kind, so it says yes here
    /// and its `--stat --compact-summary` annotates a reversed creation `(gone)`.
    pub queue_time_reverse: bool,
    /// Whether the caller read the index before queueing, as `cmd_diff_tree()` does
    /// (builtin/diff-tree.c:133-134); `builtin/diff-pairs.c` reads it only through a gitlink
    /// (see [`queues_read_index`]).
    pub index_read: bool,
    /// `DIFF_PICKAXE_IGNORE_CASE`. It is not one of `add_diff_options()`'s: the caller's
    /// `setup_revisions()` sets it from `-i` / `--regexp-ignore-case`
    /// (revision.c:2690-2692), which is why `git diff-pairs -i` is an unknown switch
    /// while a routed `diff-tree -i -S<s>` folds case.
    pub pickaxe_icase: bool,
    /// Where a routed caller collects what `diffcore_rename()` left for
    /// `diff_warn_rename_limit()`, which it prints itself once its own standard output
    /// is flushed (`diff_result_code()`, diff.c:7524-7528), or never, as
    /// `print_commit_summary()` does. `None` prints the warnings here, as
    /// `cmd_diff_pairs()` does (builtin/diff-pairs.c:198).
    pub rename_warnings: Option<&'a std::cell::Cell<diffcore_rename::Warnings>>,
}

pub(crate) fn render_raw_stream(
    args: &[String],
    pairs: Option<Vec<u8>>,
    sink: Option<&mut Vec<u8>>,
    route: RouteCtx<'_>,
) -> Result<Status> {
    // Dispatch passes the subcommand itself at index 0.
    let args = match args.first().map(String::as_str) {
        Some("diff-pairs") => &args[1..],
        _ => args,
    };

    let mut opts = Opts {
        formats: Formats::default(),
        ctx: 3,
        full_index: false,
        src_prefix: BString::from("a/"),
        dst_prefix: BString::from("b/"),
        exit_code: false,
        ws: Whitespace::Keep,
        ignore_lines: Vec::new(),
        reverse: false,
        queue_time_reverse: route.queue_time_reverse,
        filter: None,
        pickaxe: None,
        relative: Relative::No,
        anchor: None,
        stat: StatWidths::plumbing(),
        compact_summary: false,
        ind_new: b'+',
        ind_old: b'-',
        ind_context: b' ',
        algo: None,
        text: false,
        line_prefix: Vec::new(),
        binary: false,
        abbrev_explicit: route.abbrev,
        irreversible_delete: false,
        indent_heuristic: true,
        ignore_blank_lines: false,
        func_context: false,
        inter_hunk_ctx: 0,
        orderfile: None,
        rename: diffcore_rename::Options::default(),
        color_when: None,
        // git's `ws_error_highlight_default`; `diff.wsErrorHighlight` replaces it
        // once the repository is open, unless a flag already set it.
        ws_error_highlight: diff_color::WSEH_NEW,
        dirstat: diff_files::DirStat::default(),
        dirstat_config: route.dirstat_config,
        dirstat_params: Vec::new(),
        ignore_submodules: false,
        ignore_submodules_set: false,
        submodule_format: SubmoduleFormat::Short,
        allow_external: false,
        log_header: route.log_header.map(<[u8]>::to_vec),
        resolve_statuses: false,
        istate: None,
        bad_threshold: false,
    };
    // Whether a `--ws-error-highlight` flag was seen, so the config default does not
    // overwrite it (git reads the config first and the command line last).
    let mut wseh_explicit = false;
    // `--quiet` sets `flags.quick`, which `diff_setup_done()` — not the option parser —
    // turns into `output_format = DIFF_FORMAT_NO_OUTPUT` plus `exit_with_status`.
    let mut quick = false;
    // `--color-moved*` / `--word-diff*` / `--color-words`, layered over
    // `diff.colorMoved` / `diff.colorMovedWS` / `diff.wordRegex` once the repository
    // is open.
    let mut move_word = diff_color::MoveWordOpts::default();
    let mut nul = false;
    // `--output=<file>`: git redirects the whole diff stream into this file.
    let mut output_file: Option<String> = None;
    // `--follow` is fatal for this command (see the `--follow` arm), but only after the
    // whole command line has been parsed, exactly like git's `diff_setup_done`.
    let mut follow = false;
    // Deferred until the whole line is read so `--pickaxe-regex`/`--pickaxe-all`, which
    // may follow the `-S`/`-G`, can fold in. `b'S'` counts occurrences, `b'G'` greps.
    // `--textconv` / `--no-textconv`: `o->flags.allow_textconv`. The driver machinery
    // itself is only built once the repository is open, since it needs the index.
    let mut allow_textconv = false;
    let mut pickaxe_pending: Option<(u8, Vec<u8>)> = None;
    let mut find_object_args: Vec<String> = Vec::new();
    let mut pickaxe_all = false;
    let mut pickaxe_regex = false;
    // A flag stock git parses happily but this port cannot serve. It is recorded
    // here rather than refused on the spot because `cmd_diff_pairs()` has no
    // opinion about any of these at parse time: its own option table is a bare
    // `OPT_END()` and every name comes from `add_diff_options()`, so
    // `parse_options()` accepts them all and the very next statement is the
    // `-z` requirement. Refusing during the scan put this port's gap ahead of
    // git's own gate, so `git diff-pairs --bin` answered `unsupported flag
    // "--binary"` where stock answers `usage: working without -z is not
    // supported`. The first one seen is the one reported, which is the order the
    // scan used to refuse in.
    let mut unsupported: Option<String> = None;
    let mut anchors: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        // Respell a unique abbreviation as the name it resolves to, ahead of every
        // arm below — including the two value-taking pre-match handlers, so
        // `--color-moved-w <mode>` consumes its separate value the way its full
        // spelling does. Short options and unknown names pass through untouched, so
        // the refusals below still quote what was typed.
        let canonical;
        // `do_get_value()`'s `=<value>` refusal prints its own line and answers
        // 129; like the ambiguity above, the number travels as a [`Status`].
        if super::long_takes_no_value(args[i].as_str(), LONG_OPTS).is_some() {
            return Ok(Status::from(129));
        }
        let s = match super::canonical_long(args[i].as_str(), LONG_OPTS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                // `ambiguous_option()` prints the report and answers 129; the
                // number has to travel as a [`Status`] so a routed `diff-tree`
                // can exit with it rather than with 0.
                let _ = super::ambiguous_option(
                    &args[i],
                    &first,
                    &second,
                    &format!("{USAGE_LINE}{DIFF_OPTIONS}"),
                );
                return Ok(Status::from(129));
            }
        };
        // Fetch the value of a `--opt=v` / `--opt v` / `-Xv` / `-X v` option, advancing
        // the cursor past a separate value argument.
        macro_rules! want_value {
            ($prefix_len:expr) => {{
                let prefix_len: usize = $prefix_len;
                if s.len() > prefix_len {
                    s[prefix_len..].to_string()
                } else {
                    i += 1;
                    match args.get(i) {
                        Some(v) => v.clone(),
                        None => {
                            // parse-options' `error: option `x' requires a value` for a
                            // long name, `switch `x'` for a short one; exit 129 either way.
                            eprintln!("error: {}", diff_color::missing_value(s));
                            return Ok(Status::from(129));
                        }
                    }
                }
            }};
        }
        // `--color-moved-ws <modes>` and `--word-diff-regex <re>` also spell their
        // value as the next argument; parse-options consumes it and then hands the
        // pair to the same callback the `=` form uses.
        if diff_color::needs_separate_value(s) {
            let glued = format!("{s}={}", want_value!(s.len()));
            if let Some(Err(msg)) = move_word.parse_flag(&glued, &mut opts.color_when) {
                eprintln!("{msg}");
                return Ok(Status::from(129));
            }
            i += 1;
            continue;
        }
        // `--color-moved[=<mode>]`, `--color-moved-ws=<modes>`, `--word-diff[=<mode>]`,
        // `--word-diff-regex=<re>` and `--color-words[=<re>]`.
        if let Some(res) = move_word.parse_flag(s, &mut opts.color_when) {
            if let Err(msg) = res {
                eprintln!("{msg}");
                return Ok(Status::from(129));
            }
            i += 1;
            continue;
        }
        match s {
            // `--help-all` is matched whole by a `strcmp()` of its own inside
            // `parse_options_step()`, so it neither abbreviates nor takes an
            // `=<value>`; it renders `USAGE_FULL`, which is this same block
            // because no entry of the table is `PARSE_OPT_HIDDEN`.
            "-h" | "--help-all" => {
                return Ok(Status::from(super::show_usage_status(&format!("{USAGE_LINE}{DIFF_OPTIONS}"))));
            }
            "-z" => nul = true,
            "-p" | "-u" | "--patch" => opts.formats.or_patch(),
            // `diff_opt_binary()` (diff.c:5730) runs `enable_patch_output()` first, so
            // `--binary` turns the patch format on by itself.
            "--binary" => {
                opts.formats.or_patch();
                opts.binary = true;
            }
            "-s" | "--no-patch" => opts.formats.set_no_output(),
            "--raw" => opts.formats.or_raw(),
            "--name-only" => opts.formats.name_only = true,
            "--name-status" => opts.formats.name_status = true,
            "--numstat" => opts.formats.or_numstat(),
            "--shortstat" => opts.formats.or_shortstat(),
            "--summary" => opts.formats.or_summary(),
            "--stat" => opts.formats.or_stat(),
            // `--check` (`OPT_BIT_F`, so it does not clear `-s`).
            "--check" => opts.formats.check = true,
            // The dirstat family (`diff_opt_dirstat()` → `parse_dirstat_opt()`).
            // `-X` is a short `PARSE_OPT_OPTARG`, so only the attached `-Xlines` form
            // carries a value; `--dirstat lines` never consumes the next argument.
            "--dirstat" | "-X" => {
                if let Some(c) = apply_dirstat(&mut opts, "") {
                    return Ok(c);
                }
            }
            _ if s.starts_with("--dirstat=") || (s.starts_with("-X") && s.len() > 2) => {
                let v = s.strip_prefix("--dirstat=").unwrap_or(&s[2..]).to_string();
                if let Some(c) = apply_dirstat(&mut opts, &v) {
                    return Ok(c);
                }
            }
            "--cumulative" => {
                if let Some(c) = apply_dirstat(&mut opts, "cumulative") {
                    return Ok(c);
                }
            }
            // `--dirstat-by-file` folds in `files` first and then its own parameters,
            // so `--dirstat-by-file=lines` really does end up in `lines` mode.
            "--dirstat-by-file" => {
                if let Some(c) = apply_dirstat(&mut opts, "files") {
                    return Ok(c);
                }
                if let Some(c) = apply_dirstat(&mut opts, "") {
                    return Ok(c);
                }
            }
            _ if s.starts_with("--dirstat-by-file=") => {
                if let Some(c) = apply_dirstat(&mut opts, "files") {
                    return Ok(c);
                }
                let v = s["--dirstat-by-file=".len()..].to_string();
                if let Some(c) = apply_dirstat(&mut opts, &v) {
                    return Ok(c);
                }
            }
            _ if s.starts_with("--stat=") => {
                opts.formats.or_stat();
                diffstat::parse_stat_geometry(&mut opts.stat, &s["--stat=".len()..]);
            }
            "--compact-summary" => {
                opts.formats.or_stat();
                opts.compact_summary = true;
            }
            "--no-compact-summary" => opts.compact_summary = false,
            // The four `--stat-*` geometry options are `OPT_INTEGER`s, so git's
            // parse-options accepts both the `--opt=<n>` and the `--opt <n>` spelling.
            "--stat-width" | "--stat-name-width" | "--stat-graph-width" | "--stat-count" => {
                let v = want_value!(s.len());
                opts.formats.or_stat();
                let slot = match s {
                    "--stat-width" => &mut opts.stat.width,
                    "--stat-name-width" => &mut opts.stat.name_width,
                    "--stat-graph-width" => &mut opts.stat.graph_width,
                    _ => &mut opts.stat.count,
                };
                *slot = parse_i64(&v);
            }
            _ if s.starts_with("--stat-width=") => {
                opts.formats.or_stat();
                opts.stat.width = parse_i64(&s["--stat-width=".len()..]);
            }
            _ if s.starts_with("--stat-name-width=") => {
                opts.formats.or_stat();
                opts.stat.name_width = parse_i64(&s["--stat-name-width=".len()..]);
            }
            _ if s.starts_with("--stat-graph-width=") => {
                opts.formats.or_stat();
                opts.stat.graph_width = parse_i64(&s["--stat-graph-width=".len()..]);
            }
            _ if s.starts_with("--stat-count=") => {
                opts.formats.or_stat();
                opts.stat.count = parse_i64(&s["--stat-count=".len()..]);
            }
            "--patch-with-raw" => {
                opts.formats.or_patch();
                opts.formats.or_raw();
            }
            "--patch-with-stat" => {
                opts.formats.or_patch();
                opts.formats.or_stat();
            }
            "--full-index" => opts.full_index = true,
            "--no-full-index" => opts.full_index = false,
            // `--color[=<when>]` / `--no-color` (`OPT_COLOR_FLAG`).
            "--color" => opts.color_when = Some(diff_color::ColorWhen::Always),
            "--no-color" => opts.color_when = Some(diff_color::ColorWhen::Never),
            _ if s.starts_with("--color=") => {
                match diff_color::parse_color_when(&s["--color=".len()..]) {
                    Some(w) => opts.color_when = Some(w),
                    None => {
                        eprintln!(
                            "error: option `color' expects \"always\", \"auto\", or \"never\""
                        );
                        return Ok(Status::from(129));
                    }
                }
            }
            // `--ws-error-highlight=<kind>` / `--ws-error-highlight <kind>`
            // (`diff_opt_ws_error_highlight()`), whose error tail is the prefix of
            // the value git had already accepted.
            _ if s == "--ws-error-highlight" || s.starts_with("--ws-error-highlight=") => {
                let v = &want_value!("--ws-error-highlight=".len());
                match diff_color::parse_ws_error_highlight(v) {
                    Ok(val) => {
                        opts.ws_error_highlight = val;
                        wseh_explicit = true;
                    }
                    Err(accepted) => {
                        eprintln!(
                            "error: unknown value after ws-error-highlight={}",
                            &v[..accepted]
                        );
                        return Ok(Status::from(129));
                    }
                }
            }
            "--no-prefix" => {
                opts.src_prefix.clear();
                opts.dst_prefix.clear();
            }
            "--default-prefix" => {
                opts.src_prefix = BString::from("a/");
                opts.dst_prefix = BString::from("b/");
            }
            "--exit-code" => opts.exit_code = true,
            "--no-exit-code" => opts.exit_code = false,
            // `--quiet` only raises `flags.quick`; `diff_setup_done()` is what turns
            // that into `output_format = DIFF_FORMAT_NO_OUTPUT` and `--exit-code`.
            "--quiet" => quick = true,
            // `OPT_BOOL(0, "quiet", &options->flags.quick)` (diff.c:6258) takes a
            // `--no-` form, which simply lowers the flag again.
            "--no-quiet" => quick = false,
            // -R swaps the two prefixes and, per pair, the two sides at render time.
            "-R" => opts.reverse = true,
            // Whitespace comparison flags.
            "-w" | "--ignore-all-space" => opts.ws = opts.ws.with(Whitespace::IgnoreAll),
            "-b" | "--ignore-space-change" => opts.ws = opts.ws.with(Whitespace::IgnoreChange),
            "--ignore-space-at-eol" => opts.ws = opts.ws.with(Whitespace::IgnoreAtEol),
            "--ignore-cr-at-eol" => opts.ws = opts.ws.with(Whitespace::IgnoreCrAtEol),
            "--ignore-blank-lines" => opts.ignore_blank_lines = true,
            // `-W` only shapes the unified output; unlike `-U<n>` it does not select the
            // patch format, so `-W --stat` prints a diffstat and nothing else.
            "-W" | "--function-context" => opts.func_context = true,
            "--no-function-context" => opts.func_context = false,
            // `OPT_MAGNITUDE`: a k/m/g suffix is accepted, and a value it cannot read is the
            // callback-error `error:` line at 129.
            "--inter-hunk-context" => {
                opts.inter_hunk_ctx = match inter_hunk_ctx(&want_value!(s.len())) {
                    Ok(n) => n,
                    Err(code) => return Ok(code),
                };
            }
            _ if s.starts_with("--inter-hunk-context=") => {
                opts.inter_hunk_ctx = match inter_hunk_ctx(&s["--inter-hunk-context=".len()..]) {
                    Ok(n) => n,
                    Err(code) => return Ok(code),
                };
            }
            // -a / --text: force a textual diff for content git would flag as binary.
            "-a" | "--text" => opts.text = true,
            "--no-text" => opts.text = false,
            // Diff-algorithm selection; the last flag on the command line wins.
            "--minimal" => opts.algo = Some(gix::diff::blob::Algorithm::MyersMinimal),
            "--histogram" => opts.algo = Some(gix::diff::blob::Algorithm::Histogram),
            "--patience" => {
                opts.algo = Some(gix::diff::blob::Algorithm::Patience);
                // `diff_opt_patience()` frees every anchor named before it (diff.c:5845-5853).
                anchors.clear();
            }
            // `diff_opt_anchored()` (diff.c:5544-5556).
            _ if s == "--anchored" || s.starts_with("--anchored=") => {
                let text = match s.strip_prefix("--anchored=") {
                    Some(v) => v.to_string(),
                    None => want_value!(s.len()),
                };
                opts.algo = Some(gix::diff::blob::Algorithm::Patience);
                anchors.push(text);
            }
            "--diff-algorithm" => {
                let v = want_value!(s.len());
                match classify_algo(&v) {
                    AlgoChoice::Use(a) => opts.algo = Some(a),
                    AlgoChoice::Unknown => {
                        eprintln!(
                            "error: option diff-algorithm accepts \"myers\", \"minimal\", \
                             \"patience\" and \"histogram\""
                        );
                        return Ok(Status::from(129));
                    }
                }
            }
            _ if s.starts_with("--diff-algorithm=") => {
                match classify_algo(&s["--diff-algorithm=".len()..]) {
                    AlgoChoice::Use(a) => opts.algo = Some(a),
                    AlgoChoice::Unknown => {
                        eprintln!(
                            "error: option diff-algorithm accepts \"myers\", \"minimal\", \
                             \"patience\" and \"histogram\""
                        );
                        return Ok(Status::from(129));
                    }
                }
            }
            // `diff_opt_ignore_regex()` (diff.c:5859) compiles inline and answers
            // parse-options' `error()`: `error: invalid regex given to -I: '<pat>'`
            // and 129 — the *pattern* is quoted, not the engine's complaint — rather
            // than a `die()`. This had been an `anyhow` bail, which surfaced as
            // `zvcs: <cmd>: …` on exit 1.
            "-I" | "--ignore-matching-lines" => {
                let v = want_value!(s.len());
                match compile_regex(v.as_bytes()) {
                    Ok(re) => opts.ignore_lines.push(Needle::Regex(re)),
                    Err(_) => return Ok(invalid_ignore_regex(&v)),
                }
            }
            _ if s.starts_with("-I") => {
                let v = &s[2..];
                match compile_regex(v.as_bytes()) {
                    Ok(re) => opts.ignore_lines.push(Needle::Regex(re)),
                    Err(_) => return Ok(invalid_ignore_regex(v)),
                }
            }
            _ if s.starts_with("--ignore-matching-lines=") => {
                let v = &s["--ignore-matching-lines=".len()..];
                match compile_regex(v.as_bytes()) {
                    Ok(re) => opts.ignore_lines.push(Needle::Regex(re)),
                    Err(_) => return Ok(invalid_ignore_regex(v)),
                }
            }
            // --diff-filter
            "--diff-filter" => {
                let v = want_value!(s.len());
                if let Some(code) = accumulate_filter(&mut opts.filter, &v) {
                    return Ok(code);
                }
            }
            _ if s.starts_with("--diff-filter=") => {
                if let Some(code) = accumulate_filter(&mut opts.filter, &s["--diff-filter=".len()..]) {
                    return Ok(code);
                }
            }
            // Pickaxe.
            "-S" => pickaxe_pending = Some((b'S', want_value!(s.len()).into_bytes())),
            _ if s.starts_with("-S") => pickaxe_pending = Some((b'S', s.as_bytes()[2..].to_vec())),
            "-G" => pickaxe_pending = Some((b'G', want_value!(s.len()).into_bytes())),
            _ if s.starts_with("-G") => pickaxe_pending = Some((b'G', s.as_bytes()[2..].to_vec())),
            "--pickaxe-all" => pickaxe_all = true,
            "--pickaxe-regex" => pickaxe_regex = true,
            "--find-object" => find_object_args.push(want_value!(s.len())),
            _ if s.starts_with("--find-object=") => {
                find_object_args.push(s["--find-object=".len()..].to_string());
            }
            // --relative / --no-relative
            "--relative" => opts.relative = Relative::Cwd,
            "--no-relative" => opts.relative = Relative::No,
            _ if s.starts_with("--relative=") => {
                opts.relative = Relative::Path(BString::from(&s.as_bytes()["--relative=".len()..]));
            }
            // --rotate-to / --skip-to
            "--rotate-to" => opts.anchor = Some(Anchor::Rotate(want_value!(s.len()).into())),
            _ if s.starts_with("--rotate-to=") => {
                opts.anchor = Some(Anchor::Rotate(BString::from(
                    &s.as_bytes()["--rotate-to=".len()..],
                )));
            }
            "--skip-to" => opts.anchor = Some(Anchor::Skip(want_value!(s.len()).into())),
            _ if s.starts_with("--skip-to=") => {
                opts.anchor = Some(Anchor::Skip(BString::from(
                    &s.as_bytes()["--skip-to=".len()..],
                )));
            }
            // Accepted and ignored, matching stock git: `--abbrev=<n>` has no effect on
            // this command's `index` lines (only `core.abbrev` does).
            "--abbrev" | "--no-abbrev" => {}
            _ if s.starts_with("--abbrev=") => {}
            // `diff_opt_unified()` (diff.c:5353-5367): `strtol()` must consume the whole
            // value, else `error: --unified expects a numerical value` and parse-options'
            // callback-error exit 129 — whichever of `-U<n>` / `--unified=<n>` was typed.
            "-U" => {
                opts.ctx = match unified_ctx(&want_value!(s.len())) {
                    Ok(n) => n,
                    Err(code) => return Ok(code),
                };
                opts.formats.or_patch();
            }
            _ if s.starts_with("-U") || s.starts_with("--unified=") => {
                let value = s.strip_prefix("--unified=").unwrap_or(&s[2..]);
                opts.ctx = match unified_ctx(value) {
                    Ok(n) => n,
                    Err(code) => return Ok(code),
                };
                opts.formats.or_patch();
            }
            "--unified" => opts.formats.patch = true,
            // --output-indicator-new / -old / -context: each takes a single character.
            // git's `diff_opt_char` errors (exit 129) if the value is longer than one byte.
            "--output-indicator-new" => {
                let v = want_value!(s.len());
                if let Err(c) = set_indicator(&mut opts.ind_new, &v, "output-indicator-new") {
                    return Ok(c);
                }
            }
            _ if s.starts_with("--output-indicator-new=") => {
                let v = &s["--output-indicator-new=".len()..];
                if let Err(c) = set_indicator(&mut opts.ind_new, v, "output-indicator-new") {
                    return Ok(c);
                }
            }
            "--output-indicator-old" => {
                let v = want_value!(s.len());
                if let Err(c) = set_indicator(&mut opts.ind_old, &v, "output-indicator-old") {
                    return Ok(c);
                }
            }
            _ if s.starts_with("--output-indicator-old=") => {
                let v = &s["--output-indicator-old=".len()..];
                if let Err(c) = set_indicator(&mut opts.ind_old, v, "output-indicator-old") {
                    return Ok(c);
                }
            }
            "--output-indicator-context" => {
                let v = want_value!(s.len());
                if let Err(c) = set_indicator(&mut opts.ind_context, &v, "output-indicator-context")
                {
                    return Ok(c);
                }
            }
            _ if s.starts_with("--output-indicator-context=") => {
                let v = &s["--output-indicator-context=".len()..];
                if let Err(c) = set_indicator(&mut opts.ind_context, v, "output-indicator-context") {
                    return Ok(c);
                }
            }
            // The three prefix options are `OPT_STRING`s: `--opt=<v>` and `--opt <v>` both
            // parse, so each accepts a detached value as well as an attached one.
            "--src-prefix" => opts.src_prefix = BString::from(want_value!(s.len())),
            _ if s.starts_with("--src-prefix=") => {
                opts.src_prefix = BString::from(&s.as_bytes()["--src-prefix=".len()..]);
            }
            "--dst-prefix" => opts.dst_prefix = BString::from(want_value!(s.len())),
            _ if s.starts_with("--dst-prefix=") => {
                opts.dst_prefix = BString::from(&s.as_bytes()["--dst-prefix=".len()..]);
            }
            "--line-prefix" => opts.line_prefix = want_value!(s.len()).into_bytes(),
            _ if s.starts_with("--line-prefix=") => {
                opts.line_prefix = s.as_bytes()["--line-prefix=".len()..].to_vec();
            }
            // `--output=<file>`: `set_default_output_file` reopens the diff stream on the
            // named file, so nothing reaches stdout.
            "--output" => output_file = Some(want_value!(s.len())),
            _ if s.starts_with("--output=") => output_file = Some(s["--output=".len()..].to_string()),
            // `-O<file>`: `diffcore_order` reorders the queue by the first glob in the
            // file that matches the destination path or any of its directory prefixes.
            // `fix_filename()` turns an empty name into NULL (parse-options.c:64-70),
            // and a missing `:(optional)<file>` keeps the earlier one (:226-229).
            "-O" => {
                let v = want_value!(s.len());
                crate::parseopt::opt_filename(&mut opts.orderfile, &v, crate::parseopt::discovered_prefix)?;
            }
            _ if s.starts_with("-O") => {
                crate::parseopt::opt_filename(&mut opts.orderfile, &s[2..], crate::parseopt::discovered_prefix)?;
            }
            // `-D`: `diff_opt_irreversible_delete` — a deletion emits only its header.
            "-D" | "--irreversible-delete" => opts.irreversible_delete = true,
            // `--indent-heuristic` is git's default (`diff.indentHeuristic` defaults to
            // true); the negation runs imara-diff's plain post-processing pass instead.
            "--indent-heuristic" => opts.indent_heuristic = true,
            "--no-indent-heuristic" => opts.indent_heuristic = false,
            // `--follow` is only meaningful for a revision walk restricted to one path.
            // `diff_setup_done` dies for every other caller, and `diff-pairs` accepts no
            // pathspec at all, so the flag is always fatal here.
            "--follow" => follow = true,
            "--no-follow" => follow = false,
            // Rename/copy/break detection. `diff-pairs` runs the same `diffcore_std()`
            // passes as any other diff command over the pairs it read from stdin
            // (`builtin/diff-pairs.c` calls `diffcore_std()` per batch), so these are
            // parsed exactly as `diff.c` does and handed to `diffcore_rename`.
            "--no-renames" => opts.rename.detect_rename = 0,
            "--rename-empty" => opts.rename.rename_empty = true,
            "--no-rename-empty" => opts.rename.rename_empty = false,
            "-M" | "--find-renames" => {
                opts.rename.rename_score = 0;
                opts.rename.detect_rename = diffcore_rename::DETECT_RENAME;
            }
            _ if s.starts_with("--find-renames=") || (s.starts_with("-M") && s.len() > 2) => {
                let raw = s.strip_prefix("--find-renames=").unwrap_or(&s[2..]);
                let (score, rest) = diffcore_rename::parse_rename_score(raw);
                if !rest.is_empty() {
                    eprintln!("error: invalid argument to find-renames");
                    return Ok(Status::from(129));
                }
                opts.rename.rename_score = score;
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
            _ if s.starts_with("--find-copies=") || (s.starts_with("-C") && s.len() > 2) => {
                let raw = s.strip_prefix("--find-copies=").unwrap_or(&s[2..]);
                let (score, rest) = diffcore_rename::parse_rename_score(raw);
                if !rest.is_empty() {
                    eprintln!("error: invalid argument to find-copies");
                    return Ok(Status::from(129));
                }
                opts.rename.rename_score = score;
                if opts.rename.detect_rename == diffcore_rename::DETECT_COPY {
                    opts.rename.find_copies_harder = true;
                } else {
                    opts.rename.detect_rename = diffcore_rename::DETECT_COPY;
                }
            }
            "--find-copies-harder" => opts.rename.find_copies_harder = true,
            "--no-find-copies-harder" => opts.rename.find_copies_harder = false,
            "-B" | "--break-rewrites" => opts.rename.break_opt = 0,
            _ if s.starts_with("--break-rewrites=") || (s.starts_with("-B") && s.len() > 2) => {
                let raw = s.strip_prefix("--break-rewrites=").unwrap_or(&s[2..]);
                match diffcore_rename::parse_break_opt(raw) {
                    Ok(v) => opts.rename.break_opt = v,
                    Err(()) => {
                        eprintln!("error: break-rewrites expects <n>/<m> form");
                        return Ok(Status::from(129));
                    }
                }
            }
            // `-l<n>` is `OPT_INTEGER`: parse-options' integer wording, `k`/`m`/`g` suffixes included.
            "-l" => {
                let v = want_value!(s.len());
                match super::diff::parse_rename_limit(&v) {
                    Ok(n) => opts.rename.rename_limit = n,
                    Err(_) => return Ok(Status::from(129)),
                }
            }
            _ if s.starts_with("-l") => match super::diff::parse_rename_limit(&s[2..]) {
                Ok(n) => opts.rename.rename_limit = n,
                Err(_) => return Ok(Status::from(129)),
            },
            // `ita_invisible_in_index` is only consulted when a diff is computed against
            // the index (`diff-lib.c`). `diff-pairs` reads its pairs from stdin and never
            // opens the index, so both spellings are inert here, in git as well.
            "--ita-invisible-in-index" | "--ita-visible-in-index" => {}
            // `--max-depth <n>` (`diff_opt_max_depth()`): a `git_parse_int()` whose only
            // consumers are `tree-diff.c`'s recursion guards. `diff-pairs` reads its
            // pairs from stdin and never walks a tree — it dies on a `040000` entry
            // rather than descending — so the depth itself can never be consulted, in
            // stock git as well. The parse *is* live: a non-integer errors with 129.
            "--max-depth" => {
                let v = want_value!(s.len());
                if parse_git_int(&v).is_none() {
                    eprintln!("error: invalid value for '--max-depth': '{v}'");
                    return Ok(Status::from(129));
                }
            }
            _ if s.starts_with("--max-depth=") => {
                let v = &s["--max-depth=".len()..];
                if parse_git_int(v).is_none() {
                    eprintln!("error: invalid value for '--max-depth': '{v}'");
                    return Ok(Status::from(129));
                }
            }
            // `--ignore-submodules[=<when>]` (`handle_ignore_submodules_arg()`).
            "--ignore-submodules" => {
                opts.ignore_submodules = true;
                opts.ignore_submodules_set = true;
            }
            _ if s.starts_with("--ignore-submodules=") => {
                opts.ignore_submodules_set = true;
                match &s["--ignore-submodules=".len()..] {
                    "all" => opts.ignore_submodules = true,
                    // `none`, `untracked` and `dirty` only relax what counts as a
                    // *modification* of a checked-out submodule, which needs a worktree
                    // comparison; `diff-pairs` is handed the pair already, so all three
                    // leave it in the queue.
                    "none" | "untracked" | "dirty" => opts.ignore_submodules = false,
                    v => {
                        eprintln!("fatal: bad --ignore-submodules argument: {v}");
                        return Ok(Status::from(128));
                    }
                }
            }
            // `--textconv` / `--no-textconv` (`DIFF_OPT_ALLOW_TEXTCONV`). Off by
            // default here: `diff_setup()` only turns textconv on for the porcelain
            // commands, so plumbing needs the flag before a `diff.<driver>.textconv`
            // program is ever consulted.
            "--textconv" => allow_textconv = true,
            "--no-textconv" => allow_textconv = false,
            // `--ext-diff` / `--no-ext-diff` (`o->flags.allow_external`). Off by
            // default: `diff_setup()` leaves external drivers off for plumbing, so
            // `--no-ext-diff` asks for the state this command starts in.
            "--ext-diff" => opts.allow_external = true,
            "--no-ext-diff" => opts.allow_external = false,
            // `--submodule[=<format>]` (`parse_submodule_params()`): the bare form is
            // `log`, matching `diff_opt_submodule()`'s `arg ? arg : "log"`.
            "--submodule" => opts.submodule_format = SubmoduleFormat::Log,
            _ if s.starts_with("--submodule=") => {
                match &s["--submodule=".len()..] {
                    "short" => opts.submodule_format = SubmoduleFormat::Short,
                    "log" => opts.submodule_format = SubmoduleFormat::Log,
                    "diff" => opts.submodule_format = SubmoduleFormat::InlineDiff,
                    v => {
                        eprintln!("error: failed to parse --submodule option parameter: '{v}'");
                        return Ok(Status::from(129));
                    }
                }
            }
            // `parse_options_step()` consumes a lone `--` before any table lookup
            // (parse-options.c: `if (!arg[2]) { ... ctx->argc--; ctx->argv++;
            // break; }`), so it ends option parsing rather than being looked up
            // — where it resolved to nothing and was reported as
            // ``unknown option `''``.
            "--" => break,
            // A name `parse_options()` has never heard of is rejected there, before any
            // of this command's own work begins — it is git's error, not a gap here.
            _ if !is_known_option(&s) => return Ok(unknown_option(&s)),
            // A flag stock git accepts and this port has not implemented. The
            // message carries no inventory of what *is* ported: that list is an
            // implementation detail of this module, it goes stale the moment a flag
            // lands, and stock git never prints anything like it.
            _ => {
                unsupported.get_or_insert_with(|| format!("unsupported flag {s:?}"));
            }
        }
        i += 1;
    }
    set_anchor_texts(anchors);

    // ---- diff_setup_done() ----
    // `check_mask`: `--name-only`, `--name-status`, `--check` and `-s` are mutually
    // exclusive, and any one of them turns every other output format off. `--quiet`
    // is *not* part of the mask — it only raises `flags.quick`, which is applied
    // further down, so `--quiet --check` is legal where `-s --check` is not.
    if opts.formats.check_mask_bits() > 1 {
        return Ok(fatal(
            "options '--name-only', '--name-status', '--check', and '-s' cannot be used together",
        ));
    }
    if opts.formats.check_mask_bits() == 1 {
        opts.formats.clear_others();
    }
    // `diff_setup_done` runs before the `-z` requirement is checked, so `--follow` wins
    // over the usage error just as it does in stock git.
    if follow {
        return Ok(fatal("--follow requires exactly one pathspec"));
    }
    // `diff_setup_done()` (diff.c:5288): `--find-copies-harder` turns copy detection on
    // by itself. `-C -C` already arrives here with `detect_rename` set by its second
    // `-C`; a lone `--find-copies-harder` sets only the flag, and without this the
    // rename pass — and with it the copy this flag exists to find — never runs.
    if opts.rename.find_copies_harder {
        opts.rename.detect_rename = diffcore_rename::DETECT_COPY;
    }
    // `flags.quick`: showing the first hit found makes no sense, so the whole output is
    // dropped and the exit status carries the answer instead.
    if quick {
        opts.formats.set_no_output();
        opts.exit_code = true;
        opts.rename.detect_rename = 0;
        opts.rename.find_copies_harder = false;
    }
    // `builtin/diff-pairs.c` refuses to parse anything but the NUL-terminated stream.
    // An in-process caller has already produced that stream, so the flag it would have
    // had to pass only decides how the raw/name records come back out.
    if !nul && pairs.is_none() {
        eprintln!("usage: working without -z is not supported");
        return Ok(Status::from(129));
    }
    // Only now, once every refusal `cmd_diff_pairs()` itself makes has had its
    // turn, does a gap in this port get to speak.
    if let Some(msg) = unsupported {
        bail!("{msg}");
    }
    opts.formats.nul = nul;
    // `skip_resolving_statuses` exists because `diff-pairs` is handed status letters on
    // stdin; an in-process caller queues raw pairs the way `diff_tree_oid()` does and
    // needs `diff_resolve_rename_copy()` to assign them.
    opts.resolve_statuses = pairs.is_some();
    if !opts.formats.requested() {
        opts.formats.or_patch();
    }

    let repo = match crate::setup::discover() {
        Ok(r) => r,
        Err(_) => {
            eprintln!("fatal: not a git repository (or any of the parent directories): .git");
            return Ok(Status::from(128));
        }
    };
    if !wseh_explicit {
        if let Ok(v) = diff_color::ws_error_highlight_default(&repo) {
            opts.ws_error_highlight = v;
        }
    }
    // `diff_setup_done()` (diff.c:5317-5318): with rename detection on, an unset `-l`
    // takes `diff_rename_limit_default`, which `git_diff_basic_config()` sets from
    // `diff.renameLimit` (diff.c:483-484). `cmd_diff_pairs()` and `cmd_diff_tree()`
    // both load that callback (builtin/diff-pairs.c:59, builtin/diff-tree.c:127), and
    // the default lives in a static, so the order against `repo_init_revisions()`
    // does not matter here.
    if opts.rename.detect_rename != 0 && opts.rename.rename_limit < 0 {
        opts.rename.rename_limit = repo
            .config_snapshot()
            .integer("diff.renameLimit")
            .unwrap_or(diffcore_rename::DEFAULT_RENAME_LIMIT);
    }
    // The gitattributes stack and filter pipeline `userdiff_find_by_path()` and
    // `prep_temp_blob()` need, built once for the whole stream as git builds its
    // attribute check once and reuses it for every filespec. `--textconv` and
    // `--ext-diff` both drive it, so one instance serves both.
    let drivers = if allow_textconv || opts.allow_external {
        match super::cat_file::Textconv::new(&repo) {
            Ok(t) => Some(std::cell::RefCell::new(t)),
            Err(e) => return Ok(fatal(&e.to_string())),
        }
    } else {
        None
    };
    let textconv = if allow_textconv { drivers.as_ref() } else { None };
    // `git_diff_basic_config()`'s `diff.dirstat` arm parses the value and warns about
    // whatever it could not understand. It cannot change *this* command's behaviour:
    // `builtin/diff-pairs.c` runs `repo_init_revisions()` — which copies
    // `default_diff_options` — before `repo_config()`, so the parsed parameters land in
    // a struct the command has already finished copying from. The warning is the whole
    // of the observable effect, and it is emitted whether or not `--dirstat` was given.
    {
        let snap = repo.config_snapshot();
        if let Some(v) = snap.string("diff.dirstat") {
            let mut seeded = diff_files::DirStat::default();
            let errors = diff_files::parse_dirstat_params(&v.to_string(), &mut seeded);
            if !errors.is_empty() {
                eprint!("warning: Found errors in 'diff.dirstat' config variable:\n{errors}\n");
            }
            // A host that reaches `repo_diff_setup()` the ordinary way round — every
            // command except `diff-pairs` itself — starts from the configured block
            // and lets each `--dirstat=<params>` refine it, so replay the flags in
            // the order they were given on top of what the config chose.
            if opts.dirstat_config {
                for params in &opts.dirstat_params {
                    let _ = diff_files::parse_dirstat_params(params, &mut seeded);
                }
                opts.dirstat = seeded;
            }
        }
    }
    // `--color[=<when>]` / `--no-color` and, with no switch given, the terminal
    // test alone: `git diff-pairs` loads `git_diff_basic_config`
    // (`builtin/diff-pairs.c:59`), as does the `diff-tree`
    // (`builtin/diff-tree.c:127`) that reaches this renderer through
    // [`render_raw_stream`], so `color.diff` and `color.ui` cannot turn color on
    // here. The `color.diff.<slot>` palette that same callback does read still
    // applies.
    let colors = diff_color::DiffColors::resolve(
        &repo,
        diff_color::resolve_color_plumbing(opts.color_when),
    );
    let ws_rule = diff_color::whitespace_rule_cfg(&repo);
    // `whitespace_rule()`'s one `static struct attr_check` (ws.c:84-90) for the whole
    // stream: `--check` and the patch share it across every batch, and it is built by
    // its first lookup.
    let mut ws_rules: Option<super::diff::WsRules<'_>> = None;
    let mut extra = match move_word.resolve(&repo) {
        Ok(e) => e,
        Err(msg) => {
            eprintln!("{msg}");
            return Ok(Status::from(128));
        }
    };
    // `external_diff()` (diff.c:558) and `diff_setup_done()`'s two consequences of it:
    // a `GIT_EXTERNAL_DIFF` that is allowed to run turns `--color-moved` off, since
    // move detection needs the symbol stream the driver's output never enters.
    let ext_env = match external_diff_env() {
        Ok(e) => e,
        Err(msg) => return Ok(fatal(&msg)),
    };
    let ext = match (opts.allow_external, drivers.as_ref()) {
        (true, Some(d)) => {
            if ext_env.is_some() {
                extra.color_moved = None;
            }
            Some(ExtCtx {
                drivers: d,
                env: ext_env,
                counter: std::cell::Cell::new(0),
                index_read: std::cell::Cell::new(route.index_read),
                index: std::cell::OnceCell::new(),
            })
        }
        _ => None,
    };
    opts.bad_threshold = crate::config::big_file_threshold_refusal(&repo).is_some();
    if route.index_read {
        opts.istate = super::filespec::Istate::read(&repo);
    }

    // Finalize the pickaxe now that the whole line has been read.
    opts.pickaxe = match finalize_pickaxe(
        &repo,
        pickaxe_pending,
        find_object_args,
        pickaxe_all,
        pickaxe_regex,
        route.pickaxe_icase,
    ) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("{msg}");
            return Ok(Status::from(128));
        }
    };

    // -R swaps the two prefixes once, globally.
    if opts.reverse {
        std::mem::swap(&mut opts.src_prefix, &mut opts.dst_prefix);
    }

    let input = match pairs {
        Some(v) => v,
        None => {
            let mut v = Vec::new();
            std::io::stdin().read_to_end(&mut v)?;
            v
        }
    };

    let hexsz = repo.object_hash().len_in_hex();
    let base_abbrev = base_abbrev(&repo);
    let mut cache = repo.diff_resource_cache_for_tree_diff()?;

    let stdout = std::io::stdout();
    // `--output=<file>` swaps the diff stream for a freshly truncated file; git's
    // `xfopen` reports the failure verbatim and exits 128. An in-process caller
    // (`diff-tree`) passes its own buffer instead, so its commit-id lines and this
    // renderer's output interleave in the right order.
    let mut out: Box<dyn Write + '_> = match sink {
        Some(buf) => Box::new(buf),
        None => match &output_file {
            Some(path) => match std::fs::File::create(path) {
                Ok(f) => Box::new(std::io::BufWriter::new(f)),
                Err(e) => {
                    return Ok(fatal(&format!(
                        "could not open '{path}' for writing: {}",
                        io_reason(&e)
                    )))
                }
            },
            None => Box::new(stdout.lock()),
        },
    };
    // `o->flags.has_changes`, assigned by each `diffcore_std()` (see [`flush`]).
    let mut has_changes = false;
    let mut batch: Vec<Pair> = Vec::new();
    // `diff_result_code()` prints the rename-limit warnings once, after the whole
    // stream has been written.
    let mut warnings = diffcore_rename::Warnings::default();
    // `o->flags.check_failed`: sticky across batches, read once by `diff_result_code()`.
    let mut check_failed = false;
    // `o->found_changes`: only consulted when `diff_from_contents` is on.
    let mut found_changes = false;
    // `userdiff_find_by_path()`'s state — the gitattributes stack and the driver list —
    // built once for the whole stream, as git builds its one static `attr_check`. Every
    // batch resolves through it, so a driver's pattern is compiled once no matter how
    // many pairs or `--flush` batches name it.
    let mut ffs = crate::userdiff::Lookup::new(&repo)?;
    let mut cursor = 0usize;

    // Records are NUL-terminated fields; a zero-length header field closes a batch.
    //
    // ```c
    // if (strbuf_getwholeline(&meta, stdin, line_term) == EOF)
    //         break;
    // ```
    //
    // (builtin/diff-pairs.c:106-107.) `strbuf_getwholeline()` reports EOF only when it read
    // nothing at all, so the last field of the stream may be unterminated and is still a
    // field — which is why running out of input is not itself an error here.
    while let Some(header) = getwholeline(&input, &mut cursor) {
        let header = header.as_slice();
        if header.is_empty() {
            match flush(&mut out, &repo, &mut cache, &batch, &opts, base_abbrev, &colors, &extra, ws_rule, &mut ws_rules, &mut warnings, &mut check_failed, textconv, ext.as_ref(), &mut found_changes, &mut has_changes, &mut ffs)? {
                Ok(()) => {}
                Err(code) => return Ok(code),
            }
            out.write_all(b"\0")?;
            out.flush()?;
            batch.clear();
            continue;
        }

        // A tree entry is only legal for the raw and name listings; every content
        // format forces recursion in git, so one reaching here would mean the caller
        // asked this module to read a tree as a blob.
        let allow_trees = route.allow_trees && !opts.formats.reads_content();
        let pair = match parse_header(header, hexsz, allow_trees) {
            Ok(p) => p,
            Err(msg) => return Ok(fatal(&msg)),
        };
        // ```c
        // status = *p++;
        //
        // if (strbuf_getwholeline(&path, stdin, line_term) == EOF)
        //         die(_("got EOF while reading path"));
        // ```
        //
        // (builtin/diff-pairs.c:135-138.) The path is read *before* the status is dispatched
        // on, so a record whose status git does not know still has to have its path — a
        // truncated `:… X` reports the missing path, not the unknown status.
        let Some(old_path) = getwholeline(&input, &mut cursor).map(BString::from) else {
            return Ok(fatal("got EOF while reading path"));
        };
        let new_path = match pair.0 {
            b'A' | b'D' | b'T' | b'M' => old_path.clone(),
            b'R' | b'C' => match getwholeline(&input, &mut cursor).map(BString::from) {
                Some(path) => path,
                None => return Ok(fatal("got EOF while reading destination path")),
            },
            // `default: die(_("unknown diff status: %c"), status);` — one raw byte, whatever
            // it was.
            other => return Ok(unknown_status(other)),
        };

        let (_, mut pair) = pair;
        pair.old_path = old_path;
        pair.new_path = new_path;
        if queues_read_index(&pair, opts.ignore_submodules_set) {
            if let Some(ctx) = ext.as_ref() {
                ctx.index_read.set(true);
            }
            if opts.istate.is_none() {
                opts.istate = super::filespec::Istate::read(&repo);
            }
        }
        batch.push(pair);
    }

    match flush(&mut out, &repo, &mut cache, &batch, &opts, base_abbrev, &colors, &extra, ws_rule, &mut ws_rules, &mut warnings, &mut check_failed, textconv, ext.as_ref(), &mut found_changes, &mut has_changes, &mut ffs)? {
        Ok(()) => {}
        Err(code) => return Ok(code),
    }
    out.flush()?;
    match route.rename_warnings {
        // `cmd_diff_tree()`'s `--stdin` loop keeps the largest `needed_rename_limit`
        // and any `degraded_cc_to_c` over every diff it ran (builtin/diff-tree.c:225-232).
        Some(sink) => {
            let mut kept = sink.get();
            kept.needed_rename_limit = kept.needed_rename_limit.max(warnings.needed_rename_limit);
            kept.degraded_cc_to_c |= warnings.degraded_cc_to_c;
            sink.set(kept);
        }
        None => warnings.emit("diff.renameLimit"),
    }

    // `diff_result_code()`: bit 0 is `--exit-code` with changes, bit 1 is `--check`
    // having reported something. They are independent, so `--check --exit-code` on a
    // dirty tree exits 3.
    let mut code = 0u8;
    // `diff_flush()`'s tail (diff.c:7284): with `diff_from_contents` on, `has_changes`
    // is replaced by what the rendering pass found, so an external driver that reports
    // "equal" can bring the status back to 0. Without it, `diffcore_std()`'s own
    // assignment stands.
    let changed = if opts.diff_from_contents() {
        found_changes
    } else {
        has_changes
    };
    if opts.exit_code && changed {
        code |= 0o1;
    }
    if opts.formats.check && check_failed {
        code |= 0o2;
    }
    Ok(Status::from(code))
}

/// `parse_dirstat_opt()` (diff.c:5454): fold one parameter list into the accumulated
/// `--dirstat` state and turn the format on, or report git's `die()` and its exit code.
fn apply_dirstat(opts: &mut Opts, params: &str) -> Option<Status> {
    opts.dirstat_params.push(params.to_owned());
    let errors = diff_files::parse_dirstat_params(params, &mut opts.dirstat);
    if !errors.is_empty() {
        eprint!("fatal: Failed to parse --dirstat/-X option parameter:\n{errors}\n");
        return Some(Status::from(128));
    }
    opts.formats.or_dirstat();
    None
}

/// `git_parse_int()` → `git_parse_signed()` with an `int` ceiling (config.c): optional
/// leading blanks, then `strtoimax` in base 0 — so `0x10` is hex and `010` is octal —
/// then an optional `k`/`m`/`g` unit suffix, then the end of the string. The value must
/// still fit an `int` after the suffix multiplies it.
pub(super) fn parse_git_int(value: &str) -> Option<i32> {
    let b = value.as_bytes();
    let mut i = 0usize;
    // `strtoimax` skips leading whitespace, so `" 3"` parses but `"3 "` does not.
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let negative = match b.get(i) {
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
    let (radix, start) = if b[i..].starts_with(b"0x") || b[i..].starts_with(b"0X") {
        (16u32, i + 2)
    } else if b.get(i) == Some(&b'0') {
        (8u32, i)
    } else {
        (10u32, i)
    };
    i = start;
    let digits_at = i;
    let mut magnitude: i64 = 0;
    while let Some(d) = b.get(i).and_then(|c| (*c as char).to_digit(radix)) {
        magnitude = magnitude.checked_mul(i64::from(radix))?.checked_add(i64::from(d))?;
        if magnitude > i64::from(u32::MAX) {
            return None;
        }
        i += 1;
    }
    if i == digits_at {
        return None;
    }
    let factor: i64 = match b.get(i) {
        Some(b'k') | Some(b'K') => {
            i += 1;
            1024
        }
        Some(b'm') | Some(b'M') => {
            i += 1;
            1024 * 1024
        }
        Some(b'g') | Some(b'G') => {
            i += 1;
            1024 * 1024 * 1024
        }
        _ => 1,
    };
    if i != b.len() {
        return None;
    }
    let val = magnitude.checked_mul(factor)?;
    let val = if negative { -val } else { val };
    i32::try_from(val).ok()
}

/// `diff_opt_ignore_regex()`'s refusal: parse-options' `error()` naming the
/// pattern, and its 129. Not a `die()`, so there is no `fatal:` and no usage block.
/// `diff_opt_diff_filter()` (diff.c:5449-5479): each `--diff-filter` value ors into
/// the accumulated sets, and a letter that names no change class is refused inline
/// at exit 129.
fn accumulate_filter(filter: &mut Option<super::diff_filter::Filter>, value: &str) -> Option<Status> {
    let f = filter.get_or_insert_with(Default::default);
    match f.accumulate(value) {
        Ok(()) => None,
        Err(bad) => {
            eprintln!("error: unknown change class '{bad}' in --diff-filter={value}");
            Some(Status::from(129))
        }
    }
}

fn invalid_ignore_regex(pat: &str) -> Status {
    eprintln!("error: invalid regex given to -I: '{pat}'");
    Status::from(129)
}

/// Report a git-style fatal error and yield its exit code.
fn fatal(msg: &str) -> Status {
    eprintln!("fatal: {msg}");
    Status::from(128)
}

/// The bare `strerror` text of an I/O failure: Rust appends ` (os error <n>)` to the
/// system message, which git's `%s` of `strerror(errno)` never prints.
pub(crate) fn io_reason(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.find(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

/// `diff_line_prefix()`: `--line-prefix=<s>` is written once at the start of every record
/// git emits. `body` holds records terminated by newlines (the stat block, the summary and
/// the patch), so the prefix goes at the start and after every terminator but the last.
pub(crate) fn append_prefixed(out: &mut Vec<u8>, lp: &[u8], body: &[u8]) {
    if lp.is_empty() {
        out.extend_from_slice(body);
        return;
    }
    for line in byte_lines(body) {
        out.extend_from_slice(lp);
        out.extend_from_slice(line);
    }
}

/// `diff_opt_unified()`'s value check, reported as parse-options reports a callback
/// error: the message alone on stderr and exit 129.
fn unified_ctx(value: &str) -> std::result::Result<u32, Status> {
    if let Err(msg) = crate::diffopt::check("unified", Some(value)) {
        eprintln!("error: {msg}");
        return Err(Status::from(129));
    }
    let n = crate::diffopt::strtol_long(value).unwrap_or(0);
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// `--inter-hunk-context=<n>` (`OPT_MAGNITUDE`): `parse-options`' unsigned reading of the
/// value, reported as it reports a bad one: the message alone on stderr, exit 129.
fn inter_hunk_ctx(value: &str) -> std::result::Result<usize, Status> {
    match crate::optint::unsigned_prec(&crate::optint::long_opt("inter-hunk-context"), value, 4) {
        Ok(n) => Ok(n as usize),
        Err(e) => {
            eprintln!("error: {e}");
            Err(Status::from(129))
        }
    }
}

/// Parse a bare integer for the `--stat-*` width options; git treats a bad value as unset.
fn parse_i64(s: &str) -> i64 {
    s.parse::<i64>().unwrap_or(-1)
}

/// `diff_opt_char`: the value for a `--output-indicator-*` option must be a single byte.
/// git errors with `error: <name> expects a character, got '<val>'` (exit 129) for any
/// value longer than one byte; an empty value leaves the marker as a NUL byte, matching
/// git's read past the empty string.
fn set_indicator(slot: &mut u8, val: &str, name: &str) -> std::result::Result<(), Status> {
    if val.len() <= 1 {
        *slot = val.as_bytes().first().copied().unwrap_or(0);
        Ok(())
    } else {
        eprintln!("error: {name} expects a character, got '{val}'");
        Err(Status::from(129))
    }
}

/// The outcome of resolving a `--diff-algorithm=<name>` value.
enum AlgoChoice {
    Use(gix::diff::blob::Algorithm),
    Unknown,
}

/// Map a `--diff-algorithm` value to an imara-diff algorithm, matching git's
/// case-insensitive `parse_algorithm` (which accepts `myers`/`default`, `minimal`,
/// `histogram` and `patience`).
fn classify_algo(name: &str) -> AlgoChoice {
    use gix::diff::blob::Algorithm::{Histogram, Myers, MyersMinimal, Patience};
    match name.to_ascii_lowercase().as_str() {
        "myers" | "default" => AlgoChoice::Use(Myers),
        "minimal" => AlgoChoice::Use(MyersMinimal),
        "histogram" => AlgoChoice::Use(Histogram),
        "patience" => AlgoChoice::Use(Patience),
        _ => AlgoChoice::Unknown,
    }
}

/// Resolve the deferred pickaxe request into a [`Pickaxe`]. The last of `-S`/`-G`/
/// `--find-object` wins (they share one option slot in git).
fn finalize_pickaxe(
    repo: &gix::Repository,
    pending: Option<(u8, Vec<u8>)>,
    find_object_args: Vec<String>,
    all: bool,
    regex: bool,
    icase: bool,
) -> std::result::Result<Option<Pickaxe>, String> {
    if !find_object_args.is_empty() {
        let mut ids = Vec::new();
        for arg in &find_object_args {
            match repo.rev_parse_single(arg.as_str()) {
                Ok(id) => ids.push(id.detach()),
                Err(_) => return Err(format!("error: unable to resolve '{arg}'")),
            }
        }
        return Ok(Some(Pickaxe {
            kind: PickaxeKind::ObjFind(ids),
            all,
        }));
    }
    let Some((which, pat)) = pending else {
        return Ok(None);
    };
    let needle = diff_pickaxe::compile_needle(pat, which == b'G' || regex, icase)
        .map_err(|e| format!("fatal: invalid regex: {e}"))?;
    let kind = match which {
        b'G' => PickaxeKind::Grep(needle),
        _ => PickaxeKind::Occurrences(needle),
    };
    Ok(Some(Pickaxe { kind, all }))
}

/// Read the NUL-terminated field starting at `at`, returning it and the next offset.
fn take_field(input: &[u8], at: usize) -> Option<(BString, usize)> {
    let end = input.get(at..)?.iter().position(|&b| b == 0)?;
    Some((BString::from(&input[at..at + end]), at + end + 1))
}

/// `strbuf_getwholeline(buf, stdin, '\0')` over a buffer already in memory.
///
/// `None` is its `EOF`, which it reports only when there was nothing left to read; a final
/// field that the producer did not terminate is returned like any other, minus a terminator
/// it never had.
fn getwholeline(input: &[u8], cursor: &mut usize) -> Option<Vec<u8>> {
    if *cursor >= input.len() {
        return None;
    }
    let rest = &input[*cursor..];
    Some(match rest.iter().position(|&b| b == 0) {
        Some(at) => {
            *cursor += at + 1;
            rest[..at].to_vec()
        }
        None => {
            *cursor = input.len();
            rest.to_vec()
        }
    })
}

/// `die(_("unknown diff status: %c"), status)`, which prints the byte it was given
/// rather than a character — a status outside ASCII would come out as two bytes
/// through Rust's `char`.
fn unknown_status(status: u8) -> Status {
    use std::io::Write;
    let mut line = b"fatal: unknown diff status: ".to_vec();
    line.push(status);
    line.push(b'\n');
    let _ = std::io::stderr().write_all(&line);
    Status::from(128)
}

/// Parse `:<omode> <nmode> <ooid> <noid> <status>` into a pair with empty path fields.
fn parse_header(header: &[u8], hexsz: usize, allow_trees: bool) -> Result<(u8, Pair), String> {
    let invalid = || "invalid raw diff input".to_string();
    if header.first() != Some(&b':') {
        return Err(invalid());
    }
    let body = &header[1..];
    let mode_end = 6;
    if body.len() < 6 + 1 + 6 + 1 {
        return Err(invalid());
    }
    let old_mode = parse_mode(&body[..mode_end]).ok_or_else(invalid)?;
    if body[6] != b' ' {
        return Err(invalid());
    }
    let new_mode = parse_mode(&body[7..13]).ok_or_else(invalid)?;
    if body[13] != b' ' {
        return Err(invalid());
    }

    let oid_at = 14;
    let old_id = parse_oid(body, oid_at, hexsz)?;
    let new_at = oid_at + hexsz + 1;
    let new_id = parse_oid(body, new_at, hexsz)?;

    // `status = *p++`, over a buffer git NUL-terminates: a header that stops here yields the
    // terminator, which the status dispatch then reports as an unknown status.
    let status_at = new_at + hexsz + 1;
    let status = BString::from(body.get(status_at..).unwrap_or(b"\0"));

    if !allow_trees && (old_mode & IFMT == 0o040000 || new_mode & IFMT == 0o040000) {
        return Err("tree objects not supported".to_string());
    }

    let kind = status[0];
    Ok((
        kind,
        Pair {
            old_mode,
            new_mode,
            old_id,
            new_id,
            status,
            old_path: BString::default(),
            new_path: BString::default(),
            unresolved: false,
            ff: None,
            drivers: (None, None),
            judged: (false, false),
        },
    ))
}

fn parse_mode(field: &[u8]) -> Option<u32> {
    let s = std::str::from_utf8(field).ok()?;
    u32::from_str_radix(s, 8).ok()
}

/// Parse the full-length hex id at `at`, followed by a single space.
fn parse_oid(body: &[u8], at: usize, hexsz: usize) -> Result<ObjectId, String> {
    let fail = || {
        format!(
            "unable to parse object id: {}",
            body.get(at..).unwrap_or_default().as_bstr()
        )
    };
    let end = at + hexsz;
    if body.len() <= end || body[end] != b' ' {
        return Err(fail());
    }
    ObjectId::from_hex(&body[at..end]).map_err(|_| fail())
}

/// Reads a filespec's blob for [`diffcore_rename`]. Every side of a `diff-pairs`
/// record names an object in the database, so `diff_populate_filespec()` here is an
/// odb lookup, unless `reuse_worktree_file()` hands it the checked-out file instead
/// (diff.c:4505-4506).
struct OdbContent<'a> {
    repo: &'a gix::Repository,
    istate: Option<&'a super::filespec::Istate>,
}

impl OdbContent<'_> {
    /// The index, when the side is a checked-out file it vouches for.
    fn reused(&self, spec: &diffcore_rename::FileSpec) -> Option<&super::filespec::Istate> {
        self.istate
            .filter(|istate| spec.oid_valid && istate.reuse_worktree_file(self.repo, spec.path.as_bstr(), &spec.oid, false))
    }
}

impl diffcore_rename::Content for OdbContent<'_> {
    fn size(&mut self, spec: &diffcore_rename::FileSpec) -> Option<u64> {
        // `s->size = xsize_t(st.st_size)` of the reused file (diff.c:4515).
        if let Some(istate) = self.reused(spec) {
            return Some(std::fs::symlink_metadata(istate.worktree_path(spec.path.as_bstr())).map_or(0, |m| m.len()));
        }
        // `check_size_only = 1`: the odb header answers without inflating the blob.
        let header = self.repo.find_header(spec.oid).ok()?;
        (header.kind() == gix::object::Kind::Blob).then(|| header.size())
    }

    fn data(&mut self, spec: &diffcore_rename::FileSpec) -> Option<Vec<u8>> {
        if let Some(istate) = self.reused(spec) {
            return Some(istate.populate(spec.path.as_bstr()));
        }
        self.repo.find_object(spec.oid).ok().map(|o| o.detach().data)
    }

    fn populate(&mut self, spec: &diffcore_rename::FileSpec) -> Option<diffcore_rename::Populated> {
        if let Some(istate) = self.reused(spec) {
            return Some(diffcore_rename::Populated::Data(istate.populate(spec.path.as_bstr())));
        }
        diffcore_rename::populate_from_odb(self.repo, spec.oid)
    }
}

/// The `diffcore_std()` break / rename / merge-broken slice over one batch, rewriting
/// `pairs` in place with the detected renames, copies and rewrites plus the status
/// tokens `diff_resolve_rename_copy()` assigns.
fn run_rename_detection(
    repo: &gix::Repository,
    istate: Option<&super::filespec::Istate>,
    pairs: &mut Vec<Pair>,
    opts: &diffcore_rename::Options,
    resolve_statuses: bool,
) -> std::result::Result<diffcore_rename::Warnings, Status> {
    let mut q = diffcore_rename::Queue::default();
    for p in pairs.iter() {
        // A mode of zero is git's `!DIFF_FILE_VALID`; the record's own (all-zero)
        // object id is kept so it round-trips into the rebuilt pair unchanged.
        let one = q.add_spec(diffcore_rename::FileSpec::new(
            p.old_path.clone(),
            p.old_mode,
            p.old_id,
            p.old_valid(),
        ));
        let two = q.add_spec(diffcore_rename::FileSpec::new(
            p.new_path.clone(),
            p.new_mode,
            p.new_id,
            p.new_valid(),
        ));
        // The record's own status and score come along: without `-M` git never calls
        // `diff_resolve_rename_copy()` (`skip_resolving_statuses`), so these are what
        // the output has to reproduce.
        let idx = q.add_pair(one, two);
        q.pairs[idx].status = p.kind();
        q.pairs[idx].score = p.score() * (diffcore_rename::MAX_SCORE as u32) / 100;
    }

    let mut opts = *opts;
    opts.hash_kind = repo.object_hash();
    let mut content = OdbContent { repo, istate };
    let warnings = diffcore_rename::run(&mut q, &opts, &mut content);
    // `builtin/diff-pairs.c` sets `skip_resolving_statuses` when no rename detection
    // was asked for, leaving the statuses read off stdin alone.
    if resolve_statuses || opts.detect_rename != 0 {
        diffcore_rename::resolve_rename_copy(&mut q);
    }

    pairs.clear();
    for p in &q.pairs {
        let one = &q.specs[p.one];
        let two = &q.specs[p.two];
        // A pair that reached the flush with no status at all — which is what `-B`
        // without `-M` leaves behind for every pair it broke — is `check_pair_status()`'s
        // fatal case, raised by whichever render block reaches it first.
        let unresolved = p.status == 0;
        let mut status = BString::from(vec![if unresolved { b'M' } else { p.status }]);
        if p.score != 0 {
            status.extend_from_slice(
                format!("{:03}", diffcore_rename::similarity_index(p.score)).as_bytes(),
            );
        }
        pairs.push(Pair {
            old_mode: one.mode,
            new_mode: two.mode,
            old_id: one.oid,
            new_id: two.oid,
            status,
            old_path: one.path.clone(),
            new_path: two.path.clone(),
            unresolved,
            ff: None,
            drivers: (None, None),
            judged: (one.judged, two.judged),
        });
    }
    Ok(warnings)
}

/// Render one batch of pairs after running git's `diffcore_std` pipeline over it.
///
/// The inner `Result` carries a git fatal exit code (e.g. an unreadable blob) so the
/// caller can stop after the bytes already written.
#[allow(clippy::type_complexity)]
/// `diff_setup_done()`'s `diff_from_contents` (diff.c:5282 and :5359): the queue
/// alone cannot answer "did anything change", so the *rendering* pass has to.
///
/// Two independent reasons:
///
///   * `XDF_WHITESPACE_FLAGS` (`-w`/`-b`/`--ignore-space-at-eol`/
///     `--ignore-cr-at-eol`) or a `-I<regex>`, either of which can make a pair with
///     two different blob ids render nothing at all;
///   * an external driver, which "could declare non-identical contents equal".
///
/// The first was missing here, and it is what `diff_flush()`'s raw/name loop
/// consults to drop a pair (diff.c:7210). Without it `git diff-tree -r -w` and
/// `git diff-tree -r -I<re>` listed a raw record for a file whose every changed line
/// the option ignores, where git lists nothing — the `--stat` path already dropped
/// it, so the two formats disagreed with each other.
impl Opts {
    fn diff_from_contents(&self) -> bool {
        self.ws != Whitespace::Keep
            || !self.ignore_lines.is_empty()
            || (self.allow_external && self.exit_code)
    }
}

fn flush<'r>(
    out: &mut impl Write,
    repo: &'r gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    batch: &[Pair],
    opts: &Opts,
    base_abbrev: usize,
    colors: &diff_color::DiffColors,
    extra: &diff_color::ExtraPaint,
    ws_rule: u32,
    ws_rules: &mut Option<super::diff::WsRules<'r>>,
    warnings: &mut diffcore_rename::Warnings,
    // `o->flags.check_failed`, accumulated across every batch — `diff_result_code()`
    // reads it once, after the whole stream has been written.
    check_failed: &mut bool,
    tc: TextconvRef<'_, '_>,
    ext: Option<&ExtCtx<'_, '_>>,
    // `o->found_changes`, accumulated across every batch. Only consulted when
    // `diff_from_contents` is on, which for this command means `--ext-diff
    // --exit-code`.
    found_changes: &mut bool,
    // `o->flags.has_changes`, which `diffcore_std()` *assigns* at its very end
    // (diff.c:7528) from the queue it is about to hand to `diff_flush()`. Assigned,
    // not accumulated: `builtin/diff-pairs.c:111` runs one `diffcore_std()` per
    // explicit batch flush, so the last batch is the one `diff_result_code()` sees.
    has_changes: &mut bool,
    // `userdiff_find_by_path()`'s driver list and gitattributes stack, built once for
    // the whole stream the way git builds its one static `attr_check` — every batch
    // resolves its pairs' funcname patterns through it.
    ffs: &mut crate::userdiff::Lookup<'_>,
) -> Result<std::result::Result<(), Status>> {
    let from_contents = opts.diff_from_contents();
    // `diffcore_std()` runs whatever the output format is, so its trailing
    // `has_changes` assignment happens even for a batch it will not render.
    *has_changes = false;
    if batch.is_empty() {
        return Ok(Ok(()));
    }

    let mut pairs: Vec<Pair> = batch.to_vec();

    // `diff_queue_change()` refuses to queue a pair whose *both* sides are gitlinks
    // once the submodule is ignored, so `--ignore-submodules[=all]` drops it before
    // `diffcore_std()` ever sees it. A gitlink that was only added or only deleted
    // keeps one non-gitlink (zero) mode and survives.
    if opts.ignore_submodules {
        pairs.retain(|p| !(is_gitlink_mode(p.old_mode) && is_gitlink_mode(p.new_mode)));
    }

    // A queue-time `-R` (`flags.reverse_diff`) swaps each pair as `diff_change()` and
    // `diff_addremove()` queue it (diff.c:7605-7607, 7647-7652), ahead of
    // `diffcore_std()`: the rename pass pairs the swapped sides, the filter reads the
    // swapped letters, and the queue keeps the walk's order.
    if opts.reverse && opts.queue_time_reverse {
        for p in &mut pairs {
            reverse_pair(p, true);
        }
    }

    // ---- diffcore_std order: break -> rename -> merge-broken -> pickaxe ----
    // `builtin/diff-pairs.c` calls `diffcore_std()` per batch, and only sets
    // `skip_resolving_statuses` when no detection was asked for — so the status
    // letters read off stdin survive untouched unless `-M`/`-C`/`-B` is present.
    if opts.rename.detect_rename != 0 || opts.rename.break_opt != -1 {
        match run_rename_detection(repo, opts.istate.as_ref(), &mut pairs, &opts.rename, opts.resolve_statuses) {
            // `needed_rename_limit` is reset by every `too_many_rename_candidates()`
            // call, so the last batch's value is the one `diff_result_code()` reports;
            // `degraded_cc_to_c` is only ever set, never cleared.
            Ok(w) => {
                warnings.needed_rename_limit = w.needed_rename_limit;
                warnings.degraded_cc_to_c |= w.degraded_cc_to_c;
            }
            Err(code) => return Ok(Err(code)),
        }
    }

    // ---- diffcore_std order: pickaxe -> rotate -> apply_filter ----
    if let Some(px) = &opts.pickaxe {
        let mut keep = Vec::with_capacity(pairs.len());
        for p in &pairs {
            match pickaxe_hit(repo, cache, px, p, opts, tc) {
                Ok(hit) => keep.push(hit),
                Err(code) => return Ok(Err(code)),
            }
        }
        if px.all {
            if !keep.iter().any(|k| *k) {
                pairs.clear();
            }
        } else {
            let mut idx = 0usize;
            pairs.retain(|_| {
                let k = keep[idx];
                idx += 1;
                k
            });
        }
    }

    // `diffcore_order` sits between the pickaxe and the rotation in `diffcore_std`.
    if let Some(path) = &opts.orderfile {
        let patterns = match std::fs::read(path) {
            Ok(data) => parse_orderfile(&data),
            Err(e) => {
                return Ok(Err(fatal(&format!(
                    "failed to read orderfile '{path}': {}",
                    io_reason(&e)
                ))))
            }
        };
        pairs.sort_by_key(|p| match_order(&patterns, &p.new_path));
    }

    if let Some(anchor) = &opts.anchor {
        rotate(&mut pairs, anchor);
    }

    // `diffcore_apply_filter()` (diff.c:7283-7321): `match_filter()` reads `p->score`,
    // so a modification `-B` scored answers to `B` rather than to `M`.
    if let Some(f) = opts.filter {
        let classes: Vec<(u8, Option<u32>)> =
            pairs.iter().map(|p| (p.kind(), Some(p.score()).filter(|&s| s != 0))).collect();
        let mut keep = super::diff_filter::apply(f, &classes).into_iter();
        pairs.retain(|_| keep.next().unwrap_or(false));
    }

    // `--relative` re-anchors the rendered paths and drops what falls outside.
    // `run_diff()` captures `attr_path` off `p->one->path` before `strip_prefix()`
    // shortens the printed name (diff.c:5036-5038), so the driver lookup runs on the
    // repository-relative paths — i.e. ahead of `--relative`.
    let lookups = crate::unpack_sparse::HeldLookups::new(repo);
    resolve_funcnames(ffs, &mut pairs)?;

    let full_names: Vec<(BString, BString)> =
        pairs.iter().map(|p| (p.old_path.clone(), p.new_path.clone())).collect();
    apply_relative(repo, &mut pairs, &opts.relative)?;

    // `-R`: swap each pair's two sides for display (the prefixes were swapped globally),
    // unless the queue was built reversed above.
    if opts.reverse && !opts.queue_time_reverse {
        for p in &mut pairs {
            reverse_pair(p, false);
        }
    }

    // `diffcore_std()`'s last act (diff.c:7528): the queue that survived break,
    // rename, pickaxe, order, rotate and `--diff-filter` is the answer to "did
    // anything change" — unless the contents have to be consulted, in which case it
    // is `found_changes` below. Reading the *input* pair count instead made
    // `git diff-tree -r --quiet -S<string-that-occurs-nowhere>` exit 1, because the
    // walk had pairs even though the pickaxe kept none.
    *has_changes = !pairs.is_empty() && !from_contents;

    if pairs.is_empty() {
        return Ok(Ok(()));
    }
    if let Some(header) = &opts.log_header {
        out.write_all(header)?;
    }
    // `diff_flush()` with `DIFF_FORMAT_NO_OUTPUT` renders nothing — but its tail
    // (diff.c:7265) still walks the queue with `diff_flush_patch_quietly()` when the
    // status has to come from the contents, stopping at the first pair that did
    // change.
    if opts.formats.no_output {
        if from_contents && opts.exit_code {
            for p in &pairs {
                match pair_found_changes(
                    repo, cache, p, opts, base_abbrev, tc, ext, pairs.len(),
                ) {
                    Ok(hit) => {
                        *found_changes |= hit;
                        if *found_changes {
                            break;
                        }
                    }
                    Err(code) => return Ok(Err(code)),
                }
            }
        }
        return Ok(Ok(()));
    }

    let mut buf: Vec<u8> = Vec::new();
    let lp = opts.line_prefix.as_slice();
    // `check_pair_status()` is consulted by the raw/name loop, the diffstat loop and
    // the patch loop — in that order — but never by `--summary`. Raise its fatal at
    // whichever of those blocks runs first, after flushing what git already printed.
    let unresolved = pairs.iter().any(|p| p.unresolved);
    let unresolved_fatal = || fatal("internal error in diff-resolve-rename-copy");

    // `diff_flush()`'s raw/name/check loop consults `diff_flush_patch_quietly()` when
    // the exit status has to come from the contents, and drops every pair the probe
    // reports unchanged. The probe renders the pair a second time — with `--raw -p`
    // git runs an external driver once per loop, and so does this.
    let probed: Option<Vec<Pair>> =
        if from_contents && (opts.formats.name_group() || opts.formats.check) {
            let mut keep = Vec::with_capacity(pairs.len());
            for p in &pairs {
                match pair_found_changes(
                    repo,
                    cache,
                    p,
                    opts,
                    base_abbrev,
                    tc,
                    ext,
                    pairs.len(),
                ) {
                    Ok(hit) => {
                        *found_changes |= hit;
                        if hit {
                            keep.push(p.clone());
                        }
                    }
                    Err(code) => return Ok(Err(code)),
                }
            }
            Some(keep)
        } else {
            None
        };
    let shown: &[Pair] = probed.as_deref().unwrap_or(&pairs);

    // ---- name/raw group ----
    // These records are NUL-terminated and carry a NUL between their own fields, so the
    // line prefix is written once per record rather than once per NUL.
    if opts.formats.name_group() {
        if unresolved {
            return Ok(Err(unresolved_fatal()));
        }
        for p in shown {
            buf.extend_from_slice(lp);
            render_name(&mut buf, repo, p, &opts.formats, opts.abbrev_explicit);
        }
    }

    // ---- --check ----
    // `DIFF_FORMAT_CHECKDIFF` shares the name/raw loop's slot in `diff_flush()`, and
    // `diff_setup_done()` guarantees it is the only format left standing.
    if opts.formats.check {
        match render_check(&mut buf, repo, cache, shown, opts, colors, ws_rules, tc) {
            Ok(failed) => *check_failed |= failed,
            Err(code) => {
                out.write_all(&buf)?;
                return Ok(Err(code));
            }
        }
    }

    // ---- content analyses (numstat/stat/shortstat share these) ----
    // `show_dirstat_by_line()` reads the diffstat, so `--dirstat=lines` pulls the whole
    // stat computation in even when no stat format was asked for.
    let dirstat_by_line = opts.formats.dirstat && opts.dirstat.by_line;
    let stats_wanted =
        opts.formats.numstat || opts.formats.stat || opts.formats.shortstat || dirstat_by_line;
    if stats_wanted && unresolved {
        out.write_all(&buf)?;
        return Ok(Err(unresolved_fatal()));
    }
    let files: Vec<StatFile> = if stats_wanted {
        let mut analyses = Vec::with_capacity(pairs.len());
        for p in &pairs {
            match analyze(repo, cache, p, opts, tc, Flush::Stat) {
                Ok(a) => analyses.push(a),
                Err(code) => {
                    out.write_all(&buf)?;
                    return Ok(Err(code));
                }
            }
        }
        compute_diffstat(&pairs, &analyses, opts)
    } else {
        Vec::new()
    };
    if stats_wanted {
        // `compute_diffstat()` assigns the flag (diff.c:7576).
        *found_changes = !files.is_empty();
    }

    // ---- stat block (numstat, then diffstat, then shortstat), no internal separators ----
    // `--numstat` records are NUL-terminated with an embedded NUL like the raw ones, so
    // they take the per-record prefix; `--stat`/`--shortstat` are newline records.
    if opts.formats.numstat {
        render_numstat(&mut buf, &files, lp, opts.formats.nul);
    }
    if opts.formats.stat {
        let mut sub = Vec::new();
        diffstat::show_stats(&mut sub, &stat_rows(&files), &opts.stat, colors);
        append_prefixed(&mut buf, lp, &sub);
    }
    if opts.formats.shortstat {
        let mut sub = Vec::new();
        diffstat::show_shortstats(&mut sub, &stat_rows(&files));
        append_prefixed(&mut buf, lp, &sub);
    }
    // `show_dirstat_by_line()` closes the stat block; it counts *lines*, normalising a
    // binary file's byte counts at 64 bytes to the line.
    if dirstat_by_line {
        let damage: Vec<(BString, u64)> = files
            .iter()
            .map(|f| {
                let d = u64::from(f.added) + u64::from(f.deleted);
                (
                    f.new_path.clone(),
                    if f.binary { d.div_ceil(64) } else { d },
                )
            })
            .collect();
        let mut sub = Vec::new();
        diff_files::render_dirstat(&mut sub, damage, &opts.dirstat);
        append_prefixed(&mut buf, lp, &sub);
    }

    // ---- --dirstat (the byte-damage modes) ----
    // `show_dirstat()` sits outside the stat block and, unlike every other format,
    // never bumps `separator` — so `--dirstat -p` runs the two straight together.
    if opts.formats.dirstat && !dirstat_by_line {
        let damage = match dirstat_damage(repo, cache, &pairs, opts, tc) {
            Ok(d) => d,
            Err(code) => {
                out.write_all(&buf)?;
                return Ok(Err(code));
            }
        };
        let mut sub = Vec::new();
        diff_files::render_dirstat(&mut sub, damage, &opts.dirstat);
        append_prefixed(&mut buf, lp, &sub);
    }

    // ---- summary ----
    let summary_shown = opts.formats.summary && !summary_is_empty(&pairs);
    if summary_shown {
        let mut sub = Vec::new();
        for p in &pairs {
            render_summary(&mut sub, p);
        }
        append_prefixed(&mut buf, lp, &sub);
    }

    // ---- patch ----
    // git sets `separator` whenever any non-patch format is requested (even if it
    // produced no bytes), so `--stat -p` with an empty stat still emits the NUL.
    if opts.formats.patch && unresolved {
        out.write_all(&buf)?;
        return Ok(Err(unresolved_fatal()));
    }
    if opts.formats.patch {
        let separator = opts.formats.name_group()
            || opts.formats.numstat
            || opts.formats.stat
            || opts.formats.shortstat
            || dirstat_by_line
            || summary_shown;
        if separator {
            // `DIFF_SYMBOL_SEPARATOR` (diff.c:1592):
            //
            // ```c
            // fprintf(o->file, "%s%c", diff_line_prefix(o), o->line_termination);
            // ```
            //
            // `line_termination` is `\n` and only `-z` makes it NUL. `git diff-pairs`
            // refuses to run without `-z`, so on that path it is always the NUL — but
            // an in-process caller ([`render_raw_stream`] from `diff-tree`) reaches
            // here with whatever the *user* asked for, and `git diff-tree -p --stat`
            // separates its two blocks with a newline like every other command.
            buf.extend_from_slice(lp);
            buf.push(if opts.formats.nul { b'\0' } else { b'\n' });
        }
        // The whole patch is assembled uncolored first, then re-emitted in one pass
        // through git's `fn_out_consume()` chain — the ordering
        // `diff_flush_patch_all_file_pairs()` uses so that move detection and the
        // word diff both see every file pair.
        let paint_opts = diff_color::PaintOptions {
            ws_error_highlight: opts.ws_error_highlight,
            indicators: (opts.ind_new, opts.ind_old, opts.ind_context),
            // `diff.suppressBlankEmpty` is not read by this module, so the sign of an
            // empty context line is always kept, as git's default does.
            suppress_blank_empty: false,
            // The painter prefixes what it writes, placing it itself inside the
            // word diff's records; see [`diff_color::PaintOptions::line_prefix`].
            line_prefix: lp.to_vec(),
            ..Default::default()
        };
        let mut sink = PatchSink {
            out: Vec::new(),
            plain: Vec::new(),
            files: Vec::new(),
            colors,
            paint: paint_opts,
            extra,
            word_res: Default::default(),
            ws_rule,
            lp,
        };
        let mut failed = None;
        for p in &pairs {
            if let Err(code) = render_patch(
                &mut sink,
                repo,
                cache,
                p,
                opts,
                base_abbrev,
                ws_rule,
                ws_rules,
                tc,
                ext,
                pairs.len(),
                found_changes,
            ) {
                failed = Some(code);
                break;
            }
        }
        buf.extend_from_slice(&sink.finish());
        if let Some(code) = failed {
            out.write_all(&buf)?;
            return Ok(Err(code));
        }
    }

    // ---- the `DIFF_FORMAT_NO_OUTPUT` probe ----
    // `diff_flush()`'s last block: with nothing to print but a contents-derived exit
    // status to produce, git renders each pair quietly and stops at the first change.
    if opts.formats.no_output && from_contents {
        for p in &pairs {
            match pair_found_changes(
                repo,
                cache,
                p,
                opts,
                base_abbrev,
                tc,
                ext,
                pairs.len(),
            ) {
                Ok(hit) => *found_changes |= hit,
                Err(code) => {
                    out.write_all(&buf)?;
                    return Ok(Err(code));
                }
            }
            // The break is tested after the probe, so the first pair of a batch is
            // always rendered even when an earlier batch already found a change.
            if *found_changes {
                break;
            }
        }
    }

    lookups.replace(|held| {
        use super::filespec::{FlushPair, Pass, Side};
        let dirstat = opts.formats.dirstat && !opts.dirstat.by_line && !opts.dirstat.by_file;
        let passes: Vec<Pass> = [
            (probed.is_some(), Pass::Patch),
            (opts.formats.check, Pass::Check),
            (stats_wanted, Pass::Stat),
            (dirstat, Pass::Dirstat),
            (opts.formats.patch, Pass::Patch),
        ]
        .into_iter()
        .filter_map(|(runs, pass)| runs.then_some(pass))
        .collect();
        // `--relative` dropped the pairs outside the prefix and kept the order of the rest.
        let mut full = full_names.iter();
        let flushed: Vec<FlushPair> = pairs
            .iter()
            .filter_map(|p| {
                let (old, new) = match opts.reverse && !opts.queue_time_reverse {
                    true => (&p.new_path, &p.old_path),
                    false => (&p.old_path, &p.new_path),
                };
                let (one, two) = full.find(|(one, two)| one.ends_with(old) && two.ends_with(new))?;
                let one = Side { path: one.as_bstr(), mode: p.old_mode, worktree: false, textconv: false, judged: p.judged.0 };
                let two = Side { path: two.as_bstr(), mode: p.new_mode, worktree: false, textconv: false, judged: p.judged.1 };
                Some(FlushPair::new(&one, &two, p.new_path.as_bstr()))
            })
            .collect();
        super::filespec::flush_lookups(repo, opts.istate.is_some(), &flushed, &passes, &held)
    });
    out.write_all(&buf)?;
    Ok(Ok(()))
}

/// `prepare_order`: one glob per line, skipping empty lines and `#` comments.
pub(super) fn parse_orderfile(data: &[u8]) -> Vec<BString> {
    data.split(|&b| b == b'\n')
        .filter(|line| !line.is_empty() && line[0] != b'#')
        .map(BString::from)
        .collect()
}

/// `match_order`: the index of the first glob matching `path` or any of its directory
/// prefixes, or `patterns.len()` for a path no glob claims (which sorts last).
pub(super) fn match_order(patterns: &[BString], path: &BString) -> usize {
    for (i, pat) in patterns.iter().enumerate() {
        let mut p: &[u8] = path.as_slice();
        while !p.is_empty() {
            if gix::glob::wildmatch(
                pat.as_bstr(),
                p.as_bstr(),
                gix::glob::wildmatch::Mode::empty(),
            ) {
                return i;
            }
            match p.rfind_byte(b'/') {
                Some(at) => p = &p[..at],
                None => break,
            }
        }
    }
    patterns.len()
}

/// `diffcore_rotate`: `--rotate-to` moves everything before the anchor to the end;
/// `--skip-to` drops it. The anchor is the first path (`p->two->path`) not less than
/// the target; when the target sorts after every path, git leaves the queue untouched
/// (it does not error, unlike `git diff`).
fn rotate(pairs: &mut Vec<Pair>, anchor: &Anchor) {
    if pairs.is_empty() {
        return;
    }
    let (target, skip): (&BString, bool) = match anchor {
        Anchor::Rotate(t) => (t, false),
        Anchor::Skip(t) => (t, true),
    };
    let mut idx = pairs.len();
    for (i, p) in pairs.iter().enumerate() {
        match target.as_slice().cmp(p.new_path.as_slice()) {
            Ordering::Equal | Ordering::Less => {
                idx = i;
                break;
            }
            Ordering::Greater => {}
        }
    }
    let idx = if idx == pairs.len() { 0 } else { idx };
    if skip {
        pairs.drain(..idx);
    } else {
        pairs.rotate_left(idx);
    }
}

/// `-R`: swap the two sides of a pair for rendering.
///
/// `builtin/diff-pairs.c` applies reverse at the emit layer, so the status letter is
/// *not* recomputed — only the modes, ids and paths move — which is why stock `git
/// diff-pairs -R --raw` still prints `A` for a record it reversed.
///
/// `flip_status` is the other caller: a command whose `-R` is
/// `options->flags.reverse_diff`, which `diff_addremove()` applies while the queue is
/// built (`addremove == '+' ? '-' : addremove == '-' ? '+' : addremove`), so
/// `diff_resolve_rename_copy()` reads the swapped filespecs and a reversed creation
/// really is a deletion. Only the add/remove letter moves there; a modification, a
/// type change and a rename each reverse into themselves.
fn reverse_pair(p: &mut Pair, flip_status: bool) {
    std::mem::swap(&mut p.old_mode, &mut p.new_mode);
    std::mem::swap(&mut p.old_id, &mut p.new_id);
    std::mem::swap(&mut p.old_path, &mut p.new_path);
    if flip_status {
        p.status[0] = match p.status[0] {
            b'A' => b'D',
            b'D' => b'A',
            other => other,
        };
    }
}

/// `--relative[=<p>]`: keep only records under `<p>`, with that prefix stripped from
/// the rendered paths.
fn apply_relative(
    repo: &gix::Repository,
    pairs: &mut Vec<Pair>,
    relative: &Relative,
) -> Result<()> {
    let prefix: BString = match relative {
        Relative::No => return Ok(()),
        Relative::Path(p) => p.clone(),
        Relative::Cwd => match repo.prefix()? {
            Some(p) => gix::path::into_bstr(p).into_owned(),
            None => return Ok(()),
        },
    };
    if prefix.is_empty() {
        return Ok(());
    }
    let mut needle: Vec<u8> = prefix.into();
    if needle.last() != Some(&b'/') {
        needle.push(b'/');
    }
    pairs.retain_mut(|p| {
        // git filters on the destination path and strips the prefix from both.
        match p.new_path.strip_prefix(needle.as_slice()) {
            Some(rest) => {
                let rest = rest.to_vec();
                if let Some(o) = p.old_path.strip_prefix(needle.as_slice()) {
                    p.old_path = o.to_vec().into();
                }
                p.new_path = rest.into();
                true
            }
            None => false,
        }
    });
    Ok(())
}

/// `userdiff_find_by_path()` + `xdiff_set_find_func()` for a whole batch, in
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
/// configures only `textconv` still lets the post-image path's driver supply the
/// heading. A rename or copy is the only pair whose two sides name different paths,
/// and therefore the only one where the fall-back is observable.
///
/// A pattern that will not compile is git's
/// `die(_("Invalid regexp to look for hunk header: %s"))`, raised as this port's
/// fatal rather than at the first pair that would have used it.
fn resolve_funcnames(ffs: &mut crate::userdiff::Lookup<'_>, pairs: &mut [Pair]) -> Result<()> {
    for p in pairs.iter_mut() {
        let one = ffs.for_path(p.old_path.as_ref()).map_err(crate::fatal::die)?;
        let two = match p.old_path == p.new_path {
            true => one.clone(),
            false => ffs.for_path(p.new_path.as_ref()).map_err(crate::fatal::die)?,
        };
        let named = |drv: &Option<std::sync::Arc<crate::userdiff::Driver>>| {
            drv.clone().filter(|drv| drv.funcname.is_some())
        };
        p.ff = named(&one).or_else(|| named(&two));
        p.drivers = (one, two);
    }
    Ok(())
}

/// The "delete the old side" half of a type-change patch.
fn as_deletion(p: &Pair) -> Pair {
    Pair {
        old_mode: p.old_mode,
        new_mode: 0,
        old_id: p.old_id,
        new_id: ObjectId::null(p.old_id.kind()),
        status: BString::from("D"),
        old_path: p.old_path.clone(),
        new_path: p.old_path.clone(),
        unresolved: false,
        // Both halves name a path the parent pair already carried, so they inherit
        // the driver `userdiff_find_by_path()` gave it.
        ff: p.ff.clone(),
        drivers: p.drivers.clone(),
        judged: p.judged,
    }
}

/// The "create the new side" half of a type-change patch.
fn as_creation(p: &Pair) -> Pair {
    Pair {
        old_mode: 0,
        new_mode: p.new_mode,
        old_id: ObjectId::null(p.new_id.kind()),
        new_id: p.new_id,
        status: BString::from("A"),
        old_path: p.new_path.clone(),
        new_path: p.new_path.clone(),
        unresolved: false,
        // Both halves name a path the parent pair already carried, so they inherit
        // the driver `userdiff_find_by_path()` gave it.
        ff: p.ff.clone(),
        drivers: p.drivers.clone(),
        judged: p.judged,
    }
}

/// `--raw` / `--name-only` / `--name-status` for one pair (`--name-status` wins when
/// several are set, matching `flush_one_pair`'s precedence).
fn render_name(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    p: &Pair,
    f: &Formats,
    abbrev: Option<usize>,
) {
    let two_paths = matches!(p.kind(), b'R' | b'C');
    // `opt->line_termination`: NUL for both fields under `-z`, otherwise git's
    // `inter_name_termination` TAB between the status and the path and LF at the end.
    let sep = if f.nul { b'\0' } else { b'\t' };
    let term = if f.nul { b'\0' } else { b'\n' };
    let name = |bytes: &BString| -> Vec<u8> {
        if f.nul {
            bytes.to_vec()
        } else {
            diff_files::quoted_name(bytes)
        }
    };
    if f.name_status {
        out.extend_from_slice(&p.status);
        out.push(sep);
    } else if f.name_only {
        out.extend_from_slice(&name(&p.new_path));
        out.push(term);
        return;
    } else {
        out.extend_from_slice(
            format!(
                ":{:06o} {:06o} {} {} ",
                p.old_mode,
                p.new_mode,
                hex_or_full(repo, &p.old_id, abbrev),
                hex_or_full(repo, &p.new_id, abbrev)
            )
            .as_bytes(),
        );
        out.extend_from_slice(&p.status);
        out.push(sep);
    }
    out.extend_from_slice(&name(&p.old_path));
    out.push(if two_paths { sep } else { term });
    if two_paths {
        out.extend_from_slice(&name(&p.new_path));
        out.push(term);
    }
}

/// `diff_aligned_abbrev()` for the raw listing. `diff-pairs` itself always prints the
/// full object name — stock 2.55.0 ignores its `--abbrev`, measured — but a routed
/// `diff-tree` hands its own `o->abbrev` down, and `git diff-tree --raw --abbrev=<n>`
/// does shorten.
fn hex_or_full(repo: &gix::Repository, id: &ObjectId, abbrev: Option<usize>) -> String {
    match abbrev {
        // `diff_abbrev_oid()` (diff.c:4842) hands the request to
        // `repo_find_unique_abbrev()`, so `--abbrev=<n>` is a floor: an id that
        // shares its first `n` hex characters with another object widens until it
        // does not, which is why `git diff-tree --abbrev=4 --raw` can print five.
        Some(n) => crate::abbrev::unique_abbrev(repo, id, n),
        None => id.to_hex().to_string(),
    }
}

// ---------------------------------------------------------------------------
// --ext-diff (diff.c `external_diff`, `prepare_temp_file`, `run_external_diff`)
// ---------------------------------------------------------------------------

/// git's `struct external_diff`: the command line to run, plus whether its exit
/// status carries the "were there changes" answer.
#[derive(Clone)]
pub(crate) struct ExternalDiff {
    pub(crate) cmd: String,
    pub(crate) trust_exit_code: bool,
}

/// One filepair as [`run_external_diff`] sees it.
///
/// The engine is shared with [`super::diff`], whose queue is a different type
/// (`Delta`) built from a different source, so the seven-positional argument group
/// and the `fill_metainfo()` header are computed from this neutral view rather than
/// from either command's own pair.
pub(crate) struct ExtPair {
    pub(crate) old_path: BString,
    /// Equal to `old_path` unless the pair carries a second name (rename/copy).
    pub(crate) new_path: BString,
    pub(crate) old_id: ObjectId,
    pub(crate) new_id: ObjectId,
    /// Zero for a side git's `DIFF_FILE_VALID()` calls invalid — an addition's
    /// pre-image or a deletion's post-image.
    pub(crate) old_mode: u32,
    pub(crate) new_mode: u32,
    /// `p->one->oid_valid` / `p->two->oid_valid`. Clear for a side that is a worktree
    /// file: `diff_fill_oid_info()` (diff.c:4990) hashes such a side into `oid` but
    /// leaves the flag down, and `prepare_temp_file()` then hands the driver the
    /// worktree path itself. `diff-pairs` reads its queue from stdin and has no
    /// worktree side at all, so both are always set there.
    pub(crate) old_oid_valid: bool,
    pub(crate) new_oid_valid: bool,
    /// The status letter: `M`, `A`, `D`, `R`, `C` or `T`.
    pub(crate) kind: u8,
    /// `similarity_index(p)`: the percentage.
    pub(crate) score: u32,
    /// `dirty_submodule` of each side, which `diff_populate_gitlink()` shows as `-dirty`
    /// (diff.c:4449-4459).
    pub(crate) dirty: [bool; 2],
    /// `name` and `other` after `strip_prefix()` (diff.c:5013-5017), when `--relative` shortened
    /// them. The sides themselves keep their full paths.
    pub(crate) shown: Option<[BString; 2]>,
}

impl ExtPair {
    fn old_valid(&self) -> bool {
        self.old_mode != 0
    }

    fn new_valid(&self) -> bool {
        self.new_mode != 0
    }
}

/// How the `index <old>..<new>` line of `fill_metainfo()`'s header names its two
/// object ids: `--abbrev=<n>`, `--full-index` and the `core.abbrev` default.
pub(crate) struct IndexNaming {
    pub(crate) base_abbrev: usize,
    pub(crate) full_index: bool,
    pub(crate) abbrev_explicit: Option<usize>,
}

/// The gitattributes stack + filter pipeline `userdiff_find_by_path()` and
/// `prep_temp_blob()` share. One instance serves both `--textconv` and `--ext-diff`.
pub(crate) type Drivers<'a, 'repo> = &'a std::cell::RefCell<super::cat_file::Textconv<'repo>>;

/// The `--ext-diff` state the whole stream shares. Present only when the flag was
/// given; `env` may still be `None`, in which case only a path whose `diff`
/// attribute names a driver with a `command` reaches an external program.
pub(crate) struct ExtCtx<'a, 'repo> {
    pub(crate) drivers: Drivers<'a, 'repo>,
    /// `external_diff()`. Its *presence* — not just its use on some path — is what
    /// suppresses `run_diff()`'s file/symlink split and `--color-moved`.
    pub(crate) env: Option<ExternalDiff>,
    /// `o->diff_path_counter`: set to zero by `diff_setup_done()` and never reset,
    /// so it counts external invocations across every batch.
    pub(crate) counter: std::cell::Cell<u32>,
    /// Whether `r->index` has been populated, which decides whether
    /// `reuse_worktree_file()` can borrow a worktree file at all. See
    /// [`queues_read_index`].
    pub(crate) index_read: std::cell::Cell<bool>,
    /// The worktree index, opened the first time it is needed.
    pub(crate) index: std::cell::OnceCell<Option<super::filespec::Istate>>,
}

impl ExtCtx<'_, '_> {
    /// `reuse_worktree_file()` (diff.c:4388): whether the file checked out at `path`
    /// is known to hold exactly `oid`, so `prepare_temp_file()` can hand the driver
    /// the worktree path instead of inflating a temporary copy.
    ///
    /// The `if (!istate->cache) return 0` guard comes first: with no index read
    /// nothing is ever reused. `want_file` is 1 for this caller, which skips both
    /// the pack and the `would_convert_to_git()` shortcuts.
    fn reuse_worktree_file(&self, repo: &gix::Repository, path: &BString, oid: &ObjectId) -> bool {
        if !self.index_read.get() {
            return false;
        }
        self.index
            .get_or_init(|| super::filespec::Istate::read(repo))
            .as_ref()
            .is_some_and(|istate| istate.reuse_worktree_file(repo, path.as_bstr(), oid, true))
    }
}

/// Whether queueing this pair makes git read the index.
///
/// `diff_queue_change()` and `diff_queue_addremove()` run `is_submodule_ignored()`
/// on a gitlink, which reaches `submodule_from_path()` → `repo_read_gitmodules()` →
/// `repo_read_index()`. Nothing else in `builtin/diff-pairs.c` reads the index, so a
/// batch without a gitlink leaves `istate->cache` NULL and `reuse_worktree_file()`
/// declines every path. `--ignore-submodules[=<when>]` sets
/// `override_submodule_config`, which skips the lookup and therefore the read.
/// A rename or copy is queued by `diff_queue()` directly and never consults it.
fn queues_read_index(p: &Pair, overridden: bool) -> bool {
    if overridden {
        return false;
    }
    match p.kind() {
        b'A' => is_gitlink_mode(p.new_mode),
        b'D' => is_gitlink_mode(p.old_mode),
        b'M' | b'T' => is_gitlink_mode(p.old_mode) && is_gitlink_mode(p.new_mode),
        _ => false,
    }
}

/// The patch stream as it is assembled.
///
/// Internally produced sections are collected uncoloured and re-emitted in one pass
/// through `fn_out_consume()`'s colour chain, then given `--line-prefix`. An external
/// driver's stdout goes in exactly as the child wrote it: git hands the child its own
/// output descriptor, so neither the colouriser nor the line prefix ever touches it.
struct PatchSink<'a> {
    /// Finished bytes: coloured and prefixed sections interleaved with spliced ones.
    out: Vec<u8>,
    /// The uncoloured patch text accumulated since the last splice.
    plain: Vec<u8>,
    /// Per-file-pair paint state for the pending `plain` section.
    files: Vec<diff_color::FilePaint>,
    colors: &'a diff_color::DiffColors,
    paint: diff_color::PaintOptions,
    extra: &'a diff_color::ExtraPaint,
    /// The driver word regexes compiled so far, by pattern.
    word_res: std::collections::HashMap<String, std::sync::Arc<diff_color::WordRegex>>,
    ws_rule: u32,
    lp: &'a [u8],
}

impl PatchSink<'_> {
    /// Close the pending internal section, colouring and prefixing it — the
    /// painter writes `--line-prefix` itself (`self.paint.line_prefix`).
    fn flush_plain(&mut self) {
        if self.plain.is_empty() {
            return;
        }
        let sub = diff_color::colorize_patch_ex(
            &self.plain,
            self.colors,
            &self.paint,
            &self.files,
            diff_color::FilePaint::new(self.ws_rule),
            self.extra,
        );
        self.out.extend_from_slice(&sub);
        self.plain.clear();
        self.files.clear();
    }

    /// Splice an external driver's stdout in verbatim.
    fn splice(&mut self, bytes: &[u8]) {
        self.flush_plain();
        self.out.extend_from_slice(bytes);
    }

    /// Append lines that carry their own colouring — `--submodule=log`'s summary,
    /// whose `emit_line()` calls paint each line themselves — but still take
    /// `--line-prefix`.
    fn prefixed(&mut self, bytes: &[u8]) {
        self.flush_plain();
        append_prefixed(&mut self.out, self.lp, bytes);
    }

    fn finish(mut self) -> Vec<u8> {
        self.flush_plain();
        self.out
    }
}

/// `external_diff()` (diff.c:558), restricted to what this command can observe.
///
/// The configuration half — `diff.external` and `diff.trustExitCode` — is parsed by
/// `git_diff_ui_config()`, and `builtin/diff-pairs.c` registers
/// `git_diff_basic_config()` instead, so `diff-pairs` never reads it. Verified
/// against stock git 2.55.0: `git -c diff.external=<prog> diff-pairs -z --ext-diff`
/// still prints the internal patch. Only the environment reaches here.
pub(crate) fn external_diff_env() -> std::result::Result<Option<ExternalDiff>, String> {
    let Some(cmd) = std::env::var_os("GIT_EXTERNAL_DIFF") else {
        return Ok(None);
    };
    // `xstrdup_or_null()` keeps an empty value, so an empty variable still selects
    // an (unrunnable) external diff rather than falling back to the built-in one.
    Ok(Some(ExternalDiff {
        cmd: cmd.to_string_lossy().into_owned(),
        trust_exit_code: git_env_bool("GIT_EXTERNAL_DIFF_TRUST_EXIT_CODE", false)?,
    }))
}

/// `git_env_bool()` + `git_parse_maybe_bool()`: an unset variable takes the default,
/// `true`/`yes`/`on`/a non-zero integer are true, `false`/`no`/`off`/`0`/empty are
/// false, and anything else is fatal.
pub(crate) fn git_env_bool(key: &str, def: bool) -> std::result::Result<bool, String> {
    let Some(raw) = std::env::var_os(key) else {
        return Ok(def);
    };
    let v = raw.to_string_lossy().into_owned();
    if v.is_empty() {
        return Ok(false);
    }
    if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("on")
    {
        return Ok(true);
    }
    if v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
        || v.eq_ignore_ascii_case("off")
    {
        return Ok(false);
    }
    match v.parse::<i64>() {
        Ok(n) => Ok(n != 0),
        Err(_) => Err(format!("bad boolean environment value '{v}' for '{key}'")),
    }
}

/// `run_diff_cmd()`'s driver override: with `allow_external` on, a path whose `diff`
/// gitattribute names a driver that configures `diff.<name>.command` uses that
/// driver in preference to `GIT_EXTERNAL_DIFF`.
pub(crate) fn external_for_path(
    repo: &gix::Repository,
    drivers: Drivers<'_, '_>,
    path: &gix::bstr::BStr,
    env: Option<&ExternalDiff>,
) -> std::result::Result<Option<ExternalDiff>, String> {
    let name = match drivers.borrow_mut().driver_name(path) {
        Ok(n) => n,
        Err(e) => return Err(e.to_string()),
    };
    if let Some(name) = name {
        if let Some(cmd) = super::cat_file::diff_driver_config(repo, &name, "command") {
            let trust = super::cat_file::diff_driver_config(repo, &name, "trustexitcode")
                .map(|v| {
                    let v = v.trim();
                    !(v.is_empty()
                        || v.eq_ignore_ascii_case("false")
                        || v.eq_ignore_ascii_case("no")
                        || v.eq_ignore_ascii_case("off")
                        || v == "0")
                })
                .unwrap_or(false);
            return Ok(Some(ExternalDiff {
                cmd,
                trust_exit_code: trust,
            }));
        }
    }
    Ok(env.cloned())
}

/// One side of the argument triple `run_external_diff()` hands the driver.
pub(crate) struct TempSide {
    /// The private directory holding the temporary file, removed once the driver
    /// has run. `None` for the `/dev/null` placeholder, which owns nothing.
    pub(crate) dir: Option<std::path::PathBuf>,
    pub(crate) name: std::ffi::OsString,
    pub(crate) hex: String,
    pub(crate) mode: String,
}

/// `prepare_temp_file()` (diff.c:4698).
///
/// A missing side becomes the `/dev/null` `.`/`.` triple. An existing one is
/// normally inflated into a temporary file of its own, except when the side has no
/// object of its own (`!one->oid_valid`, i.e. a worktree file) or
/// `reuse_worktree_file()` confirms the checked-out file already holds exactly that
/// object — then the driver is handed the worktree path itself, with the pair's own
/// mode rather than the index entry's, unless `lstat()` finds no file there (the
/// `/dev/null` triple again) or a symlink (a temporary file holding its target).
/// Gitlinks never take that branch.
#[allow(clippy::too_many_arguments)]
fn prepare_temp_file(
    repo: &gix::Repository,
    drivers: Drivers<'_, '_>,
    ctx: &ExtCtx<'_, '_>,
    path: &BString,
    id: &ObjectId,
    mode: u32,
    valid: bool,
    oid_valid: bool,
    dirty: bool,
) -> std::result::Result<TempSide, String> {
    use std::os::unix::ffi::OsStrExt;

    // `not_a_valid_file:` — "A '-' entry produces this for file-2, and a '+'
    // entry produces this for file-1."
    let not_a_valid_file = || TempSide {
        dir: None,
        name: std::ffi::OsString::from("/dev/null"),
        hex: ".".to_string(),
        mode: ".".to_string(),
    };
    if !valid {
        return Ok(not_a_valid_file());
    }
    if !is_gitlink_mode(mode) && (!oid_valid || ctx.reuse_worktree_file(repo, path, id)) {
        // `lstat(one->path)`: a side that names no file after all — range-diff's
        // synthetic `a`/`b` pair, whose worktree need not hold either — is the
        // `/dev/null` triple, and a symlink is handed over as a temporary file
        // holding its target, named by the null id and `S_IFLNK` unless the side
        // has an object of its own (diff.c:4714-4733).
        // `one->path` is relative to the top of the worktree, which is where
        // `setup_git_directory()` left git's working directory.
        let rel = std::path::Path::new(std::ffi::OsStr::from_bytes(path));
        let joined = repo.workdir().map(|w| w.join(rel));
        let fs_path = joined.as_deref().unwrap_or(rel);
        let meta = match std::fs::symlink_metadata(fs_path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(not_a_valid_file()),
            Err(e) => return Err(format!("stat({}): {}", path, io_reason(&e))),
        };
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(fs_path)
                .map_err(|e| format!("readlink({}): {}", path, io_reason(&e)))?;
            let (hex, link_mode) = match oid_valid {
                true => (id.to_hex().to_string(), mode),
                false => (id.kind().null().to_hex().to_string(), 0o120000),
            };
            let dir = super::cat_file::temp_blob_dir().map_err(|e| e.to_string())?;
            let file = match drivers.borrow_mut().prep_temp_blob(
                &dir,
                path.as_bstr(),
                target.as_os_str().as_bytes(),
            ) {
                Ok(f) => f,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(format!("unable to write temp-file: {e}"));
                }
            };
            return Ok(TempSide {
                dir: Some(dir),
                name: file.into_os_string(),
                hex,
                mode: format!("{link_mode:06o}"),
            });
        }
        return Ok(TempSide {
            dir: None,
            name: std::ffi::OsStr::from_bytes(path).to_os_string(),
            // "we can borrow from the file in the work tree": a side with no object
            // of its own is named to the driver by the null id, not by the hash
            // `diff_fill_oid_info()` computed for the raw listing. Measured against
            // git 2.55.0, `GIT_EXTERNAL_DIFF=echo git diff` prints
            // `keep.txt <temp> <oid> 100644 keep.txt 0000000000000000000000000000000000000000 100644`.
            hex: match oid_valid {
                true => id.to_hex().to_string(),
                false => id.kind().null().to_hex().to_string(),
            },
            // "Even though we may sometimes borrow the contents from the work tree,
            // we always want one->mode. mode is trustworthy even when
            // !(one->oid_valid), as long as DIFF_FILE_VALID(one)."
            mode: format!("{mode:06o}"),
        });
    }
    // `diff_populate_filespec()` synthesises a gitlink's content rather than looking
    // it up, which is why a submodule pair reaches the driver as one text line.
    let data = if is_gitlink_mode(mode) {
        format!("Subproject commit {}{}\n", id.to_hex(), if dirty { "-dirty" } else { "" }).into_bytes()
    } else {
        read_blob(repo, *id, true).map_err(|_| format!("unable to read {}", id.to_hex()))?
    };
    let dir = match super::cat_file::temp_blob_dir() {
        Ok(d) => d,
        Err(e) => return Err(e.to_string()),
    };
    let file = match drivers
        .borrow_mut()
        .prep_temp_blob(&dir, path.as_bstr(), &data)
    {
        Ok(f) => f,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!("unable to write temp-file: {e}"));
        }
    };
    Ok(TempSide {
        dir: Some(dir),
        name: file.into_os_string(),
        hex: id.to_hex().to_string(),
        mode: format!("{mode:06o}"),
    })
}

/// `fill_metainfo()` (diff.c:4858) as an external driver receives it: git always
/// builds this copy with `GIT_COLOR_NEVER`, and the mode lines (`new file mode`,
/// `deleted file mode`, `old mode`/`new mode`) are *not* part of it — `builtin_diff()`
/// writes those itself — so an addition or a deletion carries nothing but the
/// `index` line.
fn external_xfrm_msg(repo: &gix::Repository, p: &ExtPair, naming: &IndexNaming) -> Vec<u8> {
    let mut msg = Vec::new();
    match p.kind {
        k @ (b'C' | b'R') => {
            let verb = if k == b'C' { "copy" } else { "rename" };
            msg.extend_from_slice(format!("similarity index {}%\n", p.score).as_bytes());
            msg.extend_from_slice(format!("{verb} from ").as_bytes());
            msg.extend_from_slice(&p.old_path);
            msg.extend_from_slice(format!("\n{verb} to ").as_bytes());
            msg.extend_from_slice(&p.new_path);
            msg.push(b'\n');
        }
        b'M' if p.score != 0 => {
            msg.extend_from_slice(format!("dissimilarity index {}%\n", p.score).as_bytes());
        }
        _ => {}
    }
    if p.old_id != p.new_id {
        msg.extend_from_slice(b"index ");
        msg.extend_from_slice(oid_text(repo, &p.old_id, naming.base_abbrev, naming.full_index, naming.abbrev_explicit).as_bytes());
        msg.extend_from_slice(b"..");
        msg.extend_from_slice(oid_text(repo, &p.new_id, naming.base_abbrev, naming.full_index, naming.abbrev_explicit).as_bytes());
        if p.old_valid() && p.new_valid() && p.old_mode == p.new_mode {
            msg.extend_from_slice(format!(" {:06o}", p.new_mode).as_bytes());
        }
        msg.push(b'\n');
    }
    msg
}

/// Whatever the driver wrote, and whether git counted the pair as changed.
pub(crate) struct ExtRun {
    pub(crate) stdout: Vec<u8>,
    pub(crate) found_changes: bool,
    /// `die(_("external diff died, stopping at %s"))`. Raised by the caller only
    /// *after* `stdout` has been passed on: git's child writes straight to the
    /// output descriptor, so everything it printed before failing is already out.
    pub(crate) died: Option<String>,
}

/// `run_external_diff()` (diff.c:4777).
///
/// The driver's stdout *is* the patch for this pair: git hands the child its own
/// output descriptor, so the bytes are never re-coloured and never carry
/// `--line-prefix`. Capturing them through a pipe and splicing them into the stream
/// puts the same bytes in the same order — git's own `fflush(NULL)` before forking
/// exists to guarantee exactly that ordering.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_external_diff(
    pgm: &ExternalDiff,
    repo: &gix::Repository,
    ctx: &ExtCtx<'_, '_>,
    p: &ExtPair,
    naming: &IndexNaming,
    total: usize,
    // `o->file`: `false` is git's quiet probe (`diff_flush_patch_quietly()`), which
    // nulls the file pointer so nothing is written.
    want_output: bool,
) -> std::result::Result<ExtRun, String> {
    use std::os::unix::ffi::OsStrExt;

    // "If we don't need to show the diff and the external diff program lacks the
    // ability to tell us whether it's empty then we consider it non-empty without
    // even asking" — the driver is not run at all.
    if !pgm.trust_exit_code && !want_output {
        return Ok(ExtRun {
            stdout: Vec::new(),
            found_changes: true,
            died: None,
        });
    }

    let [name, new_name] = p.shown.clone().unwrap_or_else(|| [p.old_path.clone(), p.new_path.clone()]);
    let other = (p.old_path != p.new_path).then_some(new_name);

    let one = prepare_temp_file(
        repo,
        ctx.drivers,
        ctx,
        &p.old_path,
        &p.old_id,
        p.old_mode,
        p.old_valid(),
        p.old_oid_valid,
        p.dirty[0],
    )?;
    let two = match prepare_temp_file(
        repo,
        ctx.drivers,
        ctx,
        &p.new_path,
        &p.new_id,
        p.new_mode,
        p.new_valid(),
        p.new_oid_valid,
        p.dirty[1],
    ) {
        Ok(t) => t,
        Err(code) => {
            if let Some(d) = &one.dir {
                let _ = std::fs::remove_dir_all(d);
            }
            return Err(code);
        }
    };

    // `run_external_diff()` builds a `use_shell` child, so the whole argv goes
    // through `prepare_shell_cmd()` at once — the arguments decide whether the
    // `"$@"` form or the bare `sh -c <cmd>` form is used, so they are collected
    // before the command is built rather than pushed onto it afterwards.
    let mut argv: Vec<std::ffi::OsString> = vec![
        std::ffi::OsStr::from_bytes(&name).to_os_string(),
        one.name.clone().into(),
        one.hex.clone().into(),
        one.mode.clone().into(),
        two.name.clone().into(),
        two.hex.clone().into(),
        two.mode.clone().into(),
    ];
    if let Some(other) = &other {
        argv.push(std::ffi::OsStr::from_bytes(other).to_os_string());
        let xfrm = external_xfrm_msg(repo, p, naming);
        if !xfrm.is_empty() {
            argv.push(std::ffi::OsStr::from_bytes(&xfrm).to_os_string());
        }
    }
    // The child inherits git's working directory, which `setup_git_directory()`
    // moved to the top of the worktree: the worktree paths in `argv` are relative
    // to it, and so is anything the program itself opens.
    ctx.counter.set(ctx.counter.get() + 1);
    let run = spawn_external(pgm, &name, &argv, repo.workdir(), ctx.counter.get(), total, want_output);
    for dir in [one.dir, two.dir].into_iter().flatten() {
        let _ = std::fs::remove_dir_all(dir);
    }
    Ok(run)
}

/// `run_external_diff()` for an unmerged path, whose `one` and `two` are NULL: the program is
/// given the name alone (diff.c:4787-4798, :5022-5026).
pub(crate) fn run_external_unmerged(
    pgm: &ExternalDiff,
    repo: &gix::Repository,
    ctx: &ExtCtx<'_, '_>,
    name: &BString,
    total: usize,
) -> ExtRun {
    use std::os::unix::ffi::OsStrExt;
    ctx.counter.set(ctx.counter.get() + 1);
    let argv = [std::ffi::OsStr::from_bytes(name).to_os_string()];
    spawn_external(pgm, name, &argv, repo.workdir(), ctx.counter.get(), total, true)
}

/// The child half of `run_external_diff()` (diff.c:4779-4811): `argv` is the
/// seven-or-more argument group after the program, `counter` is the
/// already-incremented `o->diff_path_counter`, and `total` is `q->nr`.
///
/// Shared by every caller that hands a pair to an external program, whatever
/// prepared the two temporary sides — the tracked diffs through
/// [`prepare_temp_file`], `diff --no-index` straight from the paths on disk.
pub(crate) fn spawn_external(
    pgm: &ExternalDiff,
    name: &[u8],
    argv: &[std::ffi::OsString],
    cwd: Option<&std::path::Path>,
    counter: u32,
    total: usize,
    want_output: bool,
) -> ExtRun {
    let mut cmd = crate::external::prepare_shell_cmd_str(&pgm.cmd, argv);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    cmd.env("GIT_DIFF_PATH_COUNTER", counter.to_string());
    cmd.env("GIT_DIFF_PATH_TOTAL", total.to_string());
    cmd.stdout(if want_output {
        std::process::Stdio::piped()
    } else {
        // `cmd.no_stdout = 1` opens /dev/null for the child.
        std::process::Stdio::null()
    });

    let spawned = cmd.spawn().and_then(|child| child.wait_with_output());

    let died = format!("external diff died, stopping at {}", name.to_str_lossy());
    let (rc, stdout) = match spawned {
        Ok(o) => (o.status.code().unwrap_or(-1), o.stdout),
        Err(e) => {
            // `prepare_cmd()` resolves a name with no directory separator through
            // `$PATH` and reports its own failure; a path that reaches `execve()`
            // fails inside the child instead, which `child_err_spew()` reports with
            // the die routine.
            if pgm.cmd.contains('/') {
                eprintln!("fatal: cannot exec '{}': {}", pgm.cmd, io_reason(&e));
            } else {
                eprintln!("error: cannot run {}: {}", pgm.cmd, io_reason(&e));
            }
            return ExtRun {
                stdout: Vec::new(),
                found_changes: false,
                died: Some(died),
            };
        }
    };

    let (found_changes, died) = match (pgm.trust_exit_code, rc) {
        (false, 0) => (true, None),
        (true, 0) => (false, None),
        (true, 1) => (true, None),
        _ => (false, Some(died)),
    };
    ExtRun {
        stdout,
        found_changes,
        died,
    }
}

// ---------------------------------------------------------------------------
// --submodule=log (submodule.c `show_submodule_diff_summary`)
// ---------------------------------------------------------------------------

/// `open_submodule()` (submodule.c:508) + `submodule_to_gitdir()`: `<path>/.git`
/// first — resolving a gitfile — and the superproject's `.git/modules/<name>` for an
/// absorbed submodule. `None` when the submodule is not present at all.
fn open_submodule(repo: &gix::Repository, path: &BString) -> Option<gix::Repository> {
    if let Some(workdir) = repo.workdir() {
        let dot_git = workdir
            .join(gix::path::from_bstr(path.as_bstr()).as_ref())
            .join(".git");
        if dot_git.exists() {
            if let Ok(sub) = gix::open(&dot_git) {
                return Some(sub);
            }
        }
    }
    let name = repo
        .submodules()
        .ok()
        .flatten()?
        .find(|m| m.path().map(|p| p == *path).unwrap_or(false))?
        .name()
        .to_owned();
    let dir = repo
        .common_dir()
        .join("modules")
        .join(gix::path::from_bstr(name.as_bstr()).as_ref());
    gix::open(dir).ok()
}

/// `lookup_commit_reference()`: peel `id` to a commit inside `sub`, or `None` when it
/// is the null id or simply absent from that repository.
fn lookup_commit_reference(sub: &gix::Repository, id: &ObjectId) -> Option<ObjectId> {
    if id.is_null() {
        return None;
    }
    let object = sub.find_object(*id).ok()?;
    Some(object.peel_to_kind(gix::object::Kind::Commit).ok()?.id)
}

/// One commit in the symmetric-difference walk, with the side it came from.
#[derive(Clone, Copy)]
struct SubCommit {
    id: ObjectId,
    /// `SYMMETRIC_LEFT`: `get_revision_mark()` prints `<` for it and `>` otherwise.
    left: bool,
    seconds: i64,
}

/// `commit_list_insert_by_date()`: newest first, an equal date landing after the
/// entries already holding it.
fn insert_by_date(list: &mut Vec<SubCommit>, item: SubCommit) {
    let at = list
        .iter()
        .position(|e| e.seconds < item.seconds)
        .unwrap_or(list.len());
    list.insert(at, item);
}

/// `prepare_submodule_diff_summary()` (submodule.c:451) and the `limit_list()` pass
/// behind it: a `--left-right --first-parent` walk between the two commits with the
/// merge bases marked uninteresting.
///
/// `mark_parents_uninteresting()` marks each merge base's whole ancestry over *every*
/// parent — `exclude_first_parent_only` is not set here — and `limit_list()` keeps
/// none of it. `first_parent_only` then makes each side linear, so what is left is a
/// date-ordered merge of two chains: pop the newest entry, print it, and queue its
/// first parent with the same `SYMMETRIC_LEFT` flag.
fn submodule_walk(
    sub: &gix::Repository,
    left: ObjectId,
    right: ObjectId,
    bases: &[ObjectId],
) -> Vec<SubCommit> {
    let mut uninteresting: std::collections::HashSet<ObjectId> = std::collections::HashSet::new();
    let mut stack: Vec<ObjectId> = bases.to_vec();
    while let Some(id) = stack.pop() {
        if !uninteresting.insert(id) {
            continue;
        }
        if let Ok(commit) = sub.find_commit(id) {
            stack.extend(commit.parent_ids().map(|p| p.detach()));
        }
    }

    let seconds = |id: &ObjectId| -> i64 {
        sub.find_commit(*id)
            .ok()
            .and_then(|c| c.time().ok().map(|t| t.seconds))
            .unwrap_or(0)
    };
    let mut list: Vec<SubCommit> = Vec::new();
    // The `SEEN` flag: a commit enters the list exactly once, keeping the side it was
    // first reached from.
    let mut seen: std::collections::HashSet<ObjectId> = std::collections::HashSet::new();
    let push = |list: &mut Vec<SubCommit>,
                seen: &mut std::collections::HashSet<ObjectId>,
                id: ObjectId,
                left: bool| {
        if !seen.insert(id) {
            return;
        }
        insert_by_date(
            list,
            SubCommit {
                id,
                left,
                seconds: seconds(&id),
            },
        );
    };
    push(&mut list, &mut seen, left, true);
    push(&mut list, &mut seen, right, false);

    let mut out = Vec::new();
    while !list.is_empty() {
        let e = list.remove(0);
        if uninteresting.contains(&e.id) {
            // Everything above it is uninteresting too, so the branch ends here.
            continue;
        }
        out.push(e);
        // `add_parents_to_list()` stops after the first parent under
        // `first_parent_only`.
        if let Some(parent) = sub
            .find_commit(e.id)
            .ok()
            .and_then(|c| c.parent_ids().next())
        {
            push(&mut list, &mut seen, parent.detach(), e.left);
        }
    }
    out
}

/// `DIRTY_SUBMODULE_UNTRACKED` (submodule.h): the submodule worktree holds
/// untracked files. `git diff` clears this bit by default
/// (`ignore_untracked_in_submodules` in `diff_setup_done()`, diff.c:5169).
pub(crate) const DIRTY_SUBMODULE_UNTRACKED: u8 = 1;
/// `DIRTY_SUBMODULE_MODIFIED`: tracked content inside the submodule worktree
/// differs from its `HEAD`.
pub(crate) const DIRTY_SUBMODULE_MODIFIED: u8 = 2;

/// `show_submodule_diff_summary()` (submodule.c:614), preceded by the
/// `show_submodule_header()` it shares with the inline-diff format.
///
/// The lines are written with their colours already applied, since `emit_line()`
/// paints the header with nothing and the two commit markers with `DIFF_FILE_OLD`
/// (the left side) and `DIFF_FILE_NEW` (the right). The caller supplies
/// `--line-prefix`.
///
/// `dirty` is git's `two->dirty_submodule` bitmask, which only a worktree pair
/// ever carries: its two bits print their own line ahead of the header, and an
/// otherwise-unchanged gitlink then stops there.
pub(crate) fn show_submodule_diff_summary(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    path: &BString,
    one: &ObjectId,
    two: &ObjectId,
    dirty: u8,
    base_abbrev: usize,
    colors: &diff_color::DiffColors,
) {
    let hdr = show_submodule_header(out, repo, path, one, two, dirty, base_abbrev);

    // "If we don't have both a left and a right pointer, there is no reason to try
    // and display a summary."
    let (Some(sub), Some(l), Some(r)) = (&hdr.sub, hdr.left, hdr.right) else {
        return;
    };
    for c in submodule_walk(sub, l, r, &hdr.bases) {
        let mut line = b"  ".to_vec();
        line.push(if c.left { b'<' } else { b'>' });
        line.push(b' ');
        line.extend_from_slice(&super::cherry::subject_of(sub, c.id).unwrap_or_default());
        let slot = if c.left {
            diff_color::DiffSlot::Old
        } else {
            diff_color::DiffSlot::New
        };
        diff_color::paint(out, colors, slot, &line);
        out.push(b'\n');
    }
}

/// What `show_submodule_header()` resolves for the caller that follows it: git
/// passes these back through the `sub` / `left` / `right` / `merge_bases`
/// out-parameters.
pub(crate) struct SubmoduleHeader {
    /// The submodule's own repository, when it could be opened at all.
    pub(crate) sub: Option<gix::Repository>,
    /// The pre-image commit, peeled inside `sub`.
    pub(crate) left: Option<ObjectId>,
    /// The post-image commit, peeled inside `sub`.
    pub(crate) right: Option<ObjectId>,
    /// Their merge bases, which decide `..` versus `...` and the `(rewind)` suffix.
    pub(crate) bases: Vec<ObjectId>,
}

/// `show_submodule_header()` (submodule.c:538): the `Submodule <path> <a>..<b>`
/// line both `--submodule=log` and `--submodule=diff` open with, plus the commits
/// each of them then needs.
pub(crate) fn show_submodule_header(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    path: &BString,
    one: &ObjectId,
    two: &ObjectId,
    dirty: u8,
    base_abbrev: usize,
) -> SubmoduleHeader {
    // `show_submodule_header()`'s first two statements (submodule.c:550): both
    // land before the `oideq(one, two)` early return, so a submodule that only
    // has local damage prints these and nothing else.
    if dirty & DIRTY_SUBMODULE_UNTRACKED != 0 {
        out.extend_from_slice(b"Submodule ");
        out.extend_from_slice(path);
        out.extend_from_slice(b" contains untracked content\n");
    }
    if dirty & DIRTY_SUBMODULE_MODIFIED != 0 {
        out.extend_from_slice(b"Submodule ");
        out.extend_from_slice(path);
        out.extend_from_slice(b" contains modified content\n");
    }
    let sub = open_submodule(repo, path);

    let mut message: Option<&str> = if one.is_null() {
        Some("(new submodule)")
    } else if two.is_null() {
        Some("(submodule deleted)")
    } else {
        None
    };
    let mut left = None;
    let mut right = None;
    let mut bases: Vec<ObjectId> = Vec::new();
    let mut fast_forward = false;
    let mut fast_backward = false;

    if let Some(subr) = &sub {
        left = lookup_commit_reference(subr, one);
        right = lookup_commit_reference(subr, two);
        // "Warn about missing commits in the submodule project, but only if they
        // aren't null."
        if (!one.is_null() && left.is_none()) || (!two.is_null() && right.is_none()) {
            message = Some("(commits not present)");
        }
        // `merge_bases_many()` answers with an empty list, not an error, whenever
        // one side is absent.
        match (left, right) {
            // Its `one == twos[i]` short-circuit compares the two commit *pointers*,
            // so with both sides unreadable the NULLs match: the base list becomes
            // `{NULL}`, its head equals `left`, and the header prints `..` rather
            // than `...`.
            (None, None) => fast_forward = true,
            (Some(l), Some(r)) if l == r => bases.push(l),
            (Some(l), Some(r)) => match repo_merge_bases(subr, l, r) {
                Ok(b) => bases = b,
                Err(()) => {
                    message = Some("(corrupt repository)");
                    emit_submodule_header(out, repo, path, one, two, base_abbrev, message, false, false);
                    // The header is the whole report for an object store that
                    // cannot answer a merge-base query: with no bases to mark
                    // uninteresting, a walk would print both histories in full.
                    return SubmoduleHeader { sub, left: None, right: None, bases };
                }
            },
            _ => {}
        }
        if let Some(first) = bases.first() {
            if Some(*first) == left {
                fast_forward = true;
            } else if Some(*first) == right {
                fast_backward = true;
            }
        }
        // An unchanged gitlink prints no header at all — the `-dirty` lines above
        // are the whole report.
        if one == two {
            return SubmoduleHeader { sub, left, right, bases };
        }
    } else if message.is_none() {
        message = Some("(commits not present)");
    }

    emit_submodule_header(
        out,
        repo,
        path,
        one,
        two,
        base_abbrev,
        message,
        fast_forward,
        fast_backward,
    );
    SubmoduleHeader { sub, left, right, bases }
}

/// `repo_get_merge_bases()`, reduced to the shape this caller needs: every merge
/// base, or `Err` for the "(corrupt repository)" report.
fn repo_merge_bases(
    sub: &gix::Repository,
    left: ObjectId,
    right: ObjectId,
) -> std::result::Result<Vec<ObjectId>, ()> {
    match sub.merge_bases_many(left, &[right]) {
        Ok(ids) => Ok(ids.into_iter().map(|id| id.detach()).collect()),
        Err(_) => Err(()),
    }
}

/// `show_submodule_header()`'s `output_header:` block (submodule.c:598).
#[allow(clippy::too_many_arguments)]
fn emit_submodule_header(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    path: &BString,
    one: &ObjectId,
    two: &ObjectId,
    base_abbrev: usize,
    message: Option<&str>,
    fast_forward: bool,
    fast_backward: bool,
) {
    out.extend_from_slice(b"Submodule ");
    out.extend_from_slice(path);
    out.push(b' ');
    // `strbuf_add_unique_abbrev()` shortens against the *superproject's* object
    // store, where a submodule commit is normally absent — so this is the plain
    // `DEFAULT_ABBREV`-wide prefix.
    out.extend_from_slice(oid_text(repo, one, base_abbrev, false, None).as_bytes());
    out.extend_from_slice(if fast_backward || fast_forward {
        &b".."[..]
    } else {
        &b"..."[..]
    });
    out.extend_from_slice(oid_text(repo, two, base_abbrev, false, None).as_bytes());
    match message {
        Some(m) => out.extend_from_slice(format!(" {m}\n").as_bytes()),
        None if fast_backward => out.extend_from_slice(b" (rewind):\n"),
        None => out.extend_from_slice(b":\n"),
    }
}

// ---------------------------------------------------------------------------
// blob analysis
// ---------------------------------------------------------------------------

/// A pair whose surviving side is a submodule link; those never touch the object database.
fn is_gitlink(p: &Pair) -> bool {
    (p.old_valid() && p.old_mode & IFMT == 0o160000)
        || (p.new_valid() && p.new_mode & IFMT == 0o160000)
}

/// `S_ISGITLINK()`.
fn is_gitlink_mode(mode: u32) -> bool {
    mode & IFMT == 0o160000
}

// ---------------------------------------------------------------------------
// --dirstat (diff.c `show_dirstat`)
// ---------------------------------------------------------------------------

/// `show_dirstat()` (diff.c:3366): how much damage each path contributes, in the
/// "changes" (byte-level) or "files" (one unit apiece) mode. `--dirstat=lines` does
/// not come through here — it reads the diffstat instead.
fn dirstat_damage(
    repo: &gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    pairs: &[Pair],
    opts: &Opts,
    tc: TextconvRef<'_, '_>,
) -> std::result::Result<Vec<(BString, u64)>, Status> {
    let mut out = Vec::with_capacity(pairs.len());
    for p in pairs {
        // Equal object ids mean identical content, so no blob has to be read at all.
        if p.old_valid() && p.new_valid() && p.old_id == p.new_id {
            out.push((p.new_path.clone(), 0));
            continue;
        }
        // In `--dirstat-by-file` mode the content is never examined: that the id
        // changed is the whole signal, and every file contributes equal damage.
        if opts.dirstat.by_file {
            out.push((p.new_path.clone(), 1));
            continue;
        }
        // `diff_populate_filespec()` loads both sides first (diff.c:3413-3415).
        let an = analyze(repo, cache, p, opts, tc, Flush::External)?;
        let damage = if p.old_valid() && p.new_valid() {
            // `hash_chars()` asks `diff_filespec_is_binary()` about each side on its
            // own, so the two `is_text` flags are derived separately.
            let (copied, added) = diff_files::count_changes_sides(
                &an.old_data,
                !diffcore_rename::buffer_is_binary(&an.old_data),
                &an.new_data,
                !diffcore_rename::buffer_is_binary(&an.new_data),
            );
            // Original minus copied is the removed material and `added` is the new
            // material; both are damage done to the preimage.
            (an.old_data.len() as u64).saturating_sub(copied) + added
        } else if p.old_valid() {
            an.old_data.len() as u64
        } else if p.new_valid() {
            an.new_data.len() as u64
        } else {
            continue;
        };
        // The ids differ, so *something* changed; a zero score is forced to one.
        out.push((p.new_path.clone(), if damage == 0 { 1 } else { damage }));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// --check (diff.c `builtin_checkdiff` / `checkdiff_consume`, ws.c `ws_check`)
// ---------------------------------------------------------------------------

/// `builtin_checkdiff()` (diff.c:4281) driving `checkdiff_consume()` (diff.c:3555).
///
/// Only the *new* side is examined — `--check` reports what the change introduces —
/// and the diff it walks is its own: `xecfg.ctxlen = 1` with `xpp.flags = 0`, so no
/// `-w`/`-b`/`-I`/`--ignore-blank-lines`, no indent heuristic and no
/// `--diff-algorithm` reach it. Returns `o->flags.check_failed`.
fn render_check<'r>(
    out: &mut Vec<u8>,
    repo: &'r gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    pairs: &[Pair],
    opts: &Opts,
    colors: &diff_color::DiffColors,
    ws_rules: &mut Option<super::diff::WsRules<'r>>,
    tc: TextconvRef<'_, '_>,
) -> std::result::Result<bool, Status> {
    let mut failed = false;
    // `whitespace_rule()` and `ll_merge_marker_size()` (diff.c:4276-4277), over the
    // command's one `whitespace` check.
    let rules = ws_rules.get_or_insert_with(|| super::diff::WsRules::new(repo));
    let lp = opts.line_prefix.as_slice();
    let set = colors.get(diff_color::DiffSlot::New);
    let ws_color = colors.get(diff_color::DiffSlot::Whitespace);
    let reset = colors.reset();

    for p in pairs {
        // `diff_flush_checkdiff()`: an unmodified pair and a tree entry are both skipped.
        if diff_unmodified_pair(p) {
            continue;
        }
        if (p.old_valid() && p.old_mode & IFMT == 0o040000)
            || (p.new_valid() && p.new_mode & IFMT == 0o040000)
        {
            continue;
        }

        // `run_checkdiff()`: `other` is the destination path when it differs, and both
        // the reported name and the attribute path come from it when it exists.
        let name = &p.new_path;
        // A lookup that dies is `whitespace_rule()`'s `die()` (ws.c:107-109), with the
        // pairs ahead of it already reported.
        let ws_rule = super::diff::pair_ws_rule(rules, name.as_bstr(), p.new_valid() && p.new_mode & IFMT == 0o120000)
            .map_err(|msg| fatal(&msg))?;
        let marker_size = rules.marker_size(name.as_bstr());

        let an = analyze(repo, cache, p, opts, tc, Flush::Check)?;
        // Deliberately only the new side is tested for binaryness.
        if p.new_valid() && diffcore_rename::buffer_is_binary(&an.new_data) {
            continue;
        }

        let before = byte_lines(&an.old_data);
        let after = byte_lines(&an.new_data);
        let mut input: InternedInput<Vec<u8>> = InternedInput::default();
        input.update_before(before.iter().map(|l| l.to_vec()));
        input.update_after(after.iter().map(|l| l.to_vec()));
        let mut diff =
            gix::diff::blob::Diff::compute(gix::diff::blob::Algorithm::Myers, &input);
        diff.postprocess_no_heuristic(&input);

        // xdiff hands `checkdiff_consume()` whole lines, and the record for a final
        // line without a terminator arrives with the newline `xdl_emit_diff()` writes
        // before the `\ No newline at end of file` marker — so `ws_check()` never sees
        // the missing terminator, and `WS_INCOMPLETE_LINE` is reported by the marker's
        // own branch instead.
        let mut last_added_is_final = false;
        for h in diff.hunks() {
            let start = h.after.start as usize;
            for (k, line) in after[start..start + h.after.len()].iter().enumerate() {
                let lineno = start + k + 1;
                let mut body: Vec<u8> = (*line).to_vec();
                if body.last() != Some(&b'\n') {
                    body.push(b'\n');
                    last_added_is_final = true;
                }
                if diff_files::is_conflict_marker_sized(&body, marker_size) {
                    failed = true;
                    out.extend_from_slice(lp);
                    out.extend_from_slice(name.as_slice());
                    out.extend_from_slice(format!(":{lineno}: leftover conflict marker\n").as_bytes());
                }
                let bad = diff_files::ws_check(&body, ws_rule);
                if bad == 0 {
                    continue;
                }
                failed = true;
                out.extend_from_slice(lp);
                out.extend_from_slice(name.as_slice());
                out.extend_from_slice(
                    format!(":{lineno}: {}.\n", diff_files::whitespace_error_string(bad)).as_bytes(),
                );
                // `emit_line(o, set, reset, line, 1)` prints the marker, then
                // `ws_check_emit()` repaints the body around its offending runs.
                out.extend_from_slice(lp);
                out.extend_from_slice(set.as_bytes());
                out.push(b'+');
                out.extend_from_slice(reset.as_bytes());
                diff_color::ws_check_emit(out, &body, ws_rule, set, reset, ws_color);
            }
        }

        // The `\ No newline at end of file` branch: reported only when the record it
        // follows was an added one.
        if ws_rule & diff_color::WS_INCOMPLETE_LINE != 0 && last_added_is_final {
            failed = true;
            out.extend_from_slice(lp);
            out.extend_from_slice(name.as_slice());
            out.extend_from_slice(
                format!(
                    ":{}: {}.\n",
                    after.len(),
                    diff_files::whitespace_error_string(diff_color::WS_INCOMPLETE_LINE)
                )
                .as_bytes(),
            );
        }

        // `check_blank_at_eof()` runs over the whole file rather than the hunk stream,
        // and — unlike every other line here — git prints it without the line prefix.
        if ws_rule & diff_color::WS_BLANK_AT_EOF != 0 {
            let (_, post) = diff_color::check_blank_at_eof(&an.old_data, &an.new_data);
            if post != 0 {
                failed = true;
                out.extend_from_slice(name.as_slice());
                out.extend_from_slice(
                    format!(
                        ":{post}: {}.\n",
                        diff_files::whitespace_error_string(diff_color::WS_BLANK_AT_EOF)
                    )
                    .as_bytes(),
                );
            }
        }
    }
    Ok(failed)
}

/// `diff_unmodified_pair()` (diff.c:6505).
fn diff_unmodified_pair(p: &Pair) -> bool {
    if p.old_valid() != p.new_valid() {
        return false;
    }
    if !p.old_valid() && !p.new_valid() {
        return true;
    }
    if p.old_mode != p.new_mode || p.old_path != p.new_path {
        return false;
    }
    p.old_id == p.new_id
}

fn gitlink_counts(p: &Pair) -> (u32, u32) {
    (u32::from(p.new_valid()), u32::from(p.old_valid()))
}

/// The `Subproject commit <oid>` pseudo-diff git emits for `160000` entries.
fn gitlink_hunks(p: &Pair) -> Vec<u8> {
    let line = |id: &ObjectId| format!("Subproject commit {}\n", id.to_hex());
    let mut hunks = Vec::new();
    match (p.old_valid(), p.new_valid()) {
        (true, true) => {
            hunks.extend_from_slice(b"@@ -1 +1 @@\n");
            hunks.extend_from_slice(format!("-{}", line(&p.old_id)).as_bytes());
            hunks.extend_from_slice(format!("+{}", line(&p.new_id)).as_bytes());
        }
        (false, true) => {
            hunks.extend_from_slice(b"@@ -0,0 +1 @@\n");
            hunks.extend_from_slice(format!("+{}", line(&p.new_id)).as_bytes());
        }
        (true, false) => {
            hunks.extend_from_slice(b"@@ -1 +0,0 @@\n");
            hunks.extend_from_slice(format!("-{}", line(&p.old_id)).as_bytes());
        }
        (false, false) => {}
    }
    hunks
}

/// Verify both non-null sides are present in the object database, as git does before
/// producing any patch body.
fn check_readable(repo: &gix::Repository, p: &Pair) -> std::result::Result<(), Status> {
    for id in [p.old_id, p.new_id] {
        if id.is_null() {
            continue;
        }
        match repo.try_find_header(id) {
            Ok(Some(_)) => {}
            _ => return Err(fatal(&format!("unable to read {}", id.to_hex()))),
        }
    }
    Ok(())
}

/// `run_diff()` of `p`, as [`Flush`] describes it.
fn patch_flush(p: &Pair, opts: &Opts) -> Flush {
    Flush::Patch {
        rewrite: p.kind() == b'M' && p.score() != 0,
        text: opts.text,
        loads: opts.binary && p.old_id != p.new_id,
        irreversible_delete: opts.irreversible_delete,
    }
}

/// Diff the pair's two blobs through the gitoxide blob platform, honouring the active
/// whitespace comparison rules and `-I` line filters.
fn analyze(
    repo: &gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    p: &Pair,
    opts: &Opts,
    tc: TextconvRef<'_, '_>,
    // The pass of `diff_flush()` that reads the pair.
    flush: Flush,
) -> std::result::Result<Analysis, Status> {
    // `pe` (diff.c:3622-3624), resolved onto the pair by [`resolve_funcnames`] before
    // any format ran, and handed to `xdiff_set_find_func()` here.
    let ff = p.ff.as_ref().and_then(|drv| drv.funcname.as_ref());
    if is_gitlink(p) {
        let (add, del) = gitlink_counts(p);
        return Ok(Analysis {
            add,
            del,
            binary: false,
            old_data: Vec::new(),
            new_data: Vec::new(),
            converted: None,
            hunks: gitlink_hunks(p),
        });
    }
    check_readable(repo, p)?;

    let old_kind = mode_kind(if p.old_valid() {
        p.old_mode
    } else {
        p.new_mode
    });
    let new_kind = mode_kind(if p.new_valid() {
        p.new_mode
    } else {
        p.old_mode
    });
    // `diff_populate_filespec()` reads with `contentp` and no `typep`, so a packed entry that does not
    // unpack leaves `s->data` `NULL` rather than failing (packfile.c:1323-1327): that side is
    // handed to the platform as the empty filespec, which is how xdiff reads a `NULL` buffer.
    // A blob that cannot be read at all is `die("unable to read %s")` (diff.c:4596-4598).
    //
    // `if (!s->oid_valid || reuse_worktree_file(r->index, s->path, &s->oid, 0))` (diff.c:4505-4506):
    // a side the index vouches for is the checked-out file, and the object is never read.
    let reused = |id: ObjectId, valid: bool, path: &BString| {
        valid
            && !id.is_null()
            && opts.istate.as_ref().is_some_and(|istate| istate.reuse_worktree_file(repo, path.as_bstr(), &id, false))
    };
    let old_reused = reused(p.old_id, p.old_valid(), &p.old_path);
    let new_reused = reused(p.new_id, p.new_valid(), &p.new_path);
    if opts.bad_threshold {
        // An empty checked-out file is `goto empty` ahead of the ask (diff.c:4519-4521).
        let side = |path, mode, valid: bool, judged, id: ObjectId, reused: bool| super::filespec::Side {
            path,
            mode: if valid { mode } else { 0 },
            worktree: false,
            textconv: tc.is_some(),
            judged: judged || reused && id == ObjectId::empty_blob(id.kind()),
        };
        let one = side(p.old_path.as_bstr(), p.old_mode, p.old_valid(), p.judged.0, p.old_id, old_reused);
        let two = side(p.new_path.as_bstr(), p.new_mode, p.new_valid(), p.judged.1, p.new_id, new_reused);
        match super::filespec::threshold_refusal_at(repo, &one, &two, flush) {
            Ok(None) => {}
            Ok(Some(message)) => return Err(fatal(&message)),
            Err(e) => return Err(fatal(&e.to_string())),
        }
    }
    // A side whose data is loaded, or whose `is_binary` is settled, is not weighed by its size
    // (diff.c:3698-3706).
    let loaded = matches!(flush, Flush::Check | Flush::External | Flush::Patch { loads: true, .. });
    let limit = cache.filter.options.large_file_threshold_bytes;
    let set = |cache: &mut gix::diff::blob::Platform, id: ObjectId, mode, path: &BString, kind, reuse: bool| {
        use gix::diff::blob::{pipeline::convert_to_diffable, platform::set_resource};
        if let Some(istate) = opts.istate.as_ref().filter(|_| reuse) {
            return super::worktree_filespec::set_reused_resource(cache, (id, mode), path.as_bstr(), kind, &repo.objects, istate.workdir())
                .map(|()| false)
                .map_err(|_| fatal("unable to diff blob pair"));
        }
        // `diff_filespec_is_binary()` populates with `check_binary`: the size alone first.
        if !id.is_null() && super::filespec::read_size(&repo.objects, id).is_err() {
            return Err(fatal(&format!("unable to read {}", id.to_hex())));
        }
        // The platform reads `.gitattributes` into a stack of its own for the `diff` and
        // conversion attributes, which git asks only through the checks
        // `userdiff_find_by_path()` and `convert_attrs()` own (attr.c:910-913), so its
        // parse is one git never makes and reports nothing.
        let (res, null_content) = gix::attrs::search::without_parse_reports(|| {
            gix::odb::store::find::read_content_without_type(|| {
                cache.set_resource(id, mode, path.as_bstr(), kind, &repo.objects)
            })
        });
        let res = match null_content {
            Some(_) => {
                let null = ObjectId::null(repo.object_hash());
                super::worktree_filespec::set_absent_resource(cache, kind, mode, path.as_bstr(), &repo.objects, null)
                    .map(|()| true)
            }
            None => match res {
                Err(set_resource::Error::ConvertToDiffable(convert_to_diffable::Error::FindObject(_))) => {
                    return Err(fatal(&format!("unable to read {}", id.to_hex())));
                }
                res => res.map(|()| false).map_err(Into::into),
            },
        };
        res.map_err(|_| fatal("unable to diff blob pair"))
    };
    cache.filter.options.large_file_threshold_bytes = if loaded || p.judged.0 { 0 } else { limit };
    let old_null = set(cache, p.old_id, old_kind, &p.old_path, ResourceKind::OldOrSource, old_reused);
    cache.filter.options.large_file_threshold_bytes = if loaded || p.judged.1 { 0 } else { limit };
    let new_null = old_null.is_ok().then(|| set(cache, p.new_id, new_kind, &p.new_path, ResourceKind::NewOrDestination, new_reused));
    cache.filter.options.large_file_threshold_bytes = limit;
    let (old_null, new_null) = (old_null?, new_null.transpose()?.unwrap_or(false));
    // `builtin_diffstat()`'s `fill_mmfile()` populates a `NULL` side once more when the ids may
    // differ (diff.c:4190-4235), which reads it again; `diff_filespec_is_binary()` leaves a `NULL`
    // side text (diff.c:3703-3709).
    let reread_null_sides = |old_binary: bool, new_binary: bool| -> std::result::Result<(), Status> {
        if old_binary || new_binary || p.old_id == p.new_id {
            return Ok(());
        }
        for (_, id) in [(old_null, p.old_id), (new_null, p.new_id)].into_iter().filter(|(null, _)| *null) {
            super::filespec::read_content(&repo.objects, id).map_err(|_| fatal(&format!("unable to read {id}")))?;
        }
        Ok(())
    };
    // A `NULL` side facing another `NULL` side or an invalid one is two empty buffers, which the
    // platform cannot be handed as two absent resources.
    if (old_null || new_null) && (old_null || !p.old_valid()) && (new_null || !p.new_valid()) {
        reread_null_sides(false, false)?;
        let algorithm = opts.algo.unwrap_or(gix::diff::blob::Algorithm::Myers);
        let (add, del, hunks) = text_analysis(&[], &[], opts, algorithm, ff)?;
        return Ok(Analysis {
            add,
            del,
            binary: false,
            old_data: Vec::new(),
            new_data: Vec::new(),
            converted: None,
            hunks,
        });
    }
    let prep = match cache.prepare_diff() {
        Ok(p) => p,
        Err(_) => return Err(fatal("unable to diff blob pair")),
    };
    // gitoxide hands back only the *size* of content it classified as binary, so those
    // buffers are read from the object database instead. That is what
    // `diff_populate_filespec()` does for an oid-valid filespec in any case: the
    // working-tree conversion it can apply never runs on a path that came from a tree.
    // Without them `--stat` cannot print `Bin <a> -> <b> bytes`, `--dirstat` cannot
    // score the damage, and `-a` has nothing to diff.
    let old_data = match prep.old.data.as_slice() {
        Some(d) => d.to_vec(),
        None if old_null => Vec::new(),
        None if old_reused => opts.istate.as_ref().map(|istate| istate.populate(p.old_path.as_bstr())).unwrap_or_default(),
        None => read_blob(repo, p.old_id, p.old_valid())?,
    };
    let new_data = match prep.new.data.as_slice() {
        Some(d) => d.to_vec(),
        None if new_null => Vec::new(),
        None if new_reused => opts.istate.as_ref().map(|istate| istate.populate(p.new_path.as_bstr())).unwrap_or_default(),
        None => read_blob(repo, p.new_id, p.new_valid())?,
    };
    // Whether gitoxide classified each side on its own as binary. `as_slice()` is `None`
    // exactly for the content it refused to hand back, so this is `diff_filespec_is_binary()`
    // per side — which is what the `--textconv` binary test needs, since a converted side
    // is never binary no matter what the raw blob looked like. A `NULL` side is text
    // (diff.c:3703-3709).
    let old_is_binary = p.old_valid() && prep.old.data.as_slice().is_none() && !old_null;
    let new_is_binary = p.new_valid() && prep.new.data.as_slice().is_none() && !new_null;
    reread_null_sides(old_is_binary, new_is_binary)?;

    // `builtin_diff()`'s `--textconv` path: resolve each side's `diff.<driver>.textconv`
    // program and diff its stdout instead of the blob. A side that converted is never
    // treated as binary here — git's test is
    // `(!textconv_one && is_binary(one)) || (!textconv_two && is_binary(two))` — and a
    // program that fails is `die("unable to read files to diff")`.
    //
    // This is a *patch-only* substitution. `builtin_diffstat()` resolves the drivers
    // too but then fills its buffers with `fill_mmfile()`, not `fill_textconv()`, so
    // `--stat`/`--numstat`/`--shortstat` keep counting the raw blobs and a raw-binary
    // path still reports `Bin <a> -> <b> bytes` even while its patch shows hunks.
    // `builtin_checkdiff()` and `diffcore_pickaxe()` never call `fill_textconv()` at
    // all, so they read the raw blobs as well.
    let converted = match tc {
        Some(cell) => {
            let mut conv = cell.borrow_mut();
            let one = convert_side(&mut conv, p.old_path.as_bstr(), &old_data, p.old_valid())?;
            let two = convert_side(&mut conv, p.new_path.as_bstr(), &new_data, p.new_valid())?;
            match (&one, &two) {
                // Neither path names a driver, so this is an ordinary diff.
                (None, None) => None,
                // Only a side git left unconverted can still veto with binary, and
                // `-a`/`--text` skips that test outright as it does in `builtin_diff()`.
                _ if !opts.text
                    && ((one.is_none() && old_is_binary)
                        || (two.is_none() && new_is_binary)) =>
                {
                    None
                }
                _ => Some((
                    one.unwrap_or_else(|| old_data.clone()),
                    two.unwrap_or_else(|| new_data.clone()),
                )),
            }
        }
        None => None,
    };

    let raw = match prep.operation {
        Operation::SourceOrDestinationIsBinary => {
            // `-a`/`--text` forces a textual diff even for content gitoxide flags as
            // binary. The `binary` flag itself stays set so `--stat`/`--numstat` still
            // report the file as binary — git's diffstat ignores the TEXT option, so
            // stock `git diff -a --numstat` prints `-\t-` even though `-a` makes the
            // patch textual.
            let hunks = if opts.text {
                text_analysis(
                    &old_data,
                    &new_data,
                    opts,
                    opts.algo.unwrap_or(gix::diff::blob::Algorithm::Myers),
                    ff,
                )?
                .2
            } else {
                Vec::new()
            };
            Ok(Analysis {
                add: 0,
                del: 0,
                binary: true,
                old_data,
                new_data,
                converted: None,
                hunks,
            })
        }
        // Unreachable: `prepare_diff()` only chooses this operation when
        // `Options::skip_internal_diff_if_external_is_configured` is set, and
        // `gix::diff::resource_cache()` (src/ported/gix/src/diff.rs:236) hardcodes it
        // to `false`. `--ext-diff` runs its program from `run_external_diff()` above,
        // well before the platform is asked for an operation at all.
        Operation::ExternalCommand { .. } => Err(fatal("external diff drivers are not supported")),
        Operation::InternalDiff { algorithm } => {
            // `builtin_diff()`: a `-B` rewrite that stayed a modification never runs
            // xdiff. `emit_rewrite_diff()` replaces the whole file in one hunk, and the
            // diffstat counts the same way (`count_lines()` on each side).
            if p.kind() == b'M' && p.score() != 0 {
                let hunks = emit_rewrite_diff(&old_data, &new_data, opts);
                return Ok(Analysis {
                    add: count_lines(&new_data),
                    del: count_lines(&old_data),
                    binary: false,
                    old_data,
                    new_data,
                    converted: None,
                    hunks,
                });
            }
            // `--diff-algorithm`/`--minimal`/`--histogram` override gitoxide's pick.
            let (add, del, hunks) =
                text_analysis(&old_data, &new_data, opts, opts.algo.unwrap_or(algorithm), ff)?;
            Ok(Analysis {
                add,
                del,
                binary: false,
                old_data,
                new_data,
                converted: None,
                hunks,
            })
        }
    };
    let mut raw = raw?;

    // Re-render the patch body from the textconv output. Everything else the analysis
    // carries — the counts, the binary verdict, the raw buffers the stat, pickaxe,
    // `--check` and `--dirstat` paths read — stays exactly as the unconverted diff
    // produced it, because none of those code paths calls `fill_textconv()` in git.
    if let Some((old_txt, new_txt)) = converted {
        let algorithm = opts.algo.unwrap_or(gix::diff::blob::Algorithm::Myers);
        raw.hunks = if p.kind() == b'M' && p.score() != 0 {
            emit_rewrite_diff(&old_txt, &new_txt, opts)
        } else {
            text_analysis(&old_txt, &new_txt, opts, algorithm, ff)?.2
        };
        raw.converted = Some((old_txt, new_txt));
    }
    Ok(raw)
}

/// `get_textconv()` + `fill_textconv()` for one side of a pair: `Some(text)` when the
/// path names a driver that configures `diff.<name>.textconv` and its program ran,
/// `None` when no driver applies — which is `fill_textconv()`'s "hand back the blob
/// unchanged" case. A side that does not exist has nothing to convert.
///
/// A program that could not be started or exited non-zero is `run_textconv()`'s NULL
/// return, which `fill_textconv()` turns into `die(_("unable to read files to diff"))`.
fn convert_side(
    conv: &mut super::cat_file::Textconv<'_>,
    path: &gix::bstr::BStr,
    data: &[u8],
    valid: bool,
) -> std::result::Result<Option<Vec<u8>>, Status> {
    if !valid {
        return Ok(None);
    }
    match conv.convert(path, data) {
        Ok(super::cat_file::Converted::Text(t)) => Ok(Some(t)),
        Ok(super::cat_file::Converted::NoDriver) => Ok(None),
        Ok(super::cat_file::Converted::Failed) | Err(_) => {
            Err(fatal("unable to read files to diff"))
        }
    }
}

/// `diff_populate_filespec()` for a filespec whose object id is known: the blob's
/// bytes verbatim, or nothing at all when the side does not exist.
fn read_blob(
    repo: &gix::Repository,
    id: ObjectId,
    valid: bool,
) -> std::result::Result<Vec<u8>, Status> {
    if !valid || id.is_null() {
        return Ok(Vec::new());
    }
    match repo.find_object(id) {
        Ok(o) => Ok(o.data.clone()),
        Err(_) => Err(fatal(&format!("unable to read {}", id.to_hex()))),
    }
}

/// `count_lines()`: lines in a buffer, counting an unterminated final line.
pub(crate) fn count_lines(data: &[u8]) -> u32 {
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

/// `emit_rewrite_diff()`: a `-B` rewrite's body — one hunk spanning both whole files,
/// every old line removed and every new line added, with no context. `-D` prints the
/// pre-image range as `?,?` and drops the removed lines entirely.
fn emit_rewrite_diff(old_data: &[u8], new_data: &[u8], opts: &Opts) -> Vec<u8> {
    emit_rewrite_body(old_data, new_data, opts.irreversible_delete, opts.ind_old, opts.ind_new)
}

/// [`emit_rewrite_diff`] with its three `diff_options` inputs spelled out, for the
/// commands that keep their own option struct (`diff-files`).
pub(crate) fn emit_rewrite_body(
    old_data: &[u8],
    new_data: &[u8],
    irreversible_delete: bool,
    ind_old: u8,
    ind_new: u8,
) -> Vec<u8> {
    let lc_a = count_lines(old_data);
    let lc_b = count_lines(new_data);
    let mut out = Vec::new();
    out.extend_from_slice(b"@@ -");
    if irreversible_delete {
        out.extend_from_slice(b"?,?");
    } else {
        out.extend_from_slice(rewrite_line_count(lc_a).as_bytes());
    }
    out.extend_from_slice(b" +");
    out.extend_from_slice(rewrite_line_count(lc_b).as_bytes());
    out.extend_from_slice(b" @@\n");
    if lc_a != 0 && !irreversible_delete {
        emit_rewrite_lines(&mut out, ind_old, old_data);
    }
    if lc_b != 0 {
        emit_rewrite_lines(&mut out, ind_new, new_data);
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
        out.extend_from_slice(b"\\ No newline at end of file\n");
    }
}

/// `diff.indentHeuristic`, git's `diff_indent_heuristic` (default on).
///
/// `git_diff_heuristic_config()` is called from `git_diff_basic_config()`, not from the
/// UI config, so the plumbing commands read it as well as `git diff`.
pub(crate) fn indent_heuristic_default(repo: &gix::Repository) -> bool {
    repo.config_snapshot()
        .boolean("diff.indentHeuristic")
        .unwrap_or(true)
}

/// `xdl_do_diff()` followed by `xdl_change_compact()`: build the change script from the
/// interned (and, under `-w`/`-b`/`--ignore-space-at-eol`/`--ignore-cr-at-eol`,
/// whitespace-normalized) tokens, then slide each group with the indent heuristic
/// scoring the **original** records.
///
/// git keeps the two apart. `xdl_recmatch()` honours `XDF_IGNORE_WHITESPACE*` when it
/// decides whether two records are equal, but `xdl_change_compact()`'s `get_indent()`
/// reads `xdf->recs[i]->ptr` — the unmodified line as it appears in the file. Handing
/// `postprocess_lines()` the normalized interner instead measures stripped lines, so
/// under `-w` every record scores as unindented, `group_slide_down()` finds no reason
/// to prefer one landing spot over another, and the hunk stops where the raw edit
/// script left it. That is the whole `-w` divergence.
///
/// `postprocess_with` runs the pre-image pass with `tokens = input.before` and the
/// post-image pass with `tokens = input.after`, handing the slice straight through to
/// the heuristic, so the slice's address says which side is being scored. The scorer
/// itself only ever reaches `tokens[i]` through the indent closure, so a synthetic
/// identity sequence lets the crate's own `IndentHeuristic` score *positions* while
/// the real tokens keep driving the equality tests in `slide_up`/`slide_down`.
pub(crate) fn compute_compacted<T>(
    algorithm: gix::diff::blob::Algorithm,
    input: &InternedInput<T>,
    before: &[&[u8]],
    after: &[&[u8]],
    indent_heuristic: bool,
) -> gix::diff::blob::Diff {
    compute_compacted_anchored(algorithm, input, before, after, indent_heuristic, anchor_texts())
}

/// [`compute_compacted`] with `xpp->anchors` given by the caller. `combine_diff()` clears its
/// `xpparam_t` (combine-diff.c:441), so a combined diff has none even under `--anchored`.
pub(crate) fn compute_compacted_anchored<T>(
    algorithm: gix::diff::blob::Algorithm,
    input: &InternedInput<T>,
    before: &[&[u8]],
    after: &[&[u8]],
    indent_heuristic: bool,
    anchors: &[String],
) -> gix::diff::blob::Diff {
    use gix::diff::blob::{compact, IndentHeuristic, IndentLevel, SliderHeuristic, Token};

    // ```c
    // static int diff_opt_anchored(const struct option *opt, const char *arg, int unset)
    // {
    //         options->xdl_opts = DIFF_WITH_ALG(options, PATIENCE_DIFF);
    //         ALLOC_GROW(options->anchors, options->anchors_nr + 1, options->anchors_alloc);
    //         options->anchors[options->anchors_nr++] = xstrdup(arg);
    //         return 0;
    // }
    // ```
    //
    // (`diff.c:5544-5556`.) The anchors ride into `xdl_diff()` on `xpp->anchors`
    // (`diff.c:4056-4057`) and are read by `xdl_do_patience_diff()` alone, so they are
    // inert under any other algorithm — which is what makes a later
    // `--diff-algorithm=histogram` silently drop them. `is_anchor()` matches the *raw*
    // record text, before any whitespace normalization, so the flags are decided from
    // `after` rather than from the interned tokens.
    let mut diff = if algorithm == gix::diff::blob::Algorithm::Patience && !anchors.is_empty() {
        let flags: Vec<bool> = after
            .iter()
            .map(|line| anchors.iter().any(|a| line.starts_with(a.as_bytes())))
            .collect();
        let mut diff = gix::diff::blob::Diff::default();
        diff.compute_with_anchors(&input.before, &input.after, &flags);
        diff
    } else {
        gix::diff::blob::Diff::compute(algorithm, input)
    };
    if algorithm == gix::diff::blob::Algorithm::Histogram {
        // Histogram is the one algorithm whose `xdl_change_compact()` does more than slide:
        // a group that grew by merging during the slide can hold lines that match in both
        // files, and git re-diffs the merged group with Myers to mark them unchanged
        // (`xdiff/xdiffi.c:940-958`). `postprocess_with` below has no such step, so
        // histogram goes through the full port of `xdl_change_compact()` instead.
        let line_indents = |lines: &[&[u8]]| -> Vec<i32> { lines.iter().map(|l| compact::get_indent(l)).collect() };
        let (indent_before, indent_after) = (line_indents(before), line_indents(after));
        diff.compact_with(
            algorithm,
            &input.before,
            &input.after,
            indent_heuristic.then_some((indent_before.as_slice(), indent_after.as_slice())),
        );
        return diff;
    }
    if !indent_heuristic {
        diff.postprocess_no_heuristic(input);
        return diff;
    }
    // `get_indent()`: spaces count one, tabs round up to the next multiple of eight,
    // an all-whitespace line is blank.
    let indents = |lines: &[&[u8]]| -> Vec<IndentLevel> {
        lines
            .iter()
            .map(|l| IndentLevel::for_ascii_line(l.iter().copied(), 8))
            .collect()
    };
    let (indent_before, indent_after) = (indents(before), indents(after));
    let before_ptr = input.before.as_ptr();
    let synth: Vec<Token> = (0..input.before.len().max(input.after.len()) as u32)
        .map(Token)
        .collect();
    diff.postprocess_with(
        &input.before,
        &input.after,
        |tokens: &[Token], hunk: std::ops::Range<u32>, earliest_end: u32| {
            let side = if std::ptr::eq(tokens.as_ptr(), before_ptr) {
                &indent_before
            } else {
                &indent_after
            };
            IndentHeuristic::new(|t: Token| side[t.0 as usize]).best_slider_end(
                &synth[..tokens.len()],
                hunk,
                earliest_end,
            )
        },
    );
    diff
}

/// The text half of [`analyze`]: intern the two blobs (under the active whitespace
/// rules), diff them with `algorithm`, and return `(additions, removals, rendered
/// hunks)`. Shared by the normal `InternalDiff` path and the `-a`/`--text` path that
/// forces a textual diff on content gitoxide classifies as binary.
fn text_analysis(
    old_data: &[u8],
    new_data: &[u8],
    opts: &Opts,
    algorithm: gix::diff::blob::Algorithm,
    // `xecfg.find_func` (diff.c:3629-3630): the pair driver funcname pattern, or
    // `None` for xdiff def_ff heuristic.
    funcname: Option<&crate::userdiff::FuncName>,
) -> std::result::Result<(u32, u32, Vec<u8>), Status> {
    let before: Vec<&[u8]> = byte_lines(old_data);
    let after: Vec<&[u8]> = byte_lines(new_data);
    let mut input: InternedInput<Vec<u8>> = InternedInput::default();
    input.update_before(before.iter().map(|l| normalize(l, opts.ws)));
    input.update_after(after.iter().map(|l| normalize(l, opts.ws)));
    // `xdi_diff()` (xdiff-interface.c:141-142) trims a diff without context.
    if opts.ctx == 0 && !opts.func_context {
        input.trim_common_tail(old_data, new_data);
    }

    // `--indent-heuristic` (git's default) runs the slider post-processing over the
    // original records; `--no-indent-heuristic` runs the plain one, matching
    // `XDF_INDENT_HEURISTIC` off.
    let diff = compute_compacted(algorithm, &input, &before, &after, opts.indent_heuristic);
    // The change script, in `xdchange_t` shape, with the `ignore` bit that
    // `xdl_mark_ignorable_lines` (`--ignore-blank-lines`) and `xdl_mark_ignorable_regex`
    // (`-I<re>`) set on a change whose every pre- and post-image record is ignorable.
    // The blank-line pass runs first and the regex pass opens with
    // `if (xch->ignore) continue;` — "Do not override --ignore-blank-lines"
    // (xdiff/xdiffi.c:1070-1074) — so the two verdicts are an or, not a
    // last-writer-wins: a blank-line change stays ignored even when `-I` is in force
    // and its own patterns do not match.
    let changes: Vec<Change> = diff
        .hunks()
        .map(|h| {
            let (i1, chg1) = (h.before.start as usize, h.before.len());
            let (i2, chg2) = (h.after.start as usize, h.after.len());
            let all = |pred: &dyn Fn(&[u8]) -> bool| {
                before[i1..i1 + chg1].iter().all(|l| pred(l))
                    && after[i2..i2 + chg2].iter().all(|l| pred(l))
            };
            let ignore = (opts.ignore_blank_lines && all(&|l| is_blank_rec(l, opts.ws)))
                || (!opts.ignore_lines.is_empty()
                    && all(&|l| matches_any(&opts.ignore_lines, l)));
            Change { i1, chg1, i2, chg2, ignore }
        })
        .collect();

    // Hunks render the *original* line bytes: the tokens the differ compared may be
    // whitespace-normalized, so the emitter indexes `before`/`after` directly.
    let (add, del, hunks) = emit_unified(
        &before,
        &after,
        &changes,
        &EmitGeometry {
            ctx: opts.ctx as usize,
            inter_hunk_ctx: opts.inter_hunk_ctx,
            func_context: opts.func_context,
            // `xdiff_set_find_func(&xecfg, pe->pattern, pe->cflags)` (diff.c:3629-3630):
            // the pair's driver pattern when it has one, and xdiff's `def_ff` when it
            // does not.
            funcname,
        },
    );
    Ok((add, del, hunks))
}

/// One `xdchange_t`: `chg1` pre-image records at `i1` replaced by `chg2` post-image
/// records at `i2`, plus xdiff's `ignore` bit.
#[derive(Clone, Copy)]
pub(crate) struct Change {
    pub(crate) i1: usize,
    pub(crate) chg1: usize,
    pub(crate) i2: usize,
    pub(crate) chg2: usize,
    /// `xdchange_t::ignore`: a change `-I`/`--ignore-blank-lines` marked as not
    /// worth a hunk of its own, which still prints when a real change pulls it in.
    pub(crate) ignore: bool,
}

/// `xdl_blankline`: with no whitespace option in force a record is blank only when it is
/// empty or a bare terminator; once any `XDF_WHITESPACE_FLAGS` bit is set, any record made
/// entirely of whitespace counts.
fn is_blank_rec(line: &[u8], ws: Whitespace) -> bool {
    if ws == Whitespace::Keep {
        return line.len() <= 1;
    }
    line.iter().all(|b| super::remote_fd::is_git_space(*b))
}

/// `xecfg->find_func`: the driver's compiled `funcname`/`xfuncname` pattern when the
/// path has one, and git's built-in [`super::diff::def_ff`] heuristic when it does
/// not — which is exactly what `match_func_rec()` (xdiff/xemit.c:118-126) does with a
/// NULL `find_func`.
fn find_func<'a>(ff: Option<&crate::userdiff::FuncName>, rec: &'a [u8]) -> Option<&'a [u8]> {
    match ff {
        Some(f) => f.find(rec, FUNCNAME_MAX),
        None => super::diff::def_ff(rec, FUNCNAME_MAX),
    }
}

/// `get_func_line`: walk the pre-image from `start` toward `limit` (exclusive, in either
/// direction) and return the first record the find-func accepts as a function line, or `-1`.
fn get_func_line(
    ff: Option<&crate::userdiff::FuncName>,
    before: &[&[u8]],
    start: isize,
    limit: isize,
) -> isize {
    let step: isize = if start > limit { -1 } else { 1 };
    let mut l = start;
    while l != limit && l >= 0 && (l as usize) < before.len() {
        if find_func(ff, before[l as usize]).is_some() {
            return l;
        }
        l += step;
    }
    -1
}

/// `xdl_get_hunk`: starting at change `cursor`, drop the ignorable changes that stand too
/// far from a real one and return the `(first, last)` change indices of the hunk, or
/// `None` once only droppable changes remain.
fn get_hunk(changes: &[Change], cursor: usize, ctxlen: usize, interhunk: usize) -> Option<(usize, usize)> {
    let n = changes.len();
    let max_common = 2 * ctxlen + interhunk;
    let max_ignorable = ctxlen;
    let gap = |a: usize, b: usize| changes[b].i1.saturating_sub(changes[a].i1 + changes[a].chg1);

    // Remove ignorable changes that are too far before other changes.
    let mut scr = cursor;
    let mut chp = cursor;
    while chp < n && changes[chp].ignore {
        let ch = chp + 1;
        if ch >= n || gap(chp, ch) >= max_ignorable {
            scr = ch;
        }
        chp = ch;
    }
    if scr >= n {
        return None;
    }

    let mut lxch = scr;
    let mut ignored = 0usize;
    let mut chp = scr;
    let mut ch = scr + 1;
    while ch < n {
        let distance = gap(chp, ch);
        if distance > max_common {
            break;
        }
        if distance < max_ignorable && (!changes[ch].ignore || lxch == chp) {
            lxch = ch;
            ignored = 0;
        } else if distance < max_ignorable && changes[ch].ignore {
            ignored += changes[ch].chg2;
        } else if lxch != chp
            && changes[ch].i1 + ignored > changes[lxch].i1 + changes[lxch].chg1 + max_common
        {
            break;
        } else if !changes[ch].ignore {
            lxch = ch;
            ignored = 0;
        } else {
            ignored += changes[ch].chg2;
        }
        chp = ch;
        ch += 1;
    }
    Some((scr, lxch))
}

/// The three knobs `xdl_emit_diff` reads out of `xdemitconf_t` to decide hunk
/// geometry, split out so callers that keep their options elsewhere — `git diff`'s
/// own patch path, for one — can drive the same emitter.
pub(crate) struct EmitGeometry<'a> {
    /// `--unified=<n>`.
    pub(crate) ctx: usize,
    /// `--inter-hunk-context=<n>`.
    pub(crate) inter_hunk_ctx: usize,
    /// `-W` / `--function-context`, i.e. `XDL_EMIT_FUNCCONTEXT`.
    pub(crate) func_context: bool,
    /// `xecfg->find_func`: the path's userdiff driver funcname pattern, when it has
    /// one. `None` leaves git's built-in [`super::diff::def_ff`] in charge.
    pub(crate) funcname: Option<&'a crate::userdiff::FuncName>,
}

/// Where [`emit_hunks`] delivers what `xdl_emit_diff()` hands its `xdemitcb_t`: one
/// call per hunk header, then one per record. The unified-text writer behind
/// [`emit_unified`] is one implementation; `range-diff`'s dual-colour diff-of-diffs
/// renderer is another, which is what lets both share one hunk geometry.
pub(crate) trait EmitSink {
    /// `xdl_emit_hunk_hdr()`: the 0-based start and the length of each side's
    /// range, and the enclosing-function name `XDL_EMIT_FUNCNAMES` found (empty for
    /// none).
    fn hunk(&mut self, s1: usize, len1: usize, s2: usize, len2: usize, func: &[u8]);
    /// `xdl_emit_record()`: one record behind its `' '`, `'-'` or `'+'` marker,
    /// with its line terminator when it has one.
    fn record(&mut self, marker: u8, content: &[u8]);
}

/// The unified-diff text writer: `@@ -a,b +c,d @@ <func>` headers, and records
/// followed by `\ No newline at end of file` when they lack a terminator.
struct TextSink {
    buf: Vec<u8>,
}

/// `xdl_emit_hunk_hdr()`: `@@ -a,b +c,d @@`, then one space and the function name
/// when there is one.
pub(crate) fn write_hunk_header(buf: &mut Vec<u8>, s1: usize, len1: usize, s2: usize, len2: usize, func: &[u8]) {
    buf.extend_from_slice(b"@@ -");
    buf.extend_from_slice(fmt_range(s1 as u32 + 1, len1 as u32).as_bytes());
    buf.extend_from_slice(b" +");
    buf.extend_from_slice(fmt_range(s2 as u32 + 1, len2 as u32).as_bytes());
    buf.extend_from_slice(b" @@");
    if !func.is_empty() {
        buf.push(b' ');
        buf.extend_from_slice(func);
    }
    buf.push(b'\n');
}

impl EmitSink for TextSink {
    fn hunk(&mut self, s1: usize, len1: usize, s2: usize, len2: usize, func: &[u8]) {
        write_hunk_header(&mut self.buf, s1, len1, s2, len2, func);
    }

    fn record(&mut self, marker: u8, content: &[u8]) {
        self.buf.push(marker);
        self.buf.extend_from_slice(content);
        if content.last() != Some(&b'\n') {
            self.buf.push(b'\n');
            self.buf.extend_from_slice(b"\\ No newline at end of file\n");
        }
    }
}

/// `xdl_emit_diff`: turn the change script into unified-diff text and count the emitted
/// `+`/`-` records, which is what `diffstat_consume` counts too.
pub(crate) fn emit_unified(
    before: &[&[u8]],
    after: &[&[u8]],
    changes: &[Change],
    geom: &EmitGeometry<'_>,
) -> (u32, u32, Vec<u8>) {
    let mut sink = TextSink { buf: Vec::new() };
    let (add, del) = emit_hunks(before, after, changes, geom, &mut sink);
    (add, del, sink.buf)
}

/// `xdl_emit_diff`: walk the change script into hunks, handing each header and record
/// to `sink`, and count the emitted `+`/`-` records.
///
/// Reproduces xdiff's hunk geometry: `--unified=<n>` context, `--inter-hunk-context=<n>`
/// merging (via [`get_hunk`]), `XDL_EMIT_FUNCNAMES` hunk-header function names and, under
/// `-W`, `XDL_EMIT_FUNCCONTEXT`'s expansion of both hunk ends to enclosing-function
/// boundaries.
pub(crate) fn emit_hunks(
    before: &[&[u8]],
    after: &[&[u8]],
    changes: &[Change],
    geom: &EmitGeometry<'_>,
    sink: &mut impl EmitSink,
) -> (u32, u32) {
    let (nrec1, nrec2) = (before.len(), after.len());
    let ctxlen = geom.ctx;
    let (mut add, mut del) = (0u32, 0u32);
    let mut funclineprev: isize = -1;
    let mut func_name: Vec<u8> = Vec::new();
    let mut cursor = 0usize;

    while cursor < changes.len() {
        // `xchp` is the queue position *before* `xdl_get_hunk` skips ignorable changes;
        // the `-W` pre-context walk may have to reach back to it.
        let mut xchp = cursor;
        let Some((mut first, mut last)) = get_hunk(changes, cursor, ctxlen, geom.inter_hunk_ctx)
        else {
            break;
        };

        // `pre_context_calculation`, re-entered when growing the context upwards pulled an
        // ignored change back into view.
        let (s1, s2) = loop {
            let mut s1 = changes[first].i1.saturating_sub(ctxlen);
            let mut s2 = changes[first].i2.saturating_sub(ctxlen);
            if !geom.func_context {
                break (s1, s2);
            }
            // `XDL_EMIT_FUNCCONTEXT`: grow the pre-context back to the enclosing function.
            let mut i1 = changes[first].i1 as isize;
            if i1 >= nrec1 as isize {
                // An appended chunk needs no extra context if it added a whole function.
                let mut i2 = changes[first].i2;
                while i2 < nrec2 && find_func(geom.funcname, after[i2]).is_none() {
                    i2 += 1;
                }
                if i2 < nrec2 {
                    break (s1, s2); // goto post_context_calculation
                }
                i1 = nrec1 as isize - 1;
            }
            let mut fs1 = get_func_line(geom.funcname, before, i1, -1);
            while fs1 > 0
                && !super::diff::is_empty_rec(before[(fs1 - 1) as usize])
                && find_func(geom.funcname, before[(fs1 - 1) as usize]).is_none()
            {
                fs1 -= 1;
            }
            let fs1 = fs1.max(0) as usize;
            if fs1 < s1 {
                s2 = s2.saturating_sub(s1 - fs1);
                s1 = fs1;
                while xchp != first
                    && changes[xchp].i1 + changes[xchp].chg1 <= s1
                    && changes[xchp].i2 + changes[xchp].chg2 <= s2
                {
                    xchp += 1;
                }
                if xchp != first {
                    first = xchp;
                    continue;
                }
            }
            break (s1, s2);
        };

        // `post_context_calculation`, re-entered whenever `-W` swallows the next change.
        let (e1, e2) = loop {
            let end1 = changes[last].i1 + changes[last].chg1;
            let end2 = changes[last].i2 + changes[last].chg2;
            let lctx = ctxlen.min(nrec1 - end1).min(nrec2 - end2);
            let (mut e1, mut e2) = (end1 + lctx, end2 + lctx);

            if geom.func_context {
                let mut fe1 = get_func_line(geom.funcname, before, end1 as isize, nrec1 as isize);
                while fe1 > 0 && super::diff::is_empty_rec(before[(fe1 - 1) as usize]) {
                    fe1 -= 1;
                }
                let fe1 = if fe1 < 0 { nrec1 } else { fe1 as usize };
                if fe1 > e1 {
                    e2 = (e2 + (fe1 - e1)).min(nrec2);
                    e1 = fe1;
                }
                // Overlap with the next change? Then fold it into this hunk.
                if last + 1 < changes.len() {
                    let l = changes[last + 1].i1.min(nrec1.saturating_sub(1));
                    if l <= e1 + ctxlen || get_func_line(geom.funcname, before, l as isize, e1 as isize) < 0 {
                        last += 1;
                        continue;
                    }
                }
            }
            break (e1, e2);
        };

        // `func_line` lives across hunks in `xdl_emit_diff`: a failed search leaves the
        // previously found name in place, because the search only spans back to the last
        // hunk's origin and finding nothing means the enclosing function is unchanged.
        let fl = get_func_line(geom.funcname, before, s1 as isize - 1, funclineprev);
        funclineprev = s1 as isize - 1;
        if fl >= 0 {
            func_name = find_func(geom.funcname, before[fl as usize])
                .unwrap_or_default()
                .to_vec();
        }
        // Hunk header, with `XDL_EMIT_FUNCNAMES`' enclosing-function name.
        sink.hunk(s1, e1 - s1, s2, e2 - s2, &func_name);

        // Pre-context comes from the post-image, like `xdl_emit_diff`.
        let mut c2 = s2;
        while c2 < changes[first].i2 {
            sink.record(b' ', after[c2]);
            c2 += 1;
        }
        let mut c1 = changes[first].i1;
        for ch in &changes[first..=last] {
            while c1 < ch.i1 && c2 < ch.i2 {
                sink.record(b' ', after[c2]);
                c1 += 1;
                c2 += 1;
            }
            for l in ch.i1..ch.i1 + ch.chg1 {
                sink.record(b'-', before[l]);
                del += 1;
            }
            for l in ch.i2..ch.i2 + ch.chg2 {
                sink.record(b'+', after[l]);
                add += 1;
            }
            c1 = ch.i1 + ch.chg1;
            c2 = ch.i2 + ch.chg2;
        }
        while c2 < e2 {
            sink.record(b' ', after[c2]);
            c2 += 1;
        }

        cursor = last + 1;
    }
    (add, del)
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

/// `has_changes()` for `-S`, `diff_grep()` for `-G`, and `pickaxe_match()`'s objfind
/// branch for `--find-object`.
fn pickaxe_hit(
    repo: &gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    px: &Pickaxe,
    p: &Pair,
    opts: &Opts,
    tc: TextconvRef<'_, '_>,
) -> std::result::Result<bool, Status> {
    if let PickaxeKind::ObjFind(ids) = &px.kind {
        return Ok((p.old_valid() && ids.contains(&p.old_id))
            || (p.new_valid() && ids.contains(&p.new_id)));
    }
    if !p.old_valid() && !p.new_valid() {
        return Ok(false);
    }
    // `pickaxe_match()` asks each unconverted side of a `-G` pair (diffcore-pickaxe.c:164-168).
    let flush = match &px.kind {
        PickaxeKind::Grep(_) => Flush::Patch { rewrite: false, text: opts.text, loads: false, irreversible_delete: false },
        _ => Flush::External,
    };
    let an = analyze(repo, cache, p, opts, tc, flush)?;
    Ok(match &px.kind {
        PickaxeKind::Occurrences(needle) => {
            if let Needle::Literal(n) = needle {
                if n.is_empty() {
                    return Ok(false);
                }
            }
            let old = if p.old_valid() {
                needle.count(&an.old_data)
            } else {
                0
            };
            let new = if p.new_valid() {
                needle.count(&an.new_data)
            } else {
                0
            };
            match (p.old_valid(), p.new_valid()) {
                (false, true) => new != 0,
                (true, false) => old != 0,
                _ => old != new,
            }
        }
        PickaxeKind::Grep(needle) => {
            if !p.old_valid() {
                return Ok(needle.is_match(&an.new_data));
            }
            if !p.new_valid() {
                return Ok(needle.is_match(&an.old_data));
            }
            byte_lines(&an.hunks).iter().any(|l| {
                matches!(l.first().copied(), Some(b'+') | Some(b'-')) && needle.is_match(&l[1..])
            })
        }
        PickaxeKind::ObjFind(_) => unreachable!("objfind handled above"),
    })
}

// ---------------------------------------------------------------------------
// diffstat (--numstat / --stat / --shortstat)
// ---------------------------------------------------------------------------

/// One `struct diffstat_file`.
struct StatFile {
    /// `M`, `A`, `D`, `T`, `R`, `C`.
    status: u8,
    old_path: BString,
    new_path: BString,
    /// The name as printed by `--stat`, `pprint_rename`d and possibly `--compact-summary`
    /// annotated.
    print_name: Vec<u8>,
    added: u32,
    deleted: u32,
    binary: bool,
}

/// `compute_diffstat()`, including `builtin_diffstat()`'s rule that a plain `M` entry
/// with no added, no deleted and an unchanged mode is dropped outright.
fn compute_diffstat(pairs: &[Pair], analyses: &[Analysis], opts: &Opts) -> Vec<StatFile> {
    let mut out = Vec::new();
    for (p, an) in pairs.iter().zip(analyses) {
        let (added, deleted) = if an.binary {
            // Binary counts are byte sizes, not lines.
            (an.new_data.len() as u32, an.old_data.len() as u32)
        } else {
            (an.add, an.del)
        };
        if p.kind() == b'M' && added == 0 && deleted == 0 && p.old_mode == p.new_mode && !an.binary
        {
            continue;
        }
        out.push(StatFile {
            status: p.kind(),
            old_path: p.old_path.clone(),
            new_path: p.new_path.clone(),
            print_name: stat_print_name(p, opts.compact_summary),
            added,
            deleted,
            binary: an.binary,
        });
    }
    out
}

/// `fill_print_name()` plus `get_compact_summary()`.
///
/// The plain branch is `quote_c_style(file->name, &pname, NULL, 0)`, not the raw
/// path: without it `diff-tree --stat` printed every name unquoted and so
/// ignored `core.quotePath` outright, while `diff --stat` (which quotes) did not.
fn stat_print_name(p: &Pair, with_summary: bool) -> Vec<u8> {
    let mut name = if matches!(p.kind(), b'R' | b'C') {
        pprint_rename(&p.old_path, &p.new_path)
    } else {
        diff_files::quoted_name(&p.new_path)
    };
    if with_summary {
        if let Some(comment) = compact_summary_comment(p) {
            name.extend_from_slice(b" (");
            name.extend_from_slice(comment.as_bytes());
            name.push(b')');
        }
    }
    name
}

/// `get_compact_summary()`: the `(new)`, `(gone)`, `(mode +x)`, … annotation
/// `--compact-summary` appends to a name.
fn compact_summary_comment(p: &Pair) -> Option<&'static str> {
    match p.kind() {
        b'A' => Some(match p.new_mode {
            0o120000 => "new +l",
            0o100755 => "new +x",
            _ => "new",
        }),
        b'D' => Some("gone"),
        _ => {
            if p.old_mode == 0o120000 && p.new_mode != 0o120000 {
                Some("mode -l")
            } else if p.old_mode != 0o120000 && p.new_mode == 0o120000 {
                Some("mode +l")
            } else if p.old_mode == 0o100644 && p.new_mode == 0o100755 {
                Some("mode +x")
            } else if p.old_mode == 0o100755 && p.new_mode == 0o100644 {
                Some("mode -x")
            } else {
                None
            }
        }
    }
}

/// `show_numstat()` (diff.c:2596), whose two name layouts are chosen by
/// `options->line_termination`:
///
/// ```c
/// if (options->line_termination) {
///         fprintf(options->file, "%s", diff_line_prefix(options));
///         if (!file->is_renamed) {
///                 write_name_quoted(file->name, options->file, options->line_termination);
///         } else {
///                 ... pprint_rename ...
///         }
/// } else {
///         if (file->is_renamed) { putc('\0', ...); write_name_quoted(file->from_name, ..., '\0'); }
///         write_name_quoted(file->name, options->file, '\0');
/// }
/// ```
///
/// `git diff-pairs` refuses to run without `-z` and only ever takes the second, but
/// an in-process caller ([`render_raw_stream`] from `diff-tree`) reaches here with
/// whatever the user asked for — and `git diff-tree -M --numstat` prints the
/// `pprint_rename`d `old => new` name on one newline-terminated record.
///
/// `lp` is the `--line-prefix` string, written once per record because a `-z` rename
/// record embeds NULs between its own fields.
fn render_numstat(out: &mut Vec<u8>, files: &[StatFile], lp: &[u8], nul: bool) {
    for f in files {
        out.extend_from_slice(lp);
        if f.binary {
            out.extend_from_slice(b"-\t-\t");
        } else {
            out.extend_from_slice(format!("{}\t{}\t", f.added, f.deleted).as_bytes());
        }
        let renamed = matches!(f.status, b'R' | b'C');
        if nul {
            if renamed {
                out.push(b'\0');
                out.extend_from_slice(&f.old_path);
                out.push(b'\0');
            }
            out.extend_from_slice(&f.new_path);
            out.push(b'\0');
        } else {
            if renamed {
                out.extend_from_slice(&super::diff::pprint_rename(&f.old_path, &f.new_path));
            } else {
                out.extend_from_slice(&diff_files::quoted_name(&f.new_path));
            }
            out.push(b'\n');
        }
    }
}

/// The diffstat rows [`super::diffstat::show_stats`] renders, in git's own
/// `struct diffstat_file` order. `--numstat` keeps the richer local rows because
/// it prints raw paths and the rename's two sides, neither of which survives
/// `fill_print_name()`.
fn stat_rows(files: &[StatFile]) -> Vec<diffstat::StatFile> {
    files
        .iter()
        .map(|f| diffstat::StatFile {
            print_name: f.print_name.clone(),
            added: u64::from(f.added),
            deleted: u64::from(f.deleted),
            binary: f.binary,
            // Unmerged pairs never reach this module: `diff-tree`/`diff-index`
            // feed it committed pairs, which always have both sides resolved.
            is_unmerged: false,
        })
        .collect()
}


// ---------------------------------------------------------------------------
// --summary
// ---------------------------------------------------------------------------

fn summary_is_empty(pairs: &[Pair]) -> bool {
    for p in pairs {
        match p.kind() {
            b'A' | b'D' | b'C' | b'R' => return false,
            _ => {
                // A `-B` rewrite carries a score and prints its own summary line.
                if p.score() != 0 {
                    return false;
                }
                if p.old_mode != 0 && p.new_mode != 0 && p.old_mode != p.new_mode {
                    return false;
                }
            }
        }
    }
    true
}

/// `diff_summary()`.
fn render_summary(out: &mut Vec<u8>, p: &Pair) {
    match p.kind() {
        b'D' => summary_mode_name(out, "delete", p.old_mode, &p.old_path),
        b'A' => summary_mode_name(out, "create", p.new_mode, &p.new_path),
        b'C' => summary_rename_copy(out, "copy", p),
        b'R' => summary_rename_copy(out, "rename", p),
        _ => {
            // `diff_summary()`'s default arm: a `-B` rewrite that stayed a modification
            // announces itself and suppresses the name on the mode-change line.
            let score = p.score();
            if score != 0 {
                out.extend_from_slice(b" rewrite ");
                out.extend_from_slice(&diff_files::quoted_name(&p.new_path));
                out.extend_from_slice(format!(" ({score}%)\n").as_bytes());
            }
            summary_mode_change(out, p, score == 0);
        }
    }
}

/// `show_file_mode_name()`.
fn summary_mode_name(out: &mut Vec<u8>, verb: &str, mode: u32, path: &BString) {
    if mode != 0 {
        out.extend_from_slice(format!(" {verb} mode {:06o} ", mode).as_bytes());
    } else {
        out.extend_from_slice(format!(" {verb} ").as_bytes());
    }
    out.extend_from_slice(&diff_files::quoted_name(path));
    out.push(b'\n');
}

/// `show_rename_copy()`.
fn summary_rename_copy(out: &mut Vec<u8>, verb: &str, p: &Pair) {
    out.push(b' ');
    out.extend_from_slice(verb.as_bytes());
    out.push(b' ');
    out.extend_from_slice(&pprint_rename(&p.old_path, &p.new_path));
    out.extend_from_slice(format!(" ({}%)\n", p.score()).as_bytes());
    summary_mode_change(out, p, false);
}

/// `show_mode_change()`: emit the ` mode change ...` line when the modes differ.
/// `show_name` appends the path (the plain-modification case); rename/copy omit it.
fn summary_mode_change(out: &mut Vec<u8>, p: &Pair, show_name: bool) {
    if p.old_mode != 0 && p.new_mode != 0 && p.old_mode != p.new_mode {
        out.extend_from_slice(
            format!(" mode change {:06o} => {:06o}", p.old_mode, p.new_mode).as_bytes(),
        );
        if show_name {
            out.push(b' ');
            out.extend_from_slice(&diff_files::quoted_name(&p.new_path));
        }
        out.push(b'\n');
    }
}

/// `pprint_rename()`: compress the common leading directory and trailing suffix of a
/// rename/copy into `pfx{old-mid => new-mid}sfx`.
pub(crate) fn pprint_rename(a: &[u8], b: &[u8]) -> Vec<u8> {
    // A path that needs C-quoting skips the factoring entirely — git cannot splice
    // braces into a quoted string, so it prints `"old" => "new"` whole.
    if diff_files::needs_c_quote(a) || diff_files::needs_c_quote(b) {
        let mut out = diff_files::quoted_name_bytes(a);
        out.extend_from_slice(b" => ");
        out.extend_from_slice(&diff_files::quoted_name_bytes(b));
        return out;
    }
    let (la, lb) = (a.len(), b.len());
    let at = |s: &[u8], i: usize| -> u8 {
        if i < s.len() {
            s[i]
        } else {
            0 // virtual NUL terminator, matching git's pointer walk
        }
    };

    // Common prefix, recorded up to and including the last shared slash.
    let mut pfx = 0usize;
    {
        let mut i = 0;
        while i < la && i < lb && a[i] == b[i] {
            if a[i] == b'/' {
                pfx = i + 1;
            }
            i += 1;
        }
    }

    // Common suffix, from the (virtual) terminators backwards, stopping at the prefix.
    let mut sfx = 0usize;
    {
        let pfx_adjust = if pfx > 0 { 1isize } else { 0 };
        let lo = pfx as isize - pfx_adjust;
        let mut oa = la as isize;
        let mut ob = lb as isize;
        while oa >= lo && ob >= lo && at(a, oa as usize) == at(b, ob as usize) {
            if at(a, oa as usize) == b'/' {
                sfx = la - oa as usize;
            }
            oa -= 1;
            ob -= 1;
        }
    }

    let a_mid = (la as isize - pfx as isize - sfx as isize).max(0) as usize;
    let b_mid = (lb as isize - pfx as isize - sfx as isize).max(0) as usize;

    let mut out = Vec::new();
    if pfx + sfx > 0 {
        out.extend_from_slice(&a[..pfx]);
        out.push(b'{');
        out.extend_from_slice(&a[pfx..pfx + a_mid]);
        out.extend_from_slice(b" => ");
        out.extend_from_slice(&b[pfx..pfx + b_mid]);
        out.push(b'}');
        out.extend_from_slice(&a[la - sfx..]);
    } else {
        out.extend_from_slice(a);
        out.extend_from_slice(b" => ");
        out.extend_from_slice(b);
    }
    out
}

// ---------------------------------------------------------------------------
// patch
// ---------------------------------------------------------------------------

/// Render one pair as one or two `diff --git` file sections (a type change splits into
/// a deletion patch followed by a creation patch, exactly as `run_diff()` does).
///
/// The bytes land in `out` uncolored and each section's whitespace state is pushed to
/// `files`; the caller re-emits the whole patch at once, which is what
/// `diff_flush_patch_all_file_pairs()` does and what lets `--color-moved` see a block
/// that moved from one file to another.
#[allow(clippy::too_many_arguments)]
fn render_patch<'r>(
    sink: &mut PatchSink<'_>,
    repo: &'r gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    p: &Pair,
    opts: &Opts,
    base_abbrev: usize,
    ws_rule: u32,
    ws_rules: &mut Option<super::diff::WsRules<'r>>,
    tc: TextconvRef<'_, '_>,
    ext: Option<&ExtCtx<'_, '_>>,
    total: usize,
    found_changes: &mut bool,
) -> std::result::Result<(), Status> {
    // `diff_flush_patch()` drops a pair whose two sides are identical in every
    // respect before `run_diff()` ever sees it.
    if diff_unmodified_pair(p) {
        return Ok(());
    }
    // `run_diff()` splits a file/symlink type change into a deletion followed by a
    // creation, but only `if (!pgm)` — with a `GIT_EXTERNAL_DIFF` in play the pair
    // goes to the driver whole. A driver reached through the path's `diff`
    // attribute does not suppress the split: `run_diff()` tests the environment
    // program, and each half re-resolves the attribute afterwards.
    let split = p.type_changed() && ext.is_none_or(|e| e.env.is_none());
    let steps: Vec<Pair> = if split {
        vec![as_deletion(p), as_creation(p)]
    } else {
        vec![p.clone()]
    };
    for step in &steps {
        if let Some(ctx) = ext {
            let pgm =
                external_for_path(repo, ctx.drivers, step.old_path.as_bstr(), ctx.env.as_ref())
                    .map_err(|m| fatal(&m))?;
            if let Some(pgm) = pgm {
                let naming = IndexNaming {
                    base_abbrev,
                    full_index: opts.full_index,
                    abbrev_explicit: opts.abbrev_explicit,
                };
                let run = run_external_diff(&pgm, repo, ctx, &step.ext(), &naming, total, true)
                    .map_err(|m| fatal(&m))?;
                *found_changes |= run.found_changes;
                sink.splice(&run.stdout);
                if let Some(msg) = run.died {
                    return Err(fatal(&msg));
                }
                continue;
            }
        }
        // `builtin_diff()`'s first two branches: with `--submodule=log` or
        // `--submodule=diff`, a pair whose two sides are each either absent or a
        // gitlink is rendered from the submodule itself instead of as a blob diff,
        // and always counts as a change.
        if opts.submodule_format != SubmoduleFormat::Short
            && (step.old_mode == 0 || is_gitlink_mode(step.old_mode))
            && (step.new_mode == 0 || is_gitlink_mode(step.new_mode))
        {
            let mut lines = Vec::new();
            // A `diff-pairs` batch is read from stdin, so no side of it was ever a
            // worktree: `two->dirty_submodule` is always zero here.
            if opts.submodule_format == SubmoduleFormat::Log {
                show_submodule_diff_summary(
                    &mut lines,
                    repo,
                    &step.old_path,
                    &step.old_id,
                    &step.new_id,
                    0,
                    base_abbrev,
                    sink.colors,
                );
            } else {
                super::diff::submodule_inline_section(
                    &mut lines,
                    repo,
                    &step.old_path,
                    &step.old_id,
                    &step.new_id,
                    0,
                    base_abbrev,
                    sink.colors,
                    &opts.src_prefix,
                    &opts.dst_prefix,
                    repo.object_hash(),
                );
            }
            sink.prefixed(&lines);
            *found_changes = true;
            continue;
        }
        let an = analyze(repo, cache, step, opts, tc, patch_flush(step, opts))?;
        let before = sink.plain.len();
        emit_patch(&mut sink.plain, repo, step, &an, opts, base_abbrev);
        // `builtin_diff()` asks `whitespace_rule(o->repo->index, name_b)` for a pair it
        // takes into its text arm (diff.c:4009-4013), or into `emit_rewrite_diff()` for
        // a `-B` rewrite (diff.c:1910-1914); a deletion under `-D` and a binary pair
        // never get there.
        let text_arm = !(opts.irreversible_delete && !step.new_valid())
            && !(an.binary && !opts.text && an.converted.is_none());
        let (file_ws_rule, word_regex) = match text_arm {
            false => (ws_rule, None),
            true => match super::diff::pair_ws_rule(
                ws_rules.get_or_insert_with(|| super::diff::WsRules::new(repo)),
                step.new_path.as_bstr(),
                step.new_valid() && step.new_mode & IFMT == 0o120000,
            )
            .and_then(|rule| {
                // `init_diff_words_data()` follows it there (diff.c:4053-4054).
                let (one, two) = &step.drivers;
                let want = sink.extra.wants_driver_word_regex();
                super::diff::driver_word_regex(&mut sink.word_res, one.as_deref(), two.as_deref(), want)
                    .map(|re| (rule, re))
            }) {
                Ok(found) => found,
                Err(msg) => {
                    // The `die()` leaves the pairs before this one out, and of this one
                    // only the header `must_show_header` emitted ahead of the lookup
                    // (diff.c:3999-4004). Under `--color-moved` the patch is held in
                    // `o->emitted_symbols` until the last pair (diff.c:7088-7120), so
                    // none of it is.
                    let kind = step.kind();
                    let must_show_header = !step.old_valid()
                        || !step.new_valid()
                        || matches!(kind, b'R' | b'C')
                        || step.old_mode != step.new_mode
                        || (kind == b'M' && step.score() != 0);
                    let kept = super::diff::patch_header_kept(must_show_header, &sink.plain[before..]);
                    sink.plain.truncate(before + kept);
                    if kept != 0 {
                        sink.files.push(diff_color::FilePaint::new(ws_rule));
                    }
                    if sink.colors.enabled()
                        && sink.extra.color_moved.is_some_and(|m| m != diff_color::ColorMoved::No)
                    {
                        sink.plain.clear();
                        sink.files.clear();
                    }
                    return Err(fatal(&msg));
                }
            },
        };
        // A pair that renders nothing at all contributes no `diff --git` header, so
        // it must not consume a slot in the per-file state either.
        if sink.plain.len() != before {
            // Every `builtin_diff()` arm that writes a header also sets
            // `o->found_changes`, so having written anything is the answer.
            *found_changes = true;
            // `builtin_diff()` runs `check_blank_at_eof()` on `mf1`/`mf2` — the buffers
            // it just filled — so under `--textconv` the converted text is what decides
            // whether a trailing blank line is newly added.
            let (bof_old, bof_new) = match &an.converted {
                Some((o, n)) => (o.as_slice(), n.as_slice()),
                None => (an.old_data.as_slice(), an.new_data.as_slice()),
            };
            sink.files.push(diff_color::FilePaint {
                ws_rule: file_ws_rule,
                blank_at_eof: diff_color::check_blank_at_eof(bof_old, bof_new),
                word_regex,
            });
        }
    }
    // `run_diff_cmd()` counts a copy or a rename as a change whatever the bodies did.
    if matches!(p.kind(), b'C' | b'R') {
        *found_changes = true;
    }
    Ok(())
}

/// `diff_flush_patch_quietly()` (diff.c:6566): render the pair with `o->file` nulled
/// and report only whether anything was found. Nothing is written, so an external
/// driver either runs with its stdout on `/dev/null` (when its exit status is
/// trusted) or is skipped outright.
#[allow(clippy::too_many_arguments)]
fn pair_found_changes(
    repo: &gix::Repository,
    cache: &mut gix::diff::blob::Platform,
    p: &Pair,
    opts: &Opts,
    base_abbrev: usize,
    tc: TextconvRef<'_, '_>,
    ext: Option<&ExtCtx<'_, '_>>,
    total: usize,
) -> std::result::Result<bool, Status> {
    if diff_unmodified_pair(p) {
        return Ok(false);
    }
    let split = p.type_changed() && ext.is_none_or(|e| e.env.is_none());
    let steps: Vec<Pair> = if split {
        vec![as_deletion(p), as_creation(p)]
    } else {
        vec![p.clone()]
    };
    let mut found = matches!(p.kind(), b'C' | b'R');
    for step in &steps {
        if let Some(ctx) = ext {
            let pgm =
                external_for_path(repo, ctx.drivers, step.old_path.as_bstr(), ctx.env.as_ref())
                    .map_err(|m| fatal(&m))?;
            if let Some(pgm) = pgm {
                let naming = IndexNaming {
                    base_abbrev,
                    full_index: opts.full_index,
                    abbrev_explicit: opts.abbrev_explicit,
                };
                let run = run_external_diff(&pgm, repo, ctx, &step.ext(), &naming, total, false)
                    .map_err(|m| fatal(&m))?;
                found |= run.found_changes;
                if let Some(msg) = run.died {
                    return Err(fatal(&msg));
                }
                continue;
            }
        }
        if opts.submodule_format != SubmoduleFormat::Short
            && (step.old_mode == 0 || is_gitlink_mode(step.old_mode))
            && (step.new_mode == 0 || is_gitlink_mode(step.new_mode))
        {
            found = true;
            continue;
        }
        let an = analyze(repo, cache, step, opts, tc, patch_flush(step, opts))?;
        let mut scratch = Vec::new();
        emit_patch(&mut scratch, repo, step, &an, opts, base_abbrev);
        found |= !scratch.is_empty();
    }
    Ok(found)
}

/// Emit a single file section for `p` using its precomputed [`Analysis`].
fn emit_patch(
    out: &mut Vec<u8>,
    repo: &gix::Repository,
    p: &Pair,
    an: &Analysis,
    opts: &Opts,
    base_abbrev: usize,
) {
    let kind = p.kind();
    let renamed = matches!(kind, b'R' | b'C');

    // `builtin_diff()` only emits the header once it has something to attach to it. A
    // plain modification whose content compares equal (a whitespace-only change under
    // `-w`) and whose mode is unchanged produces nothing at all.
    let must_show = !p.old_valid()
        || !p.new_valid()
        || renamed
        || p.old_mode != p.new_mode
        || an.binary
        || !an.hunks.is_empty();
    if !must_show {
        return;
    }

    let old_disp = if p.old_valid() || renamed {
        p.old_path.clone()
    } else {
        p.new_path.clone()
    };
    let new_disp = p.new_path.clone();

    out.extend_from_slice(b"diff --git ");
    out.extend_from_slice(&opts.src_prefix);
    out.extend_from_slice(&old_disp);
    out.push(b' ');
    out.extend_from_slice(&opts.dst_prefix);
    out.extend_from_slice(&new_disp);
    out.push(b'\n');

    if !p.old_valid() {
        out.extend_from_slice(format!("new file mode {:06o}\n", p.new_mode).as_bytes());
    } else if !p.new_valid() {
        out.extend_from_slice(format!("deleted file mode {:06o}\n", p.old_mode).as_bytes());
    } else if p.old_mode != p.new_mode {
        out.extend_from_slice(
            format!("old mode {:06o}\nnew mode {:06o}\n", p.old_mode, p.new_mode).as_bytes(),
        );
    }

    if renamed {
        let verb = if kind == b'C' { "copy" } else { "rename" };
        out.extend_from_slice(format!("similarity index {}%\n", p.score()).as_bytes());
        out.extend_from_slice(format!("{verb} from ").as_bytes());
        out.extend_from_slice(&p.old_path);
        out.push(b'\n');
        out.extend_from_slice(format!("{verb} to ").as_bytes());
        out.extend_from_slice(&p.new_path);
        out.push(b'\n');
    } else if kind == b'M' && p.score() != 0 {
        // `fill_metainfo()`'s MODIFIED arm: a `-B` rewrite reports how *dis*similar
        // the two sides are instead of a rename header.
        out.extend_from_slice(format!("dissimilarity index {}%\n", p.score()).as_bytes());
    }

    if p.old_id != p.new_id {
        // `fill_metainfo()` (diff.c:4920-4927): under `--binary` a pair that really is
        // binary gets full object names on its `index` line, because the payload below
        // has to be applied against exactly those objects. A text pair in the same run
        // keeps the caller's abbreviation.
        let full_index = opts.full_index || (opts.binary && an.binary);
        out.extend_from_slice(b"index ");
        out.extend_from_slice(oid_text(repo, &p.old_id, base_abbrev, full_index, opts.abbrev_explicit).as_bytes());
        out.extend_from_slice(b"..");
        out.extend_from_slice(oid_text(repo, &p.new_id, base_abbrev, full_index, opts.abbrev_explicit).as_bytes());
        if p.old_valid() && p.new_valid() && p.old_mode == p.new_mode {
            out.extend_from_slice(format!(" {:06o}", p.new_mode).as_bytes());
        }
        out.push(b'\n');
    }

    let old_label = if p.old_valid() {
        let mut s = opts.src_prefix.to_vec();
        s.extend_from_slice(&old_disp);
        s
    } else {
        b"/dev/null".to_vec()
    };
    let new_label = if p.new_valid() {
        let mut s = opts.dst_prefix.to_vec();
        s.extend_from_slice(&new_disp);
        s
    } else {
        b"/dev/null".to_vec()
    };

    // `-D`: `builtin_diff` stops right after the header whenever the post-image label is
    // `/dev/null`, so a deletion carries no pre-image body — binary or textual.
    if opts.irreversible_delete && !p.new_valid() {
        return;
    }

    // A pair whose patch body came from `--textconv` is never rendered as binary, even
    // when the raw blobs are: `builtin_diff()` only reaches its `Binary files … differ`
    // arm for a side that has no textconv driver.
    if an.binary && !opts.text && an.converted.is_none() {
        if opts.binary {
            // `emit_binary_diff()` (diff.c): the `GIT binary patch` payload replaces the
            // whole `Binary files …` line, and there is no `---`/`+++` pair in front of
            // it. `PatchSink` line-prefixes every byte it takes, which is what
            // `emit_diff_symbol(DIFF_SYMBOL_BINARY_DIFF_BODY)` does per payload line.
            super::binary_patch::emit(
                out,
                &an.old_data,
                &an.new_data,
                super::binary_patch::loose_compression_level(repo),
            );
        } else {
            out.extend_from_slice(b"Binary files ");
            out.extend_from_slice(&old_label);
            out.extend_from_slice(b" and ");
            out.extend_from_slice(&new_label);
            out.extend_from_slice(b" differ\n");
        }
    } else if !an.hunks.is_empty() {
        out.extend_from_slice(b"--- ");
        out.extend_from_slice(&old_label);
        out.push(b'\n');
        out.extend_from_slice(b"+++ ");
        out.extend_from_slice(&new_label);
        out.push(b'\n');
        write_hunks(out, &an.hunks, opts);
    }
}

/// Write the rendered hunk body, remapping each context/removed/added line's leading
/// marker to the configured `--output-indicator-*` character.
///
/// The stored `Analysis::hunks` always carry git's canonical `' '`/`'-'`/`'+'` markers
/// (so `-G` and the diffstat see the real diff); the display characters are substituted
/// only here, at emit time, exactly as `diff.c` applies `output_indicators` in
/// `emit_line_0`. Hunk-header (`@@`) and `\ No newline at end of file` lines start with
/// `'@'`/`'\'` and are left untouched. The common default triple is a straight copy.
fn write_hunks(out: &mut Vec<u8>, hunks: &[u8], opts: &Opts) {
    if opts.ind_context == b' ' && opts.ind_old == b'-' && opts.ind_new == b'+' {
        out.extend_from_slice(hunks);
        return;
    }
    for line in byte_lines(hunks) {
        let marker = match line.first() {
            Some(b' ') => Some(opts.ind_context),
            Some(b'-') => Some(opts.ind_old),
            Some(b'+') => Some(opts.ind_new),
            _ => None,
        };
        match marker {
            Some(m) => {
                out.push(m);
                out.extend_from_slice(&line[1..]);
            }
            None => out.extend_from_slice(line),
        }
    }
}

fn mode_kind(mode: u32) -> EntryKind {
    match mode & IFMT {
        0o120000 => EntryKind::Link,
        0o160000 => EntryKind::Commit,
        _ if mode & 0o111 != 0 => EntryKind::BlobExecutable,
        _ => EntryKind::Blob,
    }
}

/// The object id as it appears on an `index` line.
fn oid_text(
    repo: &gix::Repository,
    id: &ObjectId,
    base: usize,
    full: bool,
    explicit: Option<usize>,
) -> String {
    if full {
        id.to_hex().to_string()
    } else if let Some(n) = explicit {
        if id.is_null() {
            "0".repeat(n)
        } else {
            // `fill_metainfo()` (diff.c:4929) renders the `index` line through
            // `diff_abbrev_oid()` as well, so an explicit `--abbrev=<n>` widens on a
            // colliding prefix exactly as the raw listing does.
            crate::abbrev::unique_abbrev(repo, id, n)
        }
    } else if id.is_null() {
        "0".repeat(base)
    } else {
        match id.attach(repo).shorten() {
            Ok(prefix) => prefix.to_string(),
            Err(_) => id.to_hex_with_len(base).to_string(),
        }
    }
}

/// git's default `index`-line width: `core.abbrev` when set, else derived from the
/// packed object count with a floor of 7.
fn base_abbrev(repo: &gix::Repository) -> usize {
    let hexsz = repo.object_hash().len_in_hex();
    let snapshot = repo.config_snapshot();
    match snapshot.string("core.abbrev") {
        Some(v) => {
            let v = v.to_str_lossy().into_owned();
            match v.as_str() {
                "auto" => auto_abbrev(repo),
                "no" | "false" | "off" => hexsz,
                _ => v
                    .parse::<usize>()
                    .map(|n| n.clamp(4, hexsz))
                    .unwrap_or_else(|_| auto_abbrev(repo)),
            }
        }
        None => auto_abbrev(repo),
    }
}

/// `calculate_auto_hex_len` from `gix::Id::shorten`.
fn auto_abbrev(repo: &gix::Repository) -> usize {
    let count = repo.objects.packed_object_count().unwrap_or(0);
    (64 - count.leading_zeros()).div_ceil(2).max(7) as usize
}

/// One side of a hunk header (`@@ -<here> +<here> @@`): the length is omitted when it is
/// 1, and a zero length reports the preceding line number, exactly like `git diff`.
fn fmt_range(start: u32, len: u32) -> String {
    match len {
        1 => format!("{start}"),
        0 => format!("{},0", start.saturating_sub(1)),
        _ => format!("{start},{len}"),
    }
}


/// git's `diff_options.anchors` — the repeatable `--anchored=<text>` list.
///
/// One `diff_options` per command in git, and this port's blob-diff entry point
/// ([`compute_compacted`]) is reached from a dozen call sites that thread no diff
/// options of their own, so the list lives here for the process the way
/// [`crate::quote`] holds `quote_path_fully`. It is written once, while the command
/// line is being parsed, and only read afterwards.
static ANCHORS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Publish the `--anchored=<text>` list for the rest of this command. The first call
/// wins, matching git's single option parse.
pub(crate) fn set_anchor_texts(anchors: Vec<String>) {
    let _ = ANCHORS.set(anchors);
}

/// The published anchors, empty when `--anchored` was not given.
fn anchor_texts() -> &'static [String] {
    ANCHORS.get().map_or(&[], Vec::as_slice)
}
