//! `git reset` — move `HEAD` (`--soft`/`--mixed`/`--hard`) and/or unstage paths.
//!
//! Served natively via the vendored gitoxide crates so tools on PATH observe the
//! same refs and index. Every ref/index/worktree mutation is serialized through
//! [`crate::lock::RepoLock`] and matches git's staging semantics.
//!
//! ## Supported forms
//!
//! * `reset --soft [<commit>]`  — move the current branch only (no index/worktree touch).
//! * `reset --hard [<commit>]`  — move the branch, then overwrite the index and worktree
//!   from the target tree (discarding local changes to tracked files). Prints
//!   `HEAD is now at <short> <summary>` unless `--quiet`.
//! * `reset [--mixed] [<commit>]` — move the branch and reset the index to the target
//!   tree, leaving the worktree, then refresh the index against the worktree and
//!   report what is still unstaged (see below).
//! * `reset [<commit>] [--] <paths>...` — reset the given pathspecs in the index back
//!   to the target tree's version (default `HEAD`), leaving the worktree. No `HEAD`
//!   move, no `ORIG_HEAD`, but the same index refresh and report.
//! * `reset --merge [<commit>]` / `reset --keep [<commit>]` — git's two-tree merge
//!   (`unpack-trees.c` `oneway_merge` / `twoway_merge`): move the branch and update
//!   the index and worktree toward the target, but preserve local changes to files
//!   the reset does not touch, and abort (exit 128, `error: Entry '<p>' not
//!   uptodate. Cannot merge.` + `fatal: Could not reset index file …`, HEAD
//!   unmoved) if a file that must change has un-committed local modifications.
//!
//! ## Resolving the target
//!
//! `cmd_reset()` (builtin/reset.c:405-425) has three exclusive arms and they do
//! not agree on what the operand may be:
//!
//! * **unborn** — `rev` is the word `HEAD` (typed or defaulted) and `HEAD` does
//!   not resolve. The target is the empty tree, and `reset_refs()` is skipped, so
//!   the index (and, for `--hard`, the worktree) is emptied while HEAD and
//!   `ORIG_HEAD` are left alone and no `HEAD is now at` line is printed. `--keep`
//!   is the one mode that cannot run: its two-tree merge wants HEAD's tree and
//!   reports `You do not have a valid HEAD.` instead.
//! * **whole tree** — `lookup_commit_reference()`, so the operand must peel to a
//!   *commit*; one that does not gets `error: object <operand> is a <kind>, not a
//!   commit` ahead of `fatal: Could not parse object '<rev>'.`
//! * **pathspec** — `repo_parse_tree_indirect()`, so the operand only has to peel
//!   to a *tree*: `git reset <tree> -- <path>` is the documented way to load
//!   paths out of a tree, and `HEAD^{tree}` works here where it is an error
//!   above. Its peel is handed a NULL name and so fails *silently*, leaving
//!   `Could not parse object` as the only line.
//!
//! ## The `Unstaged changes after reset:` report
//!
//! `cmd_reset()` (builtin/reset.c) ends a `MIXED` reset — which includes the path
//! form, since `reset_type` defaults to `MIXED` — by calling `refresh_index()` with
//! `REFRESH_IN_PORCELAIN` and the header `Unstaged changes after reset:`. That walks
//! every index entry, `lstat`s it, and prints `<status>\t<path>` for the ones that
//! disagree with the worktree, emitting the header lazily before the first hit
//! (`show_file()`, read-cache.c). Paths are written raw — `refresh_index` does not
//! quote them. Entries that only looked stale get their stat data refreshed instead.
//! Here the walk is `Repository::status()` restricted to the index↔worktree pass,
//! whose `EntryStatus` maps 1:1 onto git's `modified`/`deleted`/`typechange` formats,
//! and whose `NeedsUpdate` carries exactly the refreshed stat git would store.
//! `--quiet` and `--no-refresh` suppress the report, as does a bare repository.
//!
//! ## `--intent-to-add` / `-N` and `--pathspec-from-file`
//!
//! `-N` (MIXED only) is git's `update_index_from_diff()` intent-to-add path: any
//! index entry the reset would drop because it is absent from the target tree is
//! kept as an intent-to-add stub instead — mode `100644`, the empty-blob object id,
//! `CE_INTENT_TO_ADD` set — so the removed path stays tracked and re-appears in
//! `git diff`. Entries present in the target tree reset to it as usual. `-N` with a
//! non-MIXED mode dies `the option '-N' requires '--mixed'`.
//!
//! `--pathspec-from-file[=<file>]` / `--pathspec-file-nul` (git's
//! `parse_pathspec_from_file()`) read the pathspec list from a file (or stdin for
//! `-`), NUL- or newline-separated; they feed the same path form as inline
//! pathspecs and reject being combined with inline pathspecs.
//!
//! ## `--recurse-submodules[=<bool>]`
//!
//! git's `option_parse_recurse_submodules_worktree_updater()`. The value is a
//! plain boolean (`git_parse_maybe_bool`), so `--recurse-submodules=on-demand` is
//! rejected with `fatal: bad recurse-submodules argument: on-demand` during the
//! parse, and `submodule.recurse` supplies the default when neither the flag nor
//! its `--no-` form is given. It rides only on the worktree-updating modes —
//! `--hard`, `--merge`, `--keep` — because git routes it through
//! `unpack_trees()`, which `--soft`/`--mixed` never run. There every submodule the
//! unpack touches goes through `submodule_move_head()` ([`super::submodule_move`]):
//! `--hard` force-resets each one onto its gitlink, moved or not, and `--merge`/`--keep`
//! dry-run each move first and refuse one that would lose changes.
//!
//! ## The interactive-hunk options
//!
//! `-U`/`--unified <n>`, `--inter-hunk-context <n>` and `--[no-]auto-advance`
//! configure git's hunk selector and nothing else, but they are still observable
//! without `--patch`: parse-options validates their values as `OPT_INTEGER`
//! (`k`/`m`/`g` suffixes, `int` range check), and `cmd_reset()` then refuses any
//! non-default value with `fatal: '--unified' cannot be negative` or `fatal: the
//! option '<x>' requires '--patch'`. Both are reproduced, in git's order — after
//! `parse_args()` verifies the leading positional, before every other
//! compatibility check. See [`PatchDiffOpts`], shared with `git checkout`.
//!
//! ## Deferred
//!
//! `--patch`/`-p` (interactive hunk selection) is unsupported.
//!
//! The index's **cache-tree extension** is not written. git primes it from the
//! target tree after a `--mixed`/`--hard` (`prime_cache_tree()`, reset.c:108-111)
//! and lets `unpack_trees()` update it for `--merge`/`--keep`; every index writer
//! in this port instead drops it (`gix::index::File::remove_tree`), so the
//! extension is absent rather than stale. It is a cache, so no command reads a
//! wrong answer out of it — but `git fsck` notices when the tree git would have
//! primed is itself absent from the odb, which is what an unborn `reset --hard`
//! or `--merge` does: stock leaves a cache tree naming the empty tree and reports
//! `missing tree 4b825dc…`, this port reports nothing. Writing it properly is a
//! whole-index feature, not a reset one.

use crate::optint;
use anyhow::{anyhow, bail, Result};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use gix::bstr::{BStr, BString};
use gix::hash::ObjectId;
use gix::index::entry::{Flags, Mode, Stat};
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResetMode {
    Soft,
    Mixed,
    Hard,
    Merge,
    Keep,
}

impl ResetMode {
    fn label(self) -> &'static str {
        match self {
            ResetMode::Soft => "soft",
            ResetMode::Mixed => "mixed",
            ResetMode::Hard => "hard",
            ResetMode::Merge => "merge",
            ResetMode::Keep => "keep",
        }
    }
}

/// The three options `git reset`, `git checkout` and `git add` share for
/// configuring the interactive hunk selector (`add-patch.c`'s `add_p_opt`):
/// `-U`/`--unified <n>`, `--inter-hunk-context <n>` and `--[no-]auto-advance`.
///
/// None of them can change a byte of output on their own — they only take effect
/// once `--patch` runs the hunk selector — but they are *not* inert: after
/// parsing, git refuses the whole command when one of them was set to anything
/// but its default and patch mode is off. That refusal, and parse-options'
/// `OPT_INTEGER` value validation, are the entire observable behavior of these
/// options outside `--patch`, and both are reproduced here.
///
/// Shared by [`reset`] and [`super::checkout::checkout`] so the two parse and
/// diagnose them identically.
#[derive(Clone, Copy)]
pub(super) struct PatchDiffOpts {
    /// `-U`/`--unified <n>` — git's `add_p_opt.context`. `-1` means "unset";
    /// anything below `-1` is git's `cannot be negative` fatal.
    unified: i32,
    /// `--inter-hunk-context <n>` — git's `add_p_opt.interhunkcontext`, same
    /// `-1` sentinel.
    inter_hunk_context: i32,
    /// `--[no-]auto-advance` — git's `add_p_opt.auto_advance`, on by default, so
    /// only `--no-auto-advance` is ever observable outside `--patch`.
    auto_advance: bool,
    /// Whether this command's option table carries `OPT_ADD_AUTO_ADVANCE` at all.
    /// `git commit` does not (only `OPT_DIFF_UNIFIED` and
    /// `OPT_DIFF_INTERHUNK_CONTEXT`), so there `--auto-advance` must stay an
    /// unknown option rather than a silently accepted toggle.
    has_auto_advance: bool,
    /// Set while a value-taking option has consumed its flag but not yet its
    /// value: `Some((<name>, <short?>))`. parse-options takes the *next* argv
    /// element verbatim, whatever it looks like.
    pending: Option<(&'static str, bool)>,
}

impl Default for PatchDiffOpts {
    fn default() -> Self {
        Self {
            unified: -1,
            inter_hunk_context: -1,
            auto_advance: true,
            has_auto_advance: true,
            pending: None,
        }
    }
}

impl PatchDiffOpts {
    /// The same options without `--[no-]auto-advance`, for `git commit`, whose
    /// option table stops at `OPT_DIFF_UNIFIED` / `OPT_DIFF_INTERHUNK_CONTEXT`.
    pub(super) fn without_auto_advance() -> Self {
        Self { has_auto_advance: false, ..Self::default() }
    }

    /// True while a separate value is owed, so the caller must hand the next
    /// token to [`Self::take_arg`] even after a `--` end-of-options marker.
    pub(super) fn awaiting_value(&self) -> bool {
        self.pending.is_some()
    }

