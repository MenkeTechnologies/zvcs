//! `git apply` — read a unified diff and apply it to the working tree.
//!
//! Unlike most modules here, `apply` has no gitoxide substrate to lean on: the
//! vendored crates ship a diff *producer* (`gix-diff`, `gix-imara-diff`) but no
//! patch *parser* or *applier*. The unified-diff parse and the hunk placement
//! search below are therefore a direct port of git's `apply.c` — specifically
//! `parse_fragment`, `find_pos` (the alternating backwards/forwards scan) and
//! `match_fragment`'s `match_beginning` / `match_end` constraints — so hunk
//! placement, offset tolerance and failure points land where stock git puts
//! them.
//!
//! Supported (output, exit code and resulting worktree match stock git):
//!   * `git apply <patch>...` / stdin (no operand, or `-`)
//!   * `-p<n>`, `-R`/`--reverse`, `--check`, `--numstat`, `--stat`, `--summary`,
//!     `-z`, `--apply`, `--allow-empty`, `--unidiff-zero`, `--no-add`,
//!     `--index`/`--cached` (stage the result into the index; `--cached` skips the
//!     worktree write — see below),
//!     `--exclude=<glob>`/`--include=<glob>` (path filtering via wildmatch),
//!     `-v`/`--verbose` (the `Checking patch`/`Applied patch`/`Hunk #<n> succeeded`
//!     progress on stderr), `--reject` (partial apply, `*.rej` files, exit 1),
//!     `-N`/`--intent-to-add` (see below), `-C<n>` (see below),
//!     `--unsafe-paths` (see below), `--inaccurate-eof` (see below),
//!     `--build-fake-ancestor=<file>` (see below),
//!     `--allow-overlap` (`state->allow_overlap`: the lines a fragment writes are no
//!     longer marked `LINE_PATCHED`, so a later fragment of the same patch may match
//!     against text the patch itself produced — apply.c:2650, :2969),
//!     `--binary`/`--allow-binary-replacement` (accepted, no-op as in modern
//!     git), `-v`/`-q` (git's `OPT__VERBOSITY` counter, so `-v -q` is silent and
//!     `-q -v` is verbose), `--whitespace=<action>`, `--recount`,
//!     `--directory=<root>` (normalised as `strbuf_normalize_path()` does, so a root
//!     that climbs above the worktree is a usage error before any patch is opened),
//!     `--`, and the `--no-` form of each of git's negatable options
//!   * `-3`/`--3way` and its `--ours`/`--theirs`/`--union` variants — see below
//!   * usage errors: unknown option/switch (git's own usage block on stderr,
//!     exit 129), a missing or non-integer option value, an unrecognised
//!     `--whitespace` action, `--ours`/`--theirs`/`--union` without `--3way`,
//!     `--reject` with `--3way`, and `--3way` outside a repository
//!     (`fatal:`/`error:`, exit 128)
//!   * patch kinds: modification, creation, deletion, rename, copy, mode change,
//!     and symlink blobs; git-style (`diff --git`) and traditional `---`/`+++` diffs
//!
//! Faithful to git on the write side: every patch is checked before any file is
//! touched (atomicity), `write_out_results()`'s two passes are kept — every removal
//! happens before any creation, so a swap-rename cannot clobber its own pre-image —
//! targets are removed and re-created rather than rewritten in place (so the
//! resulting mode is the patch's mode under the process umask, not the old file's),
//! leading directories are created for new paths, and directories emptied by a
//! deletion or rename are pruned.
//!
//! The report modes (`--stat`, `--numstat`, `--summary`) print *after* all of that,
//! where apply.c prints them (apply.c:4993): every earlier failure reaches them
//! through a `goto end` that skips them, so a patch that does not apply produces no
//! report at all. They also turn applying off unless `--apply` (git's `force_apply`)
//! says otherwise — including over `--reject`, which sets `state->apply` four lines
//! earlier and so loses to them. `--no-apply` is `OPT_BOOL` on that same
//! `force_apply`, which starts at zero, so on its own it changes nothing.
//!
//! Argument parsing covers git's whole `apply` option table, because git's own
//! ordering makes that observable: it finishes parsing, runs its usage-level
//! validations, *then* opens the patch files, *then* parses them.
//!
//! `--index`/`--cached` update the index (`git apply`'s `update_index` path,
//! served natively through the vendored `gix-index` writer, so tools on PATH — and
//! `git am`, which re-execs `apply --index` — see the same staged state). Both read
//! each file's pre-image from the index blob, exactly as git does when
//! `check_index` is set (`load_patch_target`). After the shared apply engine
//! computes a file's new content, the new blob is written to the odb and the index
//! entry for that path is added (creation), removed (deletion), or replaced with
//! the new oid/mode (modification, rename — remove old path, add new path; a copy
//! leaves the source alone). The
//! whole index is written once, under the repo lock. `--index` additionally writes
//! the worktree (the engine's usual write) and, matching git's `verify_index_match`
//! gate, refuses (`does not match index`) when the worktree file's content differs
//! from the index blob. A file that is *missing* is checked out of the index instead
//! (`checkout_target`, apply.c:3485) — during the check pass, so `--check --index`
//! recreates it too — and the patch then applies to it. `--cached`
//! skips every worktree read, check, and write. `--reject` composes with both, as it
//! does in git: the pre-image still comes from the index, a cleanly applied patch is
//! still staged, and a run that rejected *anything* rolls the whole index update
//! back — `apply_patch()` returns -1 and `apply_all_patches()` never reaches
//! `write_locked_index()` (apply.c:5129, :5173) — while everything already written to
//! the worktree stays. One floor is left under these: the executable bit of a plain
//! modification whose diff carries no `index` mode line and whose pre-image is not in
//! the index.
//!
//! `-N`/`--intent-to-add` is git's `state->ita_only`. The worktree is written as
//! usual, but the index is touched *only* for the paths the patch creates, and only
//! with a placeholder: the empty blob, a zeroed stat, and `CE_INTENT_TO_ADD`
//! (`add_index_file`, apply.c:4443-4460, and `set_object_name_for_intent_to_add_entry`,
//! read-cache.c:704), so the addition still reads as unstaged. A deletion deliberately
//! leaves its entry standing (apply.c:4431), a modification stages nothing, and
//! `check_apply_state()` cancels the flag outright — silently, no error — when
//! `--index`/`--cached` is also given or when there is no repository (apply.c:178).
//! It works alongside `--reject`, where a file whose hunks were only partly rejected
//! is still created — but nothing is *staged* by a run that rejected anything, since
//! that run never reaches `write_locked_index()` at all.
//!
//! `-3`/`--3way` is `try_threeway()`: the patch is replayed onto the blob its
//! `index <old>..` line names, that post-image is merged into the current
//! contents with the named blob as the common ancestor, and only a pre-image the
//! object store cannot supply — or a patch that will not apply even to it — falls
//! back to placing hunks (`Falling back to direct application...`). It implies
//! `check_index` exactly as `check_apply_state()` does, so the result is staged;
//! a merge that does not resolve writes `ll_merge`'s conflict markers, stages the
//! base/ours/theirs trio, prints `U <path>`, and exits 1.
//! `--ours`/`--theirs`/`--union` are `state->merge_variant`. A creation that
//! collides with an existing file takes git's `direct_to_threeway` route, merged from the
//! empty blob or tree, and the conflicts are recorded by rerere unless `--cached`.
//!
//! Path validation is [`check_unsafe_path`] (apply.c:4036), decided per patch during
//! the check and reported as `error: invalid path '<name>'` with exit 128 for the
//! whole run. It asks [`verify_path`] (read-cache.c:839), so it refuses more than an
//! escape from the worktree: an empty name, a leading or doubled or trailing `/`, and
//! any `.`, `..` or `.git` component — `.git/hooks/pre-commit` never leaves the
//! working tree and is refused all the same. `--unsafe-paths` waives the gate, and
//! `check_apply_state()` then cancels the flag again under `--index`/`--cached`
//! (and so under `--3way`), silently, at apply.c:180. Two things survive the waiver
//! because git puts them elsewhere: `check_preimage()` runs first, so a missing
//! out-of-tree file is reported as missing rather than as an invalid path, and
//! `add_index_entry()` re-checks every name on the way into the index
//! (read-cache.c:1287), which is where `-N --unsafe-paths` on an out-of-tree creation
//! ends — with the file written and the index update rolled back, as in git.
//!
//! Not reproduced inside `verify_path`: the `protect_hfs`/`protect_ntfs` arms, which
//! also refuse the Unicode- and 8.3-obfuscated spellings of `.git`
//! (`is_hfs_dotgit()`, `is_ntfs_dotgit()`). The Windows-only `has_dos_drive_prefix()`
//! and `is_valid_path()` gates are compiled out on POSIX anyway
//! (git-compat-util.h:224-229, :265).
//!
//! `--build-fake-ancestor=<file>` is `build_fake_ancestor()`: an index written to that
//! path holding, for every patch that is not a creation, the blob its `index <old>..`
//! line points at (resolved from however abbreviated a prefix git wrote), or — for a
//! patch that adds and deletes no line — the path's current index entry. A patch that
//! offers neither ends the run with `sha1 information is lacking or useless (<name>).`
//! Naming a fake ancestor turns applying off like the report modes do. The entries
//! carry a zeroed stat rather than the one `refresh_cache_entry()` fills in; nothing
//! that reads a fake ancestor consults it.
//!
//! `--inaccurate-eof` is the block at apply.c:3099-3106: when a hunk's pre- and
//! post-image both end in a newline, both lose it. The pre-image's last line then
//! matches a file that has no final newline — as a prefix, which is what git's
//! flat-buffer `memcmp` over the shortened length amounts to — and the post-image is
//! written without one, so the flag is observable even on a patch that would otherwise
//! apply cleanly.
//!
//! Not implemented — these `bail!` rather than produce plausible-looking wrong
//! results: copy patches and non-UTF-8 paths.
//!
//! One known divergence that is not about options. Several patch files on one command
//! line are read into a single buffer here, while `apply_all_patches()` (apply.c:5102)
//! runs `apply_patch()` once per file, so git's unit of atomicity is the *file*.
//! Measured consequences, all of them in the multiple-operand case only:
//!
//! * `git apply good.patch bad.patch` writes `good.patch`'s result in git and then
//!   fails; nothing is written here. Same for a second operand that cannot even be
//!   opened.
//! * `--stat`/`--numstat`/`--summary` print one report per patch file in git — so two
//!   operands produce two `N files changed` footers — and one combined report here.
//! * `--reject` interleaves `Checking patch …` / `Applied patch … cleanly.` per file
//!   in git, because each file runs its own check-then-write pass; here every check
//!   runs before every write.
//!
//! The index is *not* part of this: `apply_all_patches()` writes it once after the
//! last file (apply.c:5173), which is what this does too.
//!
//! Running below the worktree root behaves as git does. `setup_git_directory()`
//! leaves the command at the top of the worktree and hands it the invocation
//! directory as `prefix`, so [`worktree_prefix`] does both, and the prefix then
//! reaches the same three places apply.c uses it: the patch-file operands are
//! resolved through it, a traditional (non-`diff --git`) patch's names gain it
//! ([`prefix_patch`]), and [`use_patch`] drops every path that does not live
//! strictly below it — silently, exit 0, as git does.
//!
//! Binary patches are applied: the `GIT binary patch` payload is base85-decoded and
//! inflated, then either used whole (`literal`) or applied as a git delta to the
//! pre-image (`delta`, `patch_delta()`'s copy/insert opcodes). Both ends are verified
//! against the ids the `index` line names, so a payload meets the pre-image it was made
//! against or the patch is refused — which also means a patch without a full index line
//! is refused, as git refuses it. `apply_binary()`'s two shortcuts are here as well: a
//! null post-image id is a deletion and produces no content at all, and a post-image the
//! object store already holds is read straight out of it rather than rebuilt. `-R`
//! swaps the pair of ids and consumes the second (reverse) payload. `--reject` makes no
//! difference to any of it — a binary patch has no fragments to reject one at a time, so
//! it either lands whole or is rejected whole, with no `*.rej` file written for it.
//!
//! `--ignore-whitespace`/`--ignore-space-change` (both are the same flag in git,
//! `ws_ignore_action = ignore_ws_change`) relax the search: a hunk that does not
//! land byte for byte is retried with `fuzzy_matchlines()`, which compares the
//! lines with every whitespace run collapsed — a run may differ in width but may
//! not disappear, so `a b` still does not match `ab`, and line endings are ignored
//! on both sides. A hunk that only lands that way then goes through
//! `update_pre_post_images()`: every context line of the result is re-taken from
//! the file rather than the patch, so the file's own indentation survives and only
//! added lines come out of the patch.
//!
//! `-C<n>` reduces context the way `apply_one_fragment()` does, and — since `--reject`
//! is a mode of that same loop rather than a path of its own — it reduces context
//! there too. `state->p_context` is `UINT_MAX` by default, so nothing is reduced
//! unless the flag asks: a hunk that does not land as written first drops its
//! begin/end anchoring, then sheds one context line from whichever end has more of
//! them (both ends when they are equal) and is retried, down to the `<n>` floor. Each
//! leading line dropped also moves git's `pos` a line *back*, which is why the
//! `Hunk #<n> succeeded at <l> (offset <k> lines).` it prints can overstate the
//! distance, and why a `pos` that has gone negative restarts the search at the end of
//! the file (apply.c:2847-2853). `Context reduced to (<a>/<b>) to apply fragment at
//! <l>` follows it, and is printed without `-v`.
//!
//! `--whitespace=fix` is `ws_fix_copy()` (ws.c:288-) under the path's rule: added lines are
//! corrected, context is matched with both sides corrected, and blank lines added at the end
//! of the file are dropped.
//!
//! Whitespace errors are checked before anything is written, as `check_whitespace()`
//! does: every added line goes through `ws_check()` under the path's rule, and the
//! first five offenders are reported as `<patch>:<line>: <error>.` followed by the
//! line. `warn` (the default) then applies anyway, `nowarn` says nothing at all —
//! `parse_fragment()` skips the check under it, so even the trailing summary is gone
//! (apply.c:1867-1869) — and `error`/`error-all` refuse the whole patch with
//! `error: <n> lines add whitespace errors.` and exit 128. The rule is
//! `core.whitespace` refined by the path's `whitespace` attribute (`whitespace_rule()`).
//!
//! Three details of that carry the observable weight:
//!
//! * **`patch->ws_rule` is per patch and evolves as the fragment is read.**
//!   `check_old_for_crlf()` (apply.c:1716) ORs in `WS_CR_AT_EOL` the moment a context
//!   or removed line ends `\r\n`, so a CRLF patch's added lines stop being
//!   trailing-whitespace errors — but only the ones *after* that line. Under `-R` the
//!   roles invert (apply.c:1855-1869), which [`Patch::reverse`] expresses by flipping
//!   the body markers.
//! * **`set_default_whitespace_mode()` (apply.c:193-197)** turns an unchosen action
//!   into `nowarn` whenever `state->apply` is off, so `--check`, `--stat`,
//!   `--numstat`, `--summary` and `--build-fake-ancestor` say nothing about
//!   whitespace at all unless `--whitespace=`/`apply.whitespace` asks them to.
//! * **The counts print last.** `squelched <n> whitespace errors` and the
//!   `<n> lines add whitespace errors.` line live in `apply_all_patches()`'s tail
//!   (apply.c:5141-5171), past both `write_out_results()` and the `end:` label — so
//!   under `--reject` they follow `Applied patch <name> cleanly.`, and a run whose
//!   patch did not apply prints neither.
//!
//! A fragment that `parse_fragment()` rejects — a header the `@@ -a,b +c,d @@`
//! grammar does not accept, a body that runs out before the header's counts are
//! satisfied, or a body of nothing but context (`!deleted && !added`, which
//! `--recount` exempts) — reproduces git's `error: corrupt patch at <file>:<line>`
//! and exit 128, with the line counted within the input file it came from.
//! One shape is still reported under that message rather than git's own:
//! `parse_single_patch()` only enters the fragment loop on a literal `@@ -`, so a
//! header line like `@@ bogus @@` leaves the patch with no fragments at all and
//! git falls through to `patch with only garbage at <file>:<line>` (the check
//! guarded by `state->apply || state->check` and `metadata_changes()`). The exit
//! code is the same 128; the wording is not.
//!
//! Config: `apply.whitespace` is read as the default `--whitespace` action, the
//! same as git — the command line overrides it. A `warn`/`nowarn` default is the
//! same no-op; a `fix` default is honoured for git's default rule set and refused
//! beyond it, exactly as the flag is; an invalid value there is fatal (128) at startup,
//! before the patch is opened and ahead of any `--whitespace` on the command line,
//! matching git's config parse order. `apply.ignoreWhitespace` is read straight after
//! it, as git does: `change` turns the relaxed match on, `no`/`false`/`never`/`none`
//! off, and any other value is the same startup fatal (`unrecognized whitespace
//! ignore option '<v>'`, 128).
//!
//! Two spellings are accepted here as no-ops where git kills itself: `--no-whitespace`
//! and `--no-directory`. Both are `OPT_CALLBACK` entries (apply.c:5253, :5277) whose
//! table entry is missing `PARSE_OPT_NONEG` while the callback opens with
//! `BUG_ON_OPT_NEG(unset)` (apply.c:5067, :5080) — so parse-options accepts the
//! negation, hands it to the callback, and git aborts on `BUG:` with SIGABRT and exit
//! 134. Measured; these are the *only* two of apply's thirty-odd `--no-` spellings
//! that do it. Reproducing a self-detected programmer error as a crash is not parity
//! in any useful sense, so the flags are ignored instead.
//!
//! `-q`/`--quiet` silences every `error:` diagnostic, matching git, where they
//! all go through `error()`; exit codes are unaffected, and `fatal:` messages and
//! usage errors are not silenced.

use anyhow::Result;
use gix::bstr::{BString, ByteSlice};
use gix::hash::ObjectId;
use gix::index::entry::{Flags, Mode as IndexMode, Stat};
use gix::merge::blob::builtin_driver::text::{
    Conflict as MergeConflict, Labels as MergeLabels, Level as MergeLevel, Merge as MergeText,
    Rendering as MergeRendering,
};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::process::ExitCode;

use super::{Arg, LongOpt};

/// `apply_parse_options()`'s `struct option builtin_apply_options[]` (apply.c:5202),
/// in table order, as [`super::resolve_long`] reads it.
///
/// `no-add` is an entry spelled with its own `no-`, which parse-options reads as the
/// *unset* sense of `add` — so `--add` and `--no-add` are the two senses of one
/// entry, not two options. `--exclude`/`--include` and the three
/// `--ours`/`--theirs`/`--union` conflict modes carry `PARSE_OPT_NONEG`.
const LONG_OPTS: &[LongOpt] = &[
    LongOpt { name: "exclude",                     neg: false, arg: Arg::Required },
    LongOpt { name: "include",                     neg: false, arg: Arg::Required },
    LongOpt { name: "no-add",                      neg: true,  arg: Arg::None },
    LongOpt { name: "stat",                        neg: true,  arg: Arg::None },
    LongOpt { name: "allow-binary-replacement",    neg: true,  arg: Arg::None },
    LongOpt { name: "binary",                      neg: true,  arg: Arg::None },
    LongOpt { name: "numstat",                     neg: true,  arg: Arg::None },
    LongOpt { name: "summary",                     neg: true,  arg: Arg::None },
    LongOpt { name: "check",                       neg: true,  arg: Arg::None },
    LongOpt { name: "index",                       neg: true,  arg: Arg::None },
    LongOpt { name: "intent-to-add",               neg: true,  arg: Arg::None },
    LongOpt { name: "cached",                      neg: true,  arg: Arg::None },
    LongOpt { name: "unsafe-paths",                neg: true,  arg: Arg::None },
    LongOpt { name: "apply",                       neg: true,  arg: Arg::None },
    LongOpt { name: "3way",                        neg: true,  arg: Arg::None },
    LongOpt { name: "ours",                        neg: false, arg: Arg::None },
    LongOpt { name: "theirs",                      neg: false, arg: Arg::None },
    LongOpt { name: "union",                       neg: false, arg: Arg::None },
    LongOpt { name: "build-fake-ancestor",         neg: true,  arg: Arg::Required },
    LongOpt { name: "whitespace",                  neg: true,  arg: Arg::Required },
    LongOpt { name: "ignore-space-change",         neg: true,  arg: Arg::None },
    LongOpt { name: "ignore-whitespace",           neg: true,  arg: Arg::None },
    LongOpt { name: "reverse",                     neg: true,  arg: Arg::None },
    LongOpt { name: "unidiff-zero",                neg: true,  arg: Arg::None },
    LongOpt { name: "reject",                      neg: true,  arg: Arg::None },
    LongOpt { name: "allow-overlap",               neg: true,  arg: Arg::None },
    LongOpt { name: "verbose",                     neg: true,  arg: Arg::None },
    LongOpt { name: "quiet",                       neg: true,  arg: Arg::None },
    LongOpt { name: "inaccurate-eof",              neg: true,  arg: Arg::None },
    LongOpt { name: "recount",                     neg: true,  arg: Arg::None },
    LongOpt { name: "directory",                   neg: true,  arg: Arg::Required },
    LongOpt { name: "allow-empty",                 neg: true,  arg: Arg::None },
];
/// git's `apply` usage block, printed after `unknown option`/`unknown switch` on
/// stderr with exit 129 (`parse-options`' `PARSE_OPT_ERROR`).
pub(super) const USAGE: &str = r"usage: git apply [<options>] [<patch>...]

    --exclude <path>      don't apply changes matching the given path
    --include <path>      apply changes matching the given path
    -p <num>              remove <num> leading slashes from traditional diff paths
    --no-add              ignore additions made by the patch
    --add                 opposite of --no-add
    --[no-]stat           instead of applying the patch, output diffstat for the input
    --[no-]numstat        show number of added and deleted lines in decimal notation
    --[no-]summary        instead of applying the patch, output a summary for the input
    --[no-]check          instead of applying the patch, see if the patch is applicable
    --[no-]index          make sure the patch is applicable to the current index
    -N, --[no-]intent-to-add
                          mark new files with `git add --intent-to-add`
    --[no-]cached         apply a patch without touching the working tree
    --[no-]unsafe-paths   accept a patch that touches outside the working area
    --[no-]apply          also apply the patch (use with --stat/--summary/--check)
    -3, --[no-]3way       attempt three-way merge, fall back on normal patch if that fails
    --ours                for conflicts, use our version
    --theirs              for conflicts, use their version
    --union               for conflicts, use a union version
    --[no-]build-fake-ancestor <file>
                          build a temporary index based on embedded index information
    -z                    paths are separated with NUL character
    -C <n>                ensure at least <n> lines of context match
    --[no-]whitespace <action>
                          detect new or modified lines that have whitespace errors
    --[no-]ignore-space-change
                          ignore changes in whitespace when finding context
    --[no-]ignore-whitespace
                          ignore changes in whitespace when finding context
    -R, --[no-]reverse    apply the patch in reverse
    --[no-]unidiff-zero   don't expect at least one line of context
    --[no-]reject         leave the rejected hunks in corresponding *.rej files
    --[no-]allow-overlap  allow overlapping hunks
    -v, --[no-]verbose    be more verbose
    -q, --[no-]quiet      be more quiet
    --[no-]inaccurate-eof tolerate incorrectly detected missing new-line at the end of file
    --[no-]recount        do not trust the line counts in the hunk headers
    --[no-]directory <root>
                          prepend <root> to all filenames
    --[no-]allow-empty    don't return error for empty patches

";

/// `usage_with_options_internal()`'s `USAGE_FULL` rendering — what `--help-all`
/// prints. It is [`USAGE`] with the `PARSE_OPT_HIDDEN` entries left in:
/// `--[no-]allow-binary-replacement`, `--[no-]binary`.
/// Captured byte-for-byte from stock git 2.55.0's `git apply --help-all`.
pub(super) const USAGE_ALL: &str = r#"usage: git apply [<options>] [<patch>...]

    --exclude <path>      don't apply changes matching the given path
    --include <path>      apply changes matching the given path
    -p <num>              remove <num> leading slashes from traditional diff paths
    --no-add              ignore additions made by the patch
    --add                 opposite of --no-add
    --[no-]stat           instead of applying the patch, output diffstat for the input
    --[no-]allow-binary-replacement
                          no-op (backward compatibility)
    --[no-]binary         no-op (backward compatibility)
    --[no-]numstat        show number of added and deleted lines in decimal notation
    --[no-]summary        instead of applying the patch, output a summary for the input
    --[no-]check          instead of applying the patch, see if the patch is applicable
    --[no-]index          make sure the patch is applicable to the current index
    -N, --[no-]intent-to-add
                          mark new files with `git add --intent-to-add`
    --[no-]cached         apply a patch without touching the working tree
    --[no-]unsafe-paths   accept a patch that touches outside the working area
    --[no-]apply          also apply the patch (use with --stat/--summary/--check)
    -3, --[no-]3way       attempt three-way merge, fall back on normal patch if that fails
    --ours                for conflicts, use our version
    --theirs              for conflicts, use their version
    --union               for conflicts, use a union version
    --[no-]build-fake-ancestor <file>
                          build a temporary index based on embedded index information
    -z                    paths are separated with NUL character
    -C <n>                ensure at least <n> lines of context match
    --[no-]whitespace <action>
                          detect new or modified lines that have whitespace errors
    --[no-]ignore-space-change
                          ignore changes in whitespace when finding context
    --[no-]ignore-whitespace
                          ignore changes in whitespace when finding context
    -R, --[no-]reverse    apply the patch in reverse
    --[no-]unidiff-zero   don't expect at least one line of context
    --[no-]reject         leave the rejected hunks in corresponding *.rej files
    --[no-]allow-overlap  allow overlapping hunks
    -v, --[no-]verbose    be more verbose
    -q, --[no-]quiet      be more quiet
    --[no-]inaccurate-eof tolerate incorrectly detected missing new-line at the end of file
    --[no-]recount        do not trust the line counts in the hunk headers
    --[no-]directory <root>
                          prepend <root> to all filenames
    --[no-]allow-empty    don't return error for empty patches

"#;

/// How a `--whitespace`/`apply.whitespace` action classifies against the set
/// git's `parse_whitespace_option` accepts.
#[derive(Clone, Copy, PartialEq)]
enum WsAction {
    /// `nowarn`: added lines are not checked at all.
    Silent,
    /// `warn`: report each offending added line, then apply anyway.
    Warn,
    /// `error`/`error-all`: report, then refuse the whole patch (exit 128).
    Error,
    /// `fix`/`strip`: rewrite the offending lines before applying them.
    Fix,
    /// Anything else: git rejects it as an unrecognized whitespace option.
    Invalid,
}

/// Classify a whitespace action string exactly as git's `parse_whitespace_option`
/// does (used for both the `--whitespace` flag and the `apply.whitespace` config).
fn classify_whitespace(v: &str) -> WsAction {
    match v {
        "warn" => WsAction::Warn,
        "nowarn" => WsAction::Silent,
        "error" | "error-all" => WsAction::Error,
        "fix" | "strip" => WsAction::Fix,
        _ => WsAction::Invalid,
    }
}

/// Parsed command-line options for a single `apply` invocation. Only the flags
/// this port honours get a field; the rest live in the `Unhonoured` list.
struct Opts {
    /// `--whitespace=<action>` / `apply.whitespace`.
    ws: WsAction,
    /// `squelch_whitespace_errors`, which `error-all` clears.
    squelch: usize,
    /// `state->whitespace_option || apply_default_whitespace` — whether the action
    /// above was *chosen* rather than defaulted. `set_default_whitespace_mode()`
    /// (apply.c:193-197) only reaches an unchosen one.
    ws_given: bool,
    strip: usize,               // -p<n>: leading path components to drop (default 1)
    /// `state->p_value_known`: `-p<n>` appeared, so a traditional patch may not
    /// infer its own value through `guess_p_value()`.
    strip_explicit: bool,
    /// `-C<n>`: the fewest context lines a hunk may be reduced to when it does not
    /// apply as written. `None` is git's default of keeping every context line.
    p_context: Option<usize>,
    reverse: bool,              // -R/--reverse: swap pre- and post-image
    /// `state->allow_overlap` (apply.c:5268): stop marking the lines a fragment wrote
    /// with `LINE_PATCHED`, so a later fragment of the same patch may match text this
    /// patch itself produced.
    allow_overlap: bool,
    check: bool,                // --check: validate only, never write
    numstat: bool,              // --numstat: machine-readable added/deleted counts
    stat: bool,                 // --stat: git's scaled diffstat graph
    summary: bool,              // --summary: create/delete/rename/mode-change lines
    nul: bool,                  // -z: NUL-terminate --numstat records
    unidiff_zero: bool,         // --unidiff-zero: relax the begin/end anchoring
    /// `state->ws_ignore_action == ignore_ws_change`, set by
    /// `--ignore-whitespace`/`--ignore-space-change` and `apply.ignoreWhitespace`:
    /// context is matched with `fuzzy_matchlines()` instead of byte equality.
    ignore_ws: bool,
    allow_empty: bool,          // --allow-empty: an input with no patches is not an error
    no_add: bool,               // --no-add: apply context/deletions, drop additions
    /// `state->apply_verbosity`, an `OPT__VERBOSITY` counter: `-v` raises it, `-q`
    /// lowers it, each flipping the sign when it crosses zero, and `--no-verbose`
    /// /`--no-quiet` reset it. `> 0` is `verbosity_verbose` (the `Checking patch`
    /// /`Applied patch`/`Hunk #<n> succeeded` progress); `< 0` is
    /// `verbosity_silent`, which mutes every `error:` and `warning:`.
    verbosity: i32,
    reject: bool,               // --reject: apply what fits, write *.rej for the rest
    recount: bool,              // --recount: derive hunk sizes from the body, not the header
    index: bool,                // --index: apply to the worktree AND the index
    cached: bool,               // --cached: apply to the index only (no worktree touch)
    /// `-N`/`--intent-to-add`: `state->ita_only`. A patch that creates a file also
    /// records an intent-to-add index entry for it (empty-blob placeholder,
    /// `CE_INTENT_TO_ADD`); nothing else in the index is touched, and in particular
    /// a deletion leaves its entry standing (apply.c:4431). `check_apply_state()`
    /// drops the flag entirely when `--index`/`--cached` is also given or when
    /// there is no repository (apply.c:178).
    ita_only: bool,
    /// `--inaccurate-eof`: `patch->inaccurate_eof`, which lets a hunk whose last
    /// line ends in a newline match a file that does not end in one.
    inaccurate_eof: bool,
    /// `--build-fake-ancestor=<file>`: write a temporary index naming, for every
    /// path the patch does not create, the pre-image blob its `index <old>..` line
    /// points at. Like the report modes it turns applying off unless `--apply`
    /// says otherwise (apply.c:169).
    fake_ancestor: Option<String>,
    /// `--unsafe-paths`: waive [`check_unsafe_path`], the per-patch gate that
    /// refuses a path `verify_path()` calls invalid — one that leaves the working
    /// tree, names `.git`, or is otherwise unfit for the index. `check_apply_state()`
    /// clears it again under `--index`/`--cached`/`--3way` (apply.c:180).
    unsafe_paths: bool,
    /// `--directory=<root>`: prepend `<root>` to every path. Stored as
    /// `state->root` is — already run through `strbuf_normalize_path()` and
    /// completed with a trailing `/` — so an empty root means "no root".
    directory: Option<String>,
    limits: Vec<(bool, String)>, // --include/--exclude rules in argv order (true = include)
    has_include: bool,          // whether any rule is an --include
    apply_override: Option<bool>, // --apply / --no-apply
    apply: bool,                // whether the patch is actually applied
    three_way: bool,            // -3/--3way: merge the patch in rather than place its hunks
    /// `--ours`/`--theirs`/`--union`: `state->merge_variant`, which resolves a
    /// 3-way conflict to one side instead of writing conflict markers.
    merge_variant: Option<MergeVariant>,
}