    /// Feed one argv token. `Ok(true)` means it belonged to these options and was
    /// consumed; `Ok(false)` means the caller keeps parsing it; `Err(code)` is the
    /// exit code of a parse-options diagnostic already written to stderr.
    pub(super) fn take_arg(&mut self, arg: &str) -> std::result::Result<bool, ExitCode> {
        if let Some((name, short)) = self.pending.take() {
            self.store(name, short, Some(arg))?;
            return Ok(true);
        }
        match arg {
            "-U" => self.pending = Some(("unified", true)),
            "--unified" => self.pending = Some(("unified", false)),
            "--inter-hunk-context" => self.pending = Some(("inter-hunk-context", false)),
            "--auto-advance" if self.has_auto_advance => self.auto_advance = true,
            "--no-auto-advance" if self.has_auto_advance => self.auto_advance = false,
            // Sticky value forms.
            _ if arg.starts_with("-U") && !arg.starts_with("--") => {
                self.store("unified", true, Some(&arg[2..]))?;
            }
            _ if arg.starts_with("--unified=") => {
                self.store("unified", false, Some(&arg["--unified=".len()..]))?;
            }
            _ if arg.starts_with("--inter-hunk-context=") => {
                self.store(
                    "inter-hunk-context",
                    false,
                    Some(&arg["--inter-hunk-context=".len()..]),
                )?;
            }
            // `--[no-]auto-advance` is a pure toggle; a `=value` is a usage error.
            _ if self.has_auto_advance && arg.starts_with("--auto-advance=") => {
                eprintln!("error: option `auto-advance' takes no value");
                return Err(ExitCode::from(129));
            }
            _ if self.has_auto_advance && arg.starts_with("--no-auto-advance=") => {
                eprintln!("error: option `no-auto-advance' takes no value");
                return Err(ExitCode::from(129));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// End of argv with a value still owed: parse-options' `requires a value`.
    pub(super) fn finish(&self) -> std::result::Result<(), ExitCode> {
        match self.pending {
            Some((name, short)) => {
                let label = if short {
                    optint::short_opt('U')
                } else {
                    optint::long_opt(name)
                };
                eprintln!("error: {label} requires a value");
                Err(ExitCode::from(129))
            }
            None => Ok(()),
        }
    }

    /// Validate and record one `-U`/`--inter-hunk-context` value through
    /// [`optint::integer`], which is `OPTION_INTEGER` — the diagnostics come out
    /// in git's own order: an absent value, then an empty one, then one the
    /// base-0 + `k`/`m`/`g` grammar rejects, then one outside the `int` range.
    fn store(
        &mut self,
        name: &'static str,
        short: bool,
        value: Option<&str>,
    ) -> std::result::Result<(), ExitCode> {
        let label = if short {
            optint::short_opt('U')
        } else {
            optint::long_opt(name)
        };
        let Some(raw) = value else {
            eprintln!("error: {label} requires a value");
            return Err(ExitCode::from(129));
        };
        // `OPTION_INTEGER` over an `int`: the empty value, the base-0 + k/m/g
        // grammar and the range clause all come with git's own wording.
        let narrowed = match optint::integer(&label, raw) {
            Ok(v) => v as i32,
            Err(e) => {
                eprintln!("error: {}", e.message());
                return Err(ExitCode::from(129));
            }
        };
        if name == "unified" {
            self.unified = narrowed;
        } else {
            self.inter_hunk_context = narrowed;
        }
        Ok(())
    }

    /// git's post-parse refusal block, in git's fixed order (verified against git
    /// 2.55.0): both `cannot be negative` checks first, then the three
    /// `requires '--patch'` checks. `Some(code)` means the diagnostic has been
    /// written and the command must exit with it.
    ///
    /// `patch` is whether `--patch` is in effect; this port never enters the hunk
    /// selector, so callers pass `false` and every non-default value is refused
    /// exactly as stock git refuses it.
    pub(super) fn require_patch(&self, patch: bool) -> Option<ExitCode> {
        self.require_patch_named(patch, "--patch")
    }

    /// [`Self::require_patch`] with the name git cites for "patch mode" in this
    /// command: `--patch` for `reset`/`checkout`, `--interactive/--patch` for
    /// `add` and `commit`, whose `-i` reaches the same hunk selector.
    pub(super) fn require_patch_named(&self, patch: bool, what: &str) -> Option<ExitCode> {
        // `?` would be exactly backwards here: `reject_negative()` returning
        // `None` means *no* negative value was given, which is the case that has
        // to fall through to the `requires` half rather than end the check.
        if let Some(code) = self.reject_negative() {
            return Some(code);
        }
        self.require_patch_only(patch, what)
    }

    /// The `cannot be negative` half of [`Self::require_patch_named`], for
    /// `git commit`, which runs it at the top of `prepare_index()` — several
    /// pathspec refusals ahead of the `requires` half.
    pub(super) fn reject_negative(&self) -> Option<ExitCode> {
        if self.unified < -1 {
            eprintln!("fatal: '--unified' cannot be negative");
            return Some(ExitCode::from(128));
        }
        if self.inter_hunk_context < -1 {
            eprintln!("fatal: '--inter-hunk-context' cannot be negative");
            return Some(ExitCode::from(128));
        }
        None
    }

    /// The `requires '<what>'` half of [`Self::require_patch_named`].
    pub(super) fn require_patch_only(&self, patch: bool, what: &str) -> Option<ExitCode> {
        if patch {
            return None;
        }
        let opt = if self.unified != -1 {
            "--unified"
        } else if self.inter_hunk_context != -1 {
            "--inter-hunk-context"
        } else if !self.auto_advance {
            "--no-auto-advance"
        } else {
            return None;
        };
        eprintln!("fatal: the option '{opt}' requires '{what}'");
        Some(ExitCode::from(128))
    }

    /// The values, once validated, as the hunk selector's [`Options`].
    ///
    /// [`Options`]: super::add_patch::Options
    pub(super) fn to_interactive(self, disallow_edit: bool) -> super::add_patch::Options {
        super::add_patch::Options {
            context: self.unified,
            interhunk: self.inter_hunk_context,
            auto_advance: self.auto_advance,
            disallow_edit,
        }
    }
}

/// `cmd_reset()`'s `struct option options[]` (builtin/reset.c), in table order, as
/// [`super::resolve_long`] reads it.
///
/// The five mode selectors (`--mixed`, `--soft`, `--hard`, `--merge`, `--keep`)
/// are `OPT_SET_INT_F ... PARSE_OPT_NONEG`, and `--unified` /
/// `--inter-hunk-context` are `PARSE_OPT_NONEG` too, so none of the seven has a
/// `--no-` spelling. `no-refresh` is an entry spelled with its own `no-`, which
/// parse-options reads as the *unset* sense of `refresh`.
/// `cmd_reset()`'s short options (builtin/reset.c's `options[]`): `-q`, `-p`
/// and `-N` take no value, `-U`/`--unified` requires one.
const SHORT_OPTS: crate::parseopt::Shorts<'static> =
    crate::parseopt::Shorts { flags: "qpNh", values: "U", optargs: "", number: false };

const LONG_OPTS: &[super::LongOpt] = &[
    super::LongOpt { name: "quiet",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "no-refresh",                  neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "mixed",                       neg: false, arg: super::Arg::None },
    super::LongOpt { name: "soft",                        neg: false, arg: super::Arg::None },
    super::LongOpt { name: "hard",                        neg: false, arg: super::Arg::None },
    super::LongOpt { name: "merge",                       neg: false, arg: super::Arg::None },
    super::LongOpt { name: "keep",                        neg: false, arg: super::Arg::None },
    super::LongOpt { name: "recurse-submodules",          neg: true,  arg: super::Arg::Optional },
    super::LongOpt { name: "patch",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "auto-advance",                neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "unified",                     neg: false, arg: super::Arg::Required },
    super::LongOpt { name: "inter-hunk-context",          neg: false, arg: super::Arg::Required },
    super::LongOpt { name: "intent-to-add",               neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "pathspec-from-file",          neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "pathspec-file-nul",           neg: true,  arg: super::Arg::None },
];

/// `git reset -h` / the block parse-options prints on a bad option, verbatim.
const USAGE: &str = "\
usage: git reset [--mixed | --soft | --hard | --merge | --keep] [-q] [<commit>]
   or: git reset [-q] [<tree-ish>] [--] <pathspec>...
   or: git reset [-q] [--pathspec-from-file [--pathspec-file-nul]] [<tree-ish>]
   or: git reset --patch [<tree-ish>] [--] [<pathspec>...]

    -q, --[no-]quiet      be quiet, only report errors
    --no-refresh          skip refreshing the index after reset
    --refresh             opposite of --no-refresh
    --mixed               reset HEAD and index
    --soft                reset only HEAD
    --hard                reset HEAD, index and working tree
    --merge               reset HEAD, index and working tree
    --keep                reset HEAD but keep local changes
    --[no-]recurse-submodules[=<reset>]
                          control recursive updating of submodules
    -p, --[no-]patch      select hunks interactively
    --[no-]auto-advance   auto advance to the next file when selecting hunks interactively
    -U, --unified <n>     generate diffs with <n> lines context
    --inter-hunk-context <n>
                          show context between diff hunks up to the specified number of lines
    -N, --[no-]intent-to-add
                          record only the fact that removed paths will be added later
    --[no-]pathspec-from-file <file>
                          read pathspec from file
    --[no-]pathspec-file-nul
                          with --pathspec-from-file, pathspec elements are separated with NUL character

";

pub fn reset(args: &[String]) -> Result<ExitCode> {
    // git.c:474-476 demotes this command's `RUN_SETUP` to `RUN_SETUP_GENTLY`
    // for a lone `-h` — "demote to GENTLY to allow 'git cmd -h' outside repo" —
    // and `parse_options()` then answers the request before the builtin has
    // looked at a repository. Answering it only after `discover()` made
    // `git reset -h` outside one die `fatal: not a git repository` at 128, where
    // stock prints the usage block on stdout at exit 0.
    if let Some(code) = super::show_usage_if_asked(args, USAGE) {
        return Ok(code);
    }
    // Every `reset` that moves HEAD writes a reflog line, and the reflog writer
    // (`log_ref_write_fd()`, refs/files-backend.c:1940-41) fills a missing
    // committer with `git_committer_info(0)` — flag 0, so `fmt_ident()` runs
    // *non-strict* and synthesizes the ident from the account and host instead
    // of dying. Only object-writing commands pass `IDENT_STRICT` and refuse.
    // `checkout`/`branch`/`fetch`/… already fill this gap; `reset` did not, so
    // it failed on any machine with no `user.name`/`user.email`.
    let mut repo = crate::setup::discover()?;
    crate::ensure_reflog_identity(&mut repo);
    let repo = repo;

    // ---- 1. Parse flags, honoring the `--` paths separator. ----
    // `parse_short_opt()`'s character loop (parse-options.c:426-461), so `-qN`
    // is `-q -N`. `-U` is the one short option here that requires a value, so
    // it takes the rest of its word (builtin/reset.c's `options[]`).
    let expanded = crate::parseopt::expand_short(args, SHORT_OPTS);
    let args = &expanded[..];
    let mut mode: Option<ResetMode> = None;
    let mut quiet = false;
    let mut refresh = true;
    let mut saw_dd = false;
    let mut intent_to_add = false;
    let mut pathspec_from_file: Option<String> = None;
    let mut pathspec_file_nul = false;
    let mut take_pff_value = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    // `-U`/`--unified`, `--inter-hunk-context`, `--[no-]auto-advance`: the
    // interactive-hunk-selector options, refused after the argument split below
    // exactly as git refuses them without `--patch`.
    let mut patch_opts = PatchDiffOpts::default();
    // `-p`/`--patch`: unstage hunks interactively instead of whole paths.
    let mut patch_mode = false;
    // `--recurse-submodules[=<bool>]` / `--no-recurse-submodules`. `None` = fall
    // back to `submodule.recurse`; `Some(b)` = explicit flag. Only the
    // worktree-updating modes (`--hard`, `--merge`, `--keep`) can move a
    // submodule, matching git's `unpack_trees()` submodule updater.
    let mut recurse_submodules: Option<bool> = None;
    // Whether `--end-of-options` has been seen; see the loop body.
    let mut saw_eoo = false;

    for typed in args {
        let a = typed;
        // `--pathspec-from-file <file>` (separate-argument form): parse-options
        // consumes the very next token as the value regardless of what it looks like.
        // `OPT_PATHSPEC_FROM_FILE` is an `OPT_FILENAME` (parse-options.c:223-233).
        if take_pff_value {
            crate::parseopt::opt_filename(&mut pathspec_from_file, a, crate::parseopt::discovered_prefix)?;
            take_pff_value = false;
            continue;
        }
        // Likewise for a `-U`/`--unified`/`--inter-hunk-context` value still owed —
        // and precisely because it is a value, it is never resolved as an option name.
        if patch_opts.awaiting_value() {
            match patch_opts.take_arg(a) {
                Err(code) => return Ok(code),
                Ok(true) => continue,
                Ok(false) => {}
            }
        }
        if saw_dd {
            paths.push(a.clone());
            continue;
        }
        // ```c
        // } else if (!strcmp(arg + 2, "end-of-options")) {
        //         if (!(ctx->flags & PARSE_OPT_KEEP_UNKNOWN_OPT)) {
        //                 ctx->argc--;
        //                 ctx->argv++;
        //         }
        //         break;
        // }
        // ```
        //
        // (parse-options.c:1116-1122.) `cmd_reset` passes `PARSE_OPT_KEEP_DASHDASH`
        // and not `PARSE_OPT_KEEP_UNKNOWN_OPT`, so the marker itself is eaten and
        // option parsing stops. Everything after it belongs to `parse_args()`
        // (builtin/reset.c:180-215), which is why `git reset --hard
        // --end-of-options --foo` resolves the branch literally named `--foo`
        // instead of refusing an unknown option. `--` is still `parse_args()`'s own
        // separator there.
        if saw_eoo {
            if a == "--" {
                saw_dd = true;
            } else {
                positionals.push(typed);
            }
            continue;
        }
        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt() and so ahead of the unknown-option refusal
        // below: the name never abbreviates and never takes an `=<value>`. This
        // table has no `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` renders the
        // same block `-h` prints.
        if a == "--help-all" {
            return Ok(super::show_usage(USAGE));
        }
        // Tested with a `strcmp()` ahead of `parse_long_opt()`, so the name never
        // abbreviates.
        if a == "--end-of-options" {
            saw_eoo = true;
            continue;
        }
        // Respell a unique abbreviation as the name it resolves to, ahead of both
        // the shared value-option handler and the match below, so `--intent-to`
        // reaches the same arm as `--intent-to-add`.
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
        match patch_opts.take_arg(a) {
            Err(code) => return Ok(code),
            Ok(true) => continue,
            Ok(false) => {}
        }
        match a {
            "--" => saw_dd = true,
            "--soft" => mode = Some(ResetMode::Soft),
            "--mixed" => mode = Some(ResetMode::Mixed),
            "--hard" => mode = Some(ResetMode::Hard),
            "-q" | "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            "--refresh" => refresh = true,
            "--no-refresh" => refresh = false,
            "--merge" => mode = Some(ResetMode::Merge),
            "--keep" => mode = Some(ResetMode::Keep),
            "-p" | "--patch" => patch_mode = true,
            "--no-patch" => patch_mode = false,
            "-N" | "--intent-to-add" => intent_to_add = true,
            "--no-intent-to-add" => intent_to_add = false,
            "--pathspec-from-file" => take_pff_value = true,
            // accepted and ignored: measured against stock, an earlier --pathspec-from-file survives it.
            "--no-pathspec-from-file" => {}
            "--pathspec-file-nul" => pathspec_file_nul = true,
            "--no-pathspec-file-nul" => pathspec_file_nul = false,
            s if s.starts_with("--pathspec-from-file=") => {
                let v = &s["--pathspec-from-file=".len()..];
                crate::parseopt::opt_filename(&mut pathspec_from_file, v, crate::parseopt::discovered_prefix)?;
            }
            // `--recurse-submodules[=<bool>]`: git's
            // `option_parse_recurse_submodules_worktree_updater()`, whose value is a
            // plain boolean (`parse_update_recurse_submodules_arg()` →
            // `git_parse_maybe_bool`), so `on-demand` is as invalid as any other
            // non-boolean and dies inside the parse loop.
            "--recurse-submodules" => recurse_submodules = Some(true),
            "--no-recurse-submodules" => recurse_submodules = Some(false),
            s if s.starts_with("--recurse-submodules=") => {
                let val = &s["--recurse-submodules=".len()..];
                match optint::maybe_bool(val) {
                    Some(b) => recurse_submodules = Some(b),
                    None => {
                        eprintln!("fatal: bad recurse-submodules argument: {val}");
                        return Ok(ExitCode::from(128));
                    }
                }
            }
            other if other.starts_with("--") => {
                eprintln!("error: unknown option `{}'", &other[2..]);
                eprint!("{USAGE}");
                return Ok(ExitCode::from(129));
            }
            // parse_options_step()'s `internal_help` check: `-h` answers on
            // stdout at exit 0, with no `error:` line — it is not a rejection.
            "-h" => return Ok(super::show_usage(USAGE)),
            other if other.starts_with('-') && other != "-" => {
                let sw = other.chars().nth(1).unwrap_or('-');
                eprintln!("error: unknown switch `{sw}'");
                eprint!("{USAGE}");
                return Ok(ExitCode::from(129));
            }
            // A non-option argument is handed back unchanged by the resolver, so the
            // argv slice itself is pushed and the operand keeps `args`' lifetime.
            _ => positionals.push(typed),
        }
    }

    // parse-options rejects a dangling value-taking option with exit 129.
    if take_pff_value {
        eprintln!("error: option `pathspec-from-file' requires a value");
        return Ok(ExitCode::from(129));
    }
    if let Err(code) = patch_opts.finish() {
        return Ok(code);
    }

    // An explicit `--[no-]recurse-submodules` wins over `submodule.recurse`, which
    // git reads into the same `config_update_recurse_submodules` slot.
    let recurse_submodules = recurse_submodules
        .unwrap_or_else(|| repo.config_snapshot().boolean("submodule.recurse") == Some(true));

    // ---- 2. Split positionals into an optional <commit> and pathspecs. ----
    // With `--`, a lone token before it is the commit; everything after is a path.
    // Without `--`, git takes the first positional as <commit> iff it resolves as a
    // revision; otherwise it must name an existing worktree path (`verify_filename()`),
    // and the remainder are pathspecs that go unverified.
    let mut commit_spec: Option<&str> = None;
    let mut unverified: Option<&str> = None;
    if saw_dd {
        match positionals.as_slice() {
            [] => {}
            [c] => commit_spec = Some(*c),
            _ => crate::git_fatal!("too many revisions given before `--`"),
        }
    } else if let Some((first, rest)) = positionals.split_first() {
        // `parse_args()` asks `repo_get_oid_{committish,treeish}()`, which reach
        // `get_oid_basic()` — and its first branch decodes a full-length hex name
        // *without consulting the odb* (see [`crate::objname`]). So a well-formed
        // but absent id is a <rev> here, not a path: git goes on to die with
        // `Could not parse object` below rather than treating the token as a
        // filename. `rev_parse_single()` alone resolves through the odb and would
        // misfile it as a pathspec, producing `ambiguous argument` instead.
        // A lone operand cannot be a tree, so it is asked for as a committish; with
        // paths after it, as a treeish (builtin/reset.c:278-279).
        let resolved = if rest.is_empty() {
            crate::objname::resolve_committish(&repo, first)
        } else {
            crate::objname::resolve_treeish(&repo, first)
        };
        if resolved.is_some() {
            commit_spec = Some(*first);
            paths.extend(rest.iter().map(|s| s.to_string()));
        } else {
            unverified = Some(*first);
            paths.extend(positionals.iter().map(|s| s.to_string()));
        }
    }

    // `verify_filename()`: a wildcard or long-form magic passes untouched
    // (`looks_like_pathspec()`), anything else is a bare `lstat` probe, so a
    // tracked-but-deleted path fails it just like a typo'd revision does, and both die
    // before anything is touched.
    if let Some(first) = unverified {
        // `die_verify_filename()` runs `maybe_die_on_misspelt_object_name()` before its
        // fallback (setup.c:215-221): the second resolution's reports and its more
        // specific `<rev>:<path>` / `:<path>` messages.
        if let Some(message) = crate::objpath::verify_filename_fatal(&repo, first, true) {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
    }

    // `cmd_reset()` handles `--pathspec-from-file` right after `parse_args()`
    // (builtin/reset.c:391-404): it refuses `--patch` and inline pathspecs, reads the
    // list through the one `parse_pathspec_file()` every verb shares, and a NUL
    // separator without the file option is refused. All of it precedes the
    // hunk-selector option check and the `--patch` run below.
    if let Some(f) = &pathspec_from_file {
        if patch_mode {
            eprintln!("fatal: options '--pathspec-from-file' and '--patch' cannot be used together");
            return Ok(ExitCode::from(128));
        }
        if !paths.is_empty() {
            eprintln!("fatal: '--pathspec-from-file' and pathspec arguments cannot be used together");
            return Ok(ExitCode::from(128));
        }
        paths = super::commit::read_pathspec_file(f, pathspec_file_nul)?;
    } else if pathspec_file_nul {
        eprintln!("fatal: the option '--pathspec-file-nul' requires '--pathspec-from-file'");
        return Ok(ExitCode::from(128));
    }

    // git collects the hunk-selector options into `add_p_opt` and refuses them
    // here — after `parse_args()` has verified the leading positional (so a bad
    // revision still reports `ambiguous argument` first) and before every other
    // compatibility check, including `Cannot do soft reset with paths.` and
    // `the option '-N' requires '--mixed'` (verified against git 2.55.0).
    if let Some(code) = patch_opts.require_patch(patch_mode) {
        return Ok(code);
    }

    // `-p`: `git reset -p [<tree-ish>] [--] [<pathspec>...]` picks hunks to
    // unstage — `ADD_P_RESET`, whose diff is `diff-index --cached <rev>` and
    // whose apply is `apply -R --cached`. `<rev>` defaults to HEAD; any other
    // tree-ish flips the mode to the forward `patch_mode_reset_nothead`.
    if patch_mode {
        if mode.is_some() {
            eprintln!("fatal: options '--patch' and '--{{hard,mixed,soft}}' cannot be used together");
            return Ok(ExitCode::from(128));
        }
        let revision = commit_spec.unwrap_or("HEAD").to_string();
        return super::add_patch::run(
            &repo,
            super::add_patch::Mode::Reset,
            Some(&revision),
            patch_opts.to_interactive(false),
            &paths,
        );
    }

    // `parse_args()` ends in `parse_pathspec(pathspec, 0, PATHSPEC_PREFER_FULL | …,
    // prefix, argv)` (builtin/reset.c:295-298), and `cmd_reset()` calls it before
    // every one of the checks below — so `git reset --hard -- ':(bogus)x'` reports
    // the magic, not `Cannot do hard reset with paths.`, and does it at 128.
    if let Some(msg) = crate::pathspec::parse_pathspec_fatal(&repo, &paths) {
        eprintln!("fatal: {msg}");
        return Ok(ExitCode::from(128));
    }

    let with_paths = !paths.is_empty();
    if with_paths {
        if let Some(m @ (ResetMode::Soft | ResetMode::Hard | ResetMode::Merge | ResetMode::Keep)) =
            mode
        {
            eprintln!("fatal: Cannot do {} reset with paths.", m.label());
            return Ok(ExitCode::from(128));
        }
        if mode == Some(ResetMode::Mixed) {
            eprintln!("warning: --mixed with paths is deprecated; use 'git reset -- <paths>' instead.");
        }
    }

    let mode = mode.unwrap_or(ResetMode::Mixed);

    // Bare-repository refusals, in `cmd_reset()`'s order (builtin/reset.c:470-478).
    //
    // * `setup_work_tree()` runs for every mode but SOFT, and for MIXED only
    //   when a work tree exists — so in a bare repository `--hard`, `--merge`
    //   and `--keep` die there with the generic work-tree message.
    // * MIXED (including the default and the pathspec form, both of which have
    //   already defaulted to MIXED above) reaches the explicit
    //   `is_bare_repository()` check and dies naming the mode. That is
    //   `is_bare_repository_cfg && !repo_get_work_tree()` (environment.c:131-135)
    //   with the cfg starting at -1 (environment.c:49), so only an explicit
    //   `core.bare = false` spares it: standing inside a work tree's `.git`
    //   directory leaves no work tree, yet the reset rewrites the index there.
    // * `--soft` needs neither, and is the one mode that works in a bare repo.
    //
    // Both precede the `-N` check below, which is why `git reset -N --hard` in
    // a bare repository reports the work tree and not the option.
    if repo.workdir().is_none() {
        match mode {
            ResetMode::Soft => {}
            ResetMode::Mixed => {
                if repo.config_snapshot().boolean("core.bare").unwrap_or(true) {
                    crate::git_fatal!("{} reset is not allowed in a bare repository", mode.label())
                }
            }
            ResetMode::Hard | ResetMode::Merge | ResetMode::Keep => {
                return Err(crate::fatal::need_work_tree())
            }
        }
    }

    // `-N` rides only on a MIXED reset (the with-paths guard above already fired for
    // the non-MIXED path form, so this catches the whole-tree `--soft/--hard/… -N`).
    if intent_to_add && mode != ResetMode::Mixed {
        eprintln!("fatal: the option '-N' requires '--mixed'");
        return Ok(ExitCode::from(128));
    }

    let reflog_spec = commit_spec.unwrap_or("HEAD");
    // `cmd_reset()` (builtin/reset.c:405-425) picks the target in three exclusive
    // arms, and the arm decides both what `<rev>` is allowed to *be* and what is
    // printed when it is not:
    //
    // ```c
    // unborn = !strcmp(rev, "HEAD") && repo_get_oid(the_repository, "HEAD", &unused);
    // if (unborn) {
    //         /* reset on unborn branch: treat as reset to empty tree */
    //         oidcpy(&oid, the_repository->hash_algo->empty_tree);
    // } else if (!pathspec.nr && !patch_mode) {
    //         struct commit *commit;
    //         if (repo_get_oid_committish(the_repository, rev, &oid))
    //                 die(_("Failed to resolve '%s' as a valid revision."), rev);
    //         commit = lookup_commit_reference(the_repository, &oid);
    //         if (!commit)
    //                 die(_("Could not parse object '%s'."), rev);
    //         oidcpy(&oid, &commit->object.oid);
    // } else {
    //         struct tree *tree;
    //         if (repo_get_oid_treeish(the_repository, rev, &oid))
    //                 die(_("Failed to resolve '%s' as a valid tree."), rev);
    //         tree = repo_parse_tree_indirect(the_repository, &oid);
    //         if (!tree)
    //                 die(_("Could not parse object '%s'."), rev);
    //         oidcpy(&oid, &tree->object.oid);
    // }
    // ```
    //
    // The pathspec arm wants a *tree*, not a commit: `git reset <tree> -- <path>`
    // is the documented way to load paths out of a tree, so `HEAD^{tree}` there
    // succeeds where the same operand in the whole-tree arm is an error. Peeling
    // to a commit in both arms turns the working form into a failure.
    //
    // Each `die()` above is preceded by whatever the helper already printed, and
    // the two helpers differ: `lookup_commit_reference()` reports a present
    // object of the wrong type with `error: object %s is a %s, not a %s`, while
    // `repo_parse_tree_indirect()` passes a NULL name into `repo_peel_to_type()`
    // and so fails *silently* — which is why a blob operand prints two lines in
    // the whole-tree form and one in the pathspec form.
    let unborn = reflog_spec == "HEAD" && crate::objname::resolve(&repo, "HEAD").is_none();

    // The commit `HEAD` is moved to, present only in the whole-tree arm: the
    // pathspec form never moves a ref, and an unborn branch has no commit to
    // move to (`!pathspec.nr && !unborn` gates `reset_refs()` below).
    let mut head_commit: Option<gix::Commit<'_>> = None;
    let target_tree = if unborn {
        gix::ObjectId::empty_tree(repo.object_hash())
    } else {
        // The lookup can only fail for a spec that stood before a `--`, since
        // without one the split above already resolved it. `get_oid_basic()`
        // decodes a full-length hex name without consulting the odb (see
        // [`crate::objname`]), so a well-formed but absent id gets past here and
        // falls into the peel's `Could not parse object` instead.
        // `repo_get_oid_treeish()` for the pathspec form, `repo_get_oid_committish()`
        // for the whole tree (builtin/reset.c:412, :420).
        let resolved = if with_paths {
            crate::objname::resolve_treeish(&repo, reflog_spec)
        } else {
            crate::objname::resolve_committish(&repo, reflog_spec)
        };
        let target_id = match resolved {
            Some(id) => id,
            None => crate::git_fatal!(
                "Failed to resolve '{reflog_spec}' as a valid {}.",
                if with_paths { "tree" } else { "revision" }
            ),
        };
        if with_paths {
            // `repo_parse_tree_indirect()` is `repo_peel_to_type(r, NULL, 0, obj,
            // OBJ_TREE)`: tags dereference to their target, commits to their
            // tree, a tree is the answer, and a blob is a silent NULL.
            let peeled = repo.find_object(target_id).ok().and_then(|o| o.peel_to_tree().ok());
            match peeled {
                Some(tree) => tree.id,
                None => crate::git_fatal!("Could not parse object '{reflog_spec}'."),
            }
        } else {
            match crate::objname::lookup_commit_reference(&repo, target_id) {
                crate::objname::CommitRef::Commit(id) => {
                    let commit = repo.find_object(id)?.into_commit();
                    let tree = commit.tree_id()?.detach();
                    head_commit = Some(commit);
                    tree
                }
                // `error: object %s is a %s, not a %s` names the *operand* id and
                // the *peeled* type, so a tag of a tree reports the tag's id and
                // the word `tree`; [`crate::objname::CommitRef`] already carries
                // that pairing.
                other => {
                    if let Some(note) = other.type_error() {
                        eprintln!("error: {note}");
                    }
                    crate::git_fatal!("Could not parse object '{reflog_spec}'.")
                }
            }
        }
    };

    // Serialize the whole read-modify-write; held for the rest of the function.
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());
    // `repo_hold_locked_index(the_repository, &lock, LOCK_DIE_ON_ERROR)` (builtin/reset.c:491)
    // comes before the reset touches the work tree or a ref: a run that is refused, and queued,
    // starts over from the `HEAD` its `HEAD~1` was typed against. The lock is only asked about
    // here: the index write takes it for itself.
    if mode != ResetMode::Soft {
        crate::lock::ensure_index_unlocked(&repo)?;
    }

    // Capture the pre-reset index (worktree stats + tracked set) before mutating.
    // `repo_read_index()` (builtin/reset.c:480) takes a missing index file for an empty index
    // (read-cache.c:2232), so a path reset over one stages the named paths alone.
    let old_index = crate::index_open::or_empty(&repo)?;

    // ```c
    // if (reset_type == SOFT || reset_type == KEEP)
    //         die_if_unmerged_cache(reset_type);
    // ```
    // (builtin/reset.c:486.) Neither mode can collapse the stages an unfinished merge left, so
    // both refuse while `MERGE_HEAD` is there or the index still holds one — naming the mode.
    if matches!(mode, ResetMode::Soft | ResetMode::Keep) {
        let merging = repo.git_dir().join("MERGE_HEAD").exists();
        let unmerged = old_index
            .entries()
            .iter()
            .any(|e| e.stage() != gix::index::entry::Stage::Unconflicted);
        if merging || unmerged {
            crate::git_fatal!("Cannot do a {} reset in the middle of a merge.", mode.label());
        }
    }

    // ---- 3. Path form: reset the named index entries only; no HEAD move. ----
    if with_paths {
        // `read_from_tree()`'s `do_diff_cache()` runs `unpack_trees()`, whose
        // `setup_standard_excludes()` dies on an unusable `core.excludesFile`
        // (builtin/reset.c:216, diff-lib.c:572-588, unpack-trees.c:1922-1926).
        if let Some(code) = super::merge::unpack_trees_excludes_die(&repo) {
            return Ok(code);
        }
        // `if (pathspec->nr && pathspec_needs_expanded_index(...)) ensure_full_index(...)`
        // (builtin/reset.c:214-215), before the diff stages anything.
        let expand_first = crate::sparse_index::pathspec_needs_expanded_index(&repo, &old_index, &paths);
        let mut index = pathspec_index(&repo, &old_index, target_tree, &paths, intent_to_add)?;
        finish_mixed(&repo, &old_index, &mut index, quiet, refresh, expand_first)?;
        return Ok(ExitCode::SUCCESS);
    }

    // ---- 4. Whole-tree form. ----
    // `--merge`/`--keep` run git's two-tree merge (`unpack-trees.c`), which may
    // abort on local changes. git does not move HEAD when it aborts, so the merge
    // is computed and applied *before* any ref is touched.
    if matches!(mode, ResetMode::Merge | ResetMode::Keep) {
        // `reset_index()`'s KEEP arm needs HEAD's tree as the merge's first side
        // and reports before the caller's `die()` when there is none
        // (builtin/reset.c:97-100):
        //
        // ```c
        // if (reset_type == KEEP) {
        //         struct object_id head_oid;
        //         if (repo_get_oid(the_repository, "HEAD", &head_oid))
        //                 return error(_("You do not have a valid HEAD."));
        // ```
        //
        // MERGE takes no such side, so an unborn branch reaches `unpack_trees()`
        // and fails (or not) on the worktree state alone.
        let head_tree = match repo.head_id() {
            Ok(h) => h.object()?.peel_to_commit()?.tree_id()?.detach(),
            Err(_) if mode == ResetMode::Keep => {
                eprintln!("error: You do not have a valid HEAD.");
                eprintln!("fatal: Could not reset index file to revision '{reflog_spec}'.");
                return Ok(ExitCode::from(128));
            }
            Err(_) => gix::ObjectId::empty_tree(repo.object_hash()),
        };
        // `reset_index()`'s `unpack_trees()` (builtin/reset.c:117) leaves
        // `preserve_ignored` at 0 for both modes, so `setup_standard_excludes()`
        // dies on an unusable `core.excludesFile` (unpack-trees.c:1922-1926)
        // after the KEEP arm's HEAD lookup and before any ref moves.
        if let Some(code) = super::merge::unpack_trees_excludes_die(&repo) {
            return Ok(code);
        }
        let should_interrupt = AtomicBool::new(false);
        let applied = reset_two_tree(
            &repo,
            &old_index,
            head_tree,
            target_tree,
            mode == ResetMode::Keep,
            recurse_submodules,
            &should_interrupt,
        )?;
        let Some(mut index) = applied else {
            // git's `reset_index` failure: `fatal:` line, exit 128, HEAD untouched.
            // The message names `rev` — the spec as typed — not the id it resolved
            // to (`die(_("Could not reset index file to revision '%s'."), rev)`).
            eprintln!("fatal: Could not reset index file to revision '{reflog_spec}'.");
            return Ok(ExitCode::from(128));
        };
        // ```c
        // err = reset_index(ref, &oid, reset_type, quiet);
        // if (reset_type == KEEP && !err)
        //         err = reset_index(ref, &oid, MIXED, quiet);
        // ```
        // (builtin/reset.c:522-524.) `--keep` resets the index a *second* time, as a plain
        // one-way MIXED pass, so an entry in neither tree — a newly staged file — is unstaged
        // rather than carried across by `twoway_merge`'s keep-the-current-entry case. Without it
        // `git reset --keep` left `A staged.txt` staged where stock leaves it untracked.
        //
        // Both passes run over the one in-memory index, which `cmd_reset()` writes once
        // (builtin/reset.c:530): what the first pass learnt about the files it wrote
        // (`ce_mark_uptodate()`) is still true for the second, and reading the index back
        // from disk in between forgot it.
        if mode == ResetMode::Keep {
            // That second `unpack_trees()` has no `o->update`, so `o->skip_sparse_checkout` is
            // set, and the result it copies over the index is an `index_state` whose sparse
            // patterns nothing has loaded (unpack-trees.c:1931-1940, :2097-2098).
            crate::unpack_sparse::fresh_index();
            let current = index;
            index = reset_index_to_tree(&repo, &current, target_tree, false)?;
            // And it is `unpack_trees()`, so the untracked cache moves onto the result with
            // every path whose entry changed invalidated.
            super::write_tree::carry_untracked_cache(&current, &mut index);
            // That second pass is `reset_index()`, not `read_from_tree()`, so it ends in
            // `prime_cache_tree(the_repository, index, tree)` (builtin/reset.c:120-127): the
            // index it writes carries a cache-tree built from the target tree itself.
            index.prime_cache_tree(&repo.objects, &target_tree)?;
        }
        // `reset_index()` is an `unpack_trees()` into the index (builtin/reset.c:117), which marks
        // it `updated_workdir` (unpack-trees.c:2096) for the `post-index-change` hook.
        crate::index_racy::mark_updated_workdir();
        crate::unpack_sparse::check_updates();
        crate::index_racy::write(&repo, &mut index)?;
        // `if (!pathspec.nr && !unborn)`: an unborn branch has no ref to move and
        // no previous HEAD to save, so `reset_refs()` is skipped outright.
        let mut head_moved = true;
        if let Some(commit) = &head_commit {
            if let Ok(prev) = repo.head_id() {
                set_orig_head(&repo, prev.detach())?;
            }
            head_moved = move_head_reporting(&repo, commit.id, reflog_spec)?;
        }
        remove_branch_state(&repo, false)?;
        // No `HEAD is now at` here: `cmd_reset()` gates `print_new_head_line()`
        // on `reset_type == HARD`, so `--merge` and `--keep` move the branch in
        // silence even though they touch the worktree.
        return Ok(if head_moved { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }

    // soft/mixed/hard: `reset_refs()` records the pre-reset HEAD in ORIG_HEAD
    // before moving HEAD, and `remove_branch_state()` drops any in-progress
    // merge/cherry-pick/revert state. `reset_refs()` is gated on `!unborn`, so an
    // unborn branch keeps both HEAD and ORIG_HEAD as they were; `remove_branch_state()`
    // is not gated and runs for every whole-tree reset.
    //
    // `--mixed` (`read_from_tree()`'s `do_diff_cache()`) and `--hard`
    // (`reset_index()`) both reach `unpack_trees()`, and its
    // `setup_standard_excludes()` dies on an unusable `core.excludesFile` before
    // `reset_refs()` (builtin/reset.c:496-530, unpack-trees.c:1922-1926).
    if mode != ResetMode::Soft {
        if let Some(code) = super::merge::unpack_trees_excludes_die(&repo) {
            return Ok(code);
        }
    }
    // `reset_index()` runs before `reset_refs()` (builtin/reset.c:503-532), and its
    // `oneway_merge()` checks a `CE_SKIP_WORKTREE` entry the reset replaces even under
    // `o->reset` ([`skip_worktree_refusal`]); the plumbing message is reported as it is met,
    // then `die(_("Could not reset index file to revision '%s'."), rev)`, HEAD unmoved.
    if mode == ResetMode::Hard {
        let target = repo.index_from_tree(&target_tree)?;
        if let Some(path) = skip_worktree_refusal(&repo, &old_index, &target)? {
            eprintln!("error: Entry '{path}' not uptodate. Cannot merge.");
            eprintln!("fatal: Could not reset index file to revision '{reflog_spec}'.");
            return Ok(ExitCode::from(128));
        }
        // ...and so does `merged_entry()`'s forced dry run of every submodule the
        // reset moves (unpack-trees.c:315-333, :2592-2627), under `--recurse-submodules`.
        if let Some(subs) = super::submodule_move::Recursion::new(&repo, recurse_submodules, None)? {
            if let Some(path) = subs.oneway_reset_refusal(&old_index, &target, false)? {
                eprintln!("error: Submodule '{path}' cannot checkout new HEAD.");
                eprintln!("fatal: Could not reset index file to revision '{reflog_spec}'.");
                return Ok(ExitCode::from(128));
            }
        }
    }
    // `reset_index()` and the index write come before `reset_refs()`
    // (builtin/reset.c:520-536): a `die()` in `check_updates()` — a submodule
    // `submodule_move_head()` cannot move — leaves `HEAD` where it was.
    if mode == ResetMode::Hard {
        let should_interrupt = AtomicBool::new(false);
        // `if (unpack_trees(...)) goto out;`: an entry `check_updates()` could not write
        // leaves the index and `HEAD` unwritten (builtin/reset.c:108-109, :525-526).
        if reset_worktree_hard(&repo, &old_index, target_tree, recurse_submodules, &should_interrupt)? {
            eprintln!("fatal: Could not reset index file to revision '{reflog_spec}'.");
            return Ok(ExitCode::from(128));
        }
    }
    if mode == ResetMode::Mixed {
        let mut index = reset_index_to_tree(&repo, &old_index, target_tree, intent_to_add)?;
        mark_new_entries_outside_the_cone(&repo, &old_index, &mut index);
        finish_mixed(&repo, &old_index, &mut index, quiet, refresh, false)?;
    }
    let mut head_moved = true;
    if let Some(commit) = &head_commit {
        if let Ok(prev) = repo.head_id() {
            set_orig_head(&repo, prev.detach())?;
        }
        head_moved = move_head_reporting(&repo, commit.id, reflog_spec)?;
    }

    match mode {
        // The index came before the ref move.
        ResetMode::Soft | ResetMode::Mixed => {}
        ResetMode::Hard => {
            // `print_new_head_line()` sits inside the same `!unborn` guard as
            // `reset_refs()`, so an unborn `--hard` empties the worktree silently.
            if !quiet && head_moved {
                if let Some(commit) = &head_commit {
                    let summary = commit.message()?.summary().into_owned();
                    println!("HEAD is now at {} {}", commit.short_id()?, summary);
                }
            }
        }
        // Handled above, before the ref move.
        ResetMode::Merge | ResetMode::Keep => unreachable!(),
    }

    // `remove_branch_state()` is the last step of `cmd_reset()`
    // (builtin/reset.c:542-543), after the index is written (:530) and the
    // "Unstaged changes after reset:" listing and `HEAD is now at` line are
    // printed — so a `die()` inside it leaves both behind.
    remove_branch_state(&repo, false)?;

    Ok(if head_moved { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// `set_reflog_message()` (builtin/reset.c): the reflog text every `git reset`
/// writes.
///
/// ```c
/// const char *rla = getenv("GIT_REFLOG_ACTION");
/// if (rla)      strbuf_addf(sb, "%s: %s", rla, action);
/// else if (rev) strbuf_addf(sb, "reset: moving to %s", rev);
/// else          strbuf_addf(sb, "reset: %s", action);
/// ```
///
/// The variable is why one command's reset carries another command's name: a
/// merge that rewinds through `git stash apply --index` leaves `merge <heads>:
/// updating HEAD` rather than `reset: moving to HEAD`, because `cmd_merge` set
/// the variable before the reset ran. Reading it here is what keeps a reset
/// invoked *by* another verb from announcing itself as a bare reset.
/// `GIT_REFLOG_ACTION` held for the length of one command, then put back.
///
/// git's own `setenv(…, 0)` is a plain non-overwriting set: the value dies with
/// the process, and the child commands it spawns in between inherit it. This
/// binary serves several commands from one process, so the same value has to be
/// released when the command that set it returns — otherwise `zrepl`'s next line
/// reflogs under the previous line's name. Restoring the prior value (rather than
/// clearing) is what preserves the non-overwrite: `git pull` sets `pull`, the
/// merge it calls leaves it alone, and it is still `pull` afterwards.
pub(crate) struct ReflogAction(Option<std::ffi::OsString>);

impl ReflogAction {
    /// Set the action unless one is already in force, as `setenv(…, 0)` does.
    pub(crate) fn set(action: String) -> Self {
        let prior = std::env::var_os("GIT_REFLOG_ACTION");
        if prior.is_none() {
            std::env::set_var("GIT_REFLOG_ACTION", action);
        }
        Self(prior)
    }
}

impl Drop for ReflogAction {
    fn drop(&mut self) {
        match self.0.take() {
            Some(prior) => std::env::set_var("GIT_REFLOG_ACTION", prior),
            None => std::env::remove_var("GIT_REFLOG_ACTION"),
        }
    }
}

pub(crate) fn reflog_message(action: &str, rev: Option<&str>) -> String {
    match (std::env::var("GIT_REFLOG_ACTION"), rev) {
        (Ok(rla), _) if !rla.is_empty() => format!("{rla}: {action}"),
        (_, Some(rev)) => format!("reset: moving to {rev}"),
        (_, None) => format!("reset: {action}"),
    }
}

/// [`move_head`] as `reset_refs()` calls it: `update_ref(…, UPDATE_REFS_MSG_ON_ERR)` reports a ref it
/// could not lock as `error: update_ref failed for ref 'HEAD': …` and the reset carries on, ending in
/// status 1. `Ok(false)` is that outcome.
fn move_head_reporting(repo: &gix::Repository, target: ObjectId, spec: &str) -> Result<bool> {
    match move_head(repo, target, spec) {
        Ok(()) => Ok(true),
        Err(e) => match crate::fatal::lock_held_fatal(&e) {
            Some(message) => {
                eprintln!("error: update_ref failed for ref 'HEAD': {message}");
                Ok(false)
            }
            None => Err(e),
        },
    }
}

/// Point `HEAD` (or the branch it references) at `target`, writing a reflog entry
/// `reset: moving to <spec>` on both refs, exactly as `git reset` does.
pub(crate) fn move_head(repo: &gix::Repository, target: ObjectId, spec: &str) -> Result<()> {
    // `refs_update_ref(…, "HEAD", oid, orig, 0, …)` (builtin/reset.c:320-322): the old
    // value is what `HEAD` resolved to, when it did.
    let expected = match repo.head_id() {
        Ok(orig) => PreviousValue::MustExistAndMatch(Target::Object(orig.detach())),
        Err(_) => PreviousValue::Any,
    };
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: reflog_message("updating HEAD", Some(spec)).into(),
            },
            expected,
            new: Target::Object(target),
        },
        name: "HEAD"
            .try_into()
            .map_err(|e| anyhow!("invalid ref name HEAD: {e}"))?,
        deref: true,
    })?;
    Ok(())
}

/// Point `ORIG_HEAD` at `id`, as `reset_refs()` does before `HEAD` moves.
///
/// Shared with [`crate::porcelain::stash`]: `do_push_stash()` clears the
/// worktree by running `git reset --hard`, so a push inherits this side effect
/// rather than having its own.
pub(crate) fn set_orig_head(repo: &gix::Repository, id: ObjectId) -> Result<()> {
    let name: FullName = "ORIG_HEAD"
        .try_into()
        .map_err(|e| anyhow!("invalid ref name ORIG_HEAD: {e}"))?;
    // `reset_refs()` writes `<GIT_REFLOG_ACTION or "reset">: updating ORIG_HEAD`.
    let action = std::env::var("GIT_REFLOG_ACTION").unwrap_or_else(|_| "reset".to_string());
    // `refs_update_ref(…, "ORIG_HEAD", orig, old_orig, 0, …)` (builtin/reset.c:308-315):
    // the old value is the one `ORIG_HEAD` holds, when it holds one.
    let expected = match repo.try_find_reference("ORIG_HEAD").ok().flatten().map(|r| r.target().try_id().map(ToOwned::to_owned)) {
        Some(Some(old_orig)) => PreviousValue::MustExistAndMatch(Target::Object(old_orig)),
        _ => PreviousValue::Any,
    };
    repo.edit_reference(RefEdit {
        change: Change::Update {
            log: LogChange {
                mode: RefLog::AndReference,
                force_create_reflog: false,
                message: format!("{action}: updating ORIG_HEAD").into(),
            },
            expected,
            new: Target::Object(id),
        },
        name,
        deref: false,
    })?;
    Ok(())
}

/// The state files `remove_branch_state()` (branch.c) unlinks after a whole-tree
/// reset.
///
/// `remove_branch_state()` opens with `sequencer_post_commit_cleanup()`, which
/// drops the pseudo-refs but takes `.git/sequencer` **only** when a pick was in
/// progress *and* `have_finished_the_last_pick()` — a todo list of one line.
/// Removing it unconditionally would break `git cherry-pick --skip`, which is
/// `git reset --merge HEAD` followed by resuming the very todo list this would
/// have deleted.
///
/// Shared with [`crate::porcelain::stash`], whose push runs `git reset --hard`
/// as a child (builtin/stash.c:1816-1825) and so inherits this step too.
///
/// Also the tail of every branch switch: `update_refs_for_switch()`
/// (builtin/checkout.c:1044) runs `remove_branch_state(the_repository,
/// !opts->quiet)`, which is where `checkout` and `switch` announce the
/// cherry-pick or revert they cancel. `verbose` is that flag; reset
/// (builtin/reset.c:543) and stash pass `0`.
///
/// A config value the `AUTO_MERGE` deletion cannot read is fatal
/// ([`crate::sequencer::delete_state_ref`]), and it is reached before the merge
/// state files are unlinked, as branch.c:842-844 orders them.
pub(crate) fn remove_branch_state(repo: &gix::Repository, verbose: bool) -> Result<()> {
    let git_dir = repo.git_dir();
    crate::sequencer::post_commit_cleanup(repo, verbose)?;
    for name in ["MERGE_HEAD", "MERGE_RR", "MERGE_MSG", "MERGE_MODE", "SQUASH_MSG"] {
        let _ = std::fs::remove_file(git_dir.join(name));
    }
    // `remove_merge_branch_state()` deletes `AUTO_MERGE` once more (branch.c:869-870).
    crate::sequencer::delete_state_ref(repo, "AUTO_MERGE")?;
    save_autostash_ref(repo, "MERGE_AUTOSTASH")?;
    Ok(())
}

/// `save_autostash_ref(r, refname)` (sequencer.c:4851-4855), the last step of
/// `remove_merge_branch_state()` (branch.c:829-838): a `git merge --autostash`
/// whose merge is being thrown away does not re-apply its snapshot, it files it
/// as a real stash entry so the local changes stay reachable.
///
/// `apply_save_autostash_ref()` (sequencer.c:4821-4849) with `attempt_apply == 0`
/// reads the ref (a symref is refused), hands the id to
/// `apply_save_autostash_oid()`, which runs `git stash store -m autostash -q
/// <oid>` and reports on stderr (sequencer.c:4757-4777), then deletes the ref
/// whether or not the store worked. Every caller ignores the return value.
pub(crate) fn save_autostash_ref(repo: &gix::Repository, refname: &str) -> Result<()> {
    // `refs_ref_exists()` then `refs_resolve_ref_unsafe(RESOLVE_REF_READING)`.
    let Ok(reference) = repo.find_reference(refname) else {
        return Ok(());
    };
    let stash_oid = match reference.target() {
        gix::refs::TargetRef::Object(id) => id.to_owned(),
        gix::refs::TargetRef::Symbolic(_) => {
            eprintln!("error: autostash reference is a symref");
            return Ok(());
        }
    };
    let hex = stash_oid.to_string();
    let args = ["store", "-m", "autostash", "-q", &hex].map(str::to_string);
    // The store is a `git stash store` child (`store.git_cmd = 1`), so whatever
    // this process buffered goes out ahead of it (run-command.c:743).
    crate::cstdio::before_spawn();
    match super::stash::stash(&args) {
        Ok(code) if code == ExitCode::SUCCESS => eprint!(
            "Autostash exists; creating a new stash entry.\n\
             Your changes are safe in the stash.\n\
             You can run \"git stash pop\" or \"git stash drop\" at any time.\n"
        ),
        _ => eprintln!("error: cannot store {hex}"),
    }
    // `refs_delete_ref(…, refname, &stash_oid, REF_NO_DEREF)` (sequencer.c:4939-4940).
    crate::sequencer::delete_state_ref_expecting(repo, refname, Some(stash_oid))?;
    Ok(())
}

/// `REFRESH_INDEX_DELAY_WARNING_IN_MS` (builtin/reset.c): two seconds.
const REFRESH_INDEX_DELAY_WARNING_IN_MS: u64 = 2 * 1000;

/// Close out a `MIXED` reset: refresh the index against the worktree, report what is
/// still unstaged, then persist. `--quiet`, `--no-refresh` and bare repositories skip
/// the refresh, exactly as `cmd_reset()` does.
fn finish_mixed(
    repo: &gix::Repository,
    old_index: &gix::index::File,
    index: &mut gix::index::File,
    quiet: bool,
    refresh: bool,
    expand_first: bool,
) -> Result<()> {
    settle_sparsity_like_read_from_tree(repo, old_index, index, expand_first);
    // ```c
    // int flags = quiet ? REFRESH_QUIET : REFRESH_IN_PORCELAIN;
    // …
    // if (!no_refresh && repo_get_work_tree(the_repository)) {
    // ```
    //
    // (builtin/reset.c:493-506.) `--quiet` selects the flag word, it does not skip
    // the refresh: a quiet reset still rewrites the stat data of every entry
    // `read_from_tree()` just replaced. Gating the whole refresh on it left those
    // entries with the zeroed stat the rebuild gave them, so the very next
    // `diff-files` called each of them modified.
    if refresh && repo.workdir().is_some() {
        // `cmd_reset` times the refresh and, past two seconds, points at the
        // `--no-refresh` that would have skipped it.
        let t0 = std::time::Instant::now();
        super::update_index::refresh_index(
            repo,
            index,
            super::update_index::RefreshFlags {
                quiet,
                in_porcelain: !quiet,
                ..Default::default()
            },
            Some("Unstaged changes after reset:"),
            None,
        )?;
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        if !quiet
            && elapsed_ms > REFRESH_INDEX_DELAY_WARNING_IN_MS
            && crate::advice::Advice::ResetNoRefresh.enabled_in(repo)
        {
            crate::advice::Advice::ResetNoRefresh.advise_plain_in(
                repo,
                &format!(
                    "It took {:.2} seconds to refresh the index after reset.  You can use\n\
                     '--no-refresh' to avoid this.",
                    elapsed_ms as f64 / 1000.0
                ),
            );
        }
    }
    // A `--mixed` reset never repairs: `cmd_reset()` routes it through
    // `read_from_tree()` (builtin/reset.c:494), which stages the differences entry by
    // entry and so invalidates only the paths that actually moved.
    super::write_tree::carry_cache_tree_invalidating_changes(repo, old_index, index);
    // `the_repository->index->updated_skipworktree = 1` once `read_from_tree()` succeeded
    // (builtin/reset.c:499), for the `post-index-change` hook.
    crate::index_racy::mark_updated_skipworktree();
    crate::index_racy::write(repo, index)?;
    Ok(())
}

/// git's `set_object_name_for_intent_to_add_entry()` (read-cache.c:704), which
/// `update_index_from_diff()` runs for every `-N` stub it makes:
///
/// ```c
/// struct object_id oid;
/// if (odb_write_object(the_repository->objects, "", 0, OBJ_BLOB, &oid))
///         die(_("cannot create an empty blob in the object database"));
/// oidcpy(&ce->oid, &oid);
/// ```
///
/// The id is always the well-known empty-blob hash, but the call *writes* it:
/// a repository whose reset produced an intent-to-add entry has the empty blob
/// loose in its odb afterwards. Naming the id without writing it leaves the
/// index referring to an object `git fsck` reports as `missing blob e69de29…`,
/// which is what stock and zvcs disagreed on for every `-N` reset that dropped
/// a path. Called lazily, so a `-N` reset that creates no stub writes nothing.
fn empty_blob_for_intent_to_add(repo: &gix::Repository) -> Result<ObjectId> {
    Ok(repo.write_blob(b"")?.detach())
}

/// Build the `--mixed` index: `tree` verbatim, but preserving worktree stats for
/// entries whose id and mode are unchanged so the following refresh does not have to
/// re-hash every file and the index isn't spuriously reported as fully modified.
///
/// With `intent_to_add`, every old-index path absent from `tree` — which a mixed
/// reset would otherwise drop — is re-added as git's intent-to-add stub instead
/// (`update_index_from_diff()`, the `!is_in_reset_tree` branch): mode `100644`, the
/// empty-blob id, `CE_INTENT_TO_ADD` set, and a zeroed stat so it is never up to date.
fn reset_index_to_tree(
    repo: &gix::Repository,
    old: &gix::index::File,
    tree: ObjectId,
    intent_to_add: bool,
) -> Result<gix::index::File> {
    let mut new_index = repo.index_from_tree(&tree)?;
    // `o->internal.result.split_index = o->src_index->split_index` (unpack-trees.c:1950):
    // an index rebuilt from a tree keeps the shared half the one it replaces stood on, so
    // the write below writes a split index again rather than dissolving the repository's.
    new_index.inherit_split_index(old);

    // ```c
    // repo_read_index_unmerged(the_repository);
    // ```
    //
    // (`reset_index()`, builtin/reset.c:99.) Every unmerged entry is replaced by a stage-0
    // marker through `add_index_entry()`, whose `remove_index_entry_at()` records the
    // displaced stages in the resolve-undo extension (read-cache.c:1370-1371, 3404-3431).
    // The index this port builds comes from the tree instead, so the records are collected
    // from the old index and carried across — without them a `git checkout --merge <path>`
    // after the reset has nothing to put the conflict back from.
    {
        let mut collapsed = old.clone();
        collapsed.remove_entries(|_, _, e| e.stage_raw() != 0);
        if let Some(records) = collapsed.remove_resolve_undo() {
            new_index.set_resolve_undo(records);
        }
    }

    carry_skip_worktree(old, &mut new_index);

    // `oneway_merge()`'s `same(old, a)` arm re-adds the old entry itself, so an entry the
    // reset leaves alone keeps its stat — and its `CE_UPTODATE`, which `--keep`'s second
    // pass needs for the files its first pass just wrote, and its `CE_VALID`, which the first
    // pass gave them under `core.ignoreStat` (`fill_stat_cache_info()`).
    let mut old_map: HashMap<BString, (ObjectId, Mode, Stat, Flags)> =
        HashMap::with_capacity(old.entries().len());
    {
        let backing = old.path_backing();
        for e in old.entries() {
            old_map.insert(
                e.path_in(backing).to_owned(),
                (e.id, e.mode, e.stat, e.flags & (Flags::UPTODATE | Flags::ASSUME_VALID)),
            );
        }
    }

    let tree_paths: HashSet<BString> = {
        let backing = new_index.path_backing();
        new_index
            .entries()
            .iter()
            .map(|e| e.path_in(backing).to_owned())
            .collect()
    };
    {
        let backing = new_index.path_backing().to_owned();
        for e in new_index.entries_mut() {
            let path = e.path_in(&backing).to_owned();
            if let Some((oid, mode, stat, uptodate)) = old_map.get(&path) {
                if *oid == e.id && *mode == e.mode {
                    e.stat = *stat;
                    e.flags |= *uptodate;
                }
            }
        }
    }

    if intent_to_add {
        let mut ita: Option<ObjectId> = None;
        let mut added: HashSet<BString> = HashSet::new();
        let backing = old.path_backing();
        for e in old.entries() {
            let path = e.path_in(backing).to_owned();
            if !tree_paths.contains(&path) && added.insert(path.clone()) {
                let id = match ita {
                    Some(id) => id,
                    None => *ita.insert(empty_blob_for_intent_to_add(repo)?),
                };
                // EXTENDED must accompany INTENT_TO_ADD: the writer upgrades to index
                // V3 and emits the extended-flags word only when EXTENDED is set —
                // without it the i-t-a bit (>0xffff) is truncated away on write.
                new_index.dangerously_push_entry(
                    Stat::default(),
                    id,
                    Flags::INTENT_TO_ADD | Flags::EXTENDED,
                    Mode::FILE,
                    BStr::new(&path),
                );
            }
        }
        new_index.sort_entries();
    }

    Ok(new_index)
}

/// Carry `CE_SKIP_WORKTREE` from the index being replaced onto the one built from
/// the target tree.
///
/// `unpack_trees()`'s sparse-checkout loops run over `o->internal.result`, which is
/// seeded from `src_index`, so a path the sparse checkout had left out of the work
/// tree stays out of it across a reset. Without the carry the next `status` reports
/// every file outside the cone as deleted, and a `--hard` writes them all back.
///
/// `CE_EXTENDED` rides along because it is what makes `ce_write_entry()` choose
/// index version 3, without which the bit has nowhere to go on disk.
pub(super) fn carry_skip_worktree(old: &gix::index::File, new_index: &mut gix::index::File) {
    let skipped: HashSet<BString> = {
        let backing = old.path_backing();
        old.entries()
            .iter()
            .filter(|e| e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE))
            .map(|e| e.path_in(backing).to_owned())
            .collect()
    };
    if skipped.is_empty() {
        return;
    }
    let backing = new_index.path_backing().to_owned();
    for e in new_index.entries_mut() {
        if skipped.contains(&e.path_in(&backing).to_owned()) {
            e.flags |=
                gix::index::entry::Flags::SKIP_WORKTREE | gix::index::entry::Flags::EXTENDED;
        }
    }
}

/// The first entry a `oneway_merge()` run with `o->reset` and `o->update` refuses, in index
/// order: `CE_SKIP_WORKTREE` makes `verify_uptodate_1()` look at the file even under
/// `o->reset` (unpack-trees.c:2235-2239), and `merged_entry()` / `deleted_entry()` ask it of
/// every entry the tree changes or drops (:2611-2614, :2693). An entry the tree keeps is
/// `same()` and never checked (:3036-3047). See [`crate::merge_guard::SkipWorktreeUptodate`]
/// for when the bit is honoured instead.
pub(super) fn skip_worktree_refusal(
    repo: &gix::Repository,
    old: &gix::index::File,
    new_index: &gix::index::File,
) -> Result<Option<BString>> {
    let backing = old.path_backing();
    let mut skipped = old
        .entries()
        .iter()
        .filter(|e| e.stage_raw() == 0 && e.flags.contains(Flags::SKIP_WORKTREE))
        .peekable();
    if skipped.peek().is_none() {
        return Ok(None);
    }
    let check = crate::merge_guard::SkipWorktreeUptodate::new(repo, old, crate::merge_guard::sparse_patterns(repo))?;
    for e in skipped {
        let path = e.path_in(backing);
        let kept = new_index
            .entry_by_path_and_stage(path, gix::index::entry::Stage::Unconflicted)
            .is_some_and(|n| n.id == e.id && n.mode == e.mode);
        if !kept && check.rejects(repo, e, path) {
            return Ok(Some(path.to_owned()));
        }
    }
    Ok(None)
}

/// `oneway_merge()`'s `if (old && same(old, a))` arm (unpack-trees.c): a path whose mode
/// and object id the reset does not change keeps the entry it already had — stat cache and
/// all — rather than being rebuilt from the tree with a zeroed one.
///
/// ```c
/// if (old && same(old, a)) {
///         int update = 0;
///         if (o->reset && o->update && !ce_uptodate(old) && !ce_skip_worktree(old) && [...]) {
///                 struct stat st;
///                 if (lstat(old->name, &st) ||
///                     ie_match_stat(o->src_index, old, &st, [...]))
///                         update |= CE_UPDATE;
///         }
///         [...]
///         add_entry(o, old, update, CE_STAGEMASK);
///         return 0;
/// }
/// ```
///
/// The stat is the whole point: it is what tells the checkout below that the file on disk
/// already *is* the entry, so `CE_UPDATE` stays clear and nothing is written. Rebuilding
/// the entry from the tree instead leaves a zeroed stat, which matches no file, so every
/// tracked path gets re-materialised — normally invisible, and very visible when
/// `refs/replace/` maps the entry's blob elsewhere.
pub(super) fn carry_stat_of_unchanged(old: &gix::index::File, new_index: &mut gix::index::File) {
    use gix::index::entry::Stage;

    let carried: HashMap<BString, (ObjectId, gix::index::entry::Mode, gix::index::entry::Stat)> = {
        let backing = old.path_backing();
        old.entries()
            .iter()
            .filter(|e| e.stage() == Stage::Unconflicted)
            .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode, e.stat)))
            .collect()
    };
    if carried.is_empty() {
        return;
    }
    let backing = new_index.path_backing().to_owned();
    for e in new_index.entries_mut() {
        // `same(old, a)`: "the same mode and the same object id", nothing else.
        if let Some((id, mode, stat)) = carried.get(&e.path_in(&backing).to_owned()) {
            if *id == e.id && *mode == e.mode {
                e.stat = *stat;
            }
        }
    }
}

/// `unlink_entry()` (entry.c:224-236):
///
/// ```c
/// void unlink_entry(const struct cache_entry *ce, const char *super_prefix)
/// {
///         const struct submodule *sub = submodule_from_ce(ce);
///         if (sub) {
///                 /* state.force is set at the caller. */
///                 submodule_move_head(ce->name, super_prefix, "HEAD", NULL,
///                                     SUBMODULE_MOVE_HEAD_FORCE);
///         }
///         if (check_leading_path(ce->name, ce_namelen(ce), 1) >= 0)
///                 return;
///         if (remove_or_warn(ce->ce_mode, ce->name))
///                 return;
///         schedule_dir_for_removal(ce->name, ce_namelen(ce));
/// }
/// ```
///
/// `submodule_from_ce()` (submodule.c:750-758) is NULL unless the entry is a gitlink
/// *and* `should_update_submodules()` — i.e. `--recurse-submodules` /
/// `submodule.recurse`, which is when `subs` is given — which is exactly why a plain
/// `git reset --hard` across a submodule-adding commit leaves `sub/` behind with a
/// `warning: unable to rmdir 'sub': Directory not empty`, while the recursing
/// spelling moves the submodule to nothing first (`submodule_move_head()`,
/// [`super::submodule_move`]) and the whole directory goes.
fn unlink_entry(
    repo: &gix::Repository,
    path: &BStr,
    mode: Option<Mode>,
    subs: Option<&super::submodule_move::Recursion>,
) -> Result<()> {
    super::checkout::unlink_entry_recursing(repo, path, mode, subs)
}

/// `--hard`: overwrite the worktree and index from `tree`, discarding local changes
/// to tracked files and deleting files the reset removes. Untracked files are left
/// untouched, matching `git reset --hard`.
/// Returns whether an entry could not be written; the index is then left as it was.
fn reset_worktree_hard(
    repo: &gix::Repository,
    old: &gix::index::File,
    tree: ObjectId,
    recurse_submodules: bool,
    should_interrupt: &AtomicBool,
) -> Result<bool> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow!("hard reset not allowed in a bare repository"))?
        .to_owned();
    // Read before the checkout below: `is_submodule_active()` consults
    // `.gitmodules`, and a reset that drops the submodule drops that file too.
    let mut subs = super::submodule_move::Recursion::new(repo, recurse_submodules, None)?;

    // The full target index; checking it out overwrites every tracked file whose content
    // the reset changes (thus discarding worktree modifications) and back-fills fresh
    // stats onto the entries, yielding a clean index after the write. A path the reset
    // leaves alone and whose file already matches is skipped, exactly as
    // `checkout_entry_ca()` skips it — see [`crate::worktree::checkout_subset`].
    let mut new_index = repo.index_from_tree(&tree)?;
    // `o->internal.result.split_index = o->src_index->split_index` (unpack-trees.c:1950):
    // an index rebuilt from a tree keeps the shared half the one it replaces stood on, so
    // the write below writes a split index again rather than dissolving the repository's.
    new_index.inherit_split_index(old);
    // `merged_entry()`'s fresh entries carry no `ce->index` (unpack-trees.c:2567).
    new_index.unshare_entries_built_from_trees(old);
    // Carried before the checkout, not after: the worktree writer skips a
    // `SKIP_WORKTREE` entry, which is what keeps a `--hard` from materialising the
    // paths the sparse checkout deliberately left out.
    carry_skip_worktree(old, &mut new_index);
    carry_stat_of_unchanged(old, &mut new_index);
    // `o->internal.result.timestamp` is the source index's (unpack-trees.c:1941-1942): the
    // stat data carried above is racy, or not, against the index it was read from.
    new_index.set_timestamp(old.timestamp());
    // Outside a sparse checkout `o->skip_sparse_checkout` is set (unpack-trees.c:1931-1932),
    // so no `apply_sparse_checkout()` clears the `CE_UPDATE` `merged_entry()` gives an entry
    // the reset changes, and `check_updates()` writes it with its migrated `CE_SKIP_WORKTREE`
    // (:483-498, :2616-2617). Only a kept one stays unwritten (`oneway_merge()`, :3036-3042).
    let materialised: Vec<usize> = match crate::merge_guard::sparse_patterns(repo) {
        Some(_) => Vec::new(),
        None => {
            let kept: HashSet<(BString, ObjectId, u32)> = {
                let backing = old.path_backing();
                old.entries()
                    .iter()
                    .filter(|e| e.stage_raw() == 0)
                    .map(|e| (e.path_in(backing).to_owned(), e.id, e.mode.bits()))
                    .collect()
            };
            let backing = new_index.path_backing().to_owned();
            new_index
                .entries()
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    e.flags.contains(Flags::SKIP_WORKTREE)
                        && !kept.contains(&(e.path_in(&backing).to_owned(), e.id, e.mode.bits()))
                })
                .map(|(i, _)| i)
                .collect()
        }
    };

    let mut opts =
        repo.checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)?;
    opts.destination_is_initially_empty = false;
    opts.overwrite_existing = true;
    // `oneway_merge()` settles `CE_UPDATE` during the unpack — `lstat()` plus
    // `ie_match_stat()` for an entry the reset keeps — before anything is removed.
    // An entry already up to date then is not written, even when a removal below
    // takes its file (`A` going on a case-insensitive file system takes `a`).
    // Only a kept entry (`same(old, a)`) is decided then; one the reset changes is
    // `merged_entry()`'s `CE_UPDATE`, which `checkout_entry()` weighs when it gets there.
    let kept: HashSet<(BString, ObjectId, u32)> = {
        let backing = old.path_backing();
        old.entries().iter().map(|e| (e.path_in(backing).to_owned(), e.id, e.mode.bits())).collect()
    };
    // That `ie_match_stat()` is asked of `o->src_index` (unpack-trees.c:3036-3042), so a
    // racily clean kept entry is hashed with its attributes read from the index as read, and
    // one whose filtered content is still the blob is up to date (`ce_compare_data()`).
    let mut racily_verified: HashSet<BString> = HashSet::new();
    {
        let mut filter = None;
        let target: HashSet<(&BStr, ObjectId, u32)> = {
            let backing = new_index.path_backing();
            new_index.entries().iter().map(|e| (e.path_in(backing), e.id, e.mode.bits())).collect()
        };
        let backing = old.path_backing();
        for e in old.entries() {
            let path = e.path_in(backing);
            if e.flags.intersects(Flags::UPTODATE | Flags::SKIP_WORKTREE)
                || !target.contains(&(path, e.id, e.mode.bits()))
            {
                continue;
            }
            let full = workdir.join(gix::path::from_bstr(path));
            if crate::index_racy::ie_match_stat_compares_data(repo, old, e, &full) {
                crate::unpack_sparse::convert_attrs(
                    repo,
                    path,
                    crate::unpack_sparse::Istate::Source,
                    crate::unpack_sparse::Direction::Checkin,
                );
                if !super::check_ignore::has_symlink_leading_path(&workdir, path)
                    && !crate::index_racy::compare_data(repo, &mut filter, path, &full, &e.id)
                {
                    racily_verified.insert(path.to_owned());
                }
            }
        }
    }
    let settled: HashSet<BString> = {
        let backing = new_index.path_backing();
        let fresh = crate::worktree::up_to_date_paths(&new_index, &workdir, opts.stat_options);
        new_index
            .entries()
            .iter()
            .map(|e| (e.path_in(backing).to_owned(), e.id, e.mode.bits()))
            .filter(|key| (fresh.contains(&key.0) || racily_verified.contains(&key.0)) && kept.contains(key))
            .map(|(path, _, _)| path)
            .collect()
    };

    let new_paths: HashSet<BString> = {
        let backing = new_index.path_backing();
        new_index
            .entries()
            .iter()
            .map(|e| e.path_in(backing).to_owned())
            .collect()
    };

    // In a sparse checkout the sparse loops settle the result before `check_updates()`
    // (unpack-trees.c:2035-2075). Going in, `CE_UPDATE` is on every entry the reset changes
    // and on every kept one `oneway_merge()` found missing or stat-dirty — never on a kept
    // `CE_SKIP_WORKTREE` one (:3036-3042) — and `CE_WT_REMOVE` on every entry it drops.
    // `--hard` is `UNPACK_RESET_OVERWRITE_UNTRACKED` with no porcelain messages
    // (builtin/reset.c:84-88).
    let sparse = crate::unpack_sparse::SparseCheckout::begin(
        repo,
        true,
        crate::unpack_sparse::Opts {
            overwrite_untracked: true,
            ..Default::default()
        },
    );
    let sparse_sets = match &sparse {
        Some(sparse) => {
            let old_kept: HashMap<BString, (ObjectId, u32, bool)> = {
                let backing = old.path_backing();
                old.entries()
                    .iter()
                    .filter(|e| e.stage_raw() == 0)
                    .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode.bits(), e.flags.contains(Flags::SKIP_WORKTREE))))
                    .collect()
            };
            let mut update: BTreeSet<BString> = {
                let backing = new_index.path_backing();
                new_index
                    .entries()
                    .iter()
                    .map(|e| (e.path_in(backing).to_owned(), e.id, e.mode.bits()))
                    .filter(|(path, id, mode)| match old_kept.get(path) {
                        Some((old_id, old_mode, skipped)) if old_id == id && old_mode == mode => {
                            !skipped && !settled.contains(path)
                        }
                        _ => true,
                    })
                    .map(|(path, _, _)| path)
                    .collect()
            };
            let mut remove: BTreeSet<BString> = {
                let backing = old.path_backing();
                old.entries()
                    .iter()
                    .map(|e| e.path_in(backing).to_owned())
                    .filter(|p| !new_paths.contains(p))
                    .collect()
            };
            let mut result: gix::index::State = (*new_index).clone();
            sparse.apply(repo, old, &mut result, &mut update, &mut remove)?;
            crate::unpack_sparse::carry_skip_worktree_bits(&result, &mut new_index);
            Some((update, remove))
        }
        None => None,
    };

    // Under `--recurse-submodules` every gitlink of the result is `CE_UPDATE`: a kept one
    // because `verify_uptodate()` passes it under `o->reset` (unpack-trees.c:3045-3047),
    // a moved one as `merged_entry()` leaves it, and `checkout_entry()` moves each
    // submodule, forced, onto its commit (entry.c:517-535). What stands at each is read
    // before anything is removed.
    let gitlinks = match &subs {
        Some(subs) => {
            let backing = new_index.path_backing();
            subs.gitlinks(&new_index, new_index.entries().iter().map(|e| e.path_in(backing)))
        }
        None => Vec::new(),
    };

    // Remove files tracked before the reset but absent from the target tree —
    // first, as `check_updates()` (unpack-trees.c:455-469) unlinks every
    // `CE_WT_REMOVE` entry before it checks a single `CE_UPDATE` one out. On a
    // case-insensitive file system the order is what undoes `mv a A`: removing
    // `A` after writing `a` removes the file just written.
    match &sparse_sets {
        Some((_, remove)) => {
            for path in remove {
                unlink_entry(
                    repo,
                    path.as_ref(),
                    old.entry_by_path(path.as_ref()).map(|e| e.mode),
                    subs.as_ref(),
                )?;
            }
        }
        None => {
            let backing = old.path_backing();
            for e in old.entries() {
                let path = e.path_in(backing);
                if !new_paths.contains(&path.to_owned()) {
                    unlink_entry(
                        repo,
                        path,
                        Some(e.mode),
                        subs.as_ref(),
                    )?;
                }
            }
        }
    }

    // The settled entries ride through the checkout as `SKIP_WORKTREE`, which the
    // writer passes over while still reading their attributes, and get their flag
    // back afterwards. In a sparse checkout that is every entry the loops left without
    // `CE_UPDATE`.
    let hidden: Vec<usize> = {
        let backing = new_index.path_backing().to_owned();
        new_index
            .entries()
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                let path = e.path_in(&backing);
                !e.flags.contains(Flags::SKIP_WORKTREE)
                    && (match &sparse_sets {
                        Some((update, _)) => !update.contains(path),
                        None => settled.contains(path),
                    } || (subs.is_some() && e.mode == Mode::COMMIT))
            })
            .map(|(i, _)| i)
            .collect()
    };
    for &i in &hidden {
        new_index.entries_mut()[i].flags.insert(Flags::SKIP_WORKTREE);
    }
    for &i in &materialised {
        new_index.entries_mut()[i].flags.remove(Flags::SKIP_WORKTREE);
    }
    let odb = repo.objects.clone().into_arc()?;
    let discard_files = gix::progress::Discard;
    let discard_bytes = gix::progress::Discard;
    opts.keep_going_on_write_error = true;
    let written = crate::worktree::checkout_subset_errors(
        &mut new_index,
        workdir.as_path(),
        odb,
        &discard_files,
        &discard_bytes,
        should_interrupt,
        opts,
    );
    for &i in &hidden {
        new_index.entries_mut()[i].flags.remove(Flags::SKIP_WORKTREE);
    }
    for &i in &materialised {
        new_index.entries_mut()[i].flags.insert(Flags::SKIP_WORKTREE);
    }
    let mut errs = crate::worktree::report_write_errors(&written?);
    if let Some(subs) = subs.as_mut() {
        let wrote_gitmodules = new_index
            .entry_index_by_path(".gitmodules".into())
            .is_ok_and(|i| !hidden.contains(&i));
        errs |= subs.checkout_gitlinks(&gitlinks, wrote_gitmodules)?;
    }
    if errs {
        return Ok(true);
    }

    // `unpack_trees()` ends with `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)`
    // (unpack-trees.c:2088-2092), so the index git leaves here carries a cache-tree.
    super::write_tree::carry_untracked_cache(old, &mut new_index);
    super::write_tree::rebuild_cache_tree(repo, &mut new_index);
    // `o->internal.result.updated_workdir = 1` (unpack-trees.c:2096), for the
    // `post-index-change` hook.
    crate::index_racy::mark_updated_workdir();
    crate::unpack_sparse::check_updates();
    crate::index_racy::write(repo, &mut new_index)?;
    Ok(false)
}

/// Which entry of `unpack_plumbing_errors[]` (unpack-trees.c:31-60) a refused
/// path earned. `reset` never installs a porcelain message table
/// (`setup_unpack_trees_porcelain()` is `checkout`'s and `merge`'s), so these are
/// the plumbing wordings verbatim — and they are not one sentence shape: the
/// untracked ones say nothing about "Cannot merge".
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Refusal {
    /// `ERROR_NOT_UPTODATE_FILE` — `verify_uptodate()` on an entry the index
    /// already tracked (unpack-trees.c:2570, :2620).
    NotUptodate,
    /// `ERROR_WOULD_OVERWRITE` — a staged divergence `twoway_merge()` refuses to
    /// resolve.
    WouldOverwrite,
    /// `ERROR_WOULD_LOSE_UNTRACKED_OVERWRITTEN` —
    /// `verify_absent(merge, ERROR_WOULD_LOSE_UNTRACKED_OVERWRITTEN, o)`, which
    /// `merged_entry()` runs on the `!old` arm (unpack-trees.c:2538-2540): the
    /// path is new to the index, so whatever occupies it in the work tree is
    /// untracked.
    WouldLoseUntracked,
    /// `ERROR_WOULD_LOSE_UNTRACKED_REMOVED` — `deleted_entry()` with no index entry
    /// runs `verify_absent()` on the path the merge removes (unpack-trees.c:2683-2686).
    WouldLoseUntrackedRemoved,
    /// `ERROR_WOULD_LOSE_SUBMODULE` — `check_submodule_move_head()` refused the dry-run
    /// move of a submodule under `--recurse-submodules` (unpack-trees.c:315-333).
    LostSubmodule,
    /// `verify_uptodate_1()`'s submodule arm (unpack-trees.c:2244-2253): the refused
    /// dry run reports `ERROR_WOULD_LOSE_SUBMODULE`, then `ERROR_NOT_UPTODATE_FILE`.
    SubmoduleNotUptodate,
}