impl Opts {
    /// `apply_verbosity > verbosity_normal`.
    fn verbose(&self) -> bool {
        self.verbosity > 0
    }

    /// `apply_verbosity <= verbosity_silent`, which is where git swaps in its muting
    /// `error()`/`warning()` routines.
    fn quiet(&self) -> bool {
        self.verbosity < 0
    }
}

/// git's `XDL_MERGE_FAVOR_*`, the three ways `--3way` can silence a conflict.
#[derive(Clone, Copy)]
enum MergeVariant {
    Ours,
    Theirs,
    Union,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            // git's default is `warn`.
            ws: WsAction::Warn,
            squelch: 5,
            ws_given: false,
            p_context: None,
            strip: 1,
            strip_explicit: false,
            reverse: false,
            allow_overlap: false,
            check: false,
            numstat: false,
            stat: false,
            summary: false,
            nul: false,
            unidiff_zero: false,
            ignore_ws: false,
            allow_empty: false,
            no_add: false,
            verbosity: 0,
            reject: false,
            recount: false,
            index: false,
            cached: false,
            ita_only: false,
            inaccurate_eof: false,
            fake_ancestor: None,
            unsafe_paths: false,
            directory: None,
            limits: Vec::new(),
            has_include: false,
            apply_override: None,
            apply: true,
            three_way: false,
            merge_variant: None,
        }
    }
}

/// `parse_opt_verbosity_cb()`: `Some(1)` is `-v`, `Some(-1)` is `-q`, and `None` is
/// the `--no-` form of either. Each direction flips the counter's sign when it is
/// currently on the other side of zero, so `-v -q` is silent and `-q -v` is verbose.
fn bump_verbosity(target: &mut i32, dir: Option<i32>) {
    match dir {
        None => *target = 0,
        Some(1) if *target >= 0 => *target += 1,
        Some(1) => *target = 1,
        Some(_) if *target <= 0 => *target -= 1,
        Some(_) => *target = -1,
    }
}

/// `error:` diagnostics, which `-q` silences in git.
fn err(quiet: bool, msg: &str) {
    if !quiet {
        eprintln!("{msg}");
    }
}

/// Set by `git am` on the `apply` child it runs in place of git's linked-in
/// `apply_all_patches()` (builtin/am.c:1539).
pub(crate) const LINKED_ENV: &str = "ZVCS_APPLY_LINKED";

/// Set by `git am -3` beside [`LINKED_ENV`] to the scratch index its `run_apply()` hands
/// over as `apply_state.index_file` (builtin/am.c:1521-1525). git sets that field in
/// process, so the index it names is never exported as `GIT_INDEX_FILE`, and the
/// `post-index-change` hook the write runs sees the environment `am` itself has.
pub(crate) const LINKED_INDEX_ENV: &str = "ZVCS_APPLY_LINKED_INDEX";

/// `apply_state.index_file` when `git am` set one, see [`LINKED_INDEX_ENV`].
fn linked_index_file() -> Option<std::path::PathBuf> {
    std::env::var_os(LINKED_ENV)?;
    std::env::var_os(LINKED_INDEX_ENV).map(std::path::PathBuf::from)
}

/// The exit status a [`die`] reports under [`LINKED_ENV`].
///
/// git's `apply` fails two ways that both leave `git apply` at 128: a `die()`
/// (attr.c:1226, apply.c:5043, apply.c:5288) ends the process it runs in, while an
/// error `apply_all_patches()` unwinds to `-128` is returned (apply.c:5194). Inside
/// `git am` the first takes `am` down with it and the second is just a patch that
/// did not apply (builtin/am.c:1909), so the child has to say which one happened.
pub(crate) const LINKED_DIE_STATUS: u8 = 3;

/// The exit status a failed `init_apply_state()` reports under [`LINKED_ENV`].
pub(crate) const LINKED_INIT_STATUS: u8 = 4;

/// `init_apply_state()` returned -1 (apply.c:139-144): `cmd_apply()` exits 128
/// (builtin/apply.c:36-37), `git am`'s `run_apply()` treats it as a bug in the caller.
fn init_failed() -> ExitCode {
    match std::env::var_os(LINKED_ENV) {
        Some(_) => ExitCode::from(LINKED_INIT_STATUS),
        None => ExitCode::from(128),
    }
}

/// git's `die()`: `fatal: <msg>` and exit 128, or [`LINKED_DIE_STATUS`] when the
/// caller is `git am`, which then dies itself.
fn die(msg: &str) -> ExitCode {
    eprintln!("fatal: {msg}");
    if std::env::var_os(LINKED_ENV).is_some() {
        ExitCode::from(LINKED_DIE_STATUS)
    } else {
        ExitCode::from(128)
    }
}

/// Fetch the value of a long option, from `--name=value` or the following argv
/// entry.
fn long_value(
    args: &[String],
    i: &mut usize,
    name: &str,
    inline: Option<&str>,
) -> Result<String, ExitCode> {
    if let Some(v) = inline {
        return Ok(v.to_owned());
    }
    match args.get(*i) {
        Some(v) => {
            *i += 1;
            Ok(v.clone())
        }
        None => {
            eprintln!("error: option `{name}' requires a value");
            Err(ExitCode::from(129))
        }
    }
}

/// Parse the whole option table. Diagnostics are printed here; the returned
/// `ExitCode` is git's for that failure (129 for usage errors, 128 for the two
/// `fatal:` paths).
fn parse_opts(
    args: &[String],
    o: &mut Opts,
    sources: &mut Vec<String>,
) -> Result<(), ExitCode> {
    let mut conflict_given = false;
    let mut no_more_opts = false;
    let mut i = 0;

    while i < args.len() {
        let typed = args[i].clone();
        i += 1;

        if no_more_opts || typed == "-" || !typed.starts_with('-') {
            sources.push(typed);
            continue;
        }
        if typed == "--" {
            no_more_opts = true;
            continue;
        }

        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1122): tested on the token as typed, after the `--`
        // break above and ahead of the abbreviation resolver, because it is a
        // `strcmp` — `--help-a` and `--help-all=x` stay unknown options. It
        // renders `USAGE_FULL`, which for `apply` keeps the two hidden no-ops.
        if typed == "--help-all" {
            return Err(super::show_usage(USAGE_ALL));
        }

        // Respell a unique abbreviation as the name it resolves to, so `--unidiff`
        // reaches the same arm as `--unidiff-zero` — including the arms that record
        // an option as unhonoured. Short bundles pass through untouched.
        let a = match super::canonical_long(&typed, LONG_OPTS) {
            super::Long::Name(name) => name.into_owned(),
            super::Long::Ambiguous(first, second) => {
                return Err(super::ambiguous_option(&typed, &first, &second, USAGE))
            }
        };

        if let Some(long) = a.strip_prefix("--") {
            let (given, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            // `--no-add` is an option in its own right, not the negation of
            // `--add`, so it must not be split here.
            let (name, neg) = match given.strip_prefix("no-") {
                Some(rest) if given != "no-add" => (rest, true),
                _ => (given, false),
            };

            // `get_value()` (parse-options.c:112): an `=<value>` glued to an entry
            // declared without one is rejected before the entry's own handler runs.
            // The name in the message is the one that was *typed*, so `--no-stat=40`
            // reports `no-stat`.
            if inline.is_some()
                && LONG_OPTS
                    .iter()
                    .any(|o| o.name == name && matches!(o.arg, Arg::None))
            {
                eprintln!("error: option `{given}' takes no value");
                return Err(ExitCode::from(129));
            }

            match name {
                // ---- honoured ----
                "numstat" => o.numstat = !neg,
                "stat" => o.stat = !neg,
                "summary" => o.summary = !neg,
                "check" => o.check = !neg,
                "reverse" => o.reverse = !neg,
                "unidiff-zero" => o.unidiff_zero = !neg,
                "allow-empty" => o.allow_empty = !neg,
                // `parse_opt_verbosity_cb()` (parse-options-cb.c): the negated form
                // of either spelling resets the counter to `verbosity_normal`.
                "quiet" => bump_verbosity(&mut o.verbosity, if neg { None } else { Some(-1) }),
                "verbose" => bump_verbosity(&mut o.verbosity, if neg { None } else { Some(1) }),
                "reject" => o.reject = !neg,
                "recount" => o.recount = !neg,
                "apply" => o.apply_override = Some(!neg),
                "allow-overlap" => o.allow_overlap = !neg,
                // `OPT_BOOL_F(..., PARSE_OPT_NOCOMPLETE)` (apply.c:5230): hidden from
                // completion, but an ordinary boolean, so `--no-unsafe-paths` resolves
                // and turns it back off.
                "unsafe-paths" => o.unsafe_paths = !neg,
                // `apply_option_parse_directory()` (apply.c:5075) normalises the root
                // as it is parsed and fails the whole invocation when it cannot,
                // before any patch file is opened.
                //
                // `--no-directory` is the second of apply's two `BUG_ON_OPT_NEG`
                // spellings (apply.c:5080, table entry at :5277 missing
                // `PARSE_OPT_NONEG`): stock aborts with `BUG: apply.c:5080: option
                // callback does not expect negation` and exit 134. Clearing the root
                // is the reading a user typing it would want, and is what this does.
                "directory" => {
                    if neg {
                        o.directory = None;
                    } else {
                        let v = long_value(args, &mut i, name, inline)?;
                        let Some(mut root) = normalize_path(&v) else {
                            eprintln!("error: unable to normalize directory: '{v}'");
                            return Err(ExitCode::from(129));
                        };
                        // `strbuf_complete(&state->root, '/')`: a non-empty root always
                        // ends in a separator, and an empty one stays empty.
                        if !root.is_empty() && !root.ends_with('/') {
                            root.push('/');
                        }
                        o.directory = Some(root);
                    }
                }
                // `--no-whitespace` resolves in git's parse-options but then trips
                // `BUG_ON_OPT_NEG` in `apply_option_parse_whitespace()` (apply.c:5067),
                // aborting with SIGABRT and exit 134. Accepting it as a no-op is the
                // one thing here that is deliberately not what git does — reproducing
                // an abort would be worse than ignoring the flag.
                "whitespace" if neg => {}
                "whitespace" => {
                    let v = long_value(args, &mut i, name, inline)?;
                    match classify_whitespace(&v) {
                        action @ (WsAction::Silent
                        | WsAction::Warn
                        | WsAction::Error
                        | WsAction::Fix) => {
                            if v == "error-all" {
                                o.squelch = 0;
                            }
                            o.ws = action;
                            o.ws_given = true;
                        }
                        WsAction::Invalid => {
                            eprintln!("error: unrecognized whitespace option '{v}'");
                            return Err(ExitCode::from(129));
                        }
                    }
                }
                // Hidden legacy spellings, both `OPT_NOOP_NOARG` (apply.c:5216-5217)
                // — `parse_opt_noop_cb` does nothing in either sense, and neither
                // entry carries `PARSE_OPT_NONEG`, so `--no-binary` and
                // `--no-allow-binary-replacement` resolve and are no-ops too.
                "binary" | "allow-binary-replacement" => {}
                // `--add` is the default; it cancels a preceding `--no-add`.
                "add" if !neg => o.no_add = false,
                "no-add" if !neg => o.no_add = true,
                "exclude" | "include" if !neg => {
                    let pat = long_value(args, &mut i, name, inline)?;
                    o.limits.push((name == "include", pat));
                    if name == "include" {
                        o.has_include = true;
                    }
                }

                // ---- parsed, validated, reported before they could matter ----
                // `state->merge_variant`, handed to `ll_merge()` so a conflict
                // resolves to one side instead of being marked up.
                "ours" | "theirs" | "union" if !neg => {
                    conflict_given = true;
                    o.merge_variant = Some(match name {
                        "ours" => MergeVariant::Ours,
                        "theirs" => MergeVariant::Theirs,
                        _ => MergeVariant::Union,
                    });
                }
                "3way" => o.three_way = !neg,
                // --index (worktree + index) and --cached (index only) are honoured.
                "index" => o.index = !neg,
                "cached" => o.cached = !neg,
                "intent-to-add" => o.ita_only = !neg,
                "inaccurate-eof" => o.inaccurate_eof = !neg,
                // Both spellings run `apply_option_parse_space_change()`
                // (apply.c:5048), which is a plain on/off for `ws_ignore_action`.
                "ignore-space-change" | "ignore-whitespace" => o.ignore_ws = !neg,
                // `OPT_FILENAME` (apply.c:5260): the `--no-` form changes nothing and
                // the value goes through `opt_filename()` (parse-options.c:209-235).
                "build-fake-ancestor" => {
                    if !neg {
                        let v = long_value(args, &mut i, name, inline)?;
                        crate::parseopt::opt_filename(&mut o.fake_ancestor, &v, crate::parseopt::discovered_prefix)
                            .map_err(|e| die(&e.to_string()))?;
                    }
                }

                // `given`, not `name`: git names the option as it was written.
                _ => {
                    eprintln!("error: unknown option `{long}'");
                    eprint!("{USAGE}");
                    return Err(ExitCode::from(129));
                }
            }
            continue;
        }

        // Short options, which cluster (`-qR`) and may carry their value glued on
        // (`-p2`) or as the next argv entry (`-p 2`).
        let chars: Vec<char> = a[1..].chars().collect();
        let mut k = 0;
        while k < chars.len() {
            let c = chars[k];
            k += 1;
            match c {
                'p' | 'C' => {
                    let glued: String = chars[k..].iter().collect();
                    k = chars.len();
                    let v = if !glued.is_empty() {
                        glued
                    } else {
                        match args.get(i) {
                            Some(v) => {
                                i += 1;
                                v.clone()
                            }
                            None => {
                                eprintln!("error: switch `{c}' requires a value");
                                return Err(ExitCode::from(129));
                            }
                        }
                    };
                    if c == 'p' {
                        // git parses -p itself, so its rejection is `fatal:`/128,
                        // not parse-options' `error:`/129.
                        match v.parse::<usize>() {
                            Ok(n) => {
                                o.strip = n;
                                // `state->p_value_known`: an explicit `-p` stops
                                // `guess_p_value()` overriding it.
                                o.strip_explicit = true;
                            }
                            Err(_) => {
                                return Err(die(&format!(
                                    "option -p expects a non-negative integer, got '{v}'"
                                )));
                            }
                        }
                    } else {
                        // `-C` is `OPT_UNSIGNED` over an `unsigned int`, so its
                        // range clause reads `[0,4294967295]` and `0x10`/`1k`
                        // are values it accepts.
                        match crate::optint::unsigned_prec(&crate::optint::short_opt('C'), &v, 4) {
                            Ok(n) => o.p_context = Some(n as usize),
                            Err(e) => {
                                eprintln!("error: {e}");
                                return Err(ExitCode::from(129));
                            }
                        }
                    }
                }
                'z' => o.nul = true,
                'R' => o.reverse = true,
                'q' => bump_verbosity(&mut o.verbosity, Some(-1)),
                'v' => bump_verbosity(&mut o.verbosity, Some(1)),
                'N' => o.ita_only = true,
                '3' => o.three_way = true,
                // parse_options_step()'s `internal_help` check sits inside the
                // short-option loop: `-h` answers on stdout at exit 0, without the
                // `error:` line that precedes a rejection's copy of the block.
                'h' => return Err(super::show_usage(USAGE)),
                _ => {
                    eprintln!("error: unknown switch `{c}'");
                    eprint!("{USAGE}");
                    return Err(ExitCode::from(129));
                }
            }
        }
    }

    // git's one post-parse usage check, run before it opens any patch file.
    if conflict_given && !o.three_way {
        return Err(die("--ours, --theirs, and --union require --3way"));
    }

    // `check_apply_state()` (apply.c:169): `state->apply` starts at 1 and any
    // report mode turns it off — unless `--apply` was given, which is git's
    // `force_apply` and outranks them. `--reject` does *not* survive that: it sets
    // `state->apply` at apply.c:165, four lines before the report modes clear it
    // again, so `git apply --stat --reject` neither applies nor rejects anything.
    // `--no-apply` is `OPT_BOOL` on the same `force_apply`, so it only cancels an
    // earlier `--apply`; on its own it leaves the default alone.
    o.apply = o.apply_override.unwrap_or(false)
        || !(o.check || o.numstat || o.stat || o.summary || o.fake_ancestor.is_some());

    // `set_default_whitespace_mode()` (apply.c:193-197), which `apply_all_patches()`
    // calls once per operand before `apply_patch()` (apply.c:5125):
    //
    //     if (!state->whitespace_option && !apply_default_whitespace)
    //             state->ws_error_action = (state->apply ? warn_on_ws_error
    //                                                    : nowarn_ws_error);
    //
    // So a run that is not going to *write* anything says nothing about whitespace
    // either: `--check`, `--stat`, `--numstat`, `--summary` and
    // `--build-fake-ancestor` all clear `state->apply`, and the unchosen action then
    // becomes `nowarn`. Measured against stock — `git apply --check` on a patch with
    // eight trailing-whitespace lines prints not one of them. An explicit
    // `--whitespace=warn` (or `apply.whitespace`) opts back in.
    if !o.ws_given {
        o.ws = if o.apply { WsAction::Warn } else { WsAction::Silent };
    }
    Ok(())
}

pub fn apply(args: &[String]) -> Result<ExitCode> {
    let mut o = Opts::default();
    let mut sources: Vec<String> = Vec::new();

    // git reads `apply.whitespace` from config as the default `--whitespace`
    // action, before it parses arguments. An invalid value there is fatal (128)
    // immediately — before the patch input is even opened, and regardless of a
    // valid `--whitespace` on the command line, which git parses only afterward.
    // Every action it can name is honoured here on the same terms as the flag, so a
    // `--whitespace` on the command line simply replaces it.
    if let Ok(repo) = crate::setup::discover() {
        // `git_apply_config()` (apply.c:50-55) reads both keys with
        // `repo_config_get_string()`, which dies through `git_die_config()` on a
        // valueless key.
        if let Some(v) = crate::config::config_get_string(Some(&repo), "apply.whitespace") {
            match classify_whitespace(&v) {
                action @ (WsAction::Silent | WsAction::Warn | WsAction::Error | WsAction::Fix) => {
                    if v == "error-all" {
                        o.squelch = 0;
                    }
                    o.ws = action;
                    o.ws_given = true;
                }
                WsAction::Invalid => {
                    eprintln!("error: unrecognized whitespace option '{v}'");
                    return Ok(init_failed());
                }
            }
        }
        // `apply.ignorewhitespace`, read straight after it (apply.c:132) and just
        // as fatal when the value is neither the off-spelling nor `change`.
        if let Some(v) = crate::config::config_get_string(Some(&repo), "apply.ignorewhitespace") {
            match v.as_str() {
                "no" | "false" | "never" | "none" => o.ignore_ws = false,
                "change" => o.ignore_ws = true,
                _ => {
                    eprintln!("error: unrecognized whitespace ignore option '{v}'");
                    return Ok(init_failed());
                }
            }
        }
        // `git_apply_config()` ends in `git_xmerge_config()` (apply.c:54): `merge.conflictStyle` is
        // judged with the rest of the configuration, ahead of the command line. Under `git am` the
        // refusal is a `die()` of the process that links `apply` in.
        if let Err(rejection) = crate::cmd_config::validate_xmerge(&repo) {
            let message = rejection.into_fatal();
            return Ok(if message.is_empty() { ExitCode::from(128) } else { die(&message) });
        }
    }

    if let Err(code) = parse_opts(args, &mut o, &mut sources) {
        return Ok(code);
    }

    // `check_apply_state()`, in its own order: the `--reject`/`--3way` clash
    // first, then `--3way`'s repository requirement — which also turns
    // `check_index` on, since the merge base comes out of the object store — and
    // only then the same requirement for `--index`/`--cached`.
    if o.reject && o.three_way {
        eprintln!("error: options '--reject' and '--3way' cannot be used together");
        return Ok(ExitCode::from(128));
    }
    if o.three_way && crate::setup::discover().is_err() {
        eprintln!("error: '--3way' outside a repository");
        return Ok(ExitCode::from(128));
    }
    let check_index = o.index || o.cached || o.three_way;
    if check_index && crate::setup::discover().is_err() {
        let flag = if o.index { "--index" } else { "--cached" };
        eprintln!("error: '{flag}' outside a repository");
        return Ok(ExitCode::from(128));
    }
    // apply.c:178 — `-N` is dropped, silently and without an error, when the far
    // stronger `--index`/`--cached` is also in play or when there is no index to
    // record the intent in. Everything downstream then behaves as if it was never
    // given, which is why `git apply -N --index` stages the real blob.
    // apply.c:164-168 — `--reject` implies applying, and raises a *normal* run to
    // verbose. A `-q` run is already below normal, so it stays silent.
    if o.reject {
        if o.verbosity == 0 {
            o.verbosity = 1;
        }
    }
    if o.ita_only && (check_index || crate::setup::discover().is_err()) {
        o.ita_only = false;
    }
    // apply.c:180-181 — the last line of `check_apply_state()`: reading pre-images
    // from the index and writing results back into it only makes sense for paths the
    // index can hold, so `--index`/`--cached` (and `--3way`, which implies
    // `check_index`) cancel `--unsafe-paths` outright. Silently: git prints nothing,
    // and the patch then fails on whichever check it reaches first.
    if check_index {
        o.unsafe_paths = false;
    }

    // `setup_git_directory()` leaves every `RUN_SETUP` builtin standing at the top
    // of the worktree and hands it the directory it was invoked from as `prefix`
    // (with a trailing slash). apply.c then uses that prefix in three places, all
    // reproduced below: the patch-file operands are resolved through it
    // (apply.c's `prefix_filename(state->prefix, arg)` in `apply_all_patches`),
    // a traditional patch's names are prefixed by it ([`prefix_patch`]), and
    // `use_patch()` drops every path that does not live under it.
    let prefix = worktree_prefix()?;
    // `state->root`: already normalised and slash-completed at parse time, exactly
    // as `apply_option_parse_directory()` leaves it.
    let apply_root = o.directory.clone().unwrap_or_default();
    if !prefix.is_empty() {
        // `OPT_FILENAME` hands the value through `fix_filename(prefix, …)`, so a relative
        // `--build-fake-ancestor` names a file under the directory `apply` was typed in.
        if let Some(path) = o.fake_ancestor.as_mut() {
            if !std::path::Path::new(path.as_str()).is_absolute() {
                *path = format!("{prefix}{path}");
            }
        }
        for src in &mut sources {
            if src != "-" && !std::path::Path::new(src.as_str()).is_absolute() {
                *src = format!("{prefix}{src}");
            }
        }
    }

    let inputs: Vec<String> = if sources.is_empty() { vec!["-".to_string()] } else { sources.clone() };
    let quiet = o.quiet();
    let mut ws = WsState {
        action: o.ws,
        squelch: o.squelch,
        quiet,
        errors: 0,
        applied_after_fixing: 0,
        stop_apply: false,
    };
    // `errs` of `apply_all_patches()`: an input that was left in conflict, though written.
    let mut errs = false;
    // Repository + index + lock for the --index/--cached/--3way/--intent-to-add modes, opened by
    // the first input that gets as far as `read_apply_cache()` and reused by the rest.
    let mut idx_repo: Option<gix::Repository> = None;
    let mut idx_index: Option<gix::index::File> = None;
    let mut _idx_lock: Option<crate::lock::RepoLock> = None;
    let mut update_index = false;
    let mut index_touched = false;
    // `state->repo`, for everything that does not need the index.
    let found_repo = crate::setup::discover().ok();

    for input in &inputs {
        // `read_patch_file()` (apply.c:414-428).
        let mut buf: Vec<u8> = Vec::new();
        let (input_name, read) = if input == "-" {
            ("<stdin>".to_string(), std::io::stdin().read_to_end(&mut buf))
        } else {
            match std::fs::File::open(input) {
                Ok(mut file) => (input.clone(), file.read_to_end(&mut buf)),
                Err(e) => {
                    err(
                        quiet,
                        &format!("error: can't open patch '{input}': {}", crate::external::strerror(&e)),
                    );
                    return Ok(ExitCode::from(128));
                }
            }
        };
        if let Err(e) = read {
            err(quiet, &format!("error: failed to read patch: {}", crate::external::strerror(&e)));
            return Ok(ExitCode::from(128));
        }
        const MAX_APPLY_SIZE: usize = 1024 * 1024 * 1023;
        if buf.len() >= MAX_APPLY_SIZE {
            err(quiet, "error: patch too large");
            return Ok(ExitCode::from(128));
        }

        let spans = InputSpans { spans: vec![(input_name, 0)] };
        let (parsed, mut stop) = parse_chunks(
            &split_lines(&buf),
            o.strip,
            o.strip_explicit,
            &prefix,
            &apply_root,
            o.recount,
            o.apply || o.check,
            &spans,
        );
        let partial = stop.as_mut().and_then(|stop| stop.partial.take());
        let complete = parsed.len();
        let mut patches: Vec<Patch> = Vec::with_capacity(complete);
        // `patch->ws_rule`, per patch in `patches`.
        let mut ws_rules: Vec<u32> = Vec::with_capacity(complete);
        let mut rules = None;
        for (nth, mut p) in parsed.into_iter().chain(partial).enumerate() {
            if let Some(root) = &o.directory {
                prefix_names(&mut p, root);
            }
            // `prefix_patch()` (apply.c:2203) — after `--directory`, before `-R` swaps the
            // names and before the use_patch() filter below.
            if !prefix.is_empty() {
                prefix_patch(&mut p, &prefix);
            }
            if o.reverse {
                p.reverse();
            }
            // `use_patch()`: the prefix gate, then the --include/--exclude rules. A patch it turns
            // down has `ws_rule = 0` and is dropped.
            if !use_patch(&p, &prefix, &o.limits, o.has_include) {
                if verbosity(&o).verbose && nth < complete {
                    eprintln!("Skipped patch '{}'.", say_patch_name(&p));
                }
                continue;
            }
            if rules.is_none() {
                // `parse_chunk()` asks `whitespace_rule()` about the first patch it admits
                // (apply.c:2273-2280), and the first attribute lookup of the process is where a
                // bad default attribute source dies (attr.c:1216-1226).
                let refusal = match &found_repo {
                    Some(repo) => super::pack_objects::bad_default_attr_source(repo),
                    None => std::env::var_os("GIT_ATTR_SOURCE")
                        .map(|_| "cannot use --attr-source or GIT_ATTR_SOURCE without repo"),
                };
                if let Some(message) = refusal {
                    return Ok(die(message));
                }
            }
            let rules = rules.get_or_insert_with(|| found_repo.as_ref().map(super::diff::WsRules::new));
            let base = match rules {
                Some(rules) => {
                    let name = p.new_name.as_deref().or(p.old_name.as_deref()).unwrap_or_default();
                    match rules.rule(name.as_bytes().as_bstr()) {
                        Ok(rule) => rule,
                        Err(message) => return Ok(die(&message)),
                    }
                }
                None => super::diff_color::WS_DEFAULT_RULE,
            };
            let rule = report_whitespace(&p, base, &spans, o.reverse, &mut ws);
            if nth < complete {
                patches.push(p);
                ws_rules.push(rule);
            }
        }
        if let Some(ParseStop { error, .. }) = stop {
            let ends_input_only = error.is::<BinaryError>();
            if !ends_input_only && !error.is::<HeaderError>() && !error.is::<CorruptPatch>() {
                return Err(error);
            }
            err(quiet, &format!("error: {error}"));
            if !ends_input_only {
                return Ok(ExitCode::from(128));
            }
        }
        if complete == 0 {
            if o.allow_empty {
                continue;
            }
            err(quiet, "error: No valid patches in input (allow with \"--allow-empty\")");
            return Ok(ExitCode::from(128));
        }
        // `apply_patch()` prepends under `-R` (apply.c:4926-4927), so the later patches of the
        // input are checked and undone first.
        if o.reverse {
            patches.reverse();
            ws_rules.reverse();
        }

        if o.inaccurate_eof {
            for h in patches.iter_mut().flat_map(|p| &mut p.hunks) {
                drop_inaccurate_eof(h);
            }
        }

        if ws.errors > 0 && ws.action == WsAction::Error {
            o.apply = false;
        }
        update_index = (check_index || o.ita_only) && o.apply;
        if (check_index || update_index) && idx_repo.is_none() {
            let repo = crate::setup::discover()?;
            _idx_lock = Some(crate::lock::RepoLock::acquire(repo.git_dir()));
            // `repo_hold_locked_index(…, LOCK_DIE_ON_ERROR)` (apply.c:4958-4968) comes before the
            // index is read and the worktree written.
            if update_index && linked_index_file().is_none() {
                if let Err(e) = crate::lock::ensure_index_unlocked(&repo) {
                    return match crate::fatal::lock_held_fatal(&e) {
                        Some(message) if std::env::var_os(LINKED_ENV).is_some() => Ok(die(&message)),
                        _ => Err(e),
                    };
                }
            }
            idx_index = Some(match linked_index_file() {
                // `git am`'s scratch index (`state->index_file`), which may not exist yet.
                Some(path) if path.exists() => gix::index::File::at_with_git_dir(
                    &path,
                    Some(repo.git_dir()),
                    repo.object_hash(),
                    true,
                    gix::index::decode::Options::default(),
                )?,
                Some(path) => gix::index::File::from_state(gix::index::State::new(repo.object_hash()), path),
                None if repo.index_path().exists() => repo.open_index()?,
                None => gix::index::File::from_state(
                    gix::index::State::new(repo.object_hash()),
                    repo.index_path(),
                ),
            });
            idx_repo = Some(repo);
        }

        let repo = idx_repo.as_ref().or(found_repo.as_ref());
        let checked = o.check || o.apply;
        let symlinks = has_symlinks(repo);
        let mut results: Vec<Option<Checked>> = Vec::with_capacity(patches.len());
        let mut checker = Checker {
            o: &o,
            repo,
            index: if check_index { idx_index.as_mut() } else { None },
            worktree: Worktree { repo, symlinks, smudge: None },
            trust_exec: trust_executable_bit(repo),
            fn_table: HashMap::new(),
            kept_symlinks: HashSet::new(),
            removed_symlinks: HashSet::new(),
            filters: [None, None],
            spans: &spans,
        };
        if checked {
            checker.prepare(&patches);
            for (p, &rule) in patches.iter_mut().zip(&ws_rules) {
                if verbosity(&o).verbose {
                    eprintln!("Checking patch {}...", say_patch_name(p));
                }
                results.push(match checker.check_patch(p, rule, &mut ws) {
                    Ok(result) => Some(result),
                    Err(Refusal::Rejected) => None,
                    Err(Refusal::Fatal) => return Ok(ExitCode::from(128)),
                    Err(Refusal::Die(e)) => return Err(e),
                });
            }
        }
        let failed = results.iter().any(Option::is_none);
        // With `--reject` a patch that cannot be checked does not hold the others back.
        if failed && !o.reject {
            return Ok(ExitCode::from(1));
        }
        let Checker { kept_symlinks, removed_symlinks, .. } = checker;
        if ws.stop_apply {
            o.apply = false;
        }

        if o.apply {
            // `write_out_results()` (apply.c:4823-4872): phase zero removes, phase one creates.
            let mut idx_remove: Vec<BString> = Vec::new();
            let mut idx_add: Vec<(BString, ObjectId, IndexMode, Stat, Flags)> = Vec::new();
            let mut conflicted: Vec<(String, IndexMode, Stages)> = Vec::new();
            for (p, _) in patches.iter().zip(&results).filter(|(_, result)| result.is_some()) {
                let Some(old) = p.old_name.as_deref().filter(|_| !p.is_new && !p.is_copy) else {
                    continue;
                };
                if update_index && !o.ita_only {
                    idx_remove.push(old.into());
                }
                if !o.cached {
                    let cwd = prefix.trim_end_matches('/');
                    remove_worktree_file(old, p.old_mode.unwrap_or(0), p.is_delete || p.is_rename, cwd, quiet);
                }
            }
            if let (false, Some(index)) = (idx_remove.is_empty(), idx_index.as_mut()) {
                let removed: HashSet<&BString> = idx_remove.iter().collect();
                index.remove_entries(|_, path, _| removed.contains(&path.to_owned()));
            }

            // The attributes the removals leave are the ones the new files are converted by.
            let mut worktree = Worktree { repo, symlinks, smudge: None };
            let mut any_reject = false;
            for (p, result) in patches.iter().zip(&results) {
                let Some(result) = result else { continue };
                let rejects = result.applied.iter().any(|ok| !ok);
                if let Some(path) = p.new_name.as_deref().filter(|_| !p.is_delete) {
                    // `create_file()` (apply.c:4684-4701).
                    let mode = p.new_mode.filter(|&mode| mode != 0).unwrap_or(S_IFREG | 0o644);
                    let check_view = idx_index.as_ref().filter(|_| check_index);
                    if !o.cached {
                        // The up-front check may not have seen a symlink an earlier patch created.
                        let failure = if path_is_beyond_symlink(path, &kept_symlinks, &removed_symlinks, check_view) {
                            Some(format!("affected file '{path}' is beyond a symbolic link"))
                        } else {
                            worktree.create_one_file(path, mode, &result.data)?.err()
                        };
                        if let Some(message) = failure {
                            err(quiet, &format!("error: {message}"));
                            return Ok(ExitCode::from(128));
                        }
                    }
                    let index_mode = to_index_mode(create_ce_mode(mode));
                    if let Some(stages) = result.stages {
                        conflicted.push((path.to_string(), index_mode, stages));
                    } else if check_index || (update_index && p.is_new) {
                        let repo = idx_repo.as_ref().expect("opened above for both");
                        let index = idx_index.as_ref().expect("opened above for both");
                        match index_file(repo, index, &idx_add, path, mode, &result.data, &o)? {
                            Ok((id, stat, flags)) => idx_add.push((path.into(), id, index_mode, stat, flags)),
                            Err(messages) => {
                                for message in messages {
                                    err(quiet, &format!("error: {message}"));
                                }
                                return Ok(ExitCode::from(128));
                            }
                        }
                    }
                }
                if rejects {
                    any_reject = true;
                    write_out_one_reject(p, &result.applied, quiet);
                } else if verbosity(&o).verbose {
                    eprintln!("Applied patch {} cleanly.", say_patch_name(p));
                }
            }

            // With `--reject`, anything rejected rolls the index back: `apply_patch()` answers -1
            // and `apply_all_patches()` leaves without `write_locked_index()` (apply.c:4994-4998).
            if failed || any_reject {
                return Ok(ExitCode::from(1));
            }
            if update_index && !(idx_add.is_empty() && idx_remove.is_empty() && conflicted.is_empty()) {
                let index = idx_index.as_mut().expect("index present when update_index");
                // A path two patches wrote has one entry, the last one's.
                idx_add.reverse();
                let mut seen: HashSet<BString> = HashSet::new();
                idx_add.retain(|(path, ..)| seen.insert(path.clone()));
                let touched: HashSet<BString> = idx_remove
                    .into_iter()
                    .chain(idx_add.iter().map(|(path, ..)| path.clone()))
                    .chain(conflicted.iter().map(|(path, ..)| path.as_str().into()))
                    .collect();
                index.remove_entries(|_, path, _| touched.contains(&path.to_owned()));
                for (path, id, mode, stat, flags) in &idx_add {
                    index.dangerously_push_entry(*stat, *id, *flags, *mode, path.as_ref());
                }
                // `add_conflicted_stages_file()` (apply.c:4652-4682).
                for (path, mode, stages) in &conflicted {
                    use gix::index::entry::Stage;
                    for (stage, id) in [Stage::Base, Stage::Ours, Stage::Theirs].into_iter().zip(stages) {
                        let Some(id) = id else { continue };
                        let flags = Flags::from_stage(stage);
                        index.dangerously_push_entry(Stat::default(), *id, flags, *mode, path.as_bytes().as_bstr());
                    }
                }
                index.sort_entries();
                // `add_index_entry()`/`remove_file_from_index()` invalidate the cache-tree along each
                // path they touch and keep the rest of it.
                for path in &touched {
                    index.invalidate_path_in_tree(path.as_ref());
                    // `write_out_one_result()` removes the old entry in phase zero and adds a new
                    // one in phase one (apply.c:4718-4725), so none keeps its shared position.
                    index.unshare_path(path.as_ref());
                }
                index_touched = true;
            }
            if !conflicted.is_empty() {
                let mut names: Vec<&str> = conflicted.iter().map(|(path, ..)| path.as_str()).collect();
                names.sort_unstable();
                for name in names {
                    err(quiet, &format!("U {name}"));
                }
                // "rerere relies on the partially merged result being in the working tree with
                // conflict markers, but that isn't written with --cached." It finds the conflicts
                // in the index, which git still has in memory.
                if !o.cached {
                    let repo = idx_repo.as_ref().expect("--3way opened it");
                    write_index(repo, idx_index.as_mut().expect("--3way opened it"))?;
                    super::rerere::repo_rerere(repo, None)?;
                }
                errs = true;
                continue;
            }
        }

        if let Some(path) = &o.fake_ancestor {
            if !build_fake_ancestor(&patches, path, o.reverse, quiet)? {
                return Ok(ExitCode::from(128));
            }
        }
        if !quiet {
            if o.stat {
                print!("{}", render_stat(&patches));
            }
            if o.numstat {
                print!("{}", render_numstat(&patches, o.nul));
            }
            if o.summary {
                print!("{}", render_summary(&patches, checked));
            }
        }
    }

    ws_summary(&ws, o.apply);
    if ws.errors > 0 && ws.action == WsAction::Error {
        return Ok(ExitCode::from(128));
    }
    if update_index && index_touched {
        let repo = idx_repo.as_ref().expect("repo present when update_index");
        write_index(repo, idx_index.as_mut().expect("index present when update_index"))?;
    }
    Ok(if errs { ExitCode::from(1) } else { ExitCode::SUCCESS })
}

/// `write_locked_index()`, which smudges the racily clean entries first and honours the configured
/// index format.
fn write_index(repo: &gix::Repository, index: &mut gix::index::File) -> Result<()> {
    super::write_tree::prepare_offset_table(repo, index);
    crate::index_racy::write_with(repo, index, crate::config::index_write_options(repo))?;
    Ok(())
}

/// `--inaccurate-eof` (apply.c:3111-3118): the last newline of both images goes, when both have one.
fn drop_inaccurate_eof(h: &mut Hunk) {
    let (Some(pre), Some(post)) = (h.pre.last_mut(), h.post.last_mut()) else {
        return;
    };
    if pre.last() != Some(&b'\n') || post.last() != Some(&b'\n') {
        return;
    }
    pre.pop();
    post.pop();
    // With trailing context the two last lines are the same context line, which `--no-add`
    // replaces the preimage with.
    if h.trailing > 0 {
        drop_newline(h.context.last_mut());
    }
    h.eof_fudge = true;
}

/// `add_index_file()` (apply.c:4456-4505) up to the entry itself: its id, stat data and flags, or
/// what it is refused for. `added` are the entries this input has queued for `index` so far.
#[allow(clippy::type_complexity)]
fn index_file(
    repo: &gix::Repository,
    index: &gix::index::File,
    added: &[(BString, ObjectId, IndexMode, Stat, Flags)],
    path: &str,
    mode: u32,
    data: &[u8],
    o: &Opts,
) -> Result<std::result::Result<(ObjectId, Stat, Flags), Vec<String>>> {
    let entry = if o.ita_only {
        // `set_object_name_for_intent_to_add_entry()`: the empty blob.
        let id = repo.write_blob([])?.detach();
        (id, Stat::default(), Flags::EXTENDED | Flags::INTENT_TO_ADD)
    } else if mode & S_IFMT == S_IFGITLINK {
        let id = data
            .strip_prefix(b"Subproject commit ")
            .and_then(|rest| ObjectId::from_hex(rest.get(..repo.object_hash().len_in_hex())?).ok());
        match id {
            Some(id) => (id, Stat::default(), Flags::empty()),
            None => return Ok(Err(vec![format!("corrupt patch for submodule {path}")])),
        }
    } else {
        // With `--cached` there is no worktree file to take the stat from.
        let (stat, flags) = if o.cached {
            (Stat::default(), Flags::empty())
        } else {
            if let Err(e) = std::fs::symlink_metadata(path) {
                let why = crate::external::strerror(&e);
                return Ok(Err(vec![format!("unable to stat newly created file '{path}': {why}")]));
            }
            let meta = gix::index::fs::Metadata::from_path_no_follow(Path::new(path))?;
            (Stat::from_fs(&meta)?, crate::default_config::stat_cache_flags())
        };
        match crate::odb_write::write_object(repo, gix::object::Kind::Blob, data) {
            Ok(id) => (id, stat, flags),
            Err(e) => {
                return Ok(Err(vec![
                    e.to_string(),
                    format!("unable to create backing store for newly created file {path}"),
                ]))
            }
        }
    };
    // `add_index_entry(…, ADD_CACHE_OK_TO_ADD)`, which does not replace (read-cache.c:1198-1226).
    let refused = if !verify_path(path, mode) {
        format!("invalid path '{path}'")
    } else if clashes(index, added, path) {
        format!("'{path}' appears as both a file and as a directory")
    } else {
        return Ok(Ok(entry));
    };
    Ok(Err(vec![refused, format!("unable to add cache entry for {path}")]))
}

/// `check_file_directory_conflict()` against the index and the entries about to join it.
fn clashes(index: &gix::index::File, added: &[(BString, ObjectId, IndexMode, Stat, Flags)], path: &str) -> bool {
    let below = |dir: &[u8], name: &[u8]| name.starts_with(dir) && name.get(dir.len()) == Some(&b'/');
    let bytes = path.as_bytes();
    let stage = gix::index::entry::Stage::Unconflicted;
    !super::update_index::file_directory_conflicts(index, bytes.as_bstr(), stage).is_empty()
        || added.iter().any(|(name, ..)| below(bytes, name) || below(name, bytes))
}

/// `three_way_merge()` (apply.c:3640-3682): the merged contents, and whether they merged cleanly.
fn three_way_merge(
    repo: &gix::Repository,
    path: &str,
    pre_id: ObjectId,
    our_id: ObjectId,
    post_id: ObjectId,
    o: &Opts,
) -> std::result::Result<(Vec<u8>, bool), Refusal> {
    // "resolve trivial cases first"
    if pre_id == our_id {
        return Ok((read_blob_or_die(repo, post_id)?, true));
    }
    if pre_id == post_id || our_id == post_id {
        return Ok((read_blob_or_die(repo, our_id)?, true));
    }

    // `read_mmblob()` of the three, so the files are merged as the object database holds them.
    let base_bytes = read_blob_or_die(repo, pre_id)?;
    let our_bytes = read_blob_or_die(repo, our_id)?;
    let their_bytes = read_blob_or_die(repo, post_id)?;

    // `ll_binary_merge()` (merge-ll.c:50-84): one side wins outright under `--ours` or `--theirs`,
    // and anything else is a conflict that keeps ours.
    if [&base_bytes, &our_bytes, &their_bytes].iter().any(|b| buffer_is_binary(b)) {
        return Ok(match o.merge_variant {
            Some(MergeVariant::Ours) => (our_bytes, true),
            Some(MergeVariant::Theirs) => (their_bytes, true),
            _ => {
                err(
                    o.quiet(),
                    &format!("warning: Cannot merge binary files: {path} (ours vs. theirs)"),
                );
                (our_bytes, false)
            }
        });
    }

    let Ok(style) = super::merge_file::conflict_style_config(Some(repo)) else {
        err(o.quiet(), "Failed to perform three-way merge...");
        return Err(Refusal::Rejected);
    };
    let conflict = match o.merge_variant {
        Some(MergeVariant::Ours) => MergeConflict::ResolveWithOurs,
        Some(MergeVariant::Theirs) => MergeConflict::ResolveWithTheirs,
        Some(MergeVariant::Union) => MergeConflict::ResolveWithUnion,
        None => MergeConflict::Keep {
            style,
            marker_size: std::num::NonZeroU8::new(7).expect("7 is not zero"),
        },
    };
    let mut content = Vec::new();
    let mut input = gix::diff::blob::InternedInput::default();
    let merge = MergeText::new(
        &mut input,
        &our_bytes,
        &base_bytes,
        &their_bytes,
        gix::diff::blob::Algorithm::Myers,
    );
    let (_resolution, conflicts) = merge.run_with(
        &mut content,
        MergeLabels {
            current: Some(b"ours".as_bstr()),
            ancestor: Some(b"base".as_bstr()),
            other: Some(b"theirs".as_bstr()),
        },
        MergeRendering {
            conflict,
            style: Some(style),
            level: MergeLevel::Zealous,
            marker_size: Some(7),
        },
    );
    Ok((content, conflicts == 0))
}

/// `resolve_to()` / `read_mmblob()` (apply.c:3620-3622, xdiff-interface.c:191-193):
/// `odb_read_object()` must yield a blob, or the process dies.
fn read_blob_or_die(repo: &gix::Repository, id: ObjectId) -> Result<Vec<u8>> {
    match repo.find_object(id).ok().filter(|obj| obj.kind == gix::object::Kind::Blob) {
        Some(obj) => Ok(obj.detach().data),
        None => Err(crate::fatal::Fatal(format!("unable to read blob object {id}")).into()),
    }
}

/// `buffer_is_binary()` (xdiff-interface.c:197-203): a NUL anywhere in the first
/// `FIRST_FEW_BYTES` of the buffer. `ll_xdl_merge()` also treats anything over
/// `MAX_XDIFF_SIZE` (xdiff-interface.h:14) as binary.
fn buffer_is_binary(buf: &[u8]) -> bool {
    const FIRST_FEW_BYTES: usize = 8000;
    const MAX_XDIFF_SIZE: usize = 1024 * 1024 * 1023;
    buf.len() > MAX_XDIFF_SIZE || buf[..buf.len().min(FIRST_FEW_BYTES)].contains(&0)
}

/// `S_IFMT`, the file-type bits every mode comparison in `apply.c` masks with.
const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;
const S_IFREG: u32 = 0o100000;
const S_IFGITLINK: u32 = 0o160000;

/// Whether a header mode line named a symlink, for `prepare_symlink_changes()`
/// (apply.c:3978, :3983), whose `S_ISLNK()` on an absent mode is simply false.
fn is_symlink_mode(mode: Option<u32>) -> bool {
    mode.is_some_and(|m| m & S_IFMT == S_IFLNK)
}

/// `create_ce_mode()` (read-cache.h): the canonical mode git would record for a
/// path it just `lstat()`ed — symlink, gitlink, or a regular file flattened to
/// 0755/0644 by its owner-execute bit alone.
fn create_ce_mode(mode: u32) -> u32 {
    if mode & S_IFMT == S_IFLNK {
        return S_IFLNK;
    }
    if mode & S_IFMT == 0o040000 || mode & S_IFMT == S_IFGITLINK {
        return S_IFGITLINK;
    }
    S_IFREG | if mode & 0o100 != 0 { 0o755 } else { 0o644 }
}

/// `has_symlinks` (environment.c): `core.symlinks`, true unless configured off.
fn has_symlinks(repo: Option<&gix::Repository>) -> bool {
    fn read(r: Option<&gix::Repository>) -> bool {
        crate::config::config_get_string(r, "core.symlinks")
            .as_deref()
            .map_or(true, crate::userdiff::config_bool)
    }
    match repo {
        Some(r) => read(Some(r)),
        None => read(crate::setup::discover().ok().as_ref()),
    }
}

fn trust_executable_bit(repo: Option<&gix::Repository>) -> bool {
    fn read(r: Option<&gix::Repository>) -> bool {
        crate::config::config_get_string(r, "core.fileMode")
            .as_deref()
            .map_or(true, crate::userdiff::config_bool)
    }
    match repo {
        Some(r) => read(Some(r)),
        None => read(crate::setup::discover().ok().as_ref()),
    }
}

/// `path_is_beyond_symlink_1()` (apply.c:3989-4021): walk `name`'s leading
/// directories from the longest prefix down, and answer yes as soon as one of
/// them is — or this run is about to make it — a symbolic link. A prefix this run
/// *removes* a symlink from is skipped rather than answered for, "because we may
/// see a new one created at a higher level".
fn path_is_beyond_symlink(
    name: &str,
    kept: &HashSet<String>,
    removed: &HashSet<String>,
    index: Option<&gix::index::File>,
) -> bool {
    let bytes = name.as_bytes();
    let mut len = bytes.len();
    if len == 0 {
        return false;
    }
    loop {
        // `while (--name->len && name->buf[name->len] != '/') ;`
        loop {
            len -= 1;
            if len == 0 || bytes[len] == b'/' {
                break;
            }
        }
        if len == 0 {
            return false;
        }
        let prefix = &name[..len];
        if kept.contains(prefix) {
            return true;
        }
        if removed.contains(prefix) {
            continue;
        }
        let is_link = match index {
            // `index_file_exists()` (apply.c:4010-4013).
            Some(index) => index
                .entry_by_path(prefix.as_bytes().as_bstr())
                .is_some_and(|e| e.mode.bits() & S_IFMT == S_IFLNK),
            // `lstat()` (apply.c:4015-4017).
            None => std::fs::symlink_metadata(prefix)
                .is_ok_and(|m| m.file_type().is_symlink()),
        };
        if is_link {
            return true;
        }
    }
}

/// Map a patch's raw file mode to the canonical index entry mode git records
/// (`create_ce_mode`): symlink, gitlink, or a regular file normalised to
/// executable/non-executable.
fn to_index_mode(mode: u32) -> IndexMode {
    match mode & 0o170000 {
        0o120000 => IndexMode::SYMLINK,
        0o160000 => IndexMode::COMMIT,
        _ if mode & 0o111 != 0 => IndexMode::FILE_EXECUTABLE,
        _ => IndexMode::FILE,
    }
}

/// Why `check_patch()` gave up on a patch.
enum Refusal {
    /// -1: reported, and the remaining patches are still looked at.
    Rejected,
    /// -128: reported, and the run ends there.
    Fatal,
    /// A `die()`.
    Die(anyhow::Error),
}

impl From<anyhow::Error> for Refusal {
    fn from(e: anyhow::Error) -> Self {
        Refusal::Die(e)
    }
}

/// A path's entry in `state->fn_table` (apply.c:3419-3495).
enum FnEntry {
    /// `PATH_TO_BE_DELETED`: a patch of this input deletes it or renames it away.
    ToBeDeleted,
    /// `PATH_WAS_DELETED`: that patch has been checked.
    WasDeleted,
    /// A patch already checked leaves these contents there.
    Patched { data: Vec<u8>, mode: u32 },
}

/// The stages of a path `--3way` left in conflict (`patch->threeway_stage`).
type Stages = [Option<ObjectId>; 3];

/// What `check_patch()` leaves in a patch it accepts, for `write_out_results()`.
struct Checked {
    data: Vec<u8>,
    /// Per hunk, whether it applied; only `--reject` leaves a `false` here.
    applied: Vec<bool>,
    stages: Option<Stages>,
}

/// The index entry and the worktree file `check_preimage()` found for the old name.
#[derive(Default)]
struct Preimage {
    entry: Option<(u32, ObjectId)>,
    meta: Option<std::fs::Metadata>,
}

/// The worktree as `try_create_file()` writes it.
struct Worktree<'a> {
    repo: Option<&'a gix::Repository>,
    /// `core.symlinks`.
    symlinks: bool,
    /// Built by the first file that needs it; `Some(None)` outside a work tree.
    smudge: Option<Option<gix::filter::Pipeline<'a>>>,
}

/// How `try_create_file()` fails: 1 with `errno` set, or -1 once it has reported why.
enum CreateError {
    Errno(std::io::Error),
    Reported(String),
}

impl Worktree<'_> {
    /// `convert_to_working_tree()`: eol, working-tree-encoding and the smudge filter.
    fn convert(&mut self, path: &str, data: &[u8]) -> Result<Option<Vec<u8>>> {
        // git has no attributes for a path outside the worktree.
        if path.starts_with('/') || path.split('/').any(|component| component == "..") {
            return Ok(None);
        }
        let repo = self.repo;
        let pipeline = self.smudge.get_or_insert_with(|| {
            let repo = repo?;
            repo.workdir()?;
            let index = crate::index_open::or_empty(repo).ok()?;
            let source = gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping;
            let cache = repo.attributes_only(&index, source).ok()?;
            gix::filter::Pipeline::new(repo, cache.detach()).ok()
        });
        let Some(pipeline) = pipeline else { return Ok(None) };
        let mut converted = pipeline.convert_to_worktree(
            data,
            path.as_bytes().as_bstr(),
            gix::filter::plumbing::driver::apply::Delay::Forbid,
        )?;
        let mut buf = Vec::new();
        std::io::copy(&mut converted, &mut buf)?;
        Ok(Some(buf))
    }

    /// `try_create_file()` (apply.c:4513-4551).
    fn try_create_file(&mut self, path: &str, mode: u32, data: &[u8]) -> Result<std::result::Result<(), CreateError>> {
        use std::io::Write;
        let errno = |r: std::io::Result<()>| Ok(r.map_err(CreateError::Errno));
        if mode & S_IFMT == S_IFGITLINK {
            if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
                return Ok(Ok(()));
            }
            return errno(std::fs::create_dir(path));
        }
        #[cfg(unix)]
        if self.symlinks && mode & S_IFMT == S_IFLNK {
            // The target is a C string.
            let target = data.split(|&b| b == 0).next().unwrap_or_default();
            return errno(std::os::unix::fs::symlink(gix::path::from_byte_slice(target), path));
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, if mode & 0o100 != 0 { 0o777 } else { 0o666 });
        let mut file = match options.open(path) {
            Ok(file) => file,
            Err(e) => return errno(Err(e)),
        };
        let converted = self.convert(path, data)?;
        Ok(file.write_all(converted.as_deref().unwrap_or(data)).map_err(|e| {
            CreateError::Reported(format!("failed to write to '{path}': {}", crate::external::strerror(&e)))
        }))
    }

    /// `create_one_file()` (apply.c:4562-4650). The inner `Err` is the message it fails with.
    ///
    /// "We optimistically assume that the directories exist"; when something sits at the path, the
    /// file is written beside it as `<path>~<pid>` and renamed over it.
    fn create_one_file(&mut self, path: &str, mode: u32, data: &[u8]) -> Result<std::result::Result<(), String>> {
        use std::io::ErrorKind;
        let mut errno = match self.try_create_file(path, mode, data)? {
            Ok(()) => return Ok(Ok(())),
            Err(CreateError::Reported(message)) => return Ok(Err(message)),
            Err(CreateError::Errno(e)) => e,
        };
        if errno.kind() == ErrorKind::NotFound {
            // "if (safe_create_leading_directories_no_share(path)) return 0;"
            if crate::path::safe_create_leading_directories(path).is_err() {
                return Ok(Ok(()));
            }
            errno = match self.try_create_file(path, mode, data)? {
                Ok(()) => return Ok(Ok(())),
                Err(CreateError::Reported(message)) => return Ok(Err(message)),
                Err(CreateError::Errno(e)) => e,
            };
        }
        let mut exists = errno.kind() == ErrorKind::AlreadyExists;
        if exists || errno.raw_os_error() == Some(libc::EACCES) {
            // "We may be trying to create a file where a directory used to be." A call that
            // fails here leaves its own errno behind.
            let gone = std::fs::symlink_metadata(path)
                .and_then(|meta| if meta.is_dir() { std::fs::remove_dir(path) } else { Ok(()) });
            match gone {
                Ok(()) => exists = true,
                Err(e) => {
                    exists = e.kind() == ErrorKind::AlreadyExists;
                    errno = e;
                }
            }
        }
        if exists {
            for nr in std::process::id().. {
                let beside = format!("{path}~{nr}");
                match self.try_create_file(&beside, mode, data)? {
                    Ok(()) => match std::fs::rename(&beside, path) {
                        Ok(()) => return Ok(Ok(())),
                        Err(e) => {
                            let _ = std::fs::remove_file(&beside);
                            errno = e;
                            break;
                        }
                    },
                    Err(CreateError::Reported(message)) => return Ok(Err(message)),
                    Err(CreateError::Errno(e)) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(CreateError::Errno(e)) => {
                        errno = e;
                        break;
                    }
                }
            }
        }
        Ok(Err(format!(
            "unable to write file '{path}' mode {mode:o}: {}",
            crate::external::strerror(&errno)
        )))
    }
}

/// `is_missing_file_error()`: nothing is there, or a leading component is not a directory.
fn is_missing_file_error(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR))
}

/// The worktree half of `remove_file()` (apply.c:4448-4452): `remove_or_warn()`, and when it took
/// the file away and `rmdir_empty` asks for it, `remove_path()`'s removal of the directories that
/// leaves empty, up to the one the command was started in (dir.c:3525-3545).
fn remove_worktree_file(path: &str, mode: u32, rmdir_empty: bool, original_cwd: &str, quiet: bool) {
    let (op, removed) = if mode & S_IFMT == S_IFGITLINK {
        ("rmdir", std::fs::remove_dir(path))
    } else {
        ("unlink", std::fs::remove_file(path))
    };
    if let Err(e) = removed {
        if !is_missing_file_error(&e) {
            err(quiet, &format!("warning: unable to {op} '{path}': {}", crate::external::strerror(&e)));
        }
        return;
    }
    let mut dir = path;
    while let Some((parent, _)) = dir.rsplit_once('/').filter(|_| rmdir_empty) {
        if parent == original_cwd || std::fs::remove_dir(parent).is_err() {
            break;
        }
        dir = parent;
    }
}

/// `check_to_create()`'s answers (apply.c:3937-3939).
#[derive(Clone, Copy)]
enum Exists {
    InIndex,
    InIndexAsIta,
    InWorktree,
}

/// `check_patch_list()` (apply.c:4176-4194) and everything below it: the state one input's patches
/// share while they are checked and applied in core.
struct Checker<'a> {
    o: &'a Opts,
    repo: Option<&'a gix::Repository>,
    /// `state->repo->index`, under `state->check_index`.
    index: Option<&'a mut gix::index::File>,
    worktree: Worktree<'a>,
    trust_exec: bool,
    fn_table: HashMap<String, FnEntry>,
    kept_symlinks: HashSet<String>,
    removed_symlinks: HashSet<String>,
    /// `convert_to_git()` for a worktree preimage, built on demand: an `autocrlf` rule depends on
    /// whether the patch's own preimage is CRLF (`CONV_EOL_KEEP_CRLF` against `CONV_EOL_RENORMALIZE`).
    filters: [Option<super::convert_to_git::WorktreeFilter>; 2],
    spans: &'a InputSpans,
}