impl Refusal {
    fn message(self, path: &BStr) -> String {
        match self {
            Refusal::NotUptodate => format!("Entry '{path}' not uptodate. Cannot merge."),
            Refusal::WouldOverwrite => {
                format!("Entry '{path}' would be overwritten by merge. Cannot merge.")
            }
            Refusal::WouldLoseUntracked => {
                format!("Untracked working tree file '{path}' would be overwritten by merge.")
            }
            Refusal::WouldLoseUntrackedRemoved => {
                format!("Untracked working tree file '{path}' would be removed by merge.")
            }
            Refusal::LostSubmodule => format!("Submodule '{path}' cannot checkout new HEAD."),
            Refusal::SubmoduleNotUptodate => format!(
                "Submodule '{path}' cannot checkout new HEAD.\nerror: Entry '{path}' not uptodate. Cannot merge."
            ),
        }
    }
}

/// The per-path outcome of the two-tree merge.
enum Act {
    /// Leave the index and worktree entry untouched (preserving local changes).
    Keep,
    /// Remove the path from the index and worktree.
    Delete,
    /// Set the index and worktree to the target version.
    Update,
    /// Local changes would be lost — abort the whole reset.
    Conflict,
    /// Nothing to write, but the path must not be in the work tree untracked:
    /// `deleted_entry(oldtree, NULL)`'s `verify_absent()` (unpack-trees.c:2683-2686).
    VerifyAbsent,
}