impl Checker<'_> {
    /// `return error(...)`.
    fn refuse<T>(&self, message: std::fmt::Arguments<'_>) -> std::result::Result<T, Refusal> {
        err(self.o.quiet(), &format!("error: {message}"));
        Err(Refusal::Rejected)
    }

    /// `prepare_symlink_changes()` and `prepare_fn_table()`.
    fn prepare(&mut self, patches: &[Patch]) {
        for p in patches {
            if let Some(old) = &p.old_name {
                if is_symlink_mode(p.old_mode) && (p.is_rename || p.is_delete || maybe_delete(p)) {
                    self.removed_symlinks.insert(old.clone());
                }
                if p.new_name.is_none() || p.is_rename {
                    self.fn_table.insert(old.clone(), FnEntry::ToBeDeleted);
                }
            }
            if let Some(new) = p.new_name.as_ref().filter(|_| is_symlink_mode(p.new_mode)) {
                self.kept_symlinks.insert(new.clone());
            }
        }
    }

    /// `previous_patch()` (apply.c:3510-3531): what an earlier patch of this input made of the old
    /// name. A rename or copy does not depend on the order, so it never asks.
    fn previous(&self, p: &Patch) -> std::result::Result<Option<(&[u8], u32)>, Refusal> {
        let Some(old) = p.old_name.as_deref().filter(|_| !p.is_copy && !p.is_rename) else {
            return Ok(None);
        };
        match self.fn_table.get(old) {
            None | Some(FnEntry::ToBeDeleted) => Ok(None),
            Some(FnEntry::WasDeleted) => self.refuse(format_args!("path {old} has been renamed/deleted")),
            Some(FnEntry::Patched { data, mode }) => Ok(Some((data, *mode))),
        }
    }

    fn entry_position(&self, path: &str) -> Option<usize> {
        self.index
            .as_deref()?
            .entry_index_by_path_and_stage(path.as_bytes().as_bstr(), gix::index::entry::Stage::Unconflicted)
    }

    fn entry_at(&self, pos: usize) -> (u32, ObjectId) {
        let entry = &self.index.as_deref().expect("a position came from the index").entries()[pos];
        (entry.mode.bits(), entry.id)
    }

    /// `checkout_target()` (apply.c:3497-3508): write the entry out, and take its stat data.
    fn checkout_target(&mut self, pos: usize, path: &str) -> std::result::Result<std::fs::Metadata, Refusal> {
        let (mode, id) = self.entry_at(pos);
        let data = self.read_blob_object(mode, id).unwrap_or_default();
        let _ = crate::path::safe_create_leading_directories(path);
        let written = self.worktree.try_create_file(path, mode, &data)?;
        let meta = std::fs::symlink_metadata(path);
        let stat = gix::index::fs::Metadata::from_path_no_follow(Path::new(path))
            .ok()
            .and_then(|meta| Stat::from_fs(&meta).ok());
        match (written, meta, stat) {
            (Ok(()), Ok(meta), Some(stat)) => {
                let index = self.index.as_deref_mut().expect("a position came from the index");
                index.entries_mut()[pos].stat = stat;
                Ok(meta)
            }
            _ => self.refuse(format_args!("cannot checkout {path}")),
        }
    }

    /// `verify_index_match()` (apply.c:3533-3544): `ie_match_stat()`, so a file whose stat data is
    /// not the entry's does not match whatever it contains.
    fn index_matches(&self, pos: usize, path: &str, meta: &std::fs::Metadata) -> bool {
        let index = self.index.as_deref().expect("a position came from the index");
        let entry = &index.entries()[pos];
        if entry.mode.bits() & S_IFMT == S_IFGITLINK {
            return meta.is_dir();
        }
        crate::index_racy::ie_match_stat_unchanged_ignoring_valid(
            index,
            entry,
            Path::new(path),
            self.repo.and_then(|repo| repo.stat_options().ok()).unwrap_or_default(),
            self.trust_exec,
            self.worktree.symlinks,
        )
    }

    /// `check_preimage()` (apply.c:3855-3934): find what the patch modifies or deletes, refuse
    /// local modifications to it, and settle the modes. A traditional patch that may be a creation
    /// becomes one when there is nothing at the name.
    fn check_preimage(&mut self, p: &mut Patch) -> std::result::Result<Preimage, Refusal> {
        let Some(old) = p.old_name.clone() else {
            return Ok(Preimage::default());
        };
        let maybe_new = maybe_new(p);
        let previous = self.previous(p)?.map(|(_, mode)| mode);
        let mut meta = None;
        if previous.is_none() && !self.o.cached {
            match std::fs::symlink_metadata(&old) {
                Ok(found) => meta = Some(found),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return self.refuse(format_args!("{old}: {}", crate::external::strerror(&e))),
            }
        }
        let missing = previous.is_none() && !self.o.cached && meta.is_none();
        let is_new = |p: &mut Patch| {
            p.is_new = true;
            p.old_name = None;
            Ok(Preimage::default())
        };
        let mut entry = None;
        if self.index.is_some() && previous.is_none() {
            let Some(pos) = self.entry_position(&old) else {
                if maybe_new {
                    return is_new(p);
                }
                return self.refuse(format_args!("{old}: does not exist in index"));
            };
            if missing {
                meta = Some(self.checkout_target(pos, &old)?);
            }
            if meta.as_ref().is_some_and(|meta| !self.index_matches(pos, &old, meta)) {
                return self.refuse(format_args!("{old}: does not match index"));
            }
            entry = Some(self.entry_at(pos));
        } else if missing {
            if maybe_new {
                return is_new(p);
            }
            return self.refuse(format_args!("{old}: No such file or directory"));
        }

        let entry_mode = entry.map(|(mode, _)| mode);
        let st_mode = match (previous, &meta) {
            (Some(mode), _) => mode,
            (None, None) => entry_mode.unwrap_or(0),
            (None, Some(meta)) => {
                use std::os::unix::fs::MetadataExt;
                let raw = meta.mode();
                match entry_mode {
                    _ if raw & S_IFMT != S_IFREG => create_ce_mode(raw),
                    // `ce_mode_from_stat()` without `core.symlinks`.
                    Some(mode) if !self.worktree.symlinks && mode & S_IFMT == S_IFLNK => mode,
                    _ if self.trust_exec => create_ce_mode(raw),
                    Some(mode) => mode,
                    None => p.old_mode.unwrap_or(0),
                }
            }
        };
        let old_mode = *p.old_mode.get_or_insert(st_mode);
        if (st_mode ^ old_mode) & S_IFMT != 0 {
            return self.refuse(format_args!("{old}: wrong type"));
        }
        if st_mode != old_mode {
            err(self.o.quiet(), &format!("warning: {old} has type {st_mode:o}, expected {old_mode:o}"));
        }
        if p.new_mode.is_none() && !p.is_delete && !maybe_delete(p) {
            p.new_mode = Some(st_mode);
        }
        Ok(Preimage { entry, meta })
    }

    /// `check_to_create()` (apply.c:3941-3985): what stands in the way of a path the patch creates.
    fn check_to_create(&self, new: &str, ok_if_exists: bool) -> std::result::Result<Option<Exists>, Refusal> {
        if !ok_if_exists || !self.o.cached {
            if let Some(pos) = self.entry_position(new) {
                let index = self.index.as_deref().expect("a position came from the index");
                let ita = index.entries()[pos].flags.contains(Flags::INTENT_TO_ADD);
                // "allow ITA, as they do not yet exist in the index"
                if !ok_if_exists && !ita {
                    return Ok(Some(Exists::InIndex));
                }
                // "ITA entries can never match working tree files"
                if !self.o.cached && ita {
                    return Ok(Some(Exists::InIndexAsIta));
                }
            }
        }
        if self.o.cached {
            return Ok(None);
        }
        match std::fs::symlink_metadata(new) {
            Ok(meta) if meta.is_dir() || ok_if_exists => Ok(None),
            // A leading symlink this patch removes may still point at a place that has the path.
            Ok(_) if beyond_worktree_symlink(new) => Ok(None),
            Ok(_) => Ok(Some(Exists::InWorktree)),
            Err(e) if is_missing_file_error(&e) => Ok(None),
            Err(e) => self.refuse(format_args!("{new}: {}", crate::external::strerror(&e))),
        }
    }

    /// `read_blob_object()` (apply.c:3392-3410).
    fn read_blob_object(&self, mode: u32, id: ObjectId) -> Option<Vec<u8>> {
        if mode & S_IFMT == S_IFGITLINK {
            return Some(format!("Subproject commit {id}\n").into_bytes());
        }
        Some(self.repo?.find_object(id).ok()?.detach().data)
    }

    /// `read_old_data()` (apply.c:2413-2439).
    fn read_old_data(&mut self, p: &Patch, name: &str, meta: &std::fs::Metadata) -> std::result::Result<Vec<u8>, Refusal> {
        if meta.file_type().is_symlink() {
            return match std::fs::read_link(name) {
                Ok(target) => Ok(gix::path::into_bstr(target).into_owned().into()),
                Err(_) => self.refuse(format_args!("unable to read symlink {name}")),
            };
        }
        if !meta.is_file() {
            return Err(Refusal::Rejected);
        }
        let Ok(bytes) = std::fs::read(name) else {
            return self.refuse(format_args!("unable to open or read {name}"));
        };
        let Some(repo) = self.repo.filter(|repo| repo.workdir().is_some()) else {
            return Ok(bytes);
        };
        // `patch->crlf_in_old`.
        let keep_crlf = patch_ws_rule(p, 0) & super::diff_color::WS_CR_AT_EOL != 0;
        let slot = &mut self.filters[usize::from(keep_crlf)];
        if slot.is_none() {
            *slot = super::convert_to_git::WorktreeFilter::for_apply_preimage(repo, keep_crlf).ok();
        }
        let converted = slot.as_mut().and_then(|filter| filter.convert(repo, Path::new(name), &bytes).ok());
        Ok(converted.unwrap_or(bytes))
    }

    /// `load_patch_target()` (apply.c:3548-3573). `None` is `SUBMODULE_PATCH_WITHOUT_INDEX`.
    fn load_patch_target(
        &mut self,
        p: &Patch,
        pre: &Preimage,
        name: Option<&str>,
        expected_mode: u32,
    ) -> std::result::Result<Option<Vec<u8>>, Refusal> {
        if self.index.is_some() {
            let Some((mode, id)) = pre.entry else {
                return Ok(Some(Vec::new()));
            };
            return match self.read_blob_object(mode, id) {
                Some(data) => Ok(Some(data)),
                None => self.refuse(format_args!("failed to read {}", name.unwrap_or("(null)"))),
            };
        }
        let (Some(name), Some(meta)) = (name, &pre.meta) else {
            return Ok(Some(Vec::new()));
        };
        if expected_mode & S_IFMT == S_IFGITLINK {
            return Ok(None);
        }
        if beyond_worktree_symlink(name) {
            return self.refuse(format_args!("reading from '{name}' beyond a symbolic link"));
        }
        match self.read_old_data(p, name, meta) {
            Err(Refusal::Rejected) => self.refuse(format_args!("failed to read {name}")),
            read => read.map(Some),
        }
    }

    /// `load_preimage()` (apply.c:3582-3622).
    fn load_preimage(&mut self, p: &mut Patch, pre: &Preimage) -> std::result::Result<Vec<u8>, Refusal> {
        if let Some((data, _)) = self.previous(p)? {
            return Ok(data.to_vec());
        }
        match self.load_patch_target(p, pre, p.old_name.as_deref(), p.old_mode.unwrap_or(0))? {
            Some(data) => Ok(data),
            // "There is no way to apply subproject patch without looking at the index."
            None => {
                p.hunks.clear();
                Ok(Vec::new())
            }
        }
    }

    /// `load_current()` (apply.c:3689-3726): what is now at the name an add/add merge creates.
    fn load_current(&mut self, p: &Patch, new: &str) -> std::result::Result<Vec<u8>, Refusal> {
        let Some(pos) = self.entry_position(new) else {
            return self.refuse(format_args!("{new}: does not exist in index"));
        };
        let meta = match std::fs::symlink_metadata(new) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.checkout_target(pos, new)?,
            Err(e) => return self.refuse(format_args!("{new}: {}", crate::external::strerror(&e))),
        };
        if !self.index_matches(pos, new, &meta) {
            return self.refuse(format_args!("{new}: does not match index"));
        }
        let current = Preimage { entry: Some(self.entry_at(pos)), meta: Some(meta) };
        let loaded = self.load_patch_target(p, &current, Some(new), p.new_mode.unwrap_or(0))?;
        loaded.ok_or(Refusal::Rejected)
    }

    /// `apply_fragments()` (apply.c:3368-3390).
    fn apply_fragments(
        &self,
        image: Vec<u8>,
        p: &Patch,
        rule: u32,
        ws: &mut WsState,
    ) -> std::result::Result<(Vec<u8>, Vec<bool>), Refusal> {
        if p.binary {
            return match rebuild_binary(self.repo, p, &image, self.o.reverse) {
                Ok(data) => Ok((data, Vec::new())),
                Err(message) => self.refuse(format_args!("{message}")),
            };
        }
        let label = p.old_name.as_deref().or(p.new_name.as_deref()).unwrap_or_default();
        let mut lines: Vec<Vec<u8>> = split_lines(&image).into_iter().map(<[u8]>::to_vec).collect();
        match apply_hunks(&mut lines, p, rule, label, self.spans, ws, self.o) {
            Ok(applied) => Ok((lines.concat(), applied)),
            Err(()) => Err(Refusal::Rejected),
        }
    }

    /// `try_threeway()` (apply.c:3728-3813): merge the file the patch was made for, patched, with
    /// the file there is. `direct` is `patch->direct_to_threeway`, an add/add.
    fn try_threeway(
        &mut self,
        p: &mut Patch,
        pre: &Preimage,
        direct: bool,
        rule: u32,
        ws: &mut WsState,
    ) -> std::result::Result<(Vec<u8>, Option<Stages>), Refusal> {
        let gitlink = |m: Option<u32>| m.is_some_and(|m| m & S_IFMT == S_IFGITLINK);
        // "No point falling back to 3-way merge in these cases"
        if p.is_delete
            || maybe_delete(p)
            || gitlink(p.old_mode)
            || gitlink(p.new_mode)
            || (p.is_new && !direct)
            || (p.is_rename && p.added == 0 && p.deleted == 0)
        {
            return Err(Refusal::Rejected);
        }
        let quiet = self.o.quiet();
        let repo = self.repo.expect("--3way needs a repository");
        // A failed write is reported and goes on with the id, as the C ignores what
        // `odb_write_object()` returns here.
        let write_keep_id = |data: &[u8]| {
            crate::odb_write::write_object(repo, gix::object::Kind::Blob, data).unwrap_or_else(|e| {
                err(quiet, &format!("error: {e}"));
                e.id
            })
        };
        // "Preimage the patch was prepared for"
        let (pre_id, pre_data) = if p.is_new {
            (write_keep_id(b""), Vec::new())
        } else {
            let found = p
                .preimage_id(self.o.reverse)
                .and_then(|hex| repo.rev_parse_single(hex.as_bytes().as_bstr()).ok())
                .and_then(|id| Some((id.detach(), id.object().ok()?.detach().data)));
            match found {
                Some(found) => found,
                None => {
                    return self.refuse(format_args!("repository lacks the necessary blob to perform 3-way merge."))
                }
            }
        };
        if direct {
            err(quiet, "Performing three-way merge...");
        }
        let (post_data, _) = self.apply_fragments(pre_data, p, rule, ws)?;
        let post_id = write_keep_id(&post_data);
        let (name, ours) = if p.is_new {
            let new = p.new_name.clone().unwrap_or_default();
            let ours = self.load_current(p, &new);
            (new, ours)
        } else {
            (p.old_name.clone().unwrap_or_default(), self.load_preimage(p, pre))
        };
        let ours = match ours {
            Ok(ours) => ours,
            Err(Refusal::Rejected) => {
                return self.refuse(format_args!("cannot read the current contents of '{name}'"))
            }
            Err(refusal) => return Err(refusal),
        };
        let our_id = write_keep_id(&ours);
        let path = p.new_name.clone().unwrap_or_default();
        let (data, clean) = three_way_merge(repo, &path, pre_id, our_id, post_id, self.o)?;
        let how = if clean { "cleanly" } else { "with conflicts" };
        err(quiet, &format!("Applied patch to '{path}' {how}."));
        let base = (!p.is_new).then_some(pre_id);
        Ok((data, (!clean).then_some([base, Some(our_id), Some(post_id)])))
    }

    /// `check_patch()` (apply.c:4070-4174), with `apply_data()` (apply.c:3815-3842): check and
    /// apply the patch in core.
    fn check_patch(&mut self, p: &mut Patch, rule: u32, ws: &mut WsState) -> std::result::Result<Checked, Refusal> {
        let name = p.old_name.clone().or_else(|| p.new_name.clone()).unwrap_or_default();
        let pre = self.check_preimage(p)?;

        // A path an earlier patch deleted, or a later one will, may still be there.
        let ok_if_exists = p
            .new_name
            .as_ref()
            .and_then(|new| self.fn_table.get(new))
            .is_some_and(|entry| matches!(entry, FnEntry::WasDeleted | FnEntry::ToBeDeleted));
        let mut direct = false;
        if let Some(new) = p.new_name.clone().filter(|_| p.is_new || p.is_rename || p.is_copy) {
            match self.check_to_create(&new, ok_if_exists) {
                Ok(None) => {}
                Err(Refusal::Rejected) | Ok(Some(_)) if self.o.three_way => direct = true,
                Ok(Some(Exists::InIndex)) => return self.refuse(format_args!("{new}: already exists in index")),
                Ok(Some(Exists::InIndexAsIta)) => return self.refuse(format_args!("{new}: does not match index")),
                Ok(Some(Exists::InWorktree)) => {
                    return self.refuse(format_args!("{new}: already exists in working directory"))
                }
                Err(refusal) => return Err(refusal),
            }
            if p.new_mode.is_none() {
                p.new_mode = if p.is_new { Some(S_IFREG | 0o644) } else { p.old_mode };
            }
        }
        if let (Some(new), Some(old)) = (&p.new_name, &p.old_name) {
            let old_mode = p.old_mode.unwrap_or(0);
            let new_mode = *p.new_mode.get_or_insert(old_mode);
            if (old_mode ^ new_mode) & S_IFMT != 0 {
                let of = if old == new { String::new() } else { format!(" of {old}") };
                return self.refuse(format_args!(
                    "new mode ({new_mode:o}) of {new} does not match old mode ({old_mode:o}){of}"
                ));
            }
        }

        if !self.o.unsafe_paths {
            if let Some(bad) = check_unsafe_path(p) {
                err(self.o.quiet(), &format!("error: invalid path '{bad}'"));
                return Err(Refusal::Fatal);
            }
        }

        // Reading or deleting beyond a symlink is `load_patch_target()`'s to refuse; this keeps
        // the result from being deposited there.
        if let Some(new) = p.new_name.as_deref().filter(|_| !p.is_delete && !maybe_delete(p)) {
            if self.is_beyond_symlink(new) {
                return self.refuse(format_args!("affected file '{new}' is beyond a symbolic link"));
            }
        }

        match self.apply_data(p, &pre, direct, rule, ws) {
            Err(Refusal::Rejected) => self.refuse(format_args!("{name}: patch does not apply")),
            applied => applied,
        }
    }

    fn apply_data(
        &mut self,
        p: &mut Patch,
        pre: &Preimage,
        direct: bool,
        rule: u32,
        ws: &mut WsState,
    ) -> std::result::Result<Checked, Refusal> {
        let image = self.load_preimage(p, pre)?;
        let merged = if self.o.three_way {
            match self.try_threeway(p, pre, direct, rule, ws) {
                Err(Refusal::Rejected) if direct => return Err(Refusal::Rejected),
                Err(Refusal::Rejected) => {
                    err(self.o.quiet(), "Falling back to direct application...");
                    None
                }
                merged => Some(merged?),
            }
        } else {
            None
        };
        let checked = match merged {
            Some((data, stages)) => Checked { data, applied: Vec::new(), stages },
            None => {
                let (data, applied) = self.apply_fragments(image, p, rule, ws)?;
                Checked { data, applied, stages: None }
            }
        };

        // `add_to_fn_table()`.
        if let Some(new) = &p.new_name {
            let patched = FnEntry::Patched { data: checked.data.clone(), mode: p.new_mode.unwrap_or(0) };
            self.fn_table.insert(new.clone(), patched);
        }
        if let Some(old) = p.old_name.as_ref().filter(|_| p.new_name.is_none() || p.is_rename) {
            self.fn_table.insert(old.clone(), FnEntry::WasDeleted);
        }
        if p.is_delete && !checked.data.is_empty() {
            return self.refuse(format_args!("removal patch leaves file contents"));
        }
        Ok(checked)
    }

    fn is_beyond_symlink(&self, path: &str) -> bool {
        path_is_beyond_symlink(path, &self.kept_symlinks, &self.removed_symlinks, self.index.as_deref())
    }
}

/// `has_symlink_leading_path()` from the top of the worktree, which is the current directory.
fn beyond_worktree_symlink(path: &str) -> bool {
    super::check_ignore::has_symlink_leading_path(Path::new(""), path.as_bytes().as_bstr())
}

/// `write_out_one_reject()` (apply.c:4729-4815) for a patch some hunk of which was rejected: say
/// which, and leave those in `<path>.rej`.
fn write_out_one_reject(p: &Patch, applied: &[bool], quiet: bool) {
    use std::io::Write;
    let rejects = applied.iter().filter(|&&ok| !ok).count();
    let noun = if rejects == 1 { "reject" } else { "rejects" };
    err(quiet, &format!("Applying patch {} with {rejects} {noun}...", say_patch_name(p)));

    let new = p.new_name.as_deref().unwrap_or_default();
    let name = format!("{new}.rej");
    let create = || std::fs::OpenOptions::new().write(true).create_new(true).open(&name);
    let cannot = |what: &str, e: std::io::Error| {
        err(quiet, &format!("error: cannot {what}: {}", crate::external::strerror(&e)));
    };
    let mut file = match create() {
        Ok(file) => file,
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return cannot(&format!("open {name}"), e),
        Err(_) => {
            if let Err(e) = std::fs::remove_file(&name) {
                return cannot(&format!("unlink '{name}'"), e);
            }
            match create() {
                Ok(file) => file,
                Err(e) => return cannot(&format!("open {name}"), e),
            }
        }
    };
    let mut body = format!("diff a/{new} b/{new}\t(rejected hunks)\n").into_bytes();
    for (nth, (hunk, ok)) in p.hunks.iter().zip(applied).enumerate() {
        if *ok {
            err(quiet, &format!("Hunk #{} applied cleanly.", nth + 1));
            continue;
        }
        err(quiet, &format!("Rejected hunk #{}.", nth + 1));
        body.extend_from_slice(&hunk.raw);
        if hunk.raw.last() != Some(&b'\n') {
            body.push(b'\n');
        }
    }
    let _ = file.write_all(&body);
}

/// A single file's patch: the extended header facts plus its hunks.
struct Patch {
    old_name: Option<String>, // None once normalised => creation
    new_name: Option<String>, // None once normalised => deletion
    old_mode: Option<u32>,    // pre-image mode, for the summary's `mode change` line
    new_mode: Option<u32>,
    is_new: bool,
    is_delete: bool,
    is_rename: bool,
    /// `patch->is_copy`: a `copy from`/`copy to` header pair. The post-image is
    /// created exactly as a rename's is, and the *source is left in place* — which
    /// is the only difference between the two on the write side.
    is_copy: bool,
    binary: bool,
    /// The `GIT binary patch` payloads, forward first and the reverse second when the
    /// patch carries one (`--binary` writes both). `None` for a `Binary files … differ`
    /// stub, which carries no data at all.
    binary_forward: Option<BinaryPayload>,
    binary_reverse: Option<BinaryPayload>,
    /// The two ids of the `index <old>..<new>` line, when it carried them in full.
    /// A binary patch is only applied when they are there: git needs them to check
    /// that the pre-image is the one the payload was made against.
    index_old: Option<String>,
    index_new: Option<String>,
    score: u32, // `similarity`/`dissimilarity index N%`: the summary's rename, copy and rewrite `(N%)`
    /// `patch->is_toplevel_relative`: set by `parse_git_header()` (apply.c:1457) for
    /// a `diff --git` patch, whose names are already relative to the worktree root.
    /// A traditional `---`/`+++` diff leaves it clear (apply.c:1596) and its names
    /// are read as relative to the directory `git apply` was invoked from, so
    /// [`prefix_patch`] prepends the prefix to them.
    is_toplevel_relative: bool,
    hunks: Vec<Hunk>,
    added: usize,
    deleted: usize,
}

impl Patch {
    /// `patch->old_oid_prefix`: the id of the blob the patch was written against,
    /// which the 3-way merge uses as its common ancestor.
    ///
    /// `reverse_patches()` swaps the pair along with everything else it reverses.
    /// [`Patch::reverse`] leaves `index_old`/`index_new` in file order because the
    /// binary payload they are checked against is not swapped either, so under
    /// `-R` the pre-image id is the one written second.
    fn preimage_id(&self, reversed: bool) -> Option<&String> {
        if reversed {
            self.index_new.as_ref()
        } else {
            self.index_old.as_ref()
        }
    }

    /// `-R`: swap the two images, so the patch undoes itself.
    fn reverse(&mut self) {
        std::mem::swap(&mut self.old_name, &mut self.new_name);
        // A reversal swaps the two sides' modes too, so a reversed creation's
        // `new file mode` becomes the deletion's `deleted file mode`, and a
        // reversed mode change inverts — but only `if (p->new_mode ||
        // p->is_delete)` (apply.c:2348-2349): an `index` line's mode alone stays
        // the pre-image's. Context lines are direction-neutral, so `h.context`
        // (used by --no-add) is left as is.
        if self.new_mode.is_some() || self.is_delete {
            std::mem::swap(&mut self.old_mode, &mut self.new_mode);
        }
        std::mem::swap(&mut self.is_new, &mut self.is_delete);
        std::mem::swap(&mut self.added, &mut self.deleted);
        for h in &mut self.hunks {
            std::mem::swap(&mut h.pre, &mut h.post);
            std::mem::swap(&mut h.pre_common, &mut h.post_common);
            std::mem::swap(&mut h.old_pos, &mut h.new_pos);
            // The stored index into `pre`/`post` stays right because the two images
            // just traded places; only which side a body line belongs to inverts.
            // This is what `parse_fragment()` expresses as the `apply_in_reverse`
            // tests around `check_old_for_crlf()`/`check_whitespace()`
            // (apply.c:1855-1869): under `-R` it is the `-` lines that get the
            // whitespace check and the `+` lines that can relax it.
            for (_, marker, _) in &mut h.body {
                *marker = match *marker {
                    b'-' => b'+',
                    b'+' => b'-',
                    m => m,
                };
            }
        }
    }
}

/// One `@@` fragment. `pre`/`post` hold whole lines *including* their trailing
/// newline (absent on a line marked `\ No newline at end of file`), matching how
/// git's `struct image` stores them so the EOF-newline distinction falls out of
/// plain byte comparison.
#[derive(Clone)]
struct Hunk {
    old_pos: usize,
    new_pos: usize,
    pre: Vec<Vec<u8>>,
    /// `LINE_COMMON` on the pre-image: which of `pre`'s lines are context rather
    /// than deletions, so a relaxed match can pair them with the post-image's
    /// context lines the way `update_pre_post_images()` does.
    pre_common: Vec<bool>,
    post: Vec<Vec<u8>>,
    /// `LINE_COMMON` on the post-image: which of `post`'s lines are context rather
    /// than additions.
    post_common: Vec<bool>,
    /// The fragment's body lines in the order `parse_fragment()` (apply.c:1802) walks
    /// them, which is the order both whitespace passes depend on: `(index into the
    /// input, the `' '`/`'-'`/`'+'` marker, index into `pre` for the
    /// first two and into `post` for the last)`.
    ///
    /// The input index is what the whitespace check reports against
    /// (`<patch>:<line>: …`); the *order* is what makes `check_old_for_crlf()`
    /// (apply.c:1716) observable, since it only relaxes the lines that come after it.
    body: Vec<(usize, u8, usize)>,
    context: Vec<Vec<u8>>, // the context lines only, spliced in for --no-add
    raw: Vec<u8>,          // the fragment's verbatim text (header + body) for *.rej
    trailing: usize,       // trailing context lines; 0 means the hunk must match at EOF
    leading: usize,        // leading context lines, for `-C<n>` context reduction
    /// `--inaccurate-eof` took the newline off the last line of both images
    /// (apply.c:3099-3106), so the pre-image's last line has to match the file's as
    /// a prefix rather than in full — which is how git's flat-buffer `memcmp`
    /// compares it once the recorded length has shrunk.
    eof_fudge: bool,
}

// ---------------------------------------------------------------------------
// hunk placement — port of apply.c:find_pos / match_fragment
// ---------------------------------------------------------------------------

/// `apply_fragments()` (apply.c:3368-3390) for a text patch: place every hunk of `p` in `image`.
/// `label` is the name the diagnostics use, `rule` the patch's whitespace rule. The result says per
/// hunk whether it applied, which only `--reject` ever sees as `false`; `Err` is a hunk that did
/// not apply without it.
#[allow(clippy::too_many_arguments)]
fn apply_hunks(
    image: &mut Vec<Vec<u8>>,
    p: &Patch,
    rule: u32,
    label: &str,
    spans: &InputSpans,
    ws: &mut WsState,
    o: &Opts,
) -> Result<Vec<bool>, ()> {
    use super::diff_color::WS_BLANK_AT_EOF;
    let v = verbosity(o);
    let fix = ws.action == WsAction::Fix;
    let mut applied = Vec::with_capacity(p.hunks.len());
    // `LINE_PATCHED`: an image line an earlier hunk of this patch wrote, which no
    // later hunk may match unless `--allow-overlap` is given.
    let mut patched: Vec<bool> = vec![false; image.len()];
    for (idx, h) in p.hunks.iter().enumerate() {
        let (new_blank_lines, first_blank) = new_blank_lines_at_end(h, o.no_add);
        let mut h = h.clone();
        if fix && ws.errors > 0 && !o.no_add {
            for (line, _) in h.post.iter_mut().zip(&h.post_common).filter(|(_, &common)| !common) {
                let (fixed_line, fixed) = ws_fix_copy(line, rule);
                *line = fixed_line;
                ws.applied_after_fixing += usize::from(fixed);
            }
        }
        let Some(mut placed) = place_hunk(
            image.as_slice(),
            &patched,
            &h,
            o.unidiff_zero,
            o.p_context,
            o.ignore_ws,
            fix.then_some(rule),
            o.allow_overlap,
        ) else {
            // `error(_("while searching for:\n%.*s"))` is a `verbosity > normal`
            // line, and it is the preimage the placement scan was looking for.
            if v.verbose {
                let pre: Vec<u8> = h.pre.concat();
                err(
                    v.quiet,
                    &format!("error: while searching for:\n{}", String::from_utf8_lossy(&pre)),
                );
            }
            err(v.quiet, &format!("error: patch failed: {label}:{}", h.old_pos));
            if !o.reject {
                return Err(());
            }
            applied.push(false);
            continue;
        };
        let mut hunk = placed.hunk.take().unwrap_or(h);
        // apply.c:3185-3204: blank lines the hunk leaves at the end of the file.
        if new_blank_lines > 0
            && hunk.pre.len() + placed.at >= image.len()
            && rule & WS_BLANK_AT_EOF != 0
            && ws.action != WsAction::Silent
        {
            ws.record(WS_BLANK_AT_EOF, b"+", spans.location(first_blank));
            if fix {
                hunk.post.truncate(hunk.post.len().saturating_sub(new_blank_lines));
                hunk.post_common.truncate(hunk.post.len());
            }
            ws.stop_apply |= ws.action == WsAction::Error;
        }
        placed.report(idx + 1, v);
        let repl = replacement(image.as_slice(), placed.at, &hunk, o.no_add, o.ignore_ws);
        let written = repl.len();
        // `update_image()`: a preimage of blank lines may reach past the end of the file.
        let end = image.len().min(placed.at + hunk.pre.len());
        image.splice(placed.at..end, repl);
        patched.splice(placed.at..end, std::iter::repeat_n(!o.allow_overlap, written));
        applied.push(true);
    }
    Ok(applied)
}

/// `new_blank_lines_at_end` and `found_new_blank_lines_at_end` of `apply_one_fragment()`
/// (apply.c:3014-3110): how many blank lines the hunk adds after its last non-blank one, and the
/// input line of the first. Blank context between them does not end the run; the marker line of an
/// incomplete line does.
fn new_blank_lines_at_end(h: &Hunk, no_add: bool) -> (usize, usize) {
    let (mut count, mut first) = (0, 0);
    for &(input_idx, marker, idx) in &h.body {
        let Some(line) = (if marker == b'+' { h.post.get(idx) } else { h.pre.get(idx) }) else {
            continue;
        };
        let blank = super::diff_color::ws_blank_line(line);
        if marker == b'+' && blank && !no_add {
            if count == 0 {
                first = input_idx;
            }
            count += 1;
        } else if !(marker == b' ' && blank && !line.is_empty()) {
            count = 0;
        }
        if line.last() != Some(&b'\n') && !h.eof_fudge {
            count = 0;
        }
    }
    (count, first)
}

/// `state->apply_verbosity` for this run.
fn verbosity(o: &Opts) -> Verbosity {
    Verbosity {
        verbose: o.verbose(),
        quiet: o.quiet(),
        reverse: o.reverse,
    }
}

/// `state->apply_verbosity`, for the two progress lines the placement loop prints.
/// `--reject` raises a normal run to verbose (apply.c:164-168), which is why
/// `Hunk #N succeeded …` shows up there without `-v`.
#[derive(Clone, Copy)]
struct Verbosity {
    /// `apply_verbosity > verbosity_normal`: `-v`, or `--reject`.
    verbose: bool,
    /// `apply_verbosity <= verbosity_silent`: `-q`, which mutes even the
    /// context-reduction warning.
    quiet: bool,
    /// `state->apply_in_reverse`, which flips the sign of a reported offset.
    reverse: bool,
}

/// Where a hunk landed, and what it took to get it there.
struct Placed {
    /// The image line the pre-image matched at.
    at: usize,
    /// The trimmed form that matched, when context had to be dropped for it.
    /// `None` means the hunk applied as written.
    hunk: Option<Hunk>,
    /// git's running `pos`: where the hunk was *expected*, which the reduction
    /// loop decrements once per leading context line it drops (apply.c:3162).
    expected: isize,
    /// The context counts left on the placed form, for the reduction warning.
    leading: usize,
    trailing: usize,
    /// Whether context actually had to be dropped. `hunk` is also `Some` when the
    /// placement only needed whitespace correction, which git does not announce.
    reduced: bool,
}

impl Placed {
    /// The two lines apply.c:3194-3213 prints once a fragment has landed.
    fn report(&self, nth: usize, v: Verbosity) {
        if v.verbose && self.at as isize != self.expected {
            let offset = self.at as isize - self.expected;
            let offset = if v.reverse { -offset } else { offset };
            eprintln!(
                "Hunk #{nth} succeeded at {} (offset {offset} {}).",
                self.at + 1,
                if offset.abs() == 1 { "line" } else { "lines" }
            );
        }
        if self.reduced && !v.quiet {
            eprintln!(
                "Context reduced to ({}/{}) to apply fragment at {}",
                self.leading,
                self.trailing,
                self.at + 1
            );
        }
    }
}

/// The lines that replace the pre-image at `at`.
///
/// `update_pre_post_images()` (apply.c:2433), which `line_by_line_fuzzy_match()`
/// runs once a hunk has matched only under relaxed whitespace: the pre-image is
/// replaced by the bytes actually in the file, and every context line of the
/// post-image is re-taken from its counterpart there, in order. So a context line
/// keeps the file's whitespace rather than the patch's — only added lines come out
/// of the patch. When the two matched byte for byte this copies each line onto
/// itself, which is why it needs no separate "was the match fuzzy" flag.
fn replacement(
    image: &[Vec<u8>],
    at: usize,
    h: &Hunk,
    no_add: bool,
    ignore_ws: bool,
) -> Vec<Vec<u8>> {
    let source = if no_add { &h.context } else { &h.post };
    if !ignore_ws {
        return source.clone();
    }
    // The pre-image lines that are context, which the post-image's context lines
    // pair with one for one and in order (git's `LINE_COMMON` walk).
    let mut common = h
        .pre_common
        .iter()
        .enumerate()
        .filter(|(_, &c)| c)
        .map(|(j, _)| j);
    let mut out = Vec::with_capacity(source.len());
    for (k, line) in source.iter().enumerate() {
        // Under `--no-add` the replacement is the context lines alone, so every
        // one of them is common.
        if !no_add && !h.post_common.get(k).copied().unwrap_or(false) {
            out.push(line.clone());
            continue;
        }
        match common.next().and_then(|j| image.get(at + j)) {
            Some(file_line) => out.push(file_line.clone()),
            None => out.push(line.clone()),
        }
    }
    out
}

/// `apply_one_fragment()`'s placement loop (apply.c:3138-3170): try the hunk
/// where it says it goes, then — only when `-C<n>` allows it — first drop the
/// begin/end anchoring, and after that trim a context line off whichever end has
/// more of them, retrying each time down to that floor.
///
/// git reduces *both* ends in one pass when they are equal (`leading >= trailing`
/// takes the front, and the separate `trailing > leading` test then takes the back
/// off the already-shortened form), which is why the counts it reports can drop by
/// two at a time.
#[allow(clippy::too_many_arguments)]
fn place_hunk(
    image: &[Vec<u8>],
    patched: &[bool],
    h: &Hunk,
    unidiff_zero: bool,
    p_context: Option<usize>,
    ignore_ws: bool,
    ws_fix: Option<u32>,
    allow_overlap: bool,
) -> Option<Placed> {
    let mut cur = h.clone();
    // apply.c:3134 — `pos = frag->newpos ? (frag->newpos - 1) : 0`, which the
    // reduction loop then moves back one line for every leading context line it
    // drops. It can go negative, and `find_pos()` reads that as "start from the end
    // of the file".
    let mut expected = if h.new_pos == 0 { 0 } else { h.new_pos as isize - 1 };
    // "a hunk that is (oldpos <= 1) with or without leading context must match at
    // the beginning"; "a hunk without trailing lines must match at the end" — both
    // defeated by `--unidiff-zero`, which makes the absence of context
    // uninformative. Computed once, from the hunk as written, and dropped as a
    // whole on the first retry.
    let mut match_beginning = h.old_pos == 0 || (h.old_pos == 1 && !unidiff_zero);
    let mut match_end = !unidiff_zero && h.trailing == 0;
    // `state->p_context` is `UINT_MAX` by default, so the limit test below is
    // satisfied at once and no reduction happens unless `-C<n>` asked for one.
    let floor = p_context.unwrap_or(usize::MAX);
    loop {
        // "trust `match_end` more than `match_beginning`" under --allow-overlap (apply.c:2839-2847).
        let at_start = match_beginning && !(allow_overlap && match_end && image.len() != cur.pre.len());
        if let Some((at, fixed)) = find_pos(
            image,
            patched,
            &cur.pre,
            expected,
            at_start,
            match_end,
            ignore_ws,
            ws_fix,
            cur.eof_fudge,
        ) {
            let (leading, trailing) = (cur.leading, cur.trailing);
            let reduced = leading != h.leading || trailing != h.trailing;
            // A whitespace-corrected match replaces both images, so the placed form
            // has to travel with the hunk even when no context was dropped.
            let corrected = fixed.is_some();
            if let Some(fixed) = fixed {
                apply_ws_fixed_images(&mut cur, fixed);
            }
            return Some(Placed {
                at,
                hunk: (reduced || corrected).then_some(cur),
                expected,
                leading,
                trailing,
                reduced,
            });
        }
        // "Am I at my context limits?"
        if cur.leading <= floor && cur.trailing <= floor {
            return None;
        }
        if match_beginning || match_end {
            match_beginning = false;
            match_end = false;
            continue;
        }
        if cur.leading >= cur.trailing {
            cur.leading -= 1;
            cur.pre.remove(0);
            cur.pre_common.remove(0);
            cur.post.remove(0);
            cur.post_common.remove(0);
            if !cur.context.is_empty() {
                cur.context.remove(0);
            }
            expected -= 1;
        }
        if cur.trailing > cur.leading {
            cur.trailing -= 1;
            cur.pre.pop();
            cur.pre_common.pop();
            cur.post.pop();
            cur.post_common.pop();
            cur.context.pop();
            // `image_remove_last_line()` takes the shortened line away with
            // everything else, so what is left ends in a newline again.
            cur.eof_fudge = false;
        }
    }
}

/// [`place_hunk`] without `--allow-overlap`.
#[cfg(test)]
fn place_with_context(
    image: &[Vec<u8>],
    patched: &[bool],
    h: &Hunk,
    unidiff_zero: bool,
    p_context: Option<usize>,
    ignore_ws: bool,
    ws_fix: Option<u32>,
) -> Option<Placed> {
    place_hunk(image, patched, h, unidiff_zero, p_context, ignore_ws, ws_fix, false)
}

/// `update_pre_post_images()` (apply.c:2433-2494) for the `correct_ws_error` retry:
/// the pre-image becomes the whitespace-fixed text that matched, and every
/// `LINE_COMMON` line of the post-image takes its counterpart from it, in order. Only
/// the context lines move — an added line keeps whatever `apply_one_fragment()`
/// already made of it.
fn apply_ws_fixed_images(h: &mut Hunk, fixed: Vec<Vec<u8>>) {
    h.pre = fixed;
    let common: Vec<Vec<u8>> = h
        .pre
        .iter()
        .zip(&h.pre_common)
        .filter(|(_, &c)| c)
        .map(|(line, _)| line.clone())
        .collect();
    let mut next = common.iter();
    for (k, line) in h.post.iter_mut().enumerate() {
        if h.post_common.get(k).copied().unwrap_or(false) {
            if let Some(fixed) = next.next() {
                *line = fixed.clone();
            }
        }
    }
    // `--no-add` builds the post-image out of the context lines alone, so they are
    // the same lines and take the same fix.
    for (k, line) in h.context.iter_mut().enumerate() {
        if let Some(fixed) = common.get(k) {
            *line = fixed.clone();
        }
    }
}

/// Locate `pre` in `image`, starting at `line` and walking outward one line at a
/// time, alternating backwards then forwards exactly as git does (so a patch
/// that could land in two places lands where git lands it).
fn find_pos(
    image: &[Vec<u8>],
    patched: &[bool],
    pre: &[Vec<u8>],
    start: isize,
    match_beginning: bool,
    match_end: bool,
    ignore_ws: bool,
    ws_fix: Option<u32>,
    eof_fudge: bool,
) -> Option<(usize, Option<Vec<Vec<u8>>>)> {
    let mut line = if match_beginning {
        0
    } else if match_end {
        image.len() as isize - pre.len() as isize
    } else {
        start
    };
    // apply.c:2847-2853 compares as `size_t`, so a negative line — which
    // `match_end` with an over-long pre-image, and the reduction loop's `pos--`,
    // both produce — wraps past the image and is clamped to its end.
    if line < 0 || line as usize > image.len() {
        line = image.len() as isize;
    }
    let line = line as usize;

    let (mut backwards, mut forwards, mut current) = (line, line, line);
    let mut i: usize = 0;
    loop {
        if let Some(fixed) = matches_at(
            image,
            patched,
            pre,
            current,
            match_beginning,
            match_end,
            ignore_ws,
            ws_fix,
            eof_fudge,
        ) {
            return Some((current, fixed));
        }
        // Pick the next candidate: odd steps go backwards, even steps forwards,
        // skipping (and burning a step on) a direction that has run out.
        loop {
            if backwards == 0 && forwards == image.len() {
                return None;
            }
            if i % 2 == 1 {
                if backwards == 0 {
                    i += 1;
                    continue;
                }
                backwards -= 1;
                current = backwards;
            } else {
                if forwards == image.len() {
                    i += 1;
                    continue;
                }
                forwards += 1;
                current = forwards;
            }
            break;
        }
        i += 1;
    }
}

/// Whether `pre` sits in `image` at line `at`, honouring the anchoring flags.
///
/// `eof_fudge` is `--inaccurate-eof`: the pre-image's last line had its newline
/// taken off, and git compares the shortened buffer, so that line matches the
/// file's as a prefix. A hunk that must match the end of the file (`match_end`: no
/// trailing context) is compared as `current + preimage.len == img.len`, so the shortened
/// buffer has to reach the very end — the file's last line is then the shortened one,
/// newline-less, and not merely prefixed by it.
fn matches_at(
    image: &[Vec<u8>],
    // `img->line[].flag & LINE_PATCHED` (apply.c:2650), one entry per image line.
    patched: &[bool],
    pre: &[Vec<u8>],
    at: usize,
    match_beginning: bool,
    match_end: bool,
    ignore_ws: bool,
    // `Some(ws_rule)` under `--whitespace=fix`, which lets a hunk that does not land
    // byte for byte land after `ws_fix_copy()` has been run over both sides.
    ws_fix: Option<u32>,
    eof_fudge: bool,
) -> Option<Option<Vec<Vec<u8>>>> {
    // `preimage_limit`: how much of the preimage has to lie in the file. Only when blank lines at
    // the end of the file are being removed may the rest of it reach past the end (apply.c:2626-2653).
    let limit = if at + pre.len() <= image.len() {
        if match_end && at + pre.len() != image.len() {
            return None;
        }
        pre.len()
    } else if ws_fix.is_some_and(|rule| rule & super::diff_color::WS_BLANK_AT_EOF != 0) {
        image.len() - at
    } else {
        return None;
    };
    if match_beginning && at != 0 {
        return None;
    }
    // "Quick hash check" (apply.c:2648-2655): a line an earlier fragment of this same
    // patch already wrote is off limits, so a hunk cannot match text the patch itself
    // produced. `--allow-overlap` is the flag that stops the marking in the first
    // place (apply.c:2969), which is why nothing here consults it.
    if patched[at..at + limit].iter().any(|&p| p) {
        return None;
    }
    if limit < pre.len() {
        // "There must be one non-blank context line that match a line before the end of img."
        if pre[..limit].iter().all(|line| super::diff_color::ws_blank_line(line)) {
            return None;
        }
    } else if eof_fudge && !pre.is_empty() {
        let last = pre.len() - 1;
        let ends_the_file = !match_end || image[at + last].len() == pre[last].len();
        if ends_the_file && image[at..at + last] == pre[..last] && image[at + last].starts_with(&pre[last]) {
            return Some(None);
        }
    } else if image[at..at + pre.len()] == *pre {
        return Some(None);
    }
    // `line_by_line_fuzzy_match()`: every line of the preimage in the file has to match with its
    // whitespace runs collapsed, and what lies past the end has to be blank. It decides on its own;
    // the whitespace correction below is not consulted.
    if ignore_ws {
        return (image[at..at + limit].iter().zip(pre).all(|(a, b)| fuzzy_matchlines(a, b))
            && pre[limit..].iter().all(|line| super::diff_color::ws_blank_line(line)))
        .then_some(None);
    }

    // apply.c:2724-2818: the preimage was based on a version before or after the tree had its
    // whitespace fixed, so compare the two with both corrected.
    let rule = ws_fix?;
    let mut fixed: Vec<Vec<u8>> = Vec::with_capacity(pre.len());
    for (j, want) in pre.iter().enumerate() {
        let (want_fixed, _) = ws_fix_copy(want, rule);
        let matches = if j < limit {
            want_fixed == ws_fix_copy(&image[at + j], rule).0
        } else {
            super::diff_color::ws_blank_line(&want_fixed)
        };
        if !matches {
            return None;
        }
        fixed.push(want_fixed);
    }
    Some(Some(fixed))
}

/// C's `isspace()` in the C locale, which is what apply.c compares against — one
/// character wider than Rust's `is_ascii_whitespace` (vertical tab).
fn c_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// `fuzzy_matchlines()` (apply.c:2500): the two lines are equal once every run of
/// whitespace is collapsed — but a run may not vanish, so `a b` still does not
/// match `ab`. Line endings are ignored on both sides.
fn fuzzy_matchlines(s1: &[u8], s2: &[u8]) -> bool {
    let trim = |s: &[u8]| {
        let mut end = s.len();
        while end > 0 && (s[end - 1] == b'\r' || s[end - 1] == b'\n') {
            end -= 1;
        }
        end
    };
    let (e1, e2) = (trim(s1), trim(s2));
    let (mut i, mut j) = (0, 0);
    while i < e1 && j < e2 {
        if c_space(s1[i]) {
            if !c_space(s2[j]) {
                return false;
            }
            while i < e1 && c_space(s1[i]) {
                i += 1;
            }
            while j < e2 && c_space(s2[j]) {
                j += 1;
            }
        } else if s1[i] != s2[j] {
            return false;
        } else {
            i += 1;
            j += 1;
        }
    }
    // "If we reached the end on one side only, lines don't match."
    i == e1 && j == e2
}

// ---------------------------------------------------------------------------
// patch parsing
// ---------------------------------------------------------------------------

/// `error(_("corrupt patch at %s:%d"))` — every `return -1` out of apply.c's
/// `parse_fragment()` surfaces as this one message, naming the patch input and
/// the line the parser had reached, and leaves `git apply` exiting 128.
///
/// Carried as its own error type so the entry point can tell it from the
/// generic failures that share the parse path and reproduce git's wording and
/// exit code instead of the crate-wide `zvcs: apply: …` form.
#[derive(Debug)]
struct CorruptPatch(String);

impl std::fmt::Display for CorruptPatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "corrupt patch at {}", self.0)
    }
}

impl std::error::Error for CorruptPatch {}

/// A header diagnostic that already reads the way git prints it, reported through
/// `error()` and unwound to exit 128 exactly as a corrupt fragment is.
#[derive(Debug)]
struct HeaderError(String);

/// A binary hunk that does not parse. Unlike [`HeaderError`] it only ends the input: what was
/// read before it is still applied (`parse_chunk()` returning -1, apply.c:2301-2302, :4910-4916).
#[derive(Debug)]
struct BinaryError(String);

impl std::fmt::Display for BinaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BinaryError {}

/// What ended the parse of an input before its last line, and as much of the patch it happened in
/// as had been read, whose whitespace errors are reported ahead of it.
struct ParseStop {
    error: anyhow::Error,
    partial: Option<Patch>,
}

impl std::fmt::Display for HeaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HeaderError {}

/// `apply_state.patch_input_file` + `apply_state.linenr`.
///
/// git parses each `<patch>` argument on its own, resetting `linenr` per file,
/// so `corrupt patch at <file>:<line>` names the file the hunk came from and the
/// line within *that* file. Each input is parsed on its own here too, as its own
/// `apply_patch()` in [`apply`], so there is a single span starting at line 0;
/// the mapping below stays general over the name and the starting line.
struct InputSpans {
    /// `(name, index of the input's first line)` — one entry, since every
    /// input is parsed on its own.
    spans: Vec<(String, usize)>,
}

impl InputSpans {
    /// [`CorruptPatch`] for the (0-based) line `idx`, in the input that the
    /// (0-based) line `anchor` belongs to.
    ///
    /// The two differ when a fragment's body runs past the end of its own input:
    /// git, parsing one file at a time, simply runs out of bytes and reports the
    /// line one past that file's last, so the input is chosen by where the
    /// fragment *started* rather than by where the scan stopped.
    /// The `<input>:<line>` a (0-based) index in the concatenated buffer belongs to.
    fn location(&self, idx: usize) -> (String, usize) {
        let (name, start) = self
            .spans
            .iter()
            .rev()
            .find(|(_, start)| *start <= idx)
            .map(|(name, start)| (name.clone(), *start))
            .unwrap_or_else(|| ("<stdin>".to_string(), 0));
        (name, idx - start + 1)
    }

    fn corrupt_at(&self, anchor: usize, idx: usize) -> anyhow::Error {
        let (name, start) = self
            .spans
            .iter()
            .rev()
            .find(|(_, start)| *start <= anchor)
            .map(|(name, start)| (name.as_str(), *start))
            .unwrap_or(("<stdin>", 0));
        anyhow::Error::new(CorruptPatch(format!("{name}:{}", idx - start + 1)))
    }
}

/// Split `buf` into lines that keep their trailing newline; a final line without
/// one is kept as-is.
fn split_lines(buf: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &b) in buf.iter().enumerate() {
        if b == b'\n' {
            out.push(&buf[start..=i]);
            start = i + 1;
        }
    }
    if start < buf.len() {
        out.push(&buf[start..]);
    }
    out
}

/// A line as text with its terminator removed, for header matching.
fn txt(line: &[u8]) -> String {
    let end = line.len() - usize::from(line.last() == Some(&b'\n'));
    String::from_utf8_lossy(&line[..end]).into_owned()
}

/// [`parse_chunks`] for a well-formed input, whose patches are not required to change anything.
#[cfg(test)]
fn parse_patches(
    lines: &[&[u8]],
    strip: usize,
    strip_explicit: bool,
    prefix: &str,
    root: &str,
    recount: bool,
    spans: &InputSpans,
) -> Result<Vec<Patch>> {
    match parse_chunks(lines, strip, strip_explicit, prefix, root, recount, false, spans) {
        (_, Some(stop)) => Err(stop.error),
        (patches, None) => Ok(patches),
    }
}

/// `apply_patch()`'s loop over `parse_chunk()` (apply.c:4901-4945, :2263-2340): every patch of one
/// input, and what stopped it early if anything did. `demand_change` is `state->apply ||
/// state->check`, under which a text patch has to have a hunk or change some metadata.
#[allow(clippy::too_many_arguments)]
fn parse_chunks(
    lines: &[&[u8]],
    strip: usize,
    // `state->p_value_known`: an explicit `-p` (even `-p1`) turns the guessing off.
    strip_explicit: bool,
    prefix: &str,
    root: &str,
    recount: bool,
    demand_change: bool,
    spans: &InputSpans,
) -> (Vec<Patch>, Option<ParseStop>) {
    let mut out = Vec::new();
    // `state->p_value` / `state->p_value_known`: a guess that both sides of one
    // traditional patch agree on settles the value for the rest of the input.
    let mut strip = strip;
    let mut known = strip_explicit;
    let mut left: usize = lines.iter().map(|l| l.len()).sum();
    let mut i = 0;
    let stop = |error: anyhow::Error, partial| Some(ParseStop { error, partial });
    while i < lines.len() {
        let line = lines[i];
        if line.len() >= 6 && line.starts_with(b"@@ -") && line.ends_with(b"\n") && hunk_range(&txt(line)).is_some() {
            // "Make sure we don't find any unconnected patch fragments" (apply.c:1624).
            let (name, linenr) = spans.location(i);
            let shown = &line[..line.len() - 1];
            let error = HeaderError(format!(
                "patch fragment without header at {name}:{linenr}: {}",
                shown.to_str_lossy()
            ));
            return (out, stop(error.into(), None));
        }
        if line.len() >= 6 && left < line.len() + 6 {
            break;
        }
        let git_style = line.len() >= 11 && line.starts_with(b"diff --git ");
        // "--- followed by +++ ?", and by at least the start of a hunk (apply.c:1660-1671).
        let traditional = !git_style
            && line.len() >= 6
            && line.starts_with(b"--- ")
            && lines.get(i + 1).is_some_and(|next| {
                next.starts_with(b"+++ ")
                    && left >= next.len() + 14
                    && lines.get(i + 2).is_some_and(|hunk| hunk.starts_with(b"@@ -"))
            });
        if traditional && !known {
            // parse_traditional_patch() (apply.c:877-886): guess from both sides,
            // the first falling back to the second, and only believe the guess
            // when they agree.
            let q = guess_p_value(&txt(lines[i + 1])[4..], root, prefix);
            let p = guess_p_value(&txt(line)[4..], root, prefix).or(q);
            if let (Some(p), Some(q)) = (p, q) {
                if p == q {
                    strip = p;
                    known = true;
                }
            }
        }
        let mut next = i + 1;
        if git_style || traditional {
            let mut partial = None;
            match parse_one(lines, i, strip, git_style, recount, spans, &mut partial) {
                Ok(Some((p, end))) => {
                    next = end;
                    if demand_change && p.hunks.is_empty() && !p.binary && !metadata_changes(&p) {
                        let (name, linenr) = spans.location(next);
                        let error = HeaderError(format!("patch with only garbage at {name}:{linenr}"));
                        return (out, stop(error.into(), None));
                    }
                    out.push(p);
                }
                // "if (git_hdr_len <= len) continue;" (apply.c:1654-1655).
                Ok(None) => {}
                Err(error) => return (out, stop(error, partial)),
            }
        }
        left -= lines[i..next].iter().map(|l| l.len()).sum::<usize>();
        i = next;
    }
    (out, None)
}

/// `metadata_changes()` (apply.c): whether a fragment-less patch still says
/// something — a rename, a copy, a creation, a deletion or a mode change.
fn metadata_changes(p: &Patch) -> bool {
    p.is_rename
        || p.is_copy
        || p.is_new
        || p.is_delete
        || matches!((p.old_mode, p.new_mode), (Some(a), Some(b)) if a != b)
}

/// Is `patch->is_new` still -1 (apply.c:1610, :1972-1974)? A traditional patch names no file as
/// created, so one whose only hunk has no old lines may be either a creation or an addition to an
/// empty file, which `check_preimage()` decides.
fn maybe_new(p: &Patch) -> bool {
    undecided(p) && p.hunks.iter().all(|h| h.pre.is_empty())
}

/// Is `patch->is_delete` still -1 (apply.c:1975-1977)? Nothing decides that one later.
fn maybe_delete(p: &Patch) -> bool {
    undecided(p) && p.hunks.iter().all(|h| h.post.is_empty())
}

fn undecided(p: &Patch) -> bool {
    !p.is_toplevel_relative && !p.is_new && !p.is_delete && p.hunks.len() <= 1
}