/// `oneway_merge` (`--merge`): compare the index entry `i` to the target `t`.
fn classify_merge(t: Option<&(Mode, ObjectId)>, i: Option<&(Mode, ObjectId)>) -> Act {
    match (i, t) {
        (Some(_), None) => Act::Delete,
        (None, None) => Act::Keep,
        (Some(iv), Some(tv)) if iv == tv => Act::Keep,
        (_, Some(_)) => Act::Update,
    }
}

/// `twoway_merge` (`--keep`): compare HEAD `h`, target `t` and index `i`. Keeps
/// files unchanged between HEAD and target (or already at target), updates files
/// that changed only when the index still matches HEAD, and rejects everything
/// else (staged divergence).
fn classify_keep(
    h: Option<&(Mode, ObjectId)>,
    t: Option<&(Mode, ObjectId)>,
    i: Option<&(Mode, ObjectId)>,
) -> Act {
    match i {
        Some(iv) => {
            if h == t || Some(iv) == t {
                Act::Keep
            } else if t.is_none() && h == Some(iv) {
                Act::Delete
            } else if t.is_some() && h == Some(iv) {
                Act::Update
            } else {
                Act::Conflict
            }
        }
        None => match (h, t) {
            // `twoway_merge()`'s closing `return deleted_entry(oldtree, current, o)`
            // (unpack-trees.c:2988) for a path `HEAD` has and the target drops.
            (Some(_), None) => Act::VerifyAbsent,
            (None, None) => Act::Keep,
            (Some(hv), Some(_)) if Some(hv) == t => Act::Keep, // staged deletion kept
            (Some(_), Some(_)) => Act::Conflict,
            (None, Some(_)) => Act::Update,
        },
    }
}