/// Parse one file's patch beginning at `start`, returning it and the index of
/// the first line after it.
fn parse_one(
    lines: &[&[u8]],
    start: usize,
    strip: usize,
    git_style: bool,
    recount: bool,
    spans: &InputSpans,
    partial: &mut Option<Patch>,
) -> Result<Option<(Patch, usize)>> {
    let mut p = Patch {
        old_name: None,
        new_name: None,
        old_mode: None,
        new_mode: None,
        is_new: false,
        is_delete: false,
        is_rename: false,
        is_copy: false,
        binary: false,
        binary_forward: None,
        binary_reverse: None,
        index_old: None,
        index_new: None,
        score: 0,
        is_toplevel_relative: git_style,
        hunks: Vec::new(),
        added: 0,
        deleted: 0,
    };
    let mut i = start;
    // The `--- `/`+++ ` name lines of a traditional patch, kept raw: git resolves
    // the two together in `parse_traditional_patch()` rather than one at a time,
    // so the pair is only usable once both have been read.
    let (mut trad_old, mut trad_new) = (None, None);
    // `patch->extension_linenr`.
    let mut extension_line = 0;

    // `patch->def_name` (apply.c): the name off the `diff --git` line is only a
    // *fallback*. `parse_git_diff_header()` installs it after the extended-header
    // table has run, and only when neither `---` nor `+++` supplied a name — so a
    // header carrying one of the two and not the other is a parse error rather than
    // a patch to the `diff --git` name. Assigning both up front hid that.
    let mut def_name: Option<String> = None;
    if git_style {
        let header = txt(lines[i]);
        if let Some((a, _)) = git_header_names(&header["diff --git ".len()..], strip)? {
            def_name = Some(a);
        }
        i += 1;
    }

    // Extended headers, then the `---`/`+++` pair, in whatever order they appear.
    while i < lines.len() {
        let l = txt(lines[i]);
        if git_style && lines[i].last() != Some(&b'\n') {
            break;
        }
        // The message quotes the rest of the input, not just the line (apply.c:1013-1017).
        let mode = |rest: &str| -> Result<u32> {
            parse_mode(rest).ok_or_else(|| {
                let (file, line) = spans.location(i);
                let following = lines[i + 1..].concat();
                anyhow::Error::new(HeaderError(format!(
                    "invalid mode at {file}:{line}: {rest}\n{}",
                    String::from_utf8_lossy(&following)
                )))
            })
        };
        // `gitdiff_newfile()` / `gitdiff_delete()` (apply.c:1027-1045): the side that
        // exists takes the `diff --git` name there and then, which is what the
        // `---`/`+++` lines are later held against.
        if let Some(rest) = l.strip_prefix("new file mode ") {
            p.is_new = true;
            if git_style {
                p.new_name = def_name.clone();
            }
            p.new_mode = Some(mode(rest)?);
        } else if let Some(rest) = l.strip_prefix("deleted file mode ") {
            p.is_delete = true;
            if git_style {
                p.old_name = def_name.clone();
            }
            p.old_mode = Some(mode(rest)?);
        } else if let Some(rest) = l.strip_prefix("new mode ") {
            p.new_mode = Some(mode(rest)?);
        } else if let Some(rest) = l.strip_prefix("old mode ") {
            // The pre-image mode drives the summary's `mode change` line.
            p.old_mode = Some(mode(rest)?);
        } else if let Some(rest) = l.strip_prefix("rename from ").or_else(|| l.strip_prefix("rename old ")) {
            p.is_rename = true;
            p.old_name = rename_path(rest, strip)?;
        } else if let Some(rest) = l.strip_prefix("rename to ").or_else(|| l.strip_prefix("rename new ")) {
            p.is_rename = true;
            p.new_name = rename_path(rest, strip)?;
        } else if let Some(rest) = l.strip_prefix("copy from ") {
            p.is_copy = true;
            p.old_name = rename_path(rest, strip)?;
        } else if let Some(rest) = l.strip_prefix("copy to ") {
            p.is_copy = true;
            p.new_name = rename_path(rest, strip)?;
        } else if let Some(rest) = l
            .strip_prefix("similarity index ")
            .or_else(|| l.strip_prefix("dissimilarity index "))
        {
            // `gitdiff_similarity()` / `gitdiff_dissimilarity()` (apply.c:1087-1105):
            // `strtoul()` of the line, kept only when it is at most 100. It is the
            // `(N%)` of the summary's rename/copy line, and of its `rewrite` line.
            let rest = rest.trim_start();
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let val: u64 = rest[..digits].parse().unwrap_or(if digits == 0 { 0 } else { u64::MAX });
            if val <= 100 {
                p.score = val as u32;
            }
        } else if let Some(rest) = l.strip_prefix("index ") {
            // `index <old>..<new> <mode>` is `gitdiff_oldmode()` (apply.c:1150-1151):
            // it names the pre-image's mode only. `check_preimage()` then warns when
            // the file on disk has another, and gives `new_mode` the mode the file
            // has (apply.c:3918-3926), so an executable file stays one.
            if let Some((_, m)) = rest.split_once(' ') {
                p.old_mode = Some(mode(m)?);
            }
            // The ids themselves matter to a binary patch, which is only applied
            // when the line named them in full.
            let ids = rest.split(' ').next().unwrap_or("");
            if let Some((old, new)) = ids.split_once("..") {
                p.index_old = Some(old.to_string());
                p.index_new = Some(new.to_string());
            }
        } else if let Some(rest) = l.strip_prefix("--- ") {
            if git_style {
                // `gitdiff_oldname()`: `/dev/null` is expected exactly when the
                // header already said the file is new.
                verify_name(&mut p.old_name, rest, p.is_new, false, strip, spans.location(i))?;
            } else {
                trad_old = Some(rest.to_string());
            }
        } else if let Some(rest) = l.strip_prefix("+++ ") {
            if git_style {
                verify_name(&mut p.new_name, rest, p.is_delete, true, strip, spans.location(i))?;
            } else {
                trad_new = Some(rest.to_string());
            }
        } else {
            break;
        }
        if git_style {
            // `check_header_line()` (apply.c:1342-1352).
            let linenr = spans.location(i).1;
            let extensions = [p.is_delete, p.is_new, p.is_rename, p.is_copy];
            match extensions.iter().filter(|&&set| set).count() {
                0 => {}
                1 if extension_line == 0 => extension_line = linenr,
                1 => {}
                _ => {
                    return Err(anyhow::Error::new(HeaderError(format!(
                        "inconsistent header lines {extension_line} and {linenr}"
                    ))))
                }
            }
        }
        i += 1;
    }

    if !git_style {
        resolve_traditional(&mut p, trad_old.as_deref(), trad_new.as_deref(), strip)?;
    }
    // "Some things may not have the old name in the rest of the headers anywhere
    // (pure mode changes, or removing or adding empty files), so we get the default
    // name from the header."
    if p.old_name.is_none() && p.new_name.is_none() {
        if let Some(def) = &def_name {
            p.old_name = Some(def.clone());
            p.new_name = Some(def.clone());
        }
    }
    require_names(&p, git_style, strip, spans, if git_style { i } else { start })?;
    // The second check `parse_git_diff_header()` makes once the fallback has had
    // its chance: a header that named one side and not the other, without saying
    // the other side is absent, is not a patch.
    if git_style
        && ((p.new_name.is_none() && !p.is_delete) || (p.old_name.is_none() && !p.is_new))
    {
        let (file, line) = spans.location(i);
        return Err(anyhow::Error::new(HeaderError(format!(
            "git diff header lacks filename information at {file}:{line}"
        ))));
    }

    if git_style && i == start + 1 {
        return Ok(None);
    }

    while i < lines.len() && lines[i].starts_with(b"@@ -") {
        let mut partial_hunk = None;
        let (h, added, deleted, next) = match parse_hunk(lines, i, recount, spans, &mut partial_hunk) {
            Ok(parsed) => parsed,
            Err(e) => {
                p.hunks.extend(partial_hunk);
                *partial = Some(normalise(p)?);
                return Err(e);
            }
        };
        p.added += added;
        p.deleted += deleted;
        p.hunks.push(h);
        i = next;
    }
    if p.hunks.is_empty() {
        i = parse_binary(&mut p, lines, i, spans)?;
    }

    // The tail of `parse_single_patch()` (apply.c:1967-1970): a creation cannot
    // have removed anything and a deletion cannot have kept anything — the
    // fragments' old and new line counts, context included, say otherwise.
    let oldlines: usize = p.hunks.iter().map(|h| h.pre.len()).sum();
    let newlines: usize = p.hunks.iter().map(|h| h.post.len()).sum();
    if p.is_new && oldlines > 0 {
        let name = p.new_name.as_deref().unwrap_or_default();
        return Err(anyhow::Error::new(HeaderError(format!("new file {name} depends on old contents"))));
    }
    if p.is_delete && newlines > 0 {
        let name = p.old_name.as_deref().unwrap_or_default();
        return Err(anyhow::Error::new(HeaderError(format!("deleted file {name} still has contents"))));
    }

    Ok(Some((normalise(p)?, i)))
}

/// What `parse_chunk()` makes of a header no hunk follows (apply.c:2290-2325): a `GIT binary patch`
/// with its one or two blocks (`parse_binary()`, apply.c:2143-2192), or the line `diff` prints for
/// binary files that differ. Returns the line to go on from.
fn parse_binary(p: &mut Patch, lines: &[&[u8]], i: usize, spans: &InputSpans) -> Result<usize> {
    let Some(&line) = lines.get(i) else { return Ok(i) };
    if line == b"GIT binary patch\n" {
        let corrupt = |(idx, text): (usize, String)| {
            let (name, linenr) = spans.location(idx);
            anyhow::Error::new(BinaryError(format!("corrupt binary patch at {name}:{linenr}: {text}")))
        };
        let Some((forward, mut next)) = parse_binary_block(lines, i + 1).map_err(corrupt)? else {
            // "there has to be one hunk (forward hunk)"
            let (name, linenr) = spans.location(i);
            return Err(anyhow::Error::new(BinaryError(format!(
                "unrecognized binary patch at {name}:{linenr}"
            ))));
        };
        // "Not having reverse hunk is not an error, but having a corrupt reverse hunk is."
        if let Some((reverse, end)) = parse_binary_block(lines, next).map_err(corrupt)? {
            p.binary_reverse = Some(reverse);
            next = end;
        }
        p.binary_forward = Some(forward);
        p.binary = true;
        return Ok(next);
    }
    if line.ends_with(b" differ\n") && (line.starts_with(b"Binary files ") || line.starts_with(b"Files ")) {
        p.binary = true;
        return Ok(i + 1);
    }
    Ok(i)
}

/// `gitdiff_verify_name()` (apply.c:929-974), for the `---` (`is_new_side` false)
/// and `+++` lines of a `diff --git` header. A side with no name yet takes the
/// line's, unless the header already said that side is absent, in which case the
/// line must be `/dev/null`; a side that already has a name — from `deleted file
/// mode`/`new file mode` or a rename/copy line — must be named the same again,
/// and must not be claimed absent.
fn verify_name(
    name: &mut Option<String>,
    rest: &str,
    isnull: bool,
    is_new_side: bool,
    strip: usize,
    (file, line): (String, usize),
) -> Result<()> {
    let bad = |msg: String| anyhow::Error::new(HeaderError(format!("git apply: bad git-diff - {msg}")));
    // `find_name(state->root, line, NULL, p_value, TERM_TAB)`, which has no notion
    // of `/dev/null`: on a side not declared absent it is just a path, and
    // `-p1` makes it `dev/null`.
    let find_name = |rest: &str| -> Result<Option<String>> {
        let raw = &rest[..name_end(rest)];
        Ok(strip_path(&unquote(raw)?, strip)?.map(|n| squash_slash(&n)))
    };
    match name.as_deref() {
        None if !isnull => {
            *name = find_name(rest)?;
        }
        Some(existing) if isnull => {
            return Err(bad(format!("expected /dev/null, got {existing} at {file}:{line}")));
        }
        Some(existing) => {
            if find_name(rest)?.as_deref() != Some(existing) {
                let side = if is_new_side { "new" } else { "old" };
                return Err(bad(format!("inconsistent {side} filename at {file}:{line}")));
            }
        }
        None => {
            if !is_dev_null(&rest[..name_end(rest)]) {
                return Err(bad(format!("expected /dev/null at {file}:{line}")));
            }
        }
    }
    Ok(())
}

/// `parse_traditional_patch()` (apply.c:856): the two name lines are resolved
/// together, not one at a time. A `/dev/null` on either side makes the patch a
/// creation or a deletion and the other line supplies the name; otherwise the
/// `+++` line is read with the `---` line's name as `find_name_common()`'s `def`,
/// and the single name that comes out is used for *both* sides. That is what lets
/// `-p<n>` over-strip one side without failing, and what makes `--- a/f.txt.orig`
/// / `+++ a/f.txt` a patch to `f.txt` rather than a rename.
fn resolve_traditional(
    p: &mut Patch,
    first: Option<&str>,
    second: Option<&str>,
    strip: usize,
) -> Result<()> {
    let (Some(first), Some(second)) = (first, second) else {
        return Ok(());
    };
    if is_dev_null(&first[..name_end(first)]) {
        p.is_new = true;
        p.new_name = header_path(second, strip)?;
    } else if is_dev_null(&second[..name_end(second)]) {
        p.is_delete = true;
        p.old_name = header_path(first, strip)?;
    } else {
        let def = header_path(first, strip)?;
        let name = match (header_path(second, strip)?, def) {
            // "Generally we prefer the shorter name, especially if the other one
            // is just a variation of that with something else tacked on to the
            // end (ie "file.orig" or "file~")."
            (Some(name), Some(def)) if def.len() < name.len() && name.starts_with(&def) => {
                Some(def)
            }
            (Some(name), _) => Some(name),
            // `find_name_common()` falls back to `def` when the second line
            // yields nothing.
            (None, def) => def,
        };
        if has_epoch_timestamp(first) {
            p.is_new = true;
            p.new_name = name;
        } else if has_epoch_timestamp(second) {
            p.is_delete = true;
            p.old_name = name;
        } else {
            p.old_name = name.clone();
            p.new_name = name;
        }
    }
    Ok(())
}

/// The two "this header named no file" diagnostics: `parse_git_diff_header()`'s
/// `done:` block (apply.c:1425) for a `diff --git` header, and
/// `parse_traditional_patch()`'s tail (apply.c:904) for a `---`/`+++` pair. Both
/// carry `state->patch_input_file` and the line the parse was sitting on — the
/// header's last line for a git patch, the `---` line for a traditional one.
fn require_names(
    p: &Patch,
    git_style: bool,
    strip: usize,
    spans: &InputSpans,
    idx: usize,
) -> Result<()> {
    if p.old_name.is_some() || p.new_name.is_some() {
        return Ok(());
    }
    let (file, line) = spans.location(idx);
    let msg = if git_style {
        // `Q_()`: singular for one component only.
        let unit = if strip == 1 { "component" } else { "components" };
        format!(
            "git diff header lacks filename information when removing \
             {strip} leading pathname {unit} at {file}:{line}"
        )
    } else {
        format!("unable to find filename in patch at {file}:{line}")
    };
    Err(anyhow::Error::new(HeaderError(msg)))
}

/// Reconcile the creation/deletion flags with the two names, so that exactly one
/// side is `None` for a creation or deletion.
fn normalise(mut p: Patch) -> Result<Patch> {
    if p.old_name.is_none() && p.new_name.is_none() {
        crate::git_fatal!("corrupt patch: no file name in the header");
    }
    if p.old_name.is_none() {
        p.is_new = true;
    }
    if p.new_name.is_none() {
        p.is_delete = true;
    }
    if p.is_new {
        p.old_name = None;
    }
    if p.is_delete {
        p.new_name = None;
    }
    Ok(p)
}

/// Parse an `@@ -a,b +c,d @@` fragment and its body.
///
/// `recount` is `--recount`: the counts in the header are not trusted, so the
/// body runs until the first line that is not a body line instead of until the
/// header's counts are exhausted, and a mismatch is not an error.
fn parse_hunk(
    lines: &[&[u8]],
    start: usize,
    recount: bool,
    spans: &InputSpans,
    partial: &mut Option<Hunk>,
) -> Result<(Hunk, usize, usize, usize)> {
    let header = txt(lines[start]);
    // `parse_fragment_header()` failing is `parse_fragment()` returning -1 while
    // `state->linenr` still points at the `@@` line.
    let (old_pos, mut old_rem, new_pos, mut new_rem) =
        hunk_range(&header).ok_or_else(|| spans.corrupt_at(start, start))?;
    // `if (offset > 0 && patch->recount) recount_diff(...)` (apply.c:1807-1808):
    // the body's counts replace the header's, unless the scan meets a line that
    // is neither a body line nor the next header, which keeps the header's.
    if recount {
        if let Some((old, new)) = recount_diff(&lines[start + 1..]) {
            old_rem = old;
            new_rem = new;
        }
    }

    let mut h = Hunk {
        old_pos,
        new_pos,
        pre: Vec::new(),
        pre_common: Vec::new(),
        post: Vec::new(),
        post_common: Vec::new(),
        body: Vec::new(),
        context: Vec::new(),
        raw: Vec::new(),
        trailing: 0,
        leading: 0,
        eof_fudge: false,
    };
    let (mut added, mut deleted) = (0usize, 0usize);
    let mut last = Side::None;
    let mut i = start + 1;

    while i < lines.len() {
        let raw = lines[i];
        // `\ No newline at end of file` retracts the newline from the line just
        // read, on whichever image(s) that line joined.
        if raw.first() == Some(&b'\\') {
            match last {
                Side::Context => {
                    drop_newline(h.pre.last_mut());
                    drop_newline(h.post.last_mut());
                }
                Side::Pre => drop_newline(h.pre.last_mut()),
                Side::Post => drop_newline(h.post.last_mut()),
                Side::None => {}
            }
            i += 1;
            continue;
        }
        if old_rem == 0 && new_rem == 0 {
            break;
        }
        // `if (!len || line[len-1] != '\n') return -1;` — a last line cut off before its
        // newline is not a body line, and the line reported is that line itself.
        if raw.last() != Some(&b'\n') {
            *partial = Some(h);
            return Err(spans.corrupt_at(start, i));
        }
        // A context line whose single leading space was stripped in transit is
        // still a context line; git accepts the bare newline.
        let (marker, body): (u8, &[u8]) = match raw.first() {
            Some(&b'\n') | None => (b' ', &b"\n"[..]),
            Some(&c) if c == b' ' || c == b'+' || c == b'-' => (c, &raw[1..]),
            _ => break,
        };
        match marker {
            b' ' => {
                if added == 0 && deleted == 0 {
                    h.leading += 1;
                }
                h.body.push((i, b' ', h.pre.len()));
                h.pre.push(body.to_vec());
                h.pre_common.push(true);
                h.post.push(body.to_vec());
                h.post_common.push(true);
                h.context.push(body.to_vec());
                h.trailing += 1;
                last = Side::Context;
                // `unsigned long` counters (apply.c:1781): a body line past the
                // header's count wraps them, so the scan runs on to a corrupt end.
                old_rem = old_rem.wrapping_sub(1);
                new_rem = new_rem.wrapping_sub(1);
            }
            b'-' => {
                h.body.push((i, b'-', h.pre.len()));
                h.pre.push(body.to_vec());
                h.pre_common.push(false);
                h.trailing = 0;
                deleted += 1;
                last = Side::Pre;
                old_rem = old_rem.wrapping_sub(1);
            }
            _ => {
                h.body.push((i, b'+', h.post.len()));
                h.post.push(body.to_vec());
                h.post_common.push(false);
                h.trailing = 0;
                added += 1;
                last = Side::Post;
                new_rem = new_rem.wrapping_sub(1);
            }
        }
        i += 1;
    }

    // `if (oldlines || newlines) return -1;` — the body ran out (or hit a line
    // that is not a body line) before the header's counts were satisfied.
    // `state->linenr` has been advanced past every line consumed, so the line
    // reported is the one that stopped the scan, or the first line past the
    // input when it simply ended.
    if old_rem != 0 || new_rem != 0 {
        *partial = Some(h);
        return Err(spans.corrupt_at(start, i));
    }
    // `if (!patch->recount && !deleted && !added) return -1;` — a fragment that
    // is nothing but context changes nothing, so git calls the patch corrupt
    // rather than silently applying a no-op. `--recount` exempts it: the counts
    // are then derived from the body, and an all-context body is how a hunk
    // whose `+`/`-` lines were mangled in transit still reaches `recount_diff`.
    if !recount && added == 0 && deleted == 0 {
        *partial = Some(h);
        return Err(spans.corrupt_at(start, i));
    }
    // The fragment's verbatim bytes (header through the last consumed body line),
    // re-emitted unchanged into a *.rej file when the hunk is rejected.
    for line in &lines[start..i] {
        h.raw.extend_from_slice(line);
    }
    Ok((h, added, deleted, i))
}

/// Port of `recount_diff()` (apply.c:1524-1572) over the lines after a fragment
/// header: count the pre- and post-image lines up to the end of the input, the
/// next `@@ ` header or the next `diff ` line. Any other line ends the scan with
/// `warning: recount: unexpected line: <line>` (the line keeps its newline, so
/// the warning ends with a blank line) and `None`, which keeps the header's counts.
fn recount_diff(body: &[&[u8]]) -> Option<(usize, usize)> {
    let (mut old, mut new) = (0usize, 0usize);
    for &line in body {
        let ok = match line.first() {
            Some(b' ' | b'\n') => {
                old += 1;
                new += 1;
                continue;
            }
            Some(b'-') => {
                old += 1;
                continue;
            }
            Some(b'+') => {
                new += 1;
                continue;
            }
            Some(b'\\') => continue,
            Some(b'@') => line.starts_with(b"@@ "),
            Some(b'd') => line.starts_with(b"diff "),
            _ => false,
        };
        if !ok {
            // `%.*s` stops at a NUL inside the line.
            let shown = line.iter().position(|&b| b == 0).map_or(line, |nul| &line[..nul]);
            let mut msg = b"warning: recount: unexpected line: ".to_vec();
            msg.extend_from_slice(shown);
            msg.push(b'\n');
            let _ = std::io::Write::write_all(&mut std::io::stderr(), &msg);
            return None;
        }
        break;
    }
    Some((old, new))
}

/// Which image(s) the most recent body line joined, for the `\ No newline` rule.
enum Side {
    None,
    Context,
    Pre,
    Post,
}

fn drop_newline(line: Option<&mut Vec<u8>>) {
    if let Some(l) = line {
        if l.last() == Some(&b'\n') {
            l.pop();
        }
    }
}

/// `@@ -a[,b] +c[,d] @@ [section]` → `(a, b, c, d)`.
fn hunk_range(header: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = header.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let new = rest.split_once(" @@")?.0;
    let (os, oc) = one_range(old)?;
    let (ns, nc) = one_range(new)?;
    Some((os, oc, ns, nc))
}

fn one_range(s: &str) -> Option<(usize, usize)> {
    match s.split_once(',') {
        Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
        None => Some((s.parse().ok()?, 1)),
    }
}

// ---------------------------------------------------------------------------
// path handling
// ---------------------------------------------------------------------------

/// `find_name_traditional()` (apply.c:732-753): the name on a `---`/`+++` line of a traditional
/// patch, which ends where a timestamp starts, or else at a tab.
fn header_path(rest: &str, strip: usize) -> Result<Option<String>> {
    if is_dev_null(&rest[..name_end(rest)]) {
        return Ok(None);
    }
    let end = match diff_timestamp_len(rest.as_bytes()) {
        0 => name_end(rest),
        date_len => rest.len() - date_len,
    };
    Ok(strip_path(&unquote(&rest[..end])?, strip)?.map(|n| squash_slash(&n)))
}

/// The length of the last `pattern.len()` bytes of `line` if they match `pattern`, in which `0`
/// stands for a digit and `+` for a sign; 0 otherwise.
fn trailing_len(line: &[u8], pattern: &str) -> usize {
    let Some(tail) = line.len().checked_sub(pattern.len()).map(|at| &line[at..]) else {
        return 0;
    };
    let matches = tail.iter().zip(pattern.bytes()).all(|(&c, want)| match want {
        b'0' => c.is_ascii_digit(),
        b'+' => matches!(c, b'+' | b'-'),
        _ => c == want,
    });
    if matches {
        pattern.len()
    } else {
        0
    }
}

/// `diff_timestamp_len()` (apply.c:624-664): how much of the end of `line` is a POSIX
/// (`2010-07-05 19:41:17`) or GNU (`2010-07-05 19:41:17.620000023 -0500`) timestamp, with the
/// blanks before it.
fn diff_timestamp_len(line: &[u8]) -> usize {
    if !line.last().is_some_and(u8::is_ascii_digit) {
        return 0;
    }
    let mut end = line;
    let cut = |end: &mut &[u8], n: usize| *end = &end[..end.len() - n];
    let zone = match trailing_len(end, " +0000") {
        0 => trailing_len(end, " +00:00"),
        n => n,
    };
    cut(&mut end, zone);
    let time = match trailing_len(end, " 00:00:00") {
        // `fractional_time_len()`.
        0 => {
            let digits = end.iter().rev().take_while(|b| b.is_ascii_digit()).count();
            match end[..end.len() - digits].strip_suffix(b".") {
                Some(whole) if digits > 0 => match trailing_len(whole, " 00:00:00") {
                    0 => 0,
                    n => n + digits + 1,
                },
                _ => 0,
            }
        }
        n => n,
    };
    cut(&mut end, time);
    let date = match trailing_len(end, "0000-00-00") {
        0 => trailing_len(end, "00-00-00"),
        n => n,
    };
    if date == 0 {
        return 0;
    }
    cut(&mut end, date);
    match end.last() {
        Some(b'\t') => cut(&mut end, 1),
        // "Whitespace damage."
        Some(b' ') => {
            let spaces = end.iter().rev().take_while(|&&b| b == b' ').count();
            cut(&mut end, spaces);
        }
        _ => return 0,
    }
    line.len() - end.len()
}

/// `has_epoch_timestamp()` (apply.c:794-859): does the timestamp after the last tab of a
/// `---`/`+++` line say 1970-01-01 00:00:00 UTC, in whatever zone? GNU diff puts it on the side
/// that does not exist.
fn has_epoch_timestamp(nameline: &str) -> bool {
    let Some((_, stamp)) = nameline.rsplit_once('\t') else {
        return false;
    };
    let (rest, epoch_hour) = if let Some(rest) = stamp.strip_prefix("1969-12-31 ") {
        (rest, 24)
    } else if let Some(rest) = stamp.strip_prefix("1970-01-01 ") {
        (rest, 0)
    } else {
        return false;
    };
    // `^[0-2][0-9]:([0-5][0-9]):00(\.0+)? ([-+][0-2][0-9]:?[0-5][0-9])\n`
    let Some((time, zone)) = rest.split_once(' ') else {
        return false;
    };
    let pair = |s: &[u8], top: u8| match s {
        [a, b] if (b'0'..=top).contains(a) && b.is_ascii_digit() => Some(i32::from((a - b'0') * 10 + b - b'0')),
        _ => None,
    };
    let time = time.as_bytes();
    if time.len() < 8 || time[2] != b':' || time[5..8] != *b":00" {
        return false;
    }
    let fraction_is_zero = match &time[8..] {
        [] => true,
        [b'.', zeros @ ..] => !zeros.is_empty() && zeros.iter().all(|&b| b == b'0'),
        _ => false,
    };
    let zone = zone.as_bytes();
    let (zone_hour, zone_minute) = match zone.len() {
        5 => (&zone[1..3], &zone[3..5]),
        6 if zone[3] == b':' => (&zone[1..3], &zone[4..6]),
        _ => return false,
    };
    let (Some(hour), Some(minute), Some(zone_hour), Some(zone_minute)) =
        (pair(&time[..2], b'2'), pair(&time[3..5], b'5'), pair(zone_hour, b'2'), pair(zone_minute, b'5'))
    else {
        return false;
    };
    let offset = match zone[0] {
        b'+' => zone_hour * 60 + zone_minute,
        b'-' => -(zone_hour * 60 + zone_minute),
        _ => return false,
    };
    fraction_is_zero && hour * 60 + minute - offset == epoch_hour * 60
}

/// A `rename from`/`rename to` name: `find_name()` with `terminate == 0` and one
/// fewer leading component than `-p<n>` asks for, because the name here has no
/// `a/`/`b/` prefix on it (apply.c:1073).
fn rename_path(rest: &str, strip: usize) -> Result<Option<String>> {
    let name = &rest[..name_end_no_term(rest)];
    Ok(strip_path(&unquote(name)?, strip.saturating_sub(1))?.map(|n| squash_slash(&n)))
}

/// `git_isspace()` — git compiles against `sane-ctype.h`, whose `isspace()` is the
/// four bytes flagged `GIT_SPACE` in `sane_ctype[]` (ctype.c:21-23): space, `\t`,
/// `\n`, `\r`. `\v` and `\f` are `GIT_CNTRL` only, so they are *not* whitespace to
/// any of apply.c's scans, and Rust's Unicode-aware `char::is_whitespace` would
/// wrongly accept them (plus NBSP and friends).
fn git_isspace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// Where `find_name_common()`'s scan (apply.c:666-678) stops under `TERM_TAB`, which
/// is what `gitdiff_verify_name()` (apply.c:936) and `find_name_traditional()`
/// (apply.c:737) both pass: the first `isspace()` byte that `name_terminate()`
/// (apply.c:437) does not exempt. Under `TERM_TAB` only a plain space is exempt, so a
/// tab, a newline **or a carriage return** ends the name.
///
/// The `\r` arm is what makes `git am --keep-cr` of a CRLF patch behave: every header
/// line then ends `…\r\n`, and without this the path would come out as `f.txt\r` and
/// miss both the index and the working tree.
fn name_end(s: &str) -> usize {
    s.bytes()
        .position(|b| b != b' ' && git_isspace(b))
        .unwrap_or(s.len())
}

/// The same scan under `terminate == 0`, which is what `gitdiff_renamesrc()`/
/// `gitdiff_renamedst()` pass (apply.c:1073, :1083): `name_terminate()` exempts both
/// a space and a tab, so a `rename from`/`rename to` name may contain either and ends
/// only at a newline or a carriage return.
fn name_end_no_term(s: &str) -> usize {
    s.bytes()
        .position(|b| b == b'\n' || b == b'\r')
        .unwrap_or(s.len())
}

/// `squash_slash()` (apply.c:448): collapse runs of `/` into one. Every name that
/// comes back from `find_name_common()`/`find_name_gnu()` goes through it, which is
/// why `--- a/sub//g.txt` patches `sub/g.txt`.
///
/// `git_header_name()` deliberately does *not* call it — its result only ever becomes
/// `patch->def_name`, so a pure mode change on `a/sub//g.txt b/sub//g.txt` keeps the
/// doubled slash and is refused as `invalid path 'sub//g.txt'` by both git and this
/// port.
fn squash_slash(name: &str) -> String {
    if !name.contains("//") {
        return name.to_string();
    }
    let mut out = String::with_capacity(name.len());
    let mut prev_slash = false;
    for c in name.chars() {
        if c == '/' && prev_slash {
            continue;
        }
        prev_slash = c == '/';
        out.push(c);
    }
    out
}

/// `is_dev_null()` (apply.c:429): the name is `/dev/null` followed by an `isspace()`
/// byte. The name has already had its terminator taken off here, so "followed by
/// nothing" stands in for git's "followed by the `\n` that ends the line".
fn is_dev_null(name: &str) -> bool {
    match name.strip_prefix("/dev/null") {
        Some(rest) => rest.is_empty() || rest.bytes().next().is_some_and(git_isspace),
        None => false,
    }
}

/// `guess_p_value()` (apply-lib.c:747): the `-p<n>` a *traditional* (non-`diff
/// --git`) patch implies, or `None` when the name says nothing.
///
/// `parse_traditional_patch()` runs it on both name lines of the first such patch
/// and, when the two agree, fixes `p_value` for the rest of the input. This is what
/// lets `diff -u old new > p` apply with no `-p0`: a name with no slash at all can
/// only be meant whole, so the answer is 0.
///
/// `nameline` is the text after `--- `/`+++ `, and the name is read with `p_value`
/// 0 — the whole thing, timestamp trimmed and unquoted, with `--directory=<root>`
/// already in front of it, because `find_name_common()` prepends `state->root`
/// before the guess ever looks for a slash. That is why `--directory=X` changes the
/// answer for a one-component name: `X/s.txt` has a directory part and `s.txt`
/// does not.
fn guess_p_value(nameline: &str, root: &str, prefix: &str) -> Option<usize> {
    let name = header_path(nameline, 0).ok().flatten()?;
    let name = if root.is_empty() { name } else { format!("{root}{name}") };
    let Some(slash) = name.find('/') else {
        // No directory part: the name is already relative to the worktree root.
        return Some(0);
    };
    if prefix.is_empty() {
        return None;
    }
    // "Does it begin with `a/$our-prefix` and such?  Then this is very likely to
    // apply to our directory."
    let slashes = prefix.matches('/').count();
    if name.starts_with(prefix) {
        return Some(slashes);
    }
    if name[slash + 1..].starts_with(prefix) {
        return Some(slashes + 1);
    }
    None
}

/// Both names off a `diff --git a/x b/y` line.
///
/// Quoted forms are unquoted; otherwise we take git's rule of accepting a split
/// only when the two halves are the same path after stripping, which is the case
/// that matters here — a header with no `---`/`+++` pair is a pure mode change,
/// where both sides name the same file.
fn git_header_names(rest: &str, strip: usize) -> Result<Option<(String, String)>> {
    // `rest` is reindexed at original offsets (`rest[..=end]`, `rest[end + 2..]`),
    // so rebasing onto a stripped slice would not be behavior-identical.
    #[allow(clippy::manual_strip)]
    if rest.starts_with('"') {
        if let Some(end) = rest[1..].find('"').map(|i| i + 1) {
            let (Some(a), Some(b)) = (
                strip_path(&unquote(&rest[..=end])?, strip)?,
                strip_path(&unquote(rest[end + 2..].trim())?, strip)?,
            ) else {
                return Ok(None);
            };
            return Ok(Some((a, b)));
        }
        return Ok(None);
    }
    for (idx, _) in rest.match_indices(' ') {
        let (Ok(Some(a)), Ok(Some(b))) = (
            strip_path(&rest.as_bytes()[..idx], strip),
            strip_path(&rest.as_bytes()[idx + 1..], strip),
        ) else {
            continue;
        };
        if a == b {
            return Ok(Some((a, b)));
        }
    }
    Ok(None)
}