/// `--merge` / `--keep`: git's two-tree merge (`unpack-trees.c` `oneway_merge` /
/// `twoway_merge`). Updates the index and worktree toward `target_tree` while
/// preserving local changes to files the reset does not touch, and aborts —
/// writing nothing and leaving HEAD in place — if a file that must change has
/// un-committed local modifications.
///
/// The result index comes back unwritten, `None` when the merge refused: `--keep` runs a
/// second `reset_index()` over the same in-memory index before it is written.
fn reset_two_tree(
    repo: &gix::Repository,
    old: &gix::index::File,
    head_tree: ObjectId,
    target_tree: ObjectId,
    keep: bool,
    recurse_submodules: bool,
    should_interrupt: &AtomicBool,
) -> Result<Option<gix::index::File>> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| {
            anyhow!(
                "{} reset not allowed in a bare repository",
                if keep { "keep" } else { "merge" }
            )
        })?
        .to_owned();

    // Read before anything is written, for the same reason as in
    // [`reset_worktree_hard`]: `.gitmodules` may itself be on the way out.
    let mut subs = super::submodule_move::Recursion::new(repo, recurse_submodules, None)?;
    // `oneway_merge()` (`--merge`) gives a kept gitlink `CE_UPDATE` once `verify_uptodate()`
    // passes it (unpack-trees.c:3045-3047).
    let mut kept_gitlinks: Vec<BString> = Vec::new();

    let target = tree_map(repo, target_tree)?;
    let head = if keep {
        tree_map(repo, head_tree)?
    } else {
        HashMap::new()
    };
    // `repo_read_index_unmerged()`, which `reset_index()` runs before
    // `unpack_trees()`: every unmerged path collapses to a single stage-0 entry
    // carrying a null object id and the `CE_CONFLICTED` flag. The null id is
    // what makes it compare unequal to the target, and the flag is what makes
    // `merged_entry()`/`deleted_entry()` skip `verify_uptodate()` for it — which
    // is why `git reset --merge` succeeds over a conflicted index while the same
    // worktree state would abort a clean one.
    // `setup_standard_excludes()` on `o->internal.dir`, consulted by `verify_absent()`.
    let mut excludes = repo
        .excludes(old, None, gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped)
        .ok();
    let mut index = index_entry_map(old);
    let unmerged = unmerged_paths(old);
    for (path, mode) in &unmerged {
        index.insert(path.clone(), (*mode, ObjectId::null(repo.object_hash())));
    }

    let mut all: BTreeSet<BString> = BTreeSet::new();
    all.extend(index.keys().cloned());
    all.extend(target.keys().cloned());
    all.extend(head.keys().cloned());

    let sparse = crate::merge_guard::sparse_patterns(repo).is_some();
    // `populate_from_existing_patterns()` runs before `traverse_trees()` (unpack-trees.c:1931-1936),
    // so its warnings come ahead of any refusal the merge functions report. `reset_index()`
    // installs no porcelain messages (builtin/reset.c:62-125).
    let sparse_unpack = crate::unpack_sparse::SparseCheckout::begin(repo, true, Default::default());
    let mut updates: Vec<(BString, Mode, ObjectId)> = Vec::new();
    // Paths to remove, with the index mode `remove_or_warn()` (entry.c:200-203) picks
    // the removal syscall from: `S_ISGITLINK(mode) ? rmdir_or_warn() : unlink_or_warn()`.
    let mut deletes: Vec<(BString, Option<Mode>)> = Vec::new();
    // Each conflict carries git's per-entry reason; see [`Refusal`].
    let mut conflicts: BTreeSet<(BString, Refusal)> = BTreeSet::new();

    for path in &all {
        let i = index.get(path);
        let t = target.get(path);
        let act = if keep {
            classify_keep(head.get(path), t, i)
        } else {
            classify_merge(t, i)
        };
        // Under `--recurse-submodules` a gitlink naming a submodule is checked by
        // dry-running its move, not by its stat data. The traversal stops at the first
        // refusal, so no later submodule is asked once one path was refused.
        if let Some(subs) = subs.as_ref().filter(|_| conflicts.is_empty()) {
            let p = BStr::new(path);
            let is_sub = |entry: Option<&(Mode, ObjectId)>| {
                entry.is_some_and(|(mode, _)| *mode == Mode::COMMIT) && subs.is_submodule(p)
            };
            let present = repo.workdir_path(p).is_some_and(|f| f.symlink_metadata().is_ok());
            let hex = |entry: Option<&(Mode, ObjectId)>| entry.map(|(_, id)| id.to_string());
            // `verify_uptodate(old)`'s submodule arm, with the index entry.
            let uptodate_refused = || -> Result<bool> {
                if !is_sub(i) || !present || unmerged.contains_key(path) {
                    return Ok(false);
                }
                subs.check_move_head(p, Some("HEAD"), hex(i).as_deref(), false)
            };
            let refusal = match act {
                // `oneway_merge()`'s `same(old, a)` arm: a refusal is reported but fails
                // nothing, and only a gitlink that passes is written.
                Act::Keep if !keep && i.is_some_and(|(mode, _)| *mode == Mode::COMMIT) => {
                    if uptodate_refused()? {
                        eprintln!("error: {}", Refusal::SubmoduleNotUptodate.message(p));
                    } else {
                        kept_gitlinks.push(path.clone());
                    }
                    None
                }
                Act::Keep | Act::Conflict | Act::VerifyAbsent => None,
                // `deleted_entry()`: `verify_absent_if_directory(ce)`, then `verify_uptodate(old)`.
                Act::Delete => {
                    let ce = if keep { head.get(path) } else { i };
                    if is_sub(ce) && present && subs.check_move_head(p, hex(ce).as_deref(), None, false)? {
                        Some(Refusal::LostSubmodule)
                    } else if uptodate_refused()? {
                        Some(Refusal::SubmoduleNotUptodate)
                    } else {
                        None
                    }
                }
                // `merged_entry()`: `verify_uptodate(old)` or `verify_absent(merge)`, then
                // its own check of the move from the entry it replaces.
                Act::Update => {
                    if i.is_some() && uptodate_refused()? {
                        Some(Refusal::SubmoduleNotUptodate)
                    } else if i.is_none() && is_sub(t) && present && subs.check_move_head(p, hex(t).as_deref(), None, false)? {
                        Some(Refusal::LostSubmodule)
                    } else if is_sub(t) && subs.exists(p) && subs.check_move_head(p, hex(i).as_deref(), hex(t).as_deref(), false)? {
                        Some(Refusal::LostSubmodule)
                    } else {
                        None
                    }
                }
            };
            if let Some(refusal) = refusal {
                conflicts.insert((path.clone(), refusal));
                continue;
            }
        }
        // The `CE_CONFLICTED` marker `read_index_unmerged()` left behind: git
        // skips the uptodate check for it outright, so the half-merged worktree
        // file is overwritten rather than protected.
        let conflicted = unmerged.contains_key(path);
        match act {
            Act::Keep => {}
            Act::Delete => {
                if conflicted || worktree_uptodate(repo, old, BStr::new(path), i.map(|(m, _)| *m), i.map(|(_, o)| *o)) {
                    deletes.push((path.clone(), i.map(|(m, _)| *m)));
                } else {
                    conflicts.insert((path.clone(), Refusal::NotUptodate));
                }
            }
            Act::Update => {
                let (tm, to) = *t.expect("update implies a target entry");
                // `merged_entry()` forks on whether the index already had the
                // path: with an `old` entry it is `verify_uptodate()`
                // (`ERROR_NOT_UPTODATE_FILE`, unpack-trees.c:2570); without one it
                // is `verify_absent(merge, ERROR_WOULD_LOSE_UNTRACKED_OVERWRITTEN, o)`
                // (unpack-trees.c:2538-2540), because a work-tree file on a path
                // the index does not track is untracked by definition. Reporting
                // both as "not uptodate" made `git reset --keep ff-squat` over an
                // untracked `squat.txt` say `Entry 'squat.txt' not uptodate.
                // Cannot merge.` where stock says `Untracked working tree file
                // 'squat.txt' would be overwritten by merge.`
                let (clean, refusal) = match i {
                    Some((_, io)) => (
                        worktree_uptodate(repo, old, BStr::new(path), i.map(|(m, _)| *m), Some(*io)),
                        Refusal::NotUptodate,
                    ),
                    // In a sparse checkout `merged_entry()` has already set
                    // `CE_NEW_SKIP_WORKTREE` on the entry, and `verify_absent()` returns at
                    // once (unpack-trees.c:2540-2541, :2583): the sparse loops check it later.
                    None if sparse => (true, Refusal::WouldLoseUntracked),
                    None => (
                        worktree_absent_or_ignored(repo, old, &mut excludes, BStr::new(path)),
                        Refusal::WouldLoseUntracked,
                    ),
                };
                if conflicted || clean {
                    updates.push((path.clone(), tm, to));
                } else {
                    conflicts.insert((path.clone(), refusal));
                }
            }
            Act::Conflict => {
                conflicts.insert((path.clone(), Refusal::WouldOverwrite));
            }
            Act::VerifyAbsent => {
                if !conflicted && !worktree_absent_or_ignored(repo, old, &mut excludes, BStr::new(path)) {
                    conflicts.insert((path.clone(), Refusal::WouldLoseUntrackedRemoved));
                }
            }
        }
    }

    // `reset_index()` sets no `show_all_errors`, so `add_rejected_path()` reports the
    // first refused entry with `error()` and the traversal stops there
    // (unpack-trees.c:249-251); the caller (`reset_index`) prints the `fatal:` line and
    // exits 128. Nothing is written and HEAD is not moved.
    //
    // "First" is in `unpack_trees()`'s visiting order, not path order: `unpack_callback()`
    // takes an index entry through `find_cache_entry()` only when the tree walk reaches its
    // name, so a path none of the walked trees has is left over and handled by the
    // "Any left-over entries in the index?" loop after the walk (unpack-trees.c:2000-2012).
    // A stale `.gitmodules` the target drops is therefore named after a stale `a` it keeps.
    let walked = |path: &BString| target.contains_key(path) || head.contains_key(path);
    if let Some((path, refusal)) = conflicts.iter().min_by_key(|(path, _)| (!walked(path), path.clone())) {
        eprintln!("error: {}", refusal.message(BStr::new(path)));
        return Ok(None);
    }

    // No conflicts: apply. Start from the old index so kept paths retain their
    // existing entry (and thus any staged content), then apply updates/deletes.
    let mut new_index = old.clone();
    let changed: HashSet<BString> = updates
        .iter()
        .map(|(p, _, _)| p.clone())
        .chain(deletes.iter().map(|(p, _)| p.clone()))
        .collect();
    // Stage 1/2/3 entries never survive: `read_index_unmerged()` already
    // replaced them with the marker that has just been resolved one way or the
    // other, so the result is a stage-0-only index either way.
    new_index.remove_entries(|_, path, entry| {
        changed.contains(path) || entry.stage_raw() != 0
    });
    for (p, mode, oid) in &updates {
        new_index.dangerously_push_entry(Stat::default(), *oid, Flags::empty(), *mode, BStr::new(p));
    }
    new_index.sort_entries();
    // `merged_entry()`'s fresh entries carry no `ce->index` (unpack-trees.c:2567).
    new_index.unshare_entries_built_from_trees(old);
    // The entries just pushed lost whatever the old index said about them; a path the
    // sparse checkout had left out of the work tree has to keep saying so. The
    // `checkout_subset` below then skips it, as `unpack_trees()` does.
    carry_skip_worktree(old, &mut new_index);

    // `--merge` and `--keep` are both `unpack_trees()` in git, and it opens with
    // `resolve_undo_clear_index()` (unpack-trees.c) — a two-tree reset discards
    // the resolve-undo record rather than adding to it.
    //
    // This port reaches the same result by *mutating* the old index, and the
    // mutation runs through `remove_entries()`, which is exactly where git
    // *records* resolve-undo from (`remove_index_entry_at()`,
    // read-cache.c:1370-1371). So the shapes collide: at index level a
    // conflict-resolving `add` and a two-tree reset do the same thing, and only
    // the caller knows which one it is. Clearing here is that knowledge — without
    // it `git reset --merge` after a resolved conflict writes a REUC stock git
    // does not have (measured: stock 0 records, this port 3).
    new_index.remove_resolve_undo();

    // In a sparse checkout the sparse loops settle the result before `check_updates()`
    // (unpack-trees.c:2035-2075): `CE_UPDATE` on the updated entries, `CE_WT_REMOVE` on the
    // deleted ones, and `reset_index()` installs no porcelain messages (builtin/reset.c:62-125).
    let mut upd: HashSet<BString> = updates.iter().map(|(p, _, _)| p.clone()).collect();
    let mut deletes = deletes;
    if let Some(sparse) = &sparse_unpack {
        let mut update: BTreeSet<BString> = upd.iter().cloned().collect();
        let mut remove: BTreeSet<BString> = deletes.iter().map(|(p, _)| p.clone()).collect();
        sparse.apply(repo, old, &mut new_index, &mut update, &mut remove)?;
        upd = update.into_iter().collect();
        deletes = remove
            .into_iter()
            .map(|p| {
                let mode = old.entry_by_path(p.as_ref()).map(|e| e.mode);
                (p, mode)
            })
            .collect();
    }

    // `checkout_entry()` moves each gitlink written, from what stood at it before
    // anything was removed (entry.c:517-535).
    let gitlinks = match &subs {
        Some(subs) => subs.gitlinks(
            &new_index,
            upd.iter().chain(kept_gitlinks.iter()).map(|p| BStr::new(p)),
        ),
        None => Vec::new(),
    };
    if subs.is_some() {
        upd.retain(|p| !gitlinks.iter().any(|g| &g.path == p));
    }

    // `check_updates()` unlinks every `CE_WT_REMOVE` entry before it checks out a
    // single `CE_UPDATE` one (unpack-trees.c:455-469).
    for (p, mode) in &deletes {
        unlink_entry(
            repo,
            BStr::new(p),
            *mode,
            subs.as_ref(),
        )?;
    }

    // Write the changed files to the worktree by checking out a filtered copy that
    // holds only the updated entries — kept files (with their local changes) are
    // never touched.
    if !upd.is_empty() {
        let mut wt = new_index.clone();
        wt.remove_entries(|_, path, _| !upd.contains(path));
        // Outside a sparse checkout no `apply_sparse_checkout()` clears the `CE_UPDATE` of an
        // entry whose migrated `CE_SKIP_WORKTREE` stays (unpack-trees.c:1931-1932, :2616-2617),
        // so `check_updates()` writes it like any other (:483-498).
        if crate::merge_guard::sparse_patterns(repo).is_none() {
            for e in wt.entries_mut() {
                e.flags.remove(Flags::SKIP_WORKTREE);
            }
        }
        let mut opts =
            repo.checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)?;
        opts.destination_is_initially_empty = false;
        opts.overwrite_existing = true;
        let odb = repo.objects.clone().into_arc()?;
        let discard_files = gix::progress::Discard;
        let discard_bytes = gix::progress::Discard;
        crate::worktree::checkout_subset(
            &mut wt,
            workdir.as_path(),
            odb,
            &discard_files,
            &discard_bytes,
            should_interrupt,
            opts,
        )?;
        // Copy the fresh stats back onto the persisted index so the just-written
        // files are not reported modified before the next refresh.
        crate::worktree::carry_written_stat(&wt, &mut new_index);
    }
    if let Some(subs) = subs.as_mut() {
        subs.checkout_gitlinks(&gitlinks, upd.contains(&BString::from(".gitmodules")))?;
    }

    // `unpack_trees()` ends with `cache_tree_update(..., WRITE_TREE_SILENT | WRITE_TREE_REPAIR)`

    // (unpack-trees.c:2088-2092), so the index git leaves here carries a cache-tree.

    super::write_tree::carry_untracked_cache(old, &mut new_index);
    super::write_tree::rebuild_cache_tree(repo, &mut new_index);
    Ok(Some(new_index))
}

/// A tree flattened to `path -> (mode, oid)`, via a throwaway index built from it.
fn tree_map(repo: &gix::Repository, tree: ObjectId) -> Result<HashMap<BString, (Mode, ObjectId)>> {
    let index = repo.index_from_tree(&tree)?;
    let backing = index.path_backing();
    Ok(index
        .entries()
        .iter()
        .map(|e| (e.path_in(backing).to_owned(), (e.mode, e.id)))
        .collect())
}

/// The stage-0 entries of `index` as `path -> (mode, oid)`.
/// The paths `repo_read_index_unmerged()` collapses, with the mode it keeps for
/// each — git copies `ce_mode` from the last stage it walks, so the highest
/// stage present wins.
fn unmerged_paths(index: &gix::index::File) -> HashMap<BString, Mode> {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .filter(|e| e.stage_raw() != 0)
        .map(|e| (e.path_in(backing).to_owned(), e.mode))
        .collect()
}

fn index_entry_map(index: &gix::index::File) -> HashMap<BString, (Mode, ObjectId)> {
    let backing = index.path_backing();
    index
        .entries()
        .iter()
        .filter(|e| e.stage() == gix::index::entry::Stage::Unconflicted)
        .map(|e| (e.path_in(backing).to_owned(), (e.mode, e.id)))
        .collect()
}