/// Drop `n` leading slash-separated components, as `-p<n>` asks.
///
/// `None` is `find_name_common()` (apply.c:654) returning NULL: the name ran out
/// of components before `-p<n>` was satisfied (`start` never set), or nothing was
/// left after them (`len == 0`). git does not treat that as an error where it
/// happens — the name is simply absent, and whoever wanted one says so later,
/// which is why the diagnostic can name the header's line.
fn strip_path(name: &[u8], n: usize) -> Result<Option<String>> {
    let mut s: &[u8] = name;
    for _ in 0..n {
        match s.iter().position(|&b| b == b'/') {
            Some(i) => s = &s[i + 1..],
            None => return Ok(None),
        }
    }
    if s.is_empty() {
        return Ok(None);
    }
    let out = String::from_utf8(s.to_vec())
        .map_err(|_| anyhow::anyhow!("non-UTF-8 paths in patches are not supported"))?;
    Ok(Some(out))
}

/// `--directory=<root>`: git's `prefix_one()` — prepend `root` to every patch
/// path, after `-p<n>` has done its stripping. A `/dev/null` side is `None` here
/// (a creation's pre-image, a deletion's post-image) and stays that way.
///
/// Nothing is validated here, exactly as in git: a root that pushes a path out of
/// the working tree (`--directory=/tmp`) produces the joined name and lets
/// [`check_unsafe_path`] rule on it later, per patch.
fn prefix_names(p: &mut Patch, root: &str) {
    let root = root.trim_end_matches('/');
    if root.is_empty() {
        return;
    }
    for n in [&mut p.old_name, &mut p.new_name].into_iter().flatten() {
        *n = format!("{root}/{n}");
    }
}

/// `normalize_path_copy_len()` (path.c:1121), the part that runs on POSIX:
/// resolve `.` and `..` components textually and squeeze runs of `/`. `None` is
/// git's `-1` — a relative path that climbs above where it started, or an
/// absolute one that climbs above `/`, which is the only way
/// `apply_option_parse_directory()` can fail.
///
/// The Windows arms of the C (`offset_1st_component()` past a drive letter or a
/// `//server/share` prefix, backslash separators) are not reproduced; on POSIX
/// `offset_1st_component()` is just the leading `/`.
fn normalize_path(src: &str) -> Option<String> {
    let b = src.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0usize;
    // The absolute path's leading `/` is copied through and becomes the floor
    // `..` may not climb past (`dst0` in the C).
    if b.first() == Some(&b'/') {
        out.push(b'/');
        i = 1;
    }
    let floor = out.len();
    while b.get(i) == Some(&b'/') {
        i += 1;
    }

    loop {
        // A component beginning with `.` may be one of the four special forms.
        let mut up = false;
        if b.get(i) == Some(&b'.') {
            match (b.get(i + 1), b.get(i + 2)) {
                // (1) "." and ends: ignore and terminate.
                (None, _) => i += 1,
                // (2) "./": ignore, eat the slash and continue.
                (Some(b'/'), _) => {
                    i += 2;
                    while b.get(i) == Some(&b'/') {
                        i += 1;
                    }
                    continue;
                }
                // (3) ".." and ends: strip one and terminate.
                (Some(b'.'), None) => {
                    i += 2;
                    up = true;
                }
                // (4) "../": strip one, eat the slash and continue.
                (Some(b'.'), Some(b'/')) => {
                    i += 3;
                    while b.get(i) == Some(&b'/') {
                        i += 1;
                    }
                    up = true;
                }
                _ => {}
            }
        }
        if up {
            // The C steps off the trailing '/' first and only then compares
            // against `dst0`, so a `..` with nothing above it is the failure.
            if out.len() <= floor {
                return None;
            }
            out.pop();
            while out.len() > floor && out.last() != Some(&b'/') {
                out.pop();
            }
            continue;
        }
        // Copy up to the next '/', then eat every '/' that follows it.
        while let Some(&c) = b.get(i) {
            if c == b'/' {
                break;
            }
            out.push(c);
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        out.push(b'/');
        while b.get(i) == Some(&b'/') {
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `verify_dotfile()` (read-cache.c:944): rule on a path component that begins
/// with `.`, with the leading dot already consumed. `false` means the whole path
/// is invalid.
fn verify_dotfile(rest: &[u8], is_symlink: bool) -> bool {
    // "." on its own, and "./", are not allowed.
    match rest.first() {
        None | Some(b'/') => return false,
        _ => {}
    }
    match rest[0] {
        // ".git" followed by NUL or a slash, matched case-insensitively even when
        // `ignore_case` is off — ".GIT" is outlawed everywhere out of caution.
        b'g' | b'G' => {
            if !matches!(rest.get(1), Some(b'i' | b'I')) {
                return true;
            }
            if !matches!(rest.get(2), Some(b't' | b'T')) {
                return true;
            }
            if matches!(rest.get(3), None | Some(b'/')) {
                return false;
            }
            // A symlink may not be named ".gitmodules" either.
            if is_symlink {
                let tail = &rest[3..];
                if tail.len() >= 7 && tail[..7].eq_ignore_ascii_case(b"modules") {
                    return !matches!(tail.get(7), None | Some(b'/'));
                }
            }
            true
        }
        // ".." followed by NUL or a slash.
        b'.' => !matches!(rest.get(1), None | Some(b'/')),
        _ => true,
    }
}

/// `verify_path()` (read-cache.c:839): may this path be an index entry at all?
/// The rule runs at the start of the path and again after every `/`, so it rules
/// out an empty name, a leading or doubled or trailing separator, and any `.`,
/// `..` or `.git` component.
///
/// Not reproduced: the `protect_hfs`/`protect_ntfs` arms, which also reject the
/// Unicode- and 8.3-obfuscated spellings of `.git` (`is_hfs_dotgit()`,
/// `is_ntfs_dotgit()`), and the Windows-only `has_dos_drive_prefix()` /
/// `is_valid_path()` gates — on POSIX the latter two are compiled out
/// (git-compat-util.h:224-229, :265).
pub(crate) fn verify_path(path: &str, mode: u32) -> bool {
    let is_symlink = mode & 0o170000 == 0o120000;
    let b = path.as_bytes();
    let mut i = 0usize;
    loop {
        match b.get(i) {
            // The end of the string here is an empty path or a trailing '/'.
            None => return false,
            // A leading '/', or a doubled one.
            Some(b'/') => return false,
            Some(b'.') if !verify_dotfile(&b[i + 1..], is_symlink) => return false,
            _ => {}
        }
        i += 1;
        // Scan to the next separator; the checks above then run on what follows it.
        match b[i..].iter().position(|&c| c == b'/') {
            None => return true,
            Some(off) => i += off + 1,
        }
    }
}

/// `build_fake_ancestor()` (apply.c:4243): write, to the file `--build-fake-ancestor`
/// names, an index holding one entry per patch that is not a creation — the path's
/// pre-image, taken from the blob its `index <old>..` line points at.
///
/// The three ways git finds that blob, in its order: the `index` line's id (however
/// abbreviated) resolved against the object store; failing that, and only for a patch
/// that adds and deletes no line, the path's current index entry (`get_current_oid`,
/// a mode-only change); failing that, the run is over. A submodule's comes
/// from `preimage_oid_in_gitlink_patch()`.
///
/// git's entries carry the stat `refresh_cache_entry()` fills in; these are zeroed,
/// which no reader of a fake ancestor consults — `git am -3` uses it as a tree.
fn build_fake_ancestor(patches: &[Patch], path: &str, reverse: bool, quiet: bool) -> Result<bool> {
    let repo = crate::setup::discover()?;
    let mut result = gix::index::File::from_state(
        gix::index::State::new(repo.object_hash()),
        std::path::PathBuf::from(path),
    );
    // `get_current_oid()`'s source, read once and only if a mode-only change asks.
    let current = || repo.open_index().ok();
    for p in patches {
        if p.is_new {
            continue;
        }
        let name = p.old_name.as_deref().or(p.new_name.as_deref()).unwrap_or_default();
        let prefix = p.preimage_id(reverse).map_or("", String::as_str);
        let gitlink = p.old_mode.is_some_and(|mode| mode & S_IFMT == S_IFGITLINK);
        let found = if gitlink { preimage_of_gitlink_patch(p, prefix, repo.object_hash()) } else { blob_by_prefix(&repo, prefix) };
        let id = match found {
            Some(id) => id,
            None if gitlink => {
                err(
                    quiet,
                    &format!("error: sha1 information is lacking or useless for submodule {name}"),
                );
                return Ok(false);
            }
            None if p.added == 0 && p.deleted == 0 => {
                match current()
                    .and_then(|idx| idx.entry_by_path(name.as_bytes().as_bstr()).map(|e| e.id))
                {
                    Some(id) => id,
                    None => {
                        err(
                            quiet,
                            &format!("error: mode change for {name}, which is not in current HEAD"),
                        );
                        return Ok(false);
                    }
                }
            }
            None => {
                err(
                    quiet,
                    &format!("error: sha1 information is lacking or useless ({name})."),
                );
                return Ok(false);
            }
        };
        let mode = create_ce_mode(p.old_mode.unwrap_or(0));
        if !verify_path(name, mode) {
            err(quiet, &format!("error: invalid path '{name}'"));
            err(quiet, &format!("error: make_cache_entry failed for path '{name}'"));
            return Ok(false);
        }
        result.dangerously_push_entry(
            Stat::default(),
            id,
            Flags::empty(),
            to_index_mode(mode),
            BString::from(name.as_bytes().to_vec()).as_ref(),
        );
    }
    result.sort_entries();
    take_fake_ancestor_lock(path)?;
    // `INDEX_STATE_INIT` leaves the version at zero, so `do_write_index()` picks it
    // (`get_index_format_default()`), and `record_eoie()` governs `EOIE` as for any
    // other index write (read-cache.c:2957).
    result.write(crate::config::index_write_options_fresh(&repo))?;
    // `write_locked_index(&result, &lock, COMMIT_LOCK)` (apply.c:4302) ends in
    // `do_write_locked_index()`'s `post-index-change` hook (read-cache.c:3166-3170).
    crate::index_racy::run_post_index_change(&repo);
    Ok(true)
}

/// `preimage_oid_in_gitlink_patch()` (apply.c:4220-4252): the commit a submodule patch starts from,
/// read off its one `-Subproject commit` line when that agrees with the `index` line's `prefix`,
/// or else the `index` line's own id if it is a full one.
fn preimage_of_gitlink_patch(p: &Patch, prefix: &str, kind: gix::hash::Kind) -> Option<ObjectId> {
    let from_hunk = || {
        let [h] = &p.hunks[..] else { return None };
        if h.old_pos != 1 || h.pre.len() != 1 || h.body.first()?.1 != b'-' {
            return None;
        }
        let hex = h.pre[0].strip_prefix(b"Subproject commit ")?.strip_suffix(b"\n")?;
        let id = ObjectId::from_hex(hex).ok().filter(|id| id.kind() == kind)?;
        hex.starts_with(prefix.as_bytes()).then_some(id)
    };
    from_hunk().or_else(|| ObjectId::from_hex(prefix.as_bytes()).ok().filter(|id| id.kind() == kind))
}

/// `hold_lock_file_for_update(&lock, state->fake_ancestor, LOCK_DIE_ON_ERROR)` (apply.c:4243): the
/// `<file>.lock` is created exclusively before the index is written, and a refusal is
/// `unable_to_lock_message()` as a `die()`, named by the absolute path (lockfile.c). Letting the
/// index writer find the lock itself reported a missing directory as lock contention, which the
/// dispatcher answers by queueing the command as a job.
fn take_fake_ancestor_lock(path: &str) -> Result<()> {
    let lock = std::env::current_dir()?.join(format!("{path}.lock"));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
        Ok(_) => {
            let _ = std::fs::remove_file(&lock);
            Ok(())
        }
        Err(e) => {
            let text = e.to_string();
            let reason = super::add::strip_os_error(&text);
            // 2.56 shortened the long editor/crash hint to one line (lockfile.c).
            let hint = if e.kind() == std::io::ErrorKind::AlreadyExists {
                ".\n\nAnother git process seems to be running in this repository, or the lock file may be stale"
            } else {
                ""
            };
            Err(crate::fatal::die(format!("Unable to create '{}': {reason}{hint}", lock.display())))
        }
    }
}

/// `repo_get_oid_blob()` for the `index` line's id: git writes it abbreviated, so
/// this resolves a prefix, and only a blob answers.
fn blob_by_prefix(repo: &gix::Repository, hex: &str) -> Option<ObjectId> {
    let prefix = gix::hash::Prefix::from_hex(hex).ok()?;
    let id = match repo.objects.lookup_prefix(prefix, None).ok()?? {
        Ok(id) => id,
        // Ambiguous — git's `get_oid` would refuse it too.
        Err(()) => return None,
    };
    let obj = repo.try_find_object(id).ok()??;
    (obj.kind == gix::object::Kind::Blob).then_some(id)
}

/// `check_unsafe_path()` (apply.c:4036): the per-patch gate `--unsafe-paths`
/// waives. Returns the offending name, which the caller reports as git does —
/// `error: invalid path '<name>'`, and then exit 128 for the whole run.
///
/// Which names are examined is git's own selection: a deletion is judged on the
/// path it removes, a creation on the path it makes, and everything else on both.
fn check_unsafe_path(p: &Patch) -> Option<&str> {
    let old_name = if p.is_delete || !p.is_new {
        p.old_name.as_deref()
    } else {
        None
    };
    let new_name = if p.is_delete { None } else { p.new_name.as_deref() };
    if let Some(old) = old_name {
        if !verify_path(old, p.old_mode.unwrap_or(0)) {
            return Some(old);
        }
    }
    if let Some(new) = new_name {
        if !verify_path(new, p.new_mode.unwrap_or(0)) {
            return Some(new);
        }
    }
    None
}

/// `prefix_patch()` (apply.c:2191): a patch that is not already root-relative has
/// the invocation prefix prepended to both of its names, exactly as `prefix_one()`
/// does. A `/dev/null` side is `None` here and stays that way.
fn prefix_patch(p: &mut Patch, prefix: &str) {
    if p.is_toplevel_relative {
        return;
    }
    for n in [&mut p.old_name, &mut p.new_name].into_iter().flatten() {
        *n = format!("{prefix}{n}");
    }
}

/// `setup_git_directory()`'s two results, in one step: chdir to the top of the
/// worktree and return the slash-terminated path of the directory the command was
/// invoked from, relative to that top. Empty when already at the top, when the
/// repository is bare, or when there is no repository at all — the three cases where
/// git leaves `state->prefix` NULL and every path in the patch is taken as given.
fn worktree_prefix() -> Result<String> {
    let Ok(repo) = crate::setup::discover() else {
        return Ok(String::new());
    };
    let Some(workdir) = repo.workdir() else {
        return Ok(String::new());
    };
    // A work tree that does not exist (`--work-tree=<missing>`) cannot be entered; git leaves the
    // process where it stands and takes the patch's paths as given.
    let Ok(root) = workdir.canonicalize() else {
        return Ok(String::new());
    };
    let here = std::env::current_dir()?.canonicalize()?;
    let Ok(rel) = here.strip_prefix(&root) else {
        return Ok(String::new());
    };
    if rel.as_os_str().is_empty() {
        return Ok(String::new());
    }
    // Every path this port compares the prefix against is a slash-joined patch
    // header name, so the prefix is built the same way rather than through the
    // platform separator.
    let mut parts: Vec<String> = Vec::new();
    for c in rel.components() {
        parts.push(c.as_os_str().to_string_lossy().into_owned());
    }
    std::env::set_current_dir(&root)?;
    Ok(format!("{}/", parts.join("/")))
}

/// Undo git's C-style quoting when a header path is wrapped in double quotes.
fn unquote(s: &str) -> Result<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() < 2 || b[0] != b'"' || b[b.len() - 1] != b'"' {
        return Ok(b.to_vec());
    }
    let inner = &b[1..b.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] != b'\\' {
            out.push(inner[i]);
            i += 1;
            continue;
        }
        i += 1;
        let Some(&c) = inner.get(i) else {
            crate::git_fatal!("corrupt quoted path {s:?}");
        };
        i += 1;
        match c {
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b't' => out.push(b'\t'),
            b'n' => out.push(b'\n'),
            b'v' => out.push(0x0b),
            b'f' => out.push(0x0c),
            b'r' => out.push(b'\r'),
            b'"' | b'\\' => out.push(c),
            b'0'..=b'7' => {
                let mut v = u32::from(c - b'0');
                for _ in 0..2 {
                    match inner.get(i) {
                        Some(&d) if (b'0'..=b'7').contains(&d) => {
                            v = v * 8 + u32::from(d - b'0');
                            i += 1;
                        }
                        _ => break,
                    }
                }
                out.push(v as u8);
            }
            _ => crate::git_fatal!("corrupt quoted path {s:?}"),
        }
    }
    Ok(out)
}

/// `quote_c_style()`: the name verbatim unless some byte needs escaping, in which
/// case the whole name double-quoted with C escapes. The table and the
/// `core.quotePath` flag it reads live in [`crate::quote`], shared with every
/// other verb that prints a path.
fn quote_path(path: &str) -> String {
    crate::quote::quoted_name_string(path.as_bytes())
}

/// `parse_mode_line()` (apply.c:1006-1021): `strtoul()` in base 8, which whitespace or the end of
/// the line has to follow, brought down to a mode git records (`canon_mode()`, object.h:145-154).
fn parse_mode(s: &str) -> Option<u32> {
    let s = s.trim_start();
    let digits = s.bytes().take_while(|b| (b'0'..=b'7').contains(b)).count();
    if digits == 0 || !s.as_bytes().get(digits).is_none_or(|&b| c_space(b)) {
        return None;
    }
    let mode = u32::from_str_radix(&s[..digits], 8).unwrap_or(u32::MAX);
    Some(match mode & S_IFMT {
        S_IFREG => S_IFREG | if mode & 0o100 != 0 { 0o755 } else { 0o644 },
        S_IFLNK => S_IFLNK,
        0o040000 => 0o040000,
        _ => S_IFGITLINK,
    })
}

// ---------------------------------------------------------------------------
// output and filesystem
// ---------------------------------------------------------------------------

/// `--numstat`: `<added>\t<deleted>\t<path>`, `-\t-\t` for binary patches, the
/// post-image path (pre-image for a deletion), quoted unless `-z`.
fn render_numstat(patches: &[Patch], nul: bool) -> String {
    let mut out = String::new();
    for p in patches {
        if p.binary {
            out.push_str("-\t-\t");
        } else {
            out.push_str(&format!("{}\t{}\t", p.added, p.deleted));
        }
        let name = p
            .new_name
            .as_deref()
            .or(p.old_name.as_deref())
            .unwrap_or_default();
        if nul {
            out.push_str(name);
            out.push('\0');
        } else {
            out.push_str(&quote_path(name));
            out.push('\n');
        }
    }
    out
}

// ---------------------------------------------------------------------------
// --stat / --summary — port of apply.c:show_stats / summary_patch_list
// ---------------------------------------------------------------------------

/// `--stat`: git's scaled diffstat graph, one line per patch plus a summary
/// tail. A direct port of apply.c's `show_stats` / `stat_patch_list`: the name
/// column is `min(max quoted-name length, 50)` wide, the `+`/`-` graph is scaled
/// so the widest change fills `70 - name_column` columns (or is drawn 1:1 when it
/// already fits), and each line's decimal count is the file's added+deleted total.
fn render_stat(patches: &[Patch]) -> String {
    let mut names: Vec<String> = Vec::with_capacity(patches.len());
    let (mut adds, mut dels, mut max_len, mut max_change) = (0usize, 0usize, 0usize, 0usize);
    for p in patches {
        let raw = p.new_name.as_deref().or(p.old_name.as_deref()).unwrap_or("");
        let q = quote_path(raw);
        // `patch_stats()` (apply.c) widens `max_len` with *both* names, while
        // `show_stats()` prints only the post-image one — so a rename or a copy
        // sizes the column by whichever of its two names is longer.
        for name in [p.old_name.as_deref(), p.new_name.as_deref()].into_iter().flatten() {
            max_len = max_len.max(quote_path(name).len());
        }
        max_change = max_change.max(p.added + p.deleted);
        adds += p.added;
        dels += p.deleted;
        names.push(q);
    }
    let m = max_len.min(50);
    let graph_max = if m + max_change > 70 { 70 - m } else { max_change };

    let mut out = String::new();
    for (p, q) in patches.iter().zip(names.iter()) {
        let display = if q.len() > m { truncate_name(q, m) } else { q.clone() };
        if p.binary {
            out.push_str(&format!(" {display:<m$} |  Bin\n"));
            continue;
        }
        out.push_str(&format!(" {display:<m$} |"));
        let (add, del) = scale_graph(p.added, p.deleted, graph_max, max_change);
        out.push_str(&format!(
            "{:5} {}{}\n",
            p.added + p.deleted,
            "+".repeat(add),
            "-".repeat(del)
        ));
    }
    out.push_str(&stat_summary_line(patches.len(), adds, dels));
    out
}

/// Scale a hunk's add/delete counts into graph columns (apply.c's rounding:
/// `(n * max + max_change/2) / max_change`, with `del` taking the remainder).
fn scale_graph(add: usize, del: usize, graph_max: usize, max_change: usize) -> (usize, usize) {
    if max_change == 0 {
        return (0, 0);
    }
    let total = ((add + del) * graph_max + max_change / 2) / max_change;
    let a = (add * graph_max + max_change / 2) / max_change;
    (a, total - a)
}

/// Truncate an over-long stat name to the column width, keeping a trailing path
/// component and prefixing `...` (apply.c's `strchr` from `len + 3 - max`).
fn truncate_name(q: &str, m: usize) -> String {
    let bytes = q.as_bytes();
    let start = q.len() + 3 - m;
    let cut = bytes[start..]
        .iter()
        .position(|&b| b == b'/')
        .map(|i| start + i)
        .unwrap_or(start);
    format!("...{}", &q[cut..])
}

/// The `--stat` tail: `N files changed, X insertions(+), Y deletions(-)`, with
/// git's singular/plural forms and the clause-omission rules from diff.c's
/// `print_stat_summary`.
fn stat_summary_line(files: usize, ins: usize, del: usize) -> String {
    if files == 0 {
        return " 0 files changed\n".to_string();
    }
    let mut s = format!(" {} {} changed", files, if files == 1 { "file" } else { "files" });
    if ins > 0 || del == 0 {
        s.push_str(&format!(
            ", {} {}(+)",
            ins,
            if ins == 1 { "insertion" } else { "insertions" }
        ));
    }
    if del > 0 || ins == 0 {
        s.push_str(&format!(
            ", {} {}(-)",
            del,
            if del == 1 { "deletion" } else { "deletions" }
        ));
    }
    s.push('\n');
    s
}

/// `--summary`: git's `summary_patch_list` — one line per patch that creates,
/// deletes, renames, or changes the mode of a file (pure content edits print
/// nothing).
fn render_summary(patches: &[Patch], checked: bool) -> String {
    let mut out = String::new();
    for p in patches {
        // `summary_patch_list()` (apply.c:4382-4405): creation and deletion first,
        // then a rename or copy line, then a `-B` rewrite's line — each of those two
        // followed by `show_mode_change(p, 0)`, which names no path — and otherwise
        // a bare mode change, which does.
        let mode_change = |show_name: bool| -> String {
            match (p.old_mode, p.new_mode) {
                (Some(om), Some(nm)) if om != 0 && nm != 0 && om != nm => match show_name {
                    true => format!(
                        " mode change {om:06o} => {nm:06o} {}\n",
                        p.new_name.as_deref().unwrap_or("")
                    ),
                    false => format!(" mode change {om:06o} => {nm:06o}\n"),
                },
                _ => String::new(),
            }
        };
        if p.is_new || (!checked && maybe_new(p)) {
            out.push_str(&file_mode_name("create", p.new_mode, p.new_name.as_deref()));
        } else if p.is_delete || maybe_delete(p) {
            out.push_str(&file_mode_name("delete", p.old_mode, p.old_name.as_deref()));
        } else if p.is_rename || p.is_copy {
            out.push_str(&rename_line(p));
            out.push_str(&mode_change(false));
        } else if p.score != 0 {
            out.push_str(&format!(
                " rewrite {} ({}%)\n",
                p.new_name.as_deref().unwrap_or(""),
                p.score
            ));
            out.push_str(&mode_change(false));
        } else {
            out.push_str(&mode_change(true));
        }
    }
    out
}

/// `show_file_mode_name()` (apply.c:4342-4348).
fn file_mode_name(what: &str, mode: Option<u32>, name: Option<&str>) -> String {
    let name = name.unwrap_or("");
    match mode.filter(|&mode| mode != 0) {
        Some(mode) => format!(" {what} mode {mode:06o} {name}\n"),
        None => format!(" {what} {name}\n"),
    }
}

/// apply.c's `show_rename_copy`: strip the common leading *directory* prefix (whole
/// `foo/` components only, no suffix folding) and render `dir/{old => new}` when a
/// prefix was found, else `old => new`.
fn rename_line(p: &Patch) -> String {
    let verb = if p.is_copy { "copy" } else { "rename" };
    let old = p.old_name.as_deref().unwrap_or("");
    let new = p.new_name.as_deref().unwrap_or("");
    let (ob, nb) = (old.as_bytes(), new.as_bytes());
    let mut pfx = 0usize;
    loop {
        let so = ob[pfx..].iter().position(|&b| b == b'/');
        let sn = nb[pfx..].iter().position(|&b| b == b'/');
        match (so, sn) {
            (Some(a), Some(b)) if a == b && ob[pfx..pfx + a] == nb[pfx..pfx + b] => {
                pfx += a + 1;
            }
            _ => break,
        }
    }
    if pfx > 0 {
        format!(
            " {verb} {}{{{} => {}}} ({}%)\n",
            &old[..pfx],
            &old[pfx..],
            &new[pfx..],
            p.score
        )
    } else {
        format!(" {verb} {old} => {new} ({}%)\n", p.score)
    }
}

// ---------------------------------------------------------------------------
// --include / --exclude — port of apply.c:use_patch + wildmatch (flags 0)
// ---------------------------------------------------------------------------

/// `say_patch_name()` (apply.c:370-388): `old => new` when the patch renames, else the
/// post-image name (the pre-image one for a deletion), each through `quote_c_style()`.
fn say_patch_name(p: &Patch) -> String {
    let quote = |n: &str| crate::quote::quoted_name_string(n.as_bytes());
    match (p.old_name.as_deref(), p.new_name.as_deref()) {
        (Some(old), Some(new)) if old != new => format!("{} => {}", quote(old), quote(new)),
        (_, Some(n)) | (Some(n), None) => quote(n),
        (None, None) => String::new(),
    }
}

/// Whether a patch survives the `--include`/`--exclude` rule list: the first rule
/// whose glob matches the patch's post-image name decides (its include/exclude
/// sense); with no match, a path is kept unless any `--include` rule exists.
fn use_patch(p: &Patch, prefix: &str, limits: &[(bool, String)], has_include: bool) -> bool {
    let name = p.new_name.as_deref().or(p.old_name.as_deref()).unwrap_or("");
    // "Paths outside are not touched regardless of `--include`" (apply.c:2218): the
    // path must live strictly *below* the directory `git apply` was invoked from.
    if !prefix.is_empty() {
        match name.strip_prefix(prefix) {
            Some(rest) if !rest.is_empty() => {}
            _ => return false,
        }
    }
    for (is_include, pat) in limits {
        if wildmatch0(pat.as_bytes(), name.as_bytes()) {
            return *is_include;
        }
    }
    !has_include
}

/// `wildmatch(pattern, text, 0)`: `*` matches any run *including* `/`, `?` a single
/// byte, `[...]` a bracket set (with `!`/`^` negation and `a-z` ranges), and `\`
/// escapes the next byte. POSIX `[:class:]` names are not handled (unused here).
fn wildmatch0(pat: &[u8], text: &[u8]) -> bool {
    match pat.first() {
        None => text.is_empty(),
        Some(b'*') => {
            if wildmatch0(&pat[1..], text) {
                return true;
            }
            match text.split_first() {
                Some((_, trest)) => wildmatch0(pat, trest),
                None => false,
            }
        }
        Some(b'?') => match text.split_first() {
            Some((_, trest)) => wildmatch0(&pat[1..], trest),
            None => false,
        },
        Some(b'[') => match text.split_first() {
            Some((&c, trest)) => match match_class(pat, c) {
                Some((true, np)) => wildmatch0(&pat[np..], trest),
                Some((false, _)) => false,
                None => c == b'[' && wildmatch0(&pat[1..], trest),
            },
            None => false,
        },
        Some(b'\\') if pat.len() >= 2 => match text.split_first() {
            Some((&c, trest)) if c == pat[1] => wildmatch0(&pat[2..], trest),
            _ => false,
        },
        Some(&pc) => match text.split_first() {
            Some((&c, trest)) if c == pc => wildmatch0(&pat[1..], trest),
            _ => false,
        },
    }
}

/// Match one `[...]` bracket expression against byte `c`. Returns
/// `(matched, index just past the ']')`, or `None` if the class is unterminated
/// (so the caller can treat `[` as a literal).
fn match_class(pat: &[u8], c: u8) -> Option<(bool, usize)> {
    let mut i = 1;
    let negated = matches!(pat.get(i), Some(&b'!') | Some(&b'^'));
    if negated {
        i += 1;
    }
    let start = i;
    let mut matched = false;
    loop {
        match pat.get(i) {
            None => return None,
            Some(&b']') if i > start => {
                i += 1;
                break;
            }
            Some(&ch) => {
                let is_range = pat.get(i + 1) == Some(&b'-')
                    && pat.get(i + 2).is_some_and(|&d| d != b']');
                if is_range {
                    if ch <= c && c <= pat[i + 2] {
                        matched = true;
                    }
                    i += 3;
                } else {
                    if ch == c {
                        matched = true;
                    }
                    i += 1;
                }
            }
        }
    }
    Some((matched ^ negated, i))
}

// ---------------------------------------------------------------------------
// whitespace checking — apply.c's ws_check path
// ---------------------------------------------------------------------------

/// `check_old_for_crlf()` (apply.c:1716): a context or removed line that ends `\r\n`
/// means the *pre-image* is a CRLF file, so the `\r` the patch adds back on every
/// line is not a whitespace error.
fn ends_with_crlf(line: &[u8]) -> bool {
    line.ends_with(b"\r\n")
}

/// `patch->ws_rule` once `parse_fragment()` has walked the whole patch — the value
/// `apply_one_fragment()` and `match_fragment()` see, since parsing finishes before
/// anything is applied. `check_old_for_crlf()` only ever ORs bits in, so this is the
/// accumulated form rather than the per-line one [`ws_targets`] reports against.
fn patch_ws_rule(p: &Patch, base: u32) -> u32 {
    let mut rule = base;
    for h in &p.hunks {
        for &(_, marker, idx) in &h.body {
            if marker != b'+' && h.pre.get(idx).is_some_and(|l| ends_with_crlf(l)) {
                rule |= super::diff_color::WS_CR_AT_EOL;
            }
        }
    }
    rule
}

/// The whitespace side of `struct apply_state`, which outlives one input: the counts the closing
/// summary prints and the squelch on the per-line reports.
struct WsState {
    action: WsAction,
    /// `squelch_whitespace_errors`: report this many lines, 0 for all (`error-all`, apply.c:81-85).
    squelch: usize,
    quiet: bool,
    /// `whitespace_error`.
    errors: usize,
    /// `applied_after_fixing_ws`.
    applied_after_fixing: usize,
    /// `apply_one_fragment()` cleared `state->apply` (apply.c:3202-3203).
    stop_apply: bool,
}

impl WsState {
    /// `record_ws_error()` (apply.c:1683-1712) for `line`, without its newline.
    fn record(&mut self, result: u32, line: &[u8], (file, linenr): (String, usize)) {
        if result == 0 {
            return;
        }
        self.errors += 1;
        if (self.squelch != 0 && self.squelch < self.errors) || self.quiet {
            return;
        }
        let what = super::diff_color::whitespace_error_string(result);
        let mut out = format!("{file}:{linenr}: {what}.\n").into_bytes();
        // `%.*s` stops at a NUL.
        out.extend(line.iter().take_while(|&&b| b != 0));
        out.push(b'\n');
        let _ = std::io::Write::write_all(&mut std::io::stderr(), &out);
    }
}

/// The whitespace half of `parse_fragment()` (apply.c:1784-1887) over the hunks of `p`, whose path
/// has the rule `base`: report the lines that break it, and answer the rule the patch ends up with.
///
/// A symlink is not held to `incomplete-line`, and a context or removed line ending in CRLF turns
/// `cr-at-eol` on from there on (`check_old_for_crlf()`). Context lines are only checked when they
/// are to be fixed, in a patch that is not reversed.
fn report_whitespace(p: &Patch, base: u32, spans: &InputSpans, reverse: bool, ws: &mut WsState) -> u32 {
    use super::diff_color::{WS_CR_AT_EOL, WS_INCOMPLETE_LINE};
    let mut rule = base;
    if is_symlink_mode(p.new_mode.or(p.old_mode)) {
        rule &= !WS_INCOMPLETE_LINE;
    }
    for h in &p.hunks {
        for &(input_idx, marker, idx) in &h.body {
            let Some(line) = (if marker == b'+' { h.post.get(idx) } else { h.pre.get(idx) }) else {
                continue;
            };
            if marker != b'+' && ends_with_crlf(line) {
                rule |= WS_CR_AT_EOL;
            }
            let checked = match marker {
                b'+' => ws.action != WsAction::Silent,
                b' ' => ws.action == WsAction::Fix && !reverse,
                _ => false,
            };
            if !checked {
                continue;
            }
            let mut result = super::diff_color::ws_check(line, rule);
            let complete = line.last() == Some(&b'\n');
            if !complete && rule & WS_INCOMPLETE_LINE != 0 {
                result |= WS_INCOMPLETE_LINE;
            }
            // `len - 2`, which drops the newline; an incomplete line has none, so without the
            // `incomplete-line` compensation its last letter goes (apply.c:1699-1705).
            let shown = if complete || result & WS_INCOMPLETE_LINE == 0 {
                &line[..line.len().saturating_sub(1)]
            } else {
                &line[..]
            };
            ws.record(result, shown, spans.location(input_idx));
        }
    }
    rule
}

/// The closing summary of `apply_all_patches()` (apply.c:5155-5185). `apply` is `state->apply`:
/// when nothing was written, `fix` reports the breakage, not the repair.
fn ws_summary(ws: &WsState, apply: bool) {
    let n = ws.errors;
    if n == 0 {
        return;
    }
    if ws.squelch != 0 && ws.squelch < n {
        let squelched = n - ws.squelch;
        err(
            ws.quiet,
            &format!("warning: squelched {squelched} whitespace {}", plural_errors(squelched)),
        );
    }
    let adds = if n == 1 { "line adds" } else { "lines add" };
    if ws.action == WsAction::Error {
        err(ws.quiet, &format!("error: {n} {adds} whitespace errors."));
    } else if ws.applied_after_fixing > 0 && apply {
        let n = ws.applied_after_fixing;
        let lines = if n == 1 { "line" } else { "lines" };
        err(ws.quiet, &format!("warning: {n} {lines} applied after fixing whitespace errors."));
    } else {
        err(ws.quiet, &format!("warning: {n} {adds} whitespace errors."));
    }
}

/// `Q_("whitespace error", "whitespace errors", n)`.
fn plural_errors(n: usize) -> &'static str {
    if n == 1 {
        "error"
    } else {
        "errors"
    }
}