/// Whether the worktree file at `path` still matches the index (`index_oid`), so
/// overwriting or removing it loses nothing. A missing file is up to date (git's
/// `verify_uptodate` returns 0 on `ENOENT`); an unreadable one is treated as
/// changed, so the reset errs on the side of aborting.
///
/// `mode` decides which comparison `ie_match_stat()` reaches. A gitlink is never
/// hashed as a blob — `ce_modified()` sends it to `ce_compare_gitlink()`
/// (read-cache.c:270-281):
///
/// ```c
/// static int ce_compare_gitlink(const struct cache_entry *ce)
/// {
///         struct object_id oid;
///         /*
///          * We don't actually require that the .git directory
///          * under GITLINK directory be a valid git directory. It
///          * might even be missing (in which case we return 0 or
///          * 1 based on whether the ce->oid is null).
///          */
///         if (repo_resolve_gitlink_ref(the_repository, ce->name, "HEAD", &oid) < 0)
///                 return 0;
///         return !oideq(&oid, &ce->oid);
/// }
/// ```
///
/// so a submodule sitting at the commit the index records is up to date and one
/// whose git directory cannot be read at all is up to date too. Hashing the
/// submodule *directory* as a blob instead — which always fails — made
/// `git reset --keep HEAD~1` across a submodule-adding commit answer
/// `error: Entry 'sub' not uptodate. Cannot merge.` where stock removes the
/// gitlink and merely warns `unable to rmdir 'sub': Directory not empty`.
fn worktree_uptodate(
    repo: &gix::Repository,
    old: &gix::index::File,
    path: &BStr,
    mode: Option<Mode>,
    index_oid: Option<ObjectId>,
) -> bool {
    let Some(full) = repo.workdir_path(path) else {
        return true;
    };
    let meta = match std::fs::symlink_metadata(&full) {
        Ok(m) => m,
        Err(_) => return true,
    };
    let Some(oid) = index_oid else {
        return true;
    };
    if mode == Some(Mode::COMMIT) {
        let Some(workdir) = repo.workdir() else {
            return true;
        };
        return match super::worktree_filespec::gitlink_head(workdir, path) {
            Some(head) => head == oid,
            None => true,
        };
    }
    // `ie_match_stat(o->src_index, ce, &st, CE_MATCH_IGNORE_VALID|CE_MATCH_IGNORE_SKIP_WORKTREE)`
    // (unpack-trees.c:2243-2256): nothing refreshed the index `repo_read_index_unmerged()`
    // read, so a file whose stat data moved is "not uptodate" even when its bytes are still
    // the entry's, and only a racily clean one is hashed. The two flags send an
    // assume-unchanged or skip-worktree entry through the same stat comparison, which
    // `probe()` does not short-circuit.
    let backing = old.path_backing();
    let Some(entry) = old.entries().iter().find(|e| e.stage_raw() == 0 && e.path_in(backing) == path) else {
        return blob_oid(repo, &full, &meta) == Some(oid);
    };
    // A racily clean entry is hashed, its attributes, and with them the sparse patterns,
    // read from `o->src_index` (attr.c:821, dir.c:1557-1574).
    if !entry.flags.contains(Flags::UPTODATE) && crate::index_racy::ie_match_stat_compares_data(repo, old, entry, &full) {
        crate::unpack_sparse::convert_attrs(
            repo,
            path,
            crate::unpack_sparse::Istate::Source,
            crate::unpack_sparse::Direction::Checkin,
        );
    }
    match super::read_tree::StatCtx::new(repo, old) {
        Ok(stat) => !matches!(stat.probe(repo, entry, path), super::read_tree::Probe::Changed),
        Err(_) => blob_oid(repo, &full, &meta) == Some(oid),
    }
}

/// `verify_absent()` for a path the index does not track: whether it is safe to
/// create `path` from the target. `check_ok_to_remove()` (unpack-trees.c) never
/// looks at the content of the file in the way — an untracked file is refused even
/// when it already holds the target blob — and lets it through only when no file
/// is there or when the standard excludes match it (`reset_index()` runs with
/// `preserve_ignored = 0`, so ignored files are expendable).
fn worktree_absent_or_ignored(
    repo: &gix::Repository,
    old: &gix::index::File,
    excludes: &mut Option<gix::AttributeStack<'_>>,
    path: &BStr,
) -> bool {
    let Some(full) = repo.workdir_path(path) else {
        return true;
    };
    let meta = match std::fs::symlink_metadata(&full) {
        Ok(m) => m,
        Err(_) => return true,
    };
    // `check_ok_to_remove()`'s first arm:
    //     if (ignore_case && icase_exists(o, name, len, st))
    //             return 0;
    // On a case-insensitive file system the file in the way may be a tracked
    // entry spelled in another case (`git mv a A`, then a reset bringing `a` back).
    if repo.config_snapshot().boolean("core.ignorecase").unwrap_or(false)
        && icase_exists(repo, old, path, &full, &meta)
    {
        return true;
    }
    if meta.is_dir() {
        return false;
    }
    excludes.as_mut().is_some_and(|stack| {
        stack
            .at_entry(path, Some(Mode::FILE))
            .map(|p| p.is_excluded())
            .unwrap_or(false)
    })
}

/// `icase_exists()` (unpack-trees.c): the source index holds `path` under another
/// case, and that entry still describes the file found there —
/// `!ie_match_stat(o->src_index, src, st, CE_MATCH_IGNORE_VALID | CE_MATCH_IGNORE_SKIP_WORKTREE)`.
/// `ie_match_stat()` is `ce_match_stat_basic()`'s type and stat comparison and, for
/// a racily clean entry (`is_racy_timestamp()`, whole seconds), the content check
/// `ce_modified_check_fs()`.
pub(crate) fn icase_exists(
    repo: &gix::Repository,
    old: &gix::index::File,
    path: &BStr,
    full: &std::path::Path,
    meta: &std::fs::Metadata,
) -> bool {
    let backing = old.path_backing();
    let Some(entry) = old.entries().iter().find(|e| {
        e.stage() == gix::index::entry::Stage::Unconflicted
            && e.path_in(backing).eq_ignore_ascii_case(path)
    }) else {
        return false;
    };
    let type_matches = match entry.mode {
        Mode::SYMLINK => meta.file_type().is_symlink(),
        Mode::FILE | Mode::FILE_EXECUTABLE => meta.is_file(),
        _ => false,
    };
    if !type_matches {
        return false;
    }
    let Ok(fs_meta) = gix::index::fs::Metadata::from_path_no_follow(full) else {
        return false;
    };
    let Ok(current) = gix::index::entry::Stat::from_fs(&fs_meta) else {
        return false;
    };
    if !entry.stat.matches(&current, repo.stat_options().unwrap_or_default()) {
        return false;
    }
    let racy = old.timestamp().unix_seconds() as u32 <= entry.stat.mtime.secs;
    !racy || !crate::index_racy::modified_check_fs(repo.object_hash(), full, meta, &entry.id)
}

/// The blob object id a worktree file would hash to (the link target for a
/// symlink), without writing it, for the up-to-date comparison.
fn blob_oid(
    repo: &gix::Repository,
    full: &std::path::Path,
    meta: &std::fs::Metadata,
) -> Option<ObjectId> {
    let data = if meta.file_type().is_symlink() {
        std::fs::read_link(full)
            .ok()?
            .into_os_string()
            .into_string()
            .ok()?
            .into_bytes()
    } else {
        std::fs::read(full).ok()?
    };
    gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, &data).ok()
}

/// `git reset [<commit>] [--] <paths>` — build the index with the named entries (all
/// stages) reset to the target tree's version, or dropped if absent from the tree.
/// The worktree is untouched. A pathspec that matches nothing is not an error: git
/// only validates the *leading* positional, and that happens during setup.
///
/// With `intent_to_add`, a matched path that the reset would drop (present in the old
/// index but absent from the target tree) becomes an intent-to-add stub instead of
/// vanishing, matching `update_index_from_diff()`'s `!is_in_reset_tree` branch.
fn pathspec_index(
    repo: &gix::Repository,
    old: &gix::index::File,
    tree: ObjectId,
    paths: &[String],
    intent_to_add: bool,
) -> Result<gix::index::File> {
    // Desired versions for every path in the target tree.
    let target = repo.index_from_tree(&tree)?;
    let mut target_map: HashMap<BString, (Stat, ObjectId, Flags, Mode)> =
        HashMap::with_capacity(target.entries().len());
    {
        let backing = target.path_backing();
        for e in target.entries() {
            target_map.insert(e.path_in(backing).to_owned(), (e.stat, e.id, e.flags, e.mode));
        }
    }

    let mut index = old.clone();

    // Candidate paths = union of currently-tracked and target-tree paths.
    let mut candidates: BTreeSet<BString> = BTreeSet::new();
    {
        let backing = index.path_backing();
        for e in index.entries() {
            candidates.insert(e.path_in(backing).to_owned());
        }
    }
    for p in target_map.keys() {
        candidates.insert(p.clone());
    }

    // `parse_pathspec()` + `ce_path_match()`: the real matcher, magic and all. A prefix test was
    // enough for the plain `dir/file` shapes and silently ignored every other one — `:!nested/`
    // and `:(exclude)…` matched nothing (so `reset` reset nothing), `:(glob)a/**/*.txt` matched
    // only a literal path of that name, and `:(icase)` was case-sensitive. The pathspecs are also
    // taken relative to the current directory, which the engine handles through the repository's
    // own prefix.
    let mut search = repo.pathspec(
        true,
        paths.iter().map(String::as_bytes),
        false,
        old,
        gix::worktree::stack::state::attributes::Source::IdMapping,
    )?;
    let mut ops: HashSet<BString> = HashSet::new();
    for cand in &candidates {
        let matched = search
            .pattern_matching_relative_path(BStr::new(cand), Some(false))
            .is_some_and(|m| !m.is_excluded());
        if matched {
            ops.insert(cand.clone());
        }
    }

    // `read_from_tree()` walks `do_diff_cache()`, so `update_index_from_diff()` only
    // ever sees the paths where the index and the tree differ. A path that already
    // holds the tree's blob and mode at stage 0 alone is never touched: it keeps its
    // stat data, its assume-unchanged / skip-worktree bits and its cache-tree node.
    // Rebuilding it from the tree zeroed the stat, so the next status had to re-hash it.
    {
        let backing = index.path_backing();
        let mut stages: HashMap<&BStr, (usize, Option<(ObjectId, Mode)>)> = HashMap::new();
        for e in index.entries() {
            let path = e.path_in(backing);
            if !ops.contains(&path.to_owned()) {
                continue;
            }
            let slot = stages.entry(path).or_insert((0, None));
            slot.0 += 1;
            let plain = e.stage_raw() == 0 && !e.flags.contains(Flags::INTENT_TO_ADD);
            slot.1 = plain.then_some((e.id, e.mode));
        }
        for (path, (count, entry)) in stages {
            let unchanged = count == 1
                && entry.is_some_and(|(id, mode)| {
                    target_map.get(path).is_some_and(|(_, tid, _, tmode)| *tid == id && *tmode == mode)
                });
            if unchanged {
                ops.remove(&path.to_owned());
            }
        }
    }

    if ops.is_empty() {
        return Ok(index);
    }

    // Drop every stage of each selected path, then re-add the tree version if any;
    // a `-N` path missing from the tree comes back as an intent-to-add stub instead.
    index.remove_entries(|_, path, _| ops.contains(&path.to_owned()));
    let mut ita: Option<ObjectId> = None;
    for path in &ops {
        let skip = if reset_entry_skips_worktree(repo, old, BStr::new(path)) {
            Flags::SKIP_WORKTREE | Flags::EXTENDED
        } else {
            Flags::empty()
        };
        if let Some((stat, id, flags, mode)) = target_map.get(path) {
            index.dangerously_push_entry(*stat, *id, *flags | skip, *mode, BStr::new(path));
        } else if intent_to_add {
            let id = match ita {
                Some(id) => id,
                None => *ita.insert(empty_blob_for_intent_to_add(repo)?),
            };
            // EXTENDED must accompany INTENT_TO_ADD so the writer keeps the bit (V3).
            index.dangerously_push_entry(
                Stat::default(),
                id,
                Flags::INTENT_TO_ADD | Flags::EXTENDED | skip,
                Mode::FILE,
                BStr::new(path),
            );
        }
    }
    index.sort_entries();

    Ok(index)
}

/// What `read_from_tree()` does to the sparsity of the index it stages into
/// (builtin/reset.c:150-200).
///
/// `update_index_from_diff()` takes the changed paths in diff order and looks each one up with
/// `index_name_pos()` — through `remove_file_from_index()` for a path the tree drops, directly
/// for one it stages — and the first of them that lies inside a sparse directory expands the
/// whole index (read-cache.c:543-560), whose cache-tree is recomputed over the index as it
/// stands at that moment: the paths before it already staged, the rest not yet. The reset
/// index is then full, and its write collapses it again from scratch. When no changed path
/// reaches into a sparse directory the index stays collapsed, and `new` takes over the
/// directories `old` was read with so its write puts them back.
///
/// `expand_first` is `pathspec_needs_expanded_index()`'s verdict, which expands the index
/// before the diff stages anything (builtin/reset.c:214-215).
fn settle_sparsity_like_read_from_tree(
    repo: &gix::Repository,
    old: &gix::index::File,
    new: &mut gix::index::File,
    expand_first: bool,
) {
    use super::write_tree::{changed_paths, entry_states};
    if expand_first {
        let mut mid = old.clone();
        crate::sparse_index::ensure_full_index(repo, &mut mid);
        new.forget_virtual_sparse_dirs();
        return;
    }
    let (before, after) = (entry_states(old), entry_states(new));
    let mut changed: Vec<&BString> = changed_paths(&before, &after);
    changed.sort();
    changed.dedup();
    let Some(first) = changed
        .iter()
        .position(|p| old.virtual_sparse_dir_containing(p.as_ref()).is_some())
    else {
        new.inherit_sparse_index(old);
        return;
    };

    // The index git expands: `old` with the changes before `first` already staged.
    let staged: HashSet<&BString> = changed[..first].iter().copied().collect();
    let mut mid = old.clone();
    mid.remove_entries(|_, path, _| staged.contains(&path.to_owned()));
    {
        let backing = new.path_backing();
        for e in new.entries() {
            let path = e.path_in(backing);
            if staged.contains(&path.to_owned()) {
                mid.dangerously_push_entry(e.stat, e.id, e.flags, e.mode, path);
            }
        }
    }
    mid.sort_entries();
    crate::sparse_index::expand_on_lookup(repo, &mut mid, changed[first].as_ref());
    new.forget_virtual_sparse_dirs();
}

/// `update_index_from_diff()`'s skip-worktree rule for an entry it makes (builtin/reset.c:170-181):
///
/// ```c
/// pos = index_name_pos(the_repository->index, one->path, strlen(one->path));
/// if ((pos >= 0 && ce_skip_worktree(the_repository->index->cache[pos])) ||
///     (pos < 0 && !path_in_sparse_checkout(one->path, the_repository->index)))
///         ce->ce_flags |= CE_SKIP_WORKTREE;
/// ```
///
/// `old` is the index the entry replaces an entry of; only its stage-0 entry is found.
fn reset_entry_skips_worktree(repo: &gix::Repository, old: &gix::index::File, path: &BStr) -> bool {
    match old.entry_by_path_and_stage(path, gix::index::entry::Stage::Unconflicted) {
        Some(e) => e.flags.contains(Flags::SKIP_WORKTREE),
        None => !crate::sparse_index::path_in_sparse_checkout(repo, path),
    }
}

/// [`reset_entry_skips_worktree`] for every entry of a whole-tree `--mixed` reset that `old`
/// did not hold at stage 0; the ones it did hold carry their own bit across
/// ([`carry_skip_worktree`]).
fn mark_new_entries_outside_the_cone(repo: &gix::Repository, old: &gix::index::File, new: &mut gix::index::File) {
    if !repo.config_snapshot().boolean("core.sparseCheckout").unwrap_or(false) {
        return;
    }
    let mark: Vec<usize> = {
        let backing = new.path_backing();
        new.entries()
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                let path = e.path_in(backing);
                old.entry_by_path_and_stage(path, gix::index::entry::Stage::Unconflicted).is_none()
                    && reset_entry_skips_worktree(repo, old, path)
            })
            .map(|(i, _)| i)
            .collect()
    };
    for i in mark {
        new.entries_mut()[i].flags |= Flags::SKIP_WORKTREE | Flags::EXTENDED;
    }
}