// ---------------------------------------------------------------------------
// binary patches — apply.c's `GIT binary patch` payload
// ---------------------------------------------------------------------------

/// One `GIT binary patch` fragment: how to turn the pre-image into the post-image.
#[derive(Clone)]
enum BinaryPayload {
    /// `literal <size>`: the inflated bytes are the whole post-image.
    Literal(Vec<u8>),
    /// `delta <size>`: the inflated bytes are a git delta against the pre-image.
    Delta(Vec<u8>),
}

impl BinaryPayload {
    /// The post-image this payload produces from `base`.
    fn rebuild(&self, base: &[u8]) -> Option<Vec<u8>> {
        match self {
            BinaryPayload::Literal(data) => Some(data.clone()),
            BinaryPayload::Delta(delta) => apply_git_delta(base, delta),
        }
    }
}

/// `patch_delta()` (patch-delta.c): a size header for each side, then copy-from-base
/// and insert-literal instructions. `None` when the delta does not describe `base`.
fn apply_git_delta(base: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let varint = |pos: &mut usize| -> Option<usize> {
        let mut value = 0usize;
        let mut shift = 0u32;
        loop {
            let byte = *delta.get(*pos)?;
            *pos += 1;
            value |= ((byte & 0x7f) as usize) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
        }
    };
    if varint(&mut pos)? != base.len() {
        return None;
    }
    let target_size = varint(&mut pos)?;
    let mut out: Vec<u8> = Vec::with_capacity(target_size);
    while pos < delta.len() {
        let op = delta[pos];
        pos += 1;
        if op & 0x80 != 0 {
            // Copy: the low bits say which offset/size bytes are present.
            let mut offset = 0usize;
            let mut size = 0usize;
            for (bit, shift) in [(0x01, 0), (0x02, 8), (0x04, 16), (0x08, 24)] {
                if op & bit != 0 {
                    offset |= (*delta.get(pos)? as usize) << shift;
                    pos += 1;
                }
            }
            for (bit, shift) in [(0x10, 0), (0x20, 8), (0x40, 16)] {
                if op & bit != 0 {
                    size |= (*delta.get(pos)? as usize) << shift;
                    pos += 1;
                }
            }
            if size == 0 {
                size = 0x10000;
            }
            out.extend_from_slice(base.get(offset..offset.checked_add(size)?)?);
        } else if op != 0 {
            let len = op as usize;
            out.extend_from_slice(delta.get(pos..pos + len)?);
            pos += len;
        } else {
            // A zero opcode is reserved and git refuses it.
            return None;
        }
    }
    (out.len() == target_size).then_some(out)
}

/// `parse_binary_hunk()` (apply.c:2030-2136): one `literal <n>` or `delta <n>` block starting at
/// line `i`, and the line after the blank one that ends it. `Ok(None)` is no block there at all;
/// `Err` is a corrupt one, with the line it gives up on and what that line says.
fn parse_binary_block(
    lines: &[&[u8]],
    mut i: usize,
) -> std::result::Result<Option<(BinaryPayload, usize)>, (usize, String)> {
    let Some(head) = lines.get(i) else {
        return Ok(None);
    };
    let (literal, size) = if let Some(n) = head.strip_prefix(b"literal ") {
        (true, n)
    } else if let Some(n) = head.strip_prefix(b"delta ") {
        (false, n)
    } else {
        return Ok(None);
    };
    // `strtoul()`.
    let size = size.trim_ascii_start();
    let digits = size.iter().take_while(|b| b.is_ascii_digit()).count();
    let size: usize = txt(&size[..digits]).parse().unwrap_or(0);
    i += 1;
    let mut encoded: Vec<u8> = Vec::new();
    loop {
        let line = lines.get(i).copied().unwrap_or_default();
        if line.len() == 1 {
            i += 1;
            break;
        }
        let corrupt = || (i, String::from_utf8_lossy(&line[..line.len().saturating_sub(1)]).into_owned());
        // "Minimum line is "A00000\n" which is 7-byte long, and the line length must be multiple
        // of 5 plus 2."
        if line.len() < 7 || (line.len() - 2) % 5 != 0 {
            return Err(corrupt());
        }
        let max_byte_length = (line.len() - 2) / 5 * 4;
        // The leading letter is the count of raw bytes this line decodes to:
        // `A`-`Z` is 1-26, `a`-`z` is 27-52.
        let byte_length = match line[0] {
            c @ b'A'..=b'Z' => (c - b'A') as usize + 1,
            c @ b'a'..=b'z' => (c - b'a') as usize + 27,
            _ => return Err(corrupt()),
        };
        if max_byte_length < byte_length || byte_length + 4 <= max_byte_length {
            return Err(corrupt());
        }
        match super::binary_patch::decode_base85(&line[1..line.len() - 1], byte_length) {
            Some(decoded) => encoded.extend_from_slice(&decoded),
            None => return Err(corrupt()),
        }
        i += 1;
    }
    // `inflate_it()` into a buffer of exactly the stated size; anything else is corrupt.
    let mut inflate = gix::zlib::Inflate::default();
    let mut out = vec![0u8; size];
    match inflate.once(&encoded, out.as_mut_slice()) {
        Ok((_, _, written)) if written == size => {}
        _ => return Err((i - 1, String::new())),
    }
    let payload = if literal { BinaryPayload::Literal(out) } else { BinaryPayload::Delta(out) };
    Ok(Some((payload, i)))
}

/// `apply_binary()` (apply.c:3276): rebuild a binary file's post-image, refusing
/// unless the `index` line named both ids in full and the pre-image is the one the
/// payload was made against.
///
/// `reverse` is `state->apply_in_reverse`. [`Patch::reverse`] has already swapped the
/// names and modes by the time this runs, but it leaves `index_old`/`index_new` in
/// file order, so the swap `reverse_patches()` performs on the two oid prefixes
/// (apply.c:2340) — and the matching switch to the *reverse* payload
/// (apply.c:3245-3251) — happen here instead.
fn rebuild_binary(
    repo: Option<&gix::Repository>,
    p: &Patch,
    pre: &[u8],
    reverse: bool,
) -> std::result::Result<Vec<u8>, String> {
    // `apply_binary()`'s own name, which prefers the pre-image side.
    let name = p
        .old_name
        .clone()
        .or_else(|| p.new_name.clone())
        .unwrap_or_default();
    let kind = repo.map_or(gix::hash::Kind::Sha1, |repo| repo.object_hash());
    let hexsz = kind.len_in_hex();
    let (Some(old_id), Some(new_id)) = (
        p.preimage_id(reverse),
        if reverse {
            p.index_old.as_ref()
        } else {
            p.index_new.as_ref()
        },
    ) else {
        return Err(format!(
            "cannot apply binary patch to '{name}' without full index line"
        ));
    };
    if old_id.len() != hexsz || new_id.len() != hexsz {
        return Err(format!(
            "cannot apply binary patch to '{name}' without full index line"
        ));
    }

    // `apply_binary()` (apply.c:3295-3313): a patch with a pre-image side has to meet
    // contents that hash to the id it names — and the id git reports back is the one
    // it just computed from those contents, not the one the patch asked for. A patch
    // with no pre-image side (a creation) instead requires the target to be empty,
    // and that is decided by `patch->old_name`, never by the bytes.
    let have = blob_hex(kind, pre);
    if p.old_name.is_none() {
        if !pre.is_empty() {
            return Err(format!(
                "the patch applies to an empty '{name}' but it is not empty"
            ));
        }
    } else if have != *old_id {
        return Err(format!(
            "the patch applies to '{name}' ({have}), which does not match the current contents."
        ));
    }

    // A null post-image id is a deletion; the payload describes nothing (apply.c:3316).
    if new_id.bytes().all(|b| b == b'0') {
        return Ok(Vec::new());
    }

    // "We already have the postimage" (apply.c:3321): when the object store can hand
    // over the result there is no need for the payload at all — which is how a
    // reverse-apply of a patch that carries no reverse hunk still works, as long as
    // the blob it rebuilds is one the repository already holds.
    if let Some(result) = read_blob_by_hex(repo, new_id) {
        return Ok(result);
    }

    // `apply_binary_fragment()` (apply.c:3230), whose own name prefers the post-image
    // side, picks the second payload when reversing.
    let frag_name = p
        .new_name
        .clone()
        .or_else(|| p.old_name.clone())
        .unwrap_or_default();
    let payload = if reverse {
        let Some(payload) = &p.binary_reverse else {
            if p.binary_forward.is_none() {
                return Err(format!("missing binary patch data for '{frag_name}'"));
            }
            return Err(format!(
                "cannot reverse-apply a binary patch without the reverse hunk to '{frag_name}'"
            ));
        };
        payload
    } else {
        let Some(payload) = &p.binary_forward else {
            return Err(format!("missing binary patch data for '{frag_name}'"));
        };
        payload
    };

    let Some(result) = payload.rebuild(pre) else {
        return Err(format!("binary patch does not apply to '{name}'"));
    };
    let got = blob_hex(kind, &result);
    if got != *new_id {
        return Err(format!(
            "binary patch to '{name}' creates incorrect result (expecting {new_id}, got {got})"
        ));
    }
    Ok(result)
}

/// The object `hex` names, if the repository has it.
fn read_blob_by_hex(repo: Option<&gix::Repository>, hex: &str) -> Option<Vec<u8>> {
    let id = ObjectId::from_hex(hex.as_bytes()).ok()?;
    Some(repo?.try_find_object(id).ok()??.data.clone())
}

/// `hash_object_file(the_hash_algo, …, OBJ_BLOB)`, in hex.
fn blob_hex(kind: gix::hash::Kind, data: &[u8]) -> String {
    gix::objs::compute_hash(kind, gix::objs::Kind::Blob, data)
        .map(|id| id.to_hex().to_string())
        .unwrap_or_default()
}

/// `ws_fix_copy()` (ws.c:288-): `src` with what `rule` calls broken put right, and whether anything
/// had to be. `src` normally ends in `\n`, unless it is the incomplete last line.
fn ws_fix_copy(src: &[u8], rule: u32) -> (Vec<u8>, bool) {
    use super::diff_color::{
        ws_tab_width, WS_BLANK_AT_EOL, WS_CR_AT_EOL, WS_INCOMPLETE_LINE, WS_INDENT_WITH_NON_TAB,
        WS_SPACE_BEFORE_TAB, WS_TAB_IN_INDENT,
    };
    let width = ws_tab_width(rule).max(1);
    let (mut add_nl, mut add_cr, mut fixed) = (false, false, false);
    let mut src = src;
    if rule & WS_INCOMPLETE_LINE != 0 && !src.is_empty() && !src.ends_with(b"\n") {
        fixed = true;
        add_nl = true;
    }

    // Strip trailing whitespace.
    if rule & WS_BLANK_AT_EOL != 0 {
        if let Some(rest) = src.strip_suffix(b"\n") {
            add_nl = true;
            src = rest;
            if let Some(rest) = src.strip_suffix(b"\r") {
                add_cr = rule & WS_CR_AT_EOL != 0;
                src = rest;
            }
        }
        let end = src.iter().rposition(|&b| !c_space(b)).map_or(0, |i| i + 1);
        fixed |= end != src.len();
        src = &src[..end];
    }

    // Check the indent. Both hold one past the last tab or space seen in it.
    let (mut past_tab, mut past_space) = (0usize, 0usize);
    let mut need_fix_leading_space = false;
    for (i, &ch) in src.iter().enumerate() {
        match ch {
            b'\t' => {
                past_tab = i + 1;
                need_fix_leading_space |= rule & WS_SPACE_BEFORE_TAB != 0 && past_space > 0;
            }
            b' ' => {
                past_space = i + 1;
                need_fix_leading_space |= rule & WS_INDENT_WITH_NON_TAB != 0 && width <= i + 1 - past_tab;
            }
            _ => break,
        }
    }

    let mut out = Vec::with_capacity(src.len() + 2);
    if need_fix_leading_space {
        let last = if rule & WS_INDENT_WITH_NON_TAB != 0 { past_tab.max(past_space) } else { past_tab };
        // Between `src[..last]`, strip the funny spaces, turning them into tabs as needed.
        let mut consecutive_spaces = 0;
        for &ch in &src[..last] {
            if ch != b' ' {
                consecutive_spaces = 0;
                out.push(ch);
            } else {
                consecutive_spaces += 1;
                if consecutive_spaces == width {
                    out.push(b'\t');
                    consecutive_spaces = 0;
                }
            }
        }
        out.resize(out.len() + consecutive_spaces, b' ');
        src = &src[last..];
        fixed = true;
    } else if rule & WS_TAB_IN_INDENT != 0 && past_tab > 0 {
        // Expand tabs into spaces.
        for &ch in &src[..past_tab] {
            if ch == b'\t' {
                out.resize((out.len() / width + 1) * width, b' ');
            } else {
                out.push(ch);
            }
        }
        src = &src[past_tab..];
        fixed = true;
    }
    out.extend_from_slice(src);
    if add_cr {
        out.push(b'\r');
    }
    if add_nl {
        out.push(b'\n');
    }
    (out, fixed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(name: &str, toplevel_relative: bool) -> Patch {
        Patch {
            old_name: Some(name.to_string()),
            new_name: Some(name.to_string()),
            old_mode: None,
            new_mode: None,
            is_new: false,
            is_delete: false,
            is_rename: false,
            is_copy: false,
            binary: false,
            binary_forward: None,
            binary_reverse: None,
            index_old: None,
            index_new: None,
            score: 0,
            is_toplevel_relative: toplevel_relative,
            hunks: Vec::new(),
            added: 0,
            deleted: 0,
        }
    }

    /// `use_patch()`'s prefix gate (apply.c:2219): run from `sub/`, only paths
    /// strictly below `sub/` are touched. Verified against git 2.55.0 — `git apply`
    /// from a subdirectory applies the in-tree half of a whole-tree patch and
    /// silently skips the rest, exit 0.
    #[test]
    fn the_invocation_prefix_drops_paths_outside_it() {
        let keep = patch("sub/s.txt", true);
        let outside = patch("f.txt", true);
        let sibling = patch("subsidiary/x.txt", true);
        // The prefix directory itself has an empty remainder and is not a path.
        let bare = patch("sub/", true);
        assert!(use_patch(&keep, "sub/", &[], false));
        assert!(!use_patch(&outside, "sub/", &[], false));
        assert!(!use_patch(&sibling, "sub/", &[], false));
        assert!(!use_patch(&bare, "sub/", &[], false));
        // With no prefix (invoked at the top) every path is in scope.
        assert!(use_patch(&outside, "", &[], false));
    }

    /// "Paths outside are not touched regardless of `--include`" — the prefix test
    /// runs before the rule list, so an include naming an out-of-prefix path still
    /// loses. Matching happens on the whole root-relative name, which is why
    /// `--include=deep/*` from `sub/` matches nothing.
    #[test]
    fn the_prefix_outranks_an_explicit_include() {
        let outside = patch("f.txt", true);
        let inside = patch("sub/deep/t.txt", true);
        let rules = vec![(true, "f.txt".to_string())];
        assert!(!use_patch(&outside, "sub/", &rules, true));
        let rules = vec![(true, "deep/*".to_string())];
        assert!(!use_patch(&inside, "sub/", &rules, true));
        let rules = vec![(true, "sub/deep/*".to_string())];
        assert!(use_patch(&inside, "sub/", &rules, true));
    }

    /// `guess_p_value()` (apply-lib.c:747), the inference that lets a plain
    /// `diff -u old new` patch apply with no `-p0`. Verified against git 2.55.0:
    /// `git apply --stat` over `--- s.txt`/`+++ s.txt` prints ` s.txt | 2 +-` from
    /// the worktree root, from a subdirectory, and outside a repository entirely.
    #[test]
    fn a_name_with_no_directory_part_infers_p0() {
        assert_eq!(guess_p_value("s.txt", "", ""), Some(0));
        assert_eq!(guess_p_value("s.txt", "", "sub/"), Some(0));
        // A `/dev/null` side says nothing; the caller falls back to the other one.
        assert_eq!(guess_p_value("/dev/null", "", ""), None);
        // A trailing timestamp is not part of the name.
        assert_eq!(guess_p_value("s.txt\t2005-04-07 22:13:13", "", ""), Some(0));
    }

    /// With a directory part the guess only speaks when the name embeds the
    /// invocation prefix, so an ordinary `a/`-prefixed patch keeps the default
    /// `-p1` — which is why nothing about existing patches changes.
    #[test]
    fn a_name_with_a_directory_part_needs_the_prefix_to_match() {
        assert_eq!(guess_p_value("a/s.txt", "", ""), None);
        assert_eq!(guess_p_value("a/s.txt", "", "sub/"), None);
        // `sub/s.txt` from `sub/`: the name starts with the prefix, so strip its
        // own depth (one slash → 0 components before it).
        assert_eq!(guess_p_value("sub/s.txt", "", "sub/"), Some(1));
        // `a/sub/s.txt` from `sub/`: the prefix begins after the first component.
        assert_eq!(guess_p_value("a/sub/s.txt", "", "sub/"), Some(2));
        // `--directory=X` is prepended before the slash test, so a one-component
        // name stops looking like one and the guess declines.
        assert_eq!(guess_p_value("s.txt", "X/", "sub/"), None);
        assert_eq!(guess_p_value("s.txt", "X/", ""), None);
    }

    /// `prefix_patch()` (apply.c:2191): a `diff --git` patch is already relative to
    /// the worktree root and keeps its names; a traditional `---`/`+++` diff was
    /// written relative to the invocation directory and gains the prefix.
    #[test]
    fn only_a_traditional_patch_gains_the_prefix() {
        let mut git_style = patch("s.txt", true);
        prefix_patch(&mut git_style, "sub/");
        assert_eq!(git_style.old_name.as_deref(), Some("s.txt"));
        assert_eq!(git_style.new_name.as_deref(), Some("s.txt"));

        let mut traditional = patch("s.txt", false);
        prefix_patch(&mut traditional, "sub/");
        assert_eq!(traditional.old_name.as_deref(), Some("sub/s.txt"));
        assert_eq!(traditional.new_name.as_deref(), Some("sub/s.txt"));
    }

    /// The `HeaderError` text `parse_patches()` fails with, or a panic naming what
    /// happened instead.
    fn header_error(lines: &[&[u8]], strip: usize, spans: &InputSpans) -> String {
        match parse_patches(lines, strip, true, "", "", false, spans) {
            Ok(p) => panic!("expected a header diagnostic, parsed {} patch(es)", p.len()),
            Err(e) => match e.downcast_ref::<HeaderError>() {
                Some(h) => h.to_string(),
                None => panic!("expected a header diagnostic, got: {e}"),
            },
        }
    }

    /// The two shapes `-p<n>` over-strip produces, which git reports with the input
    /// file and the line the header parse stopped at. Measured against git 2.55.0:
    /// a traditional patch names its `---` line, a `diff --git` header names the
    /// line the header ended on (the `@@`, or one past the last line when the patch
    /// has no body), and the component count is singular only at one.
    #[test]
    fn over_stripping_reports_the_headers_own_line() {
        let spans = InputSpans { spans: vec![("p.patch".to_string(), 0)] };
        let trad = concat!(
            "--- a/sub/deep/f.txt\n",
            "+++ b/sub/deep/f.txt\n",
            "@@ -1,1 +1,1 @@\n",
            "-one\n",
            "+two\n",
        );
        let lines = split_lines(trad.as_bytes());
        let err = header_error(&lines, 9, &spans);
        assert_eq!(
            err,
            "unable to find filename in patch at p.patch:1"
        );

        let git_style = concat!(
            "diff --git a/sub/deep/f.txt b/sub/deep/f.txt\n",
            "index 1234567..89abcde 100644\n",
            "--- a/sub/deep/f.txt\n",
            "+++ b/sub/deep/f.txt\n",
            "@@ -1,1 +1,1 @@\n",
            "-one\n",
            "+two\n",
        );
        let lines = split_lines(git_style.as_bytes());
        let err = header_error(&lines, 9, &spans);
        assert_eq!(
            err,
            "git diff header lacks filename information when removing 9 leading \
             pathname components at p.patch:5"
        );

        // A pure mode change has no `@@` at all, so the parse runs off the end and
        // git reports the line one past the last.
        let mode_only = "diff --git x y\nold mode 100644\nnew mode 100755\n";
        let lines = split_lines(mode_only.as_bytes());
        let err = header_error(&lines, 1, &spans);
        assert_eq!(
            err,
            "git diff header lacks filename information when removing 1 leading \
             pathname component at p.patch:4"
        );
    }

    /// `parse_traditional_patch()` reads the `+++` line with the `---` line's name as
    /// `find_name_common()`'s `def`, so one side may over-strip without failing and
    /// both sides end up with the single name that came out. Measured against git
    /// 2.55.0: `-p2` on `--- a/f.txt` / `+++ b/deep/f.txt` patches `f.txt`.
    #[test]
    fn a_traditional_patch_resolves_both_names_together() {
        let spans = InputSpans { spans: vec![("p.patch".to_string(), 0)] };
        let text = concat!(
            "--- a/f.txt\n",
            "+++ b/deep/f.txt\n",
            "@@ -1,1 +1,1 @@\n",
            "-one\n",
            "+two\n",
        );
        let lines = split_lines(text.as_bytes());
        let patches = parse_patches(&lines, 2, true, "", "", false, &spans).unwrap();
        assert_eq!(patches[0].old_name.as_deref(), Some("f.txt"));
        assert_eq!(patches[0].new_name.as_deref(), Some("f.txt"));

        // "Generally we prefer the shorter name": `f.txt.orig` vs `f.txt` is a patch
        // to `f.txt`, not a rename.
        let orig = concat!(
            "--- a/f.txt\n",
            "+++ b/f.txt.orig\n",
            "@@ -1,1 +1,1 @@\n",
            "-one\n",
            "+two\n",
        );
        let lines = split_lines(orig.as_bytes());
        let patches = parse_patches(&lines, 1, true, "", "", false, &spans).unwrap();
        assert_eq!(patches[0].old_name.as_deref(), Some("f.txt"));
        assert_eq!(patches[0].new_name.as_deref(), Some("f.txt"));
    }

    /// `fuzzy_matchlines()` (apply.c:2500): whitespace runs may differ in width but
    /// may not appear or disappear, and line endings do not count on either side.
    #[test]
    fn fuzzy_matching_collapses_runs_but_not_their_absence() {
        assert!(fuzzy_matchlines(b"\tbeta   gamma\n", b"    beta gamma\n"));
        assert!(fuzzy_matchlines(b"a b\r\n", b"a\tb"));
        assert!(fuzzy_matchlines(b"same\n", b"same\n"));
        // A run that vanishes is a different line, and so is one that appears only
        // on one side.
        assert!(!fuzzy_matchlines(b"a b\n", b"ab\n"));
        assert!(!fuzzy_matchlines(b"  indented\n", b"indented\n"));
        assert!(!fuzzy_matchlines(b"one\n", b"two\n"));
        // Trailing whitespace is a run the other side does not have.
        assert!(!fuzzy_matchlines(b"trail \n", b"trail\n"));
    }

    /// `update_pre_post_images()`: a hunk that only matched under relaxed whitespace
    /// takes its context lines from the file, not from the patch, so the file's own
    /// indentation survives and only added lines come out of the patch.
    #[test]
    fn a_relaxed_match_keeps_the_files_whitespace_on_context_lines() {
        let image: Vec<Vec<u8>> = vec![
            b"\tone\n".to_vec(),
            b"  two\n".to_vec(),
            b"\tthree\n".to_vec(),
        ];
        let h = Hunk {
            old_pos: 1,
            new_pos: 1,
            pre: vec![b" one\n".to_vec(), b"\ttwo\n".to_vec(), b" three\n".to_vec()],
            pre_common: vec![true, false, true],
            post: vec![b" one\n".to_vec(), b"NEW\n".to_vec(), b" three\n".to_vec()],
            post_common: vec![true, false, true],
            body: vec![(0, b' ', 0), (0, b'-', 1), (0, b'+', 1), (0, b' ', 2)],
            context: vec![b" one\n".to_vec(), b" three\n".to_vec()],
            raw: Vec::new(),
            trailing: 1,
            leading: 1,
            eof_fudge: false,
        };
        assert_eq!(
            place_with_context(&image, &[false; 3], &h, false, None, false, None).map(|p| p.at),
            None,
            "byte-exact matching still rejects it"
        );
        assert_eq!(
            place_with_context(&image, &[false; 3], &h, false, None, true, None).map(|p| p.at),
            Some(0)
        );
        assert_eq!(
            replacement(&image, 0, &h, false, true),
            vec![b"\tone\n".to_vec(), b"NEW\n".to_vec(), b"\tthree\n".to_vec()]
        );
        // Without the flag the replacement is the patch's own text.
        assert_eq!(replacement(&image, 0, &h, false, false), h.post);
    }
}
