//! `git replay` — replay a range of commits onto a new base, touching neither
//! the index nor the working tree.
//!
//! This is a port of git's libified `replay_revisions()` (`replay.c`) plus the
//! `cmd_replay()` driver (`builtin/replay.c`). The structure below follows the C
//! function-for-function: option parsing, `get_ref_information`,
//! `set_up_replay_mode`, the topological walk, `pick_regular_commit` and the
//! final reference transaction.
//!
//! ## Covered
//!
//! * `--onto=<newbase>`, including multi-branch replay: every `refs/heads/*`
//!   that decorates a replayed commit and was named as a positive revision is
//!   updated, in git's decoration order (reverse ref-name order, `HEAD` first).
//! * `--contained` — drop the "was named on the command line" filter.
//! * `--advance=<branch>` and `--revert=<branch>`, including git's revert
//!   message conventions (`Revert "<subject>"` / `Reapply "<subject>"` plus the
//!   `This reverts commit <hash>.` line) and its use of the *current* user as
//!   the author of revert commits.
//! * `--ref=<ref>` with its `refs/`-prefix and refname-format validation.
//! * `--linearize` (2.56): every non-merge commit stacks on the previous
//!   result, a merge in the range is dropped and the refs on it move to the
//!   commit replayed last; refused with `--contained` or with more than one
//!   branch to update.
//! * `--ref-action=update|print` and the `replay.refAction` configuration
//!   variable. `print` emits `update <ref> <new> <old>` lines; `update` runs one
//!   atomic reference transaction and prints nothing.
//! * Revision ranges in the forms `<rev>`, `^<rev>`, `<a>..<b>` and `<a>...<b>`
//!   (the symmetric difference's merge bases go in as the excluded side, ahead of
//!   both endpoints, exactly as `handle_dotdot_1()` queues them), the parent
//!   marks `<rev>^@`, `<rev>^!` and `<rev>^-<n>` (`handle_revision_arg_1()`'s
//!   `add_parents_only()` block, with the operand still recorded under its
//!   untrimmed name so `get_ref_information()` cannot dwim it to a reference),
//!   plus the ref-set
//!   pseudo-options `--all`, `--branches`/`--heads`, `--tags` and `--remotes` and
//!   the `--not` toggle, walked
//!   `--topo-order` (reversed for pick mode, newest-first for revert mode) via
//!   `gix_traverse::commit::topo`, which is a port of git's
//!   `sort_in_topological_order`.
//! * Commits that become empty are dropped, matching the CLI-reachable default
//!   (`REPLAY_EMPTY_COMMIT_DROP`; git exposes no flag to change it).
//! * Exit codes: 0 clean, 1 conflicted (with no output and no ref updates, as
//!   git documents), 128 for `die`/`error` paths, 129 for the usage error.
//! * `pick_regular_commit` is `pub(super)` because `git history` replays its
//!   descendants through the same libified function git does.
//!
//! ## Not covered
//!
//! * `--` pathspec limiting, the `=<pattern>` spellings of the ref-set
//!   pseudo-options, and the rev-list commit-limiting options other than `--max-count`/`-n`
//!   and `--skip` (`--grep`,
//!   `--since`, `--merges`, …). git passes those through `setup_revisions`; here
//!   they are refused rather than silently ignored, because ignoring them would
//!   change which commits get replayed.
//! * Replaying merge commits without `--linearize` — git refuses these too.
//!
//! ## Known divergences
//!
//! * The author/committer headers are re-serialized from gitoxide's parsed
//!   signature rather than copied verbatim, so a commit carrying a signature
//!   git itself would not round-trip identically produces a different object id.
//! * `i18n.commitEncoding` is not consulted; new commits never carry an
//!   `encoding` header. Extra headers are otherwise preserved verbatim, minus
//!   `gpgsig`/`gpgsig-sha256`, exactly as git's `read_commit_extra_headers` does.
//! * Unresolvable revision arguments report through this port's error channel
//!   instead of git's `ambiguous argument` wording.

use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::io::Write;
use std::process::ExitCode;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::hash::ObjectId;
use gix::merge::blob::builtin_driver::text::Labels;
use gix::merge::tree::TreatAsUnresolved;
use gix::prelude::ObjectIdExt;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};

/// Verbatim `git replay` usage text, printed to stderr when no mode is given.
const USAGE: &str = "\
usage: (EXPERIMENTAL!) git replay ([--contained] --onto=<newbase> | --advance=<branch> | --revert=<branch>)
       [--ref=<ref>] [--ref-action=<mode>] [--linearize] <revision-range>

    --[no-]contained      update all branches that point at commits in <revision-range>
    --onto <revision>     replay onto given commit
    --advance <branch>    make replay advance given branch
    --revert <branch>     revert commits onto given branch
    --ref <branch>        reference to update with result
    --ref-action <mode>   control ref update behavior (update|print)
    --[no-]linearize      drop merge commits, replaying only non-merge commits

";

/// git's `ref_rev_parse_rules`, used by `repo_dwim_ref` to decide whether a
/// revision expression names exactly one reference.
const REV_PARSE_RULES: [&str; 6] = [
    "{}",
    "refs/{}",
    "refs/tags/{}",
    "refs/heads/{}",
    "refs/remotes/{}",
    "refs/remotes/{}/HEAD",
];

/// `enum replay_mode`.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Pick,
    Revert,
}

/// `enum replay_empty_commit_action` (replay.h).
#[derive(Clone, Copy, PartialEq)]
pub(super) enum EmptyAction {
    Drop,
    Keep,
    Abort,
}

/// What [`pick_regular_commit`] produced for one commit.
pub(super) enum Picked {
    /// The replayed commit — or, when an empty commit was dropped, the base it
    /// was replayed onto, which is what git returns in that case.
    Commit(ObjectId),
    /// The three-way merge left unresolved conflicts (`!result->clean`).
    Conflict,
    /// `--empty=abort` and the commit became empty; git sets
    /// `result->clean = error("commit %s became empty after replay")`, which the
    /// caller turns into a -1 return.
    BecameEmpty(ObjectId),
}

/// git's `get_mapped_commit` (replay.c): the replayed version of `commit`, or
/// `fallback` when `commit` is absent (a root's missing parent) or was never
/// replayed.
pub(super) fn get_mapped_commit(
    replayed: &HashMap<ObjectId, ObjectId>,
    commit: Option<ObjectId>,
    fallback: ObjectId,
) -> ObjectId {
    commit.and_then(|c| replayed.get(&c).copied()).unwrap_or(fallback)
}

/// git's `pick_regular_commit` (replay.c): three-way merge `pickme` onto
/// `replayed_base`, then commit the result.
///
/// Since 2.56 the caller chooses `replayed_base` (replay.c:477-485): the
/// replayed parent via [`get_mapped_commit`], or the previous result under
/// `--linearize` and in revert mode. The merge base stays `pickme`'s own
/// first parent either way.
pub(super) fn pick_regular_commit(
    repo: &gix::Repository,
    pickme: ObjectId,
    replayed_base: ObjectId,
    merge_options: &gix::merge::tree::Options,
    mode: Mode,
    empty: EmptyAction,
) -> Result<Picked> {
    let commit = repo.find_commit(pickme)?;
    let base = commit.parent_ids().next().map(|id| id.detach());
    let base_tree = match base {
        Some(b) => repo.find_commit(b)?.tree_id()?.detach(),
        None => repo.object_hash().empty_tree(),
    };

    let replayed_base_tree = repo.find_commit(replayed_base)?.tree_id()?.detach();
    let pickme_tree = commit.tree_id()?.detach();

    // Labels only surface inside conflict markers, which a conflicted replay
    // never writes; they are set for parity with `pick_regular_commit`.
    let ours_label = replayed_base.attach(repo).shorten_or_id().to_string();
    let pickme_label = pickme.attach(repo).shorten_or_id().to_string();
    let parent_label = format!("parent of {pickme_label}");
    let (ancestor_tree, our_tree, their_tree, labels) = match mode {
        Mode::Pick => (
            base_tree,
            replayed_base_tree,
            pickme_tree,
            Labels {
                ancestor: Some(if base.is_some() {
                    BStr::new(parent_label.as_str())
                } else {
                    BStr::new("empty tree")
                }),
                current: Some(BStr::new(ours_label.as_str())),
                other: Some(BStr::new(pickme_label.as_str())),
            },
        ),
        Mode::Revert => (
            pickme_tree,
            replayed_base_tree,
            base_tree,
            Labels {
                ancestor: Some(BStr::new(pickme_label.as_str())),
                current: Some(BStr::new(ours_label.as_str())),
                other: Some(BStr::new(parent_label.as_str())),
            },
        ),
    };

    let mut outcome =
        crate::merge_apply::merge_trees(repo, ancestor_tree, our_tree, their_tree, labels, merge_options.clone())?;
    // `merge_incore_nonrecursive()` produces `result->tree` whether or not the
    // merge came out clean — `pick_regular_commit` only inspects `result->clean`
    // afterwards — so the tree objects land in the odb either way. Writing after
    // the conflict check instead left a conflicted replay with the marked blob in
    // the store but none of the trees pointing at it.
    let tree_id = outcome.tree.write()?.detach();
    if outcome.has_unresolved_conflicts(TreatAsUnresolved::git()) {
        return Ok(Picked::Conflict);
    }

    if tree_id == replayed_base_tree && pickme_tree != base_tree {
        match empty {
            EmptyAction::Drop => return Ok(Picked::Commit(replayed_base)),
            EmptyAction::Keep => {}
            EmptyAction::Abort => return Ok(Picked::BecameEmpty(pickme)),
        }
    }

    Ok(Picked::Commit(create_commit(
        repo,
        &commit,
        tree_id,
        replayed_base,
        mode,
    )?))
}

/// `enum ref_action_mode`.
#[derive(Clone, Copy, PartialEq)]
enum RefAction {
    Update,
    Print,
}

/// One entry of git's `rev_cmdline_info`: the expression as written (with any
/// leading `^` stripped), whether it is a `BOTTOM` (negative) tip, and the
/// commit it resolves to.
struct RevArg {
    name: String,
    negative: bool,
    oid: ObjectId,
}

/// One operand `setup_revisions()` kept, in the order it was written, carrying the
/// `UNINTERESTING | BOTTOM` state `--not` had toggled to when it was reached
/// (revision.c's `handle_revision_pseudo_opt`: `if (!strcmp(arg, "--not")) *flags ^=
/// UNINTERESTING | BOTTOM;`).
enum RevInput {
    /// A revision expression as written: a name, `^<name>`, `<a>..<b>` or `<a>...<b>`.
    Expr { text: String, not: bool },
    /// One of the ref-set pseudo-options, which `handle_refs()` expands into one
    /// `rev_cmdline_entry` per reference, named by its full refname.
    Refs { kind: RefsKind, not: bool },
}

/// Which references a ref-set pseudo-option stands for.
#[derive(Clone, Copy, PartialEq)]
enum RefsKind {
    /// `--all`: `for_each_ref` and then `head_ref`, so `HEAD` comes last.
    All,
    /// `--branches`: `for_each_branch_ref`.
    Branches,
    /// `--tags`: `for_each_tag_ref`.
    Tags,
    /// `--remotes`: `for_each_remote_ref`.
    Remotes,
}

/// The references one ref-set pseudo-option stands for, in `for_each_ref` order —
/// which is refname order, with `--all`'s `HEAD` appended last because
/// `handle_revision_pseudo_opt` runs `refs_head_ref` after `refs_for_each_ref`.
///
/// Only `refs/` is walked. `for_each_ref` never yields `HEAD` or any other
/// pseudo-ref, which is exactly why `--all` has to ask for it separately.
fn ref_set(repo: &gix::Repository, kind: RefsKind) -> Result<Vec<String>> {
    let prefix = match kind {
        RefsKind::All => "refs/",
        RefsKind::Branches => "refs/heads/",
        RefsKind::Tags => "refs/tags/",
        RefsKind::Remotes => "refs/remotes/",
    };
    let mut names: Vec<String> = repo
        .references()?
        .prefixed(prefix)?
        .filter_map(std::result::Result::ok)
        .map(|r| r.name().as_bstr().to_string())
        .collect();
    names.sort();
    names.dedup();
    if kind == RefsKind::All {
        names.push("HEAD".to_string());
    }
    Ok(names)
}

/// Whether `setup_revisions()` knows `name`, an option without its `=<value>`: one of the arms of
/// `handle_revision_pseudo_opt()` and `handle_revision_opt()` (revision.c), or a diff option.
fn is_revision_opt(name: &str) -> bool {
    const LONG: &[&str] = &[
        "all",
        "branches",
        "tags",
        "remotes",
        "reflog",
        "not",
        "no-walk",
        "do-walk",
        "bisect",
        "glob",
        "indexed-objects",
        "alternate-refs",
        "exclude",
        "exclude-hidden",
        "single-worktree",
        "filter",
        "no-filter",
        "maximal-only",
        "first-parent",
        "exclude-first-parent-only",
        "ancestry-path",
        "walk-reflogs",
        "default",
        "merge",
        "simplify-merges",
        "simplify-by-decoration",
        "parents",
        "dense",
        "sparse",
        "in-commit-order",
        "remove-empty",
        "merges",
        "no-merges",
        "min-parents",
        "no-min-parents",
        "max-parents",
        "no-max-parents",
        "boundary",
        "left-right",
        "left-only",
        "right-only",
        "cherry",
        "count",
        "cherry-mark",
        "cherry-pick",
        "objects",
        "objects-edge",
        "objects-edge-aggressive",
        "verify-objects",
        "unpacked",
        "no-kept-objects",
        "pretty",
        "format",
        "expand-tabs",
        "no-expand-tabs",
        "show-notes",
        "notes",
        "show-signature",
        "no-show-signature",
        "show-linear-break",
        "show-notes-by-default",
        "no-notes",
        "standard-notes",
        "no-standard-notes",
        "oneline",
        "graph",
        "no-graph",
        "graph-lane-limit",
        "graph-indent",
        "no-graph-indent",
        "encode-email-headers",
        "no-encode-email-headers",
        "root",
        "no-commit-id",
        "always",
        "no-abbrev",
        "abbrev",
        "abbrev-commit",
        "no-abbrev-commit",
        "full-diff",
        "show-pulls",
        "relative-date",
        "date",
        "log-size",
        "author",
        "committer",
        "grep-reflog",
        "grep",
        "basic-regexp",
        "extended-regexp",
        "regexp-ignore-case",
        "fixed-strings",
        "perl-regexp",
        "all-match",
        "invert-grep",
        "encoding",
        "children",
        "ignore-missing",
        "exclude-promisor-objects",
    ];
    match name.strip_prefix("--") {
        Some(long) => LONG.contains(&long) || !super::diff_pairs::is_unknown_diff_option(name),
        None => {
            matches!(name, "-g" | "-r" | "-t" | "-v" | "-E" | "-i" | "-F" | "-P")
                || !super::diff_pairs::is_unknown_diff_option(name)
        }
    }
}

/// One queued `struct replay_ref_update`.
struct Update {
    refname: String,
    old: ObjectId,
    new: ObjectId,
}

/// `git replay ([--contained] --onto=<newbase> | --advance=<branch> | --revert=<branch>) [--ref=<ref>] [--ref-action=<mode>] <revision-range>`.
pub fn replay(args: &[String]) -> Result<ExitCode> {
    // Tolerate the subcommand being present at index 0 so both calling
    // conventions behave the same.
    let args = match args.first() {
        Some(a) if a == "replay" => &args[1..],
        _ => args,
    };

    // --- parse_options ---------------------------------------------------
    let mut contained = false;
    // `OPT_BOOL(0, "linearize", &opts.linearize, ...)` (builtin/replay.c:114-115).
    let mut linearize = false;
    let mut onto_name: Option<String> = None;
    let mut advance_name: Option<String> = None;
    let mut revert_name: Option<String> = None;
    let mut ref_name: Option<String> = None;
    let mut ref_action: Option<String> = None;
    let mut rev_exprs: Vec<RevInput> = Vec::new();
    // `*flags ^= UNINTERESTING | BOTTOM` — `--not` toggles, so a second one
    // switches the sense back.
    let mut not = false;
    // `revs.reverse`, `revs.sort_order` and the count limits of `handle_revision_opt()`. The first two
    // are forced back after a warning (builtin/replay.c:177-194), the last keep their effect.
    let mut reversed = false;
    let mut by_date = false;
    let mut counts = crate::revopt::Counts::default();
    let mut bad_count: Option<String> = None;
    // The first argument neither `parse_options()` nor `setup_revisions()` knows.
    let mut unknown: Option<String> = None;
    // The first argument `parse_options()` kept for `setup_revisions()` that this
    // port cannot hand on. Recorded rather than raised, because `parse_options()`
    // is not where git looks at it; see the arm that fills it in.
    let mut unported: Option<String> = None;
    // Whether `parse_options()` has consumed its `--`; see that arm.
    let mut dashdash = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (a, None),
        };
        let inline = inline.as_deref();
        match name {
            "--contained" if !dashdash => contained = true,
            "--no-contained" if !dashdash => contained = false,
            // `OPT_BOOL` is `PARSE_OPT_NOARG`, so an attached value is
            // `do_get_value()`'s `takes no value` refusal, in either sense.
            "--linearize" | "--no-linearize" if !dashdash && inline.is_some() => {
                let name = match name {
                    "--linearize" => crate::parseopt::OptName::Long("linearize"),
                    _ => crate::parseopt::OptName::Unset("linearize"),
                };
                return Ok(crate::parseopt::takes_no_value(name));
            }
            "--linearize" if !dashdash => linearize = true,
            "--no-linearize" if !dashdash => linearize = false,
            "--onto" if !dashdash => onto_name = Some(value_of(args, &mut i, inline, name)?),
            "--advance" if !dashdash => {
                advance_name = Some(value_of(args, &mut i, inline, name)?)
            }
            "--revert" if !dashdash => revert_name = Some(value_of(args, &mut i, inline, name)?),
            "--ref" if !dashdash => ref_name = Some(value_of(args, &mut i, inline, name)?),
            "--ref-action" if !dashdash => {
                ref_action = Some(value_of(args, &mut i, inline, name)?)
            }
            // parse_options_step()'s `internal_help`: the block on stdout at
            // 129, ahead of every unported-flag refusal below.
            // `--help-all` reaches the same renderer with USAGE_FULL, which this
            // table renders identically: it has no `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" if !dashdash => return Ok(super::show_usage(USAGE)),
            // `cmd_replay` passes `PARSE_OPT_KEEP_UNKNOWN_OPT` and no
            // `PARSE_OPT_KEEP_DASHDASH` (builtin/replay.c:117-118), so neither of
            // these is rejected by `parse_options()` at all: the separator ends
            // the sweep and everything it did not own is copied through for
            // `setup_revisions()`, which does not run until line 163 — *after*
            // the mode check at :121. Recording the refusal instead of raising it
            // here is what puts `error: exactly one of --onto, --advance, or
            // --revert is required` in front of it, which is what stock prints
            // for a bare `git replay --zzbogus`.
            //
            // Without `PARSE_OPT_KEEP_DASHDASH`, parse_options_step() drops the
            // first `--` and stops (parse-options.c:892-897); what follows reaches
            // `setup_revisions()` verbatim, so `-- div-cold` is a revision
            // argument there, and replay's own options past it are unknown ones.
            // Only a second `--` is `setup_revisions()`'s pathspec separator.
            "--" if !dashdash => dashdash = true,
            "--" => {
                unported.get_or_insert_with(|| {
                    "unsupported flag \"--\" (pathspec-limited replay is not ported; \
                     ported: --contained, --onto, --advance, --revert, --ref, --ref-action, --linearize)"
                        .to_string()
                });
            }
            // revision.c's `handle_revision_pseudo_opt`. These four expand to
            // references rather than being commit-limiting options, so they can be
            // honoured exactly rather than refused: `handle_refs()` walks the ref
            // store and hands `add_rev_cmdline()` each full refname, which is what
            // `get_ref_information()` then dwims back into `positive_refs`.
            //
            // The `=<pattern>` spellings fall through to the refusal below: a
            // pattern narrows the set and honouring the flag while ignoring it
            // would replay the wrong commits.
            "--not" if inline.is_none() => not = !not,
            "--all" if inline.is_none() => rev_exprs.push(RevInput::Refs {
                kind: RefsKind::All,
                not,
            }),
            "--branches" | "--heads" if inline.is_none() => rev_exprs.push(RevInput::Refs {
                kind: RefsKind::Branches,
                not,
            }),
            "--tags" if inline.is_none() => rev_exprs.push(RevInput::Refs {
                kind: RefsKind::Tags,
                not,
            }),
            "--remotes" if inline.is_none() => rev_exprs.push(RevInput::Refs {
                kind: RefsKind::Remotes,
                not,
            }),
            "--reverse" if inline.is_none() => reversed = !reversed,
            "--topo-order" if inline.is_none() => by_date = false,
            "--date-order" | "--author-date-order" if inline.is_none() => by_date = true,
            // `simplify_history` is 0 already (builtin/replay.c:165).
            "--full-history" if inline.is_none() => {}
            s if s.starts_with('-') && s.len() > 1 => match counts.parse(args, i) {
                Some(Ok(hit)) => {
                    i += hit.consumed;
                    continue;
                }
                Some(Err(message)) => {
                    bad_count.get_or_insert(message);
                }
                None if !is_revision_opt(s) => {
                    unknown.get_or_insert_with(|| a.to_string());
                }
                None => {
                unported.get_or_insert_with(|| {
                    format!(
                        "unsupported flag {s:?} (ported of the rev-list options: --max-count, --skip, \
                         --reverse, --topo-order, --date-order, --full-history)"
                    )
                });
            }
            },
            s => rev_exprs.push(RevInput::Expr {
                text: s.to_string(),
                not,
            }),
        }
        i += 1;
    }

    // --- mode validation, in git's order ---------------------------------
    if onto_name.is_none() && advance_name.is_none() && revert_name.is_none() {
        eprintln!("error: exactly one of --onto, --advance, or --revert is required");
        eprint!("{USAGE}");
        return Ok(ExitCode::from(129));
    }
    let modes = [
        (onto_name.is_some(), "--onto"),
        (advance_name.is_some(), "--advance"),
        (revert_name.is_some(), "--revert"),
    ];
    if let Some(message) = crate::parseopt::incompatible_options(&modes) {
        return fatal(&message);
    }
    for (flag, label) in [
        (advance_name.is_some(), "--advance"),
        (revert_name.is_some(), "--revert"),
        (ref_name.is_some(), "--ref"),
        // builtin/replay.c:137-138, new in 2.56.
        (linearize, "--linearize"),
    ] {
        if flag && contained {
            return fatal(&format!(
                "options '{label}' and '--contained' cannot be used together"
            ));
        }
    }

    let repo = crate::setup::discover()?;

    // --- get_ref_action_mode ---------------------------------------------
    // The command-line option wins and the key is then never read
    // (builtin/replay.c:35-40); `repo_config_get_string_tmp()` dies through
    // `git_die_config()` on a valueless key.
    let ref_mode = match &ref_action {
        Some(v) => match parse_ref_action(v) {
            Some(m) => m,
            None => return fatal(&format!("invalid --ref-action value: '{v}'")),
        },
        None => match crate::config::config_get_string(Some(&repo), "replay.refAction") {
            Some(v) => match parse_ref_action(&v) {
                Some(m) => m,
                None => return fatal(&format!("invalid replay.refAction value: '{v}'")),
            },
            None => RefAction::Update,
        },
    };

    let mode = if revert_name.is_some() {
        Mode::Revert
    } else {
        Mode::Pick
    };

    // Everything `parse_options()` kept reaches `setup_revisions()` at
    // builtin/replay.c:163, which is where an argument this port cannot hand on
    // stops the command — behind the mode requirement, the three
    // `die_for_incompatible_opt*` checks and `get_ref_action_mode()`, all of
    // which git runs first. The refusal itself stays this port's own: git accepts
    // the rev-list commit-limiting options here and applying them wrongly would
    // change which commits get replayed, so saying so is honest where echoing
    // git's `unrecognized argument` would not be.
    match bad_count {
        Some(message) if message.starts_with('-') => return error(&message),
        Some(message) => return fatal(&message),
        None => {}
    }
    if counts.max_count_oldest || counts.ages().any() {
        unported.get_or_insert_with(|| {
            "unsupported commit limit (ported: --max-count, --skip)".to_string()
        });
    }
    if let Some(msg) = unported {
        bail!(msg);
    }

    // The replay writes objects and (in update mode) references; hold the
    // coordinator lock across the whole read-modify-write, like `cherry-pick`.
    let _lock = crate::lock::RepoLock::acquire(repo.git_dir());

    // --- setup_revisions --------------------------------------------------
    let mut revs: Vec<RevArg> = Vec::new();
    for input in &rev_exprs {
        let (expr, not) = match input {
            RevInput::Expr { text, not } => (text, *not),
            // `handle_refs()` (revision.c): one `rev_cmdline_entry` per reference,
            // named by its full refname, in ref-name order — and for `--all`,
            // `head_ref` last, which is what puts `HEAD` at the end of the list.
            RevInput::Refs { kind, not } => {
                for name in ref_set(&repo, *kind)? {
                    // `get_reference()` peels; an annotated tag contributes the
                    // commit it names, and a ref that reaches no commit is skipped
                    // the way `handle_one_ref()`'s `object_as_type()` drops it.
                    if let Ok(oid) = peel_to_commit(&repo, &name) {
                        revs.push(RevArg {
                            name,
                            negative: *not,
                            oid,
                        });
                    }
                }
                continue;
            }
        };
        let expr = expr.as_str();
        // Every rejection here is `setup_revisions()`'s, not this port's, so the
        // whole operand goes to the shared diagnosis rather than the endpoint
        // that failed: an absent full-length hex resolves (see
        // [`crate::objname`]) and dies as `bad object <hex>` on its own or as
        // `Invalid revision range <a>..<b>` inside a range, while a name that
        // resolves to nothing keeps the `ambiguous argument` advice. Reporting
        // the gitoxide error instead leaked this port's own source paths.
        let arg = |name: &str, negative: bool| -> Result<RevArg> {
            Ok(RevArg {
                name: name.to_string(),
                negative,
                oid: peel_to_commit(&repo, name)?,
            })
        };
        // `handle_dotdot()` is the first thing `handle_revision_arg_1()` tries,
        // so a range git rejects dies here — ahead of the symmetric-difference
        // refusal below, which is this port's gap and not git's answer. Without
        // this, `git replay --onto HEAD <tag-of-a-tree>...HEAD` reported the gap
        // where git reports `error: object … is a tree, not a commit` and
        // `fatal: Invalid symmetric difference expression …` at 128.
        match crate::objname::dotdot(&repo, expr) {
            crate::objname::Dotdot::Missing { .. } => {
                eprint!("{}", super::log::bad_revision_message_in(&repo, expr));
                return Ok(ExitCode::from(128));
            }
            // Anything `handle_dotdot()` did not reject outright falls through to
            // the per-endpoint resolution below, which reports it the way
            // `setup_revisions()` does.
            _ => {}
        }
        // `handle_revision_arg_1()`'s parent-mark block (revision.c:2178-2207),
        // which git reaches only once `handle_dotdot()` has declined the operand
        // — hence the range guard. `^@` queues the parents at the operand's own
        // flags and claims the operand (`ret = 0; goto out;`); `^!` and `^-<n>`
        // queue them at `flags ^ (UNINTERESTING | BOTTOM)` and then put the
        // trimmed name back into `arg`, which is what makes `<a>^!` the range
        // `<a>^..<a>`. A mark `add_parents_only()` declines is left on the
        // operand, which then fails to resolve exactly as in git.
        let original = expr;
        let mut trimmed_mark = false;
        let mut expr = expr;
        if crate::objname::split_range(expr).is_none() {
            match crate::objname::parents_only(expr) {
                crate::objname::ParentsOnly::Absent => {}
                // `strtol_i()` refused the `^-<n>`: `ret = -1` without ever
                // resolving the operand, which `setup_revisions()` reports as a
                // bad revision.
                crate::objname::ParentsOnly::BadParent => {
                    eprint!("{}", super::log::bad_revision_message_in(&repo, expr));
                    return Ok(ExitCode::from(128));
                }
                crate::objname::ParentsOnly::Mark { base, nth, replaces } => {
                    let mut queued: Vec<RevArg> = Vec::new();
                    let parent_not = if replaces { not } else { !not };
                    let outcome = crate::objname::add_parents_only(
                        &repo,
                        base,
                        parent_not,
                        nth,
                        &mut |name: &str, oid, negative| {
                            queued.push(RevArg { name: name.to_string(), negative, oid });
                        },
                    );
                    // `get_reference()` sits inside `add_parents_only()`'s
                    // peeling loop and `die(_("bad object %s"), name)`s there
                    // when the name decoded to an object the database does not
                    // have — which a full-length hex always does.
                    if matches!(outcome, crate::objname::Parents::BadObject) {
                        return fatal(&format!(
                            "bad object {}",
                            crate::objname::uninteresting_mark(base).0
                        ));
                    }
                    if matches!(outcome, crate::objname::Parents::Queued) {
                        revs.extend(queued);
                        if replaces {
                            continue;
                        }
                        // `arg = arg_minus_excl`: the leading `^` is still on it,
                        // and the `local_flags` strip below is what consumes it.
                        expr = base;
                        trimmed_mark = true;
                    }
                }
            }
        }

        // `handle_dotdot_1()` (revision.c) computes `flags_exclude = flags ^
        // (UNINTERESTING | BOTTOM)`, so a range written after `--not` has its two
        // ends swapped along with everything else.
        let symmetric = crate::objname::split_range(expr).is_some_and(|r| r.symmetric);
        let resolved = if symmetric {
            let (left, right) = expr.split_once("...").expect("a symmetric range has `...`");
            let left = if left.is_empty() { "HEAD" } else { left };
            let right = if right.is_empty() { "HEAD" } else { right };
            // "the merge bases go in as the excluded side, then a, then b" —
            // `add_rev_cmdline_list(revs, exclude, REV_CMD_MERGE_BASE, flags_exclude)`
            // runs before either endpoint, and names each base by its hex, which is
            // why no merge base can dwim into `positive_refs`/`negative_refs`.
            arg(left, not).and_then(|a| {
                let b = arg(right, not)?;
                let mut out = Vec::new();
                for base in repo.merge_bases_many(a.oid, &[b.oid])? {
                    out.push(RevArg {
                        name: base.detach().to_string(),
                        negative: !not,
                        oid: base.detach(),
                    });
                }
                out.push(a);
                out.push(b);
                Ok(out)
            })
        } else if let Some((left, right)) = expr.split_once("..") {
            // git substitutes `HEAD` for an omitted side of the range.
            let left = if left.is_empty() { "HEAD" } else { left };
            let right = if right.is_empty() { "HEAD" } else { right };
            arg(left, !not).and_then(|a| Ok(vec![a, arg(right, not)?]))
        } else if let Some(bare) = expr.strip_prefix('^') {
            arg(bare, !not).map(|a| vec![a])
        } else {
            arg(expr, not).map(|a| vec![a])
        };
        match resolved {
            Ok(mut args) => {
                // `add_rev_cmdline(revs, object, arg_, REV_CMD_REV, …)`
                // (revision.c:2234) records the operand under `arg_`, the
                // *untouched* argument — so `<a>^!` names its own entry
                // `<a>^!`, which `get_ref_information()` cannot dwim to a
                // reference, while the parent entries `add_parents_only()`
                // queued are named `<a>` and can. That asymmetry is what keeps
                // `git replay --onto <x> <a>^!` from updating `<a>`.
                if trimmed_mark {
                    for a in &mut args {
                        a.name = original.to_string();
                    }
                }
                revs.extend(args);
            }
            Err(_) => {
                eprint!("{}", super::log::bad_revision_message_in(&repo, expr));
                return Ok(ExitCode::from(128));
            }
        }
    }

    if let Some(arg) = unknown {
        return error(&format!("unrecognized argument: {arg}"));
    }
    for (overridden, bit) in [(reversed, "reverse"), (by_date, "sort_order")] {
        if overridden {
            eprintln!(
                "warning: some rev walking options will be overridden as '{bit}' bit in \
                 'struct rev_info' will be forced"
            );
        }
    }

    // --- get_ref_information ---------------------------------------------
    let mut positive_refexprs = 0usize;
    let mut positive_refs: Vec<String> = Vec::new();
    for e in &revs {
        if e.negative {
            continue;
        }
        positive_refexprs += 1;
        if let Some(full) = dwim_ref(&repo, &e.name) {
            if !positive_refs.contains(&full) {
                positive_refs.push(full);
            }
        }
    }

    // --- set_up_replay_mode ------------------------------------------------
    let detached_head = repo.head()?.is_detached();
    if positive_refexprs == 0 {
        return fatal("need some commits to replay");
    }

    // `update_refs` exists only in --onto mode; the branch modes update exactly
    // one reference and never consult decorations.
    let mut update_refs: Option<Vec<String>> = None;
    let onto: ObjectId;
    // The fully-qualified branch that --advance/--revert updates.
    let mut branch_full: Option<String> = None;

    if let Some(spec) = &onto_name {
        onto = match try_peel_to_commit(&repo, spec, "--onto") {
            Ok(id) => id,
            Err(e) => return fatal(&e),
        };
        update_refs = Some(std::mem::take(&mut positive_refs));
    } else {
        let (raw, label) = match (&advance_name, &revert_name) {
            (Some(v), _) => (v, "--advance"),
            (_, Some(v)) => (v, "--revert"),
            _ => unreachable!("a mode was validated above"),
        };
        let Some(full) = dwim_ref(&repo, raw) else {
            return fatal(&format!("argument to {label} must be a reference"));
        };
        onto = match try_peel_to_commit(&repo, &full, label) {
            Ok(id) => id,
            Err(e) => return fatal(&e),
        };
        if positive_refexprs > 1 {
            return fatal(&format!(
                "'{label}' cannot be used with multiple revision ranges \
                 because the ordering would be ill-defined"
            ));
        }
        branch_full = Some(full);
    }

    // replay.c:414-418: a linear history can carry only one branch along.
    if linearize && update_refs.as_ref().is_some_and(|u| u.len() > 1) {
        return error("'--linearize' cannot be used with multiple branches");
    }

    // --- the single reference `--ref`/`--advance`/`--revert` updates -------
    let single_ref: Option<String>;
    let mut single_old = ObjectId::null(repo.object_hash());
    if let Some(r) = &ref_name {
        if update_refs.as_ref().is_some_and(|u| u.len() > 1) {
            return error("'--ref' cannot be used with multiple revision ranges");
        }
        if FullName::try_from(r.as_str()).is_err() || !r.starts_with("refs/") {
            return error(&format!("'{r}' is not a valid refname"));
        }
        if let Ok(Some(mut existing)) = repo.try_find_reference(r.as_str()) {
            if let Ok(id) = existing.peel_to_id() {
                single_old = id.detach();
            }
        }
        single_ref = Some(r.clone());
    } else {
        single_ref = branch_full.clone();
        if single_ref.is_some() {
            single_old = onto;
        }
    }

    // --- prepare_revision_walk --------------------------------------------
    let tips: Vec<ObjectId> = revs.iter().filter(|e| !e.negative).map(|e| e.oid).collect();
    let ends: Vec<ObjectId> = revs.iter().filter(|e| e.negative).map(|e| e.oid).collect();
    let topo = gix::traverse::commit::topo::Builder::from_iters(&repo.objects, tips, Some(ends))
        .sorting(gix::traverse::commit::topo::Sorting::TopoOrder)
        .build()?;
    let mut order = Vec::new();
    for info in topo {
        order.push(info?.id);
    }
    // `get_revision()` counts the commits off newest first and reverses what is left.
    let mut order: Vec<ObjectId> =
        order.into_iter().skip(counts.skip).take(counts.max_count.unwrap_or(usize::MAX)).collect();
    // Pick needs oldest-first so each commit builds on its replayed parent;
    // revert keeps newest-first, peeling changes off the top like `git revert`.
    if mode == Mode::Pick {
        order.reverse();
    }

    // --- the replay loop ---------------------------------------------------
    let decorations = if single_ref.is_none() {
        load_branch_decorations(&repo)?
    } else {
        HashMap::new()
    };

    // `init_basic_merge_options()` reads the merge configuration through `merge_recursive_config()`,
    // whose chain ends at `git_default_config()`: `merge.conflictStyle` and every core key it
    // refuses are fatal here, after the operands were resolved.
    crate::cmd_config::validate_merge_recursive(&repo).map_err(|r| r.into_error())?;
    if let Some(code) = super::merge::merge_recursive_config_check(&repo) {
        return Ok(code);
    }
    crate::merge_apply::validate_conflict_style(&repo).map_err(|r| r.into_error())?;
    let merge_options = repo.tree_merge_options()?;
    let mut replayed: HashMap<ObjectId, ObjectId> = HashMap::new();
    let mut last_commit = onto;
    let mut updates: Vec<Update> = Vec::new();
    let mut conflicted = false;

    for pickme in order {
        let parents: Vec<ObjectId> =
            repo.find_commit(pickme)?.parent_ids().map(|p| p.detach()).collect();
        if parents.len() > 1 {
            if !linearize {
                return fatal("replaying merge commits is not supported yet!");
            }
            // `--linearize` drops the merge (replay.c:455-464): nothing is
            // picked and `last_commit` stays put, so the merge maps to it, the
            // refs on the merge move to it, and the next commit stacks on it.
        } else {
            // replay.c:466-485: the replayed parent, or `onto` when the parent
            // was not replayed. Revert replays newest-first, so its parent is
            // never replayed yet; it and `--linearize` stack on `last_commit`.
            let mut base = get_mapped_commit(&replayed, parents.first().copied(), onto);
            if linearize || mode == Mode::Revert {
                base = last_commit;
            }
            // The CLI exposes no `--empty`, so the default `drop` is the only
            // value reachable here.
            last_commit = match pick_regular_commit(
                &repo,
                pickme,
                base,
                &merge_options,
                mode,
                EmptyAction::Drop,
            )? {
                Picked::Commit(id) => id,
                Picked::Conflict => {
                    conflicted = true;
                    break;
                }
                // Unreachable with `EmptyAction::Drop`.
                Picked::BecameEmpty(id) => {
                    bail!("commit {id} became empty after replay");
                }
            };
        }
        let new_commit = last_commit;

        // `put_mapped_commit()`.
        replayed.insert(pickme, new_commit);

        if single_ref.is_some() {
            continue;
        }
        for refname in decorations.get(&pickme).into_iter().flatten() {
            if refname.as_str() == "HEAD" && !detached_head {
                continue;
            }
            if !contained
                && !update_refs
                    .as_ref()
                    .is_some_and(|u| u.iter().any(|r| r == refname))
            {
                continue;
            }
            updates.push(Update {
                refname: refname.clone(),
                old: pickme,
                new: new_commit,
            });
        }
    }

    if conflicted {
        // git documents that a conflicted replay writes nothing at all and
        // leaves every reference alone; only the status reports it.
        return Ok(ExitCode::FAILURE);
    }

    if let Some(r) = &single_ref {
        updates.push(Update {
            refname: r.clone(),
            old: single_old,
            new: last_commit,
        });
    }

    // --- reflog message ----------------------------------------------------
    let reflog_msg = if let Some(v) = &revert_name {
        format!("replay --revert {v}")
    } else if let Some(v) = &advance_name {
        format!("replay --advance {v}")
    } else {
        format!("replay --onto {onto}")
    };

    match ref_mode {
        RefAction::Print => {
            let mut out: Vec<u8> = Vec::new();
            for u in &updates {
                writeln!(out, "update {} {} {}", u.refname, u.new, u.old)?;
            }
            std::io::stdout().lock().write_all(&out)?;
        }
        RefAction::Update => {
            let mut edits: Vec<RefEdit> = Vec::new();
            for u in &updates {
                // A no-op update is *not* nothing. `lock_ref_for_update()` skips the
                // ref write when "the reference already has the desired value"
                // (refs/files-backend.c:2804-2812) and therefore never sets
                // `REF_NEEDS_COMMIT`, so the branch's own log stays untouched — but
                // `split_head_update()` has already added a `REF_LOG_ONLY` entry for
                // `HEAD`, and `files_transaction_finish()` writes that one on
                // `REF_NEEDS_COMMIT || REF_LOG_ONLY`. So `git replay --onto main
                // main~4..main`, where every commit is dropped as empty and the
                // result is the branch it started from, still appends
                // `<oid> <oid> … replay --onto <oid>` to `.git/logs/HEAD`.
                // Dropping the edit here wrote nothing at all. `gix-ref` reproduces
                // both halves of that (its `commit()` logs a `RefLog::Only` edit
                // unconditionally and an unchanged value never), so the edit is
                // handed over as written.
                let name = FullName::try_from(u.refname.as_str())
                    .map_err(|e| anyhow!("invalid ref name {:?}: {e}", u.refname))?;
                let expected = if u.old.is_null() {
                    PreviousValue::MustNotExist
                } else {
                    PreviousValue::MustExistAndMatch(Target::Object(u.old))
                };
                edits.push(RefEdit {
                    change: Change::Update {
                        log: LogChange {
                            mode: RefLog::AndReference,
                            force_create_reflog: false,
                            message: reflog_msg.clone().into(),
                        },
                        expected,
                        new: Target::Object(u.new),
                    },
                    name,
                    deref: false,
                });
            }
            if !edits.is_empty() {
                repo.edit_references(edits)?;
            }
        }
    }

    Ok(ExitCode::SUCCESS)
}

/// The value of `--opt=<v>` or, when it was written `--opt <v>`, the argument
/// that follows — advancing the cursor past it.
///
/// A missing value is `get_arg()`'s refusal: ``error: option `<name>' requires a
/// value`` on stderr and exit 129, with no usage block. It used to unwind as an
/// ordinary error and come out as `zvcs: replay: option `--onto` requires a
/// value` at exit 1 — the port's voice for something that is not a port gap.
fn value_of(args: &[String], i: &mut usize, inline: Option<&str>, name: &str) -> Result<String> {
    match inline {
        Some(v) => Ok(v.to_string()),
        None => {
            *i += 1;
            Ok(super::value_at(args, *i, name)?.to_string())
        }
    }
}

/// `parse_ref_action_mode`.
fn parse_ref_action(v: &str) -> Option<RefAction> {
    match v {
        "update" => Some(RefAction::Update),
        "print" => Some(RefAction::Print),
        _ => None,
    }
}

/// git's `die`: the message on stderr with a `fatal:` prefix, exit 128.
fn fatal(msg: &str) -> Result<ExitCode> {
    eprintln!("fatal: {msg}");
    Ok(ExitCode::from(128))
}

/// git's `error` on a path `cmd_replay` turns into `exit(128)`.
fn error(msg: &str) -> Result<ExitCode> {
    eprintln!("error: {msg}");
    Ok(ExitCode::from(128))
}

/// Resolve a revision expression to the commit it names, for the revision walk.
fn peel_to_commit(repo: &gix::Repository, spec: &str) -> Result<ObjectId> {
    Ok(repo.rev_parse_single(spec)?.object()?.peel_to_commit()?.id)
}

/// `peel_committish`, whose three failure modes carry distinct `die` messages.
fn try_peel_to_commit(repo: &gix::Repository, name: &str, mode: &str) -> Result<ObjectId, String> {
    // `repo_get_oid()` succeeds for a full-length hex without asking the object
    // database (see [`crate::objname`]), so `parse_object_or_die()` is the next
    // thing to run and it dies first, ahead of either message below. It names
    // the operand as written — verified against stock 2.55.0, which echoes an
    // uppercase `--onto` argument back uppercase rather than folding it.
    if crate::objname::resolves_but_absent(repo, name) {
        return Err(format!("unable to parse object: {name}"));
    }
    // Resolution and lookup have unrelated error types, so each is reduced to
    // the same `die` message rather than joined through `?`.
    let object = repo
        .rev_parse_single(name)
        .map_err(|_| ())
        .and_then(|id| id.object().map_err(|_| ()))
        .map_err(|()| format!("'{name}' is not a valid commit-ish for {mode}"))?;
    let peeled = object.peel_tags_to_end();
    if let Ok(peeled) = &peeled {
        if peeled.kind != gix::object::Kind::Commit {
            // `repo_peel_to_type()` (object-name.c:896-901).
            eprintln!(
                "error: {name}: expected commit type, but the object dereferences to {} type",
                peeled.kind
            );
        }
    }
    peeled
        .ok()
        .filter(|peeled| peeled.kind == gix::object::Kind::Commit)
        .map(|peeled| peeled.id)
        .ok_or_else(|| format!("'{name}' does not point to a commit for {mode}"))
}

/// git's `repo_dwim_ref`: the fully-qualified name of the reference `name`
/// designates, but only when exactly one of the rev-parse rules matches.
fn dwim_ref(repo: &gix::Repository, name: &str) -> Option<String> {
    let mut first: Option<String> = None;
    let mut matches = 0usize;
    for rule in REV_PARSE_RULES {
        let candidate = rule.replace("{}", name);
        // `expand_ref()` calls `refs_resolve_ref_unsafe()` on the *expanded*
        // name, so each rule is an exact lookup — the bare `{}` rule asks for a
        // ref literally named `main`, which is how `HEAD` and `FETCH_HEAD`
        // resolve and why a branch does not. gix's lookups are partial-name
        // lookups that re-run this same expansion internally, so `main` resolved
        // under the `{}` rule *and* under `refs/heads/{}` — two matches where git
        // counts one, and `repo_dwim_ref(...) == 1` is what gates
        // `set_up_branch_mode()`. Every `--advance <branch>` therefore died with
        // "argument to --advance must be a reference". Requiring the resolved
        // name to be the candidate itself restores the exact-lookup semantics.
        let exact = repo
            .try_find_reference(candidate.as_str())
            .ok()
            .flatten()
            .filter(|r| r.name().as_bstr() == candidate.as_bytes());
        // `*ref = xstrdup(r)` (refs.c:825-826) keeps what
        // `refs_resolve_ref_unsafe()` returned, which is the name at the end
        // of the symref chain — `HEAD` dwims to `refs/heads/<branch>` unless
        // it is detached — and a dangling symref resolves to nothing at all.
        if let Some(resolved) = exact.and_then(|r| resolve_symref_chain(repo, r)) {
            matches += 1;
            if first.is_none() {
                first = Some(resolved);
            }
        }
    }
    if matches == 1 {
        first
    } else {
        None
    }
}

/// The refname `refs_resolve_ref_unsafe(..., RESOLVE_REF_READING, ...)`
/// returns for `start`: symbolic targets followed to the reference that holds
/// an object id. `None` for a dangling symref or a chain deeper than git's
/// `SYMREF_MAXDEPTH` (5).
fn resolve_symref_chain(repo: &gix::Repository, start: gix::Reference<'_>) -> Option<String> {
    let mut current = start;
    for _ in 0..=5 {
        let next = match current.target() {
            gix::refs::TargetRef::Object(_) => {
                return Some(current.name().as_bstr().to_str_lossy().into_owned())
            }
            gix::refs::TargetRef::Symbolic(name) => name.as_bstr().to_str_lossy().into_owned(),
        };
        current = repo.try_find_reference(next.as_str()).ok().flatten()?;
    }
    None
}

/// What `repo_dwim_ref("HEAD")` hands `get_ref_information()` for a `HEAD`
/// revision: the branch at the end of its symref chain, or `HEAD` itself when
/// detached.
pub(super) fn dwim_head(repo: &gix::Repository) -> Option<String> {
    dwim_ref(repo, "HEAD")
}

/// git's `load_branch_decorations` plus the decoration-list ordering its
/// `add_name_decoration` produces: references are visited in ascending name
/// order and *prepended*, so each commit's list runs in descending name order,
/// with `HEAD` — visited last — at the front. `HEAD` is there whether or not it is
/// detached; a caller that moves its branch instead skips it.
pub(super) fn load_branch_decorations(
    repo: &gix::Repository,
) -> Result<HashMap<ObjectId, Vec<String>>> {
    // Materialise names first: the reference iterator holds the packed-refs
    // buffer, which would block the per-ref object lookups below.
    let mut names: Vec<String> = Vec::new();
    for r in repo.references()?.all()? {
        let r = r.map_err(|e| anyhow!("{e}"))?;
        let name = r.name().as_bstr().to_str_lossy().into_owned();
        if name.starts_with("refs/heads/") {
            names.push(name);
        }
    }
    names.sort();

    let mut map: HashMap<ObjectId, Vec<String>> = HashMap::new();
    for name in names {
        let Ok(mut reference) = repo.find_reference(name.as_str()) else {
            continue;
        };
        let Ok(id) = reference.peel_to_id() else {
            continue;
        };
        map.entry(id.detach()).or_default().insert(0, name);
    }
    if let Ok(id) = repo.head_id() {
        map.entry(id.detach()).or_default().insert(0, "HEAD".into());
    }
    Ok(map)
}

/// `create_commit`: the replayed commit for `based_on`, carrying its tree, its
/// extra headers (minus the signatures) and — for a pick — its author and
/// message; a revert instead gets the current user as author and git's
/// generated revert message.
pub(super) fn create_commit(
    repo: &gix::Repository,
    based_on: &gix::Commit<'_>,
    tree: ObjectId,
    parent: ObjectId,
    mode: Mode,
) -> Result<ObjectId> {
    // `read_commit_extra_headers(based_on, exclude_gpgsig)` — gitoxide has
    // already split off the standard fields (`tree`, `parent`, `author`,
    // `committer`, `encoding`), so only the signature exclusions remain.
    let mut extra_headers: Vec<(BString, BString)> = Vec::new();
    for (key, value) in based_on.decode()?.extra_headers.iter() {
        let key: &BStr = key;
        if key == BStr::new("gpgsig") || key == BStr::new("gpgsig-sha256") {
            continue;
        }
        let value: &BStr = value.as_ref();
        extra_headers.push((key.to_owned(), value.to_owned()));
    }

    // git's `find_commit_subject` starts the message at the subject, skipping
    // the blank lines that follow the header block.
    let raw = based_on.message_raw()?;
    let all: &[u8] = raw.as_ref();
    let body = &all[all.iter().position(|&b| b != b'\n').unwrap_or(all.len())..];

    let committer = repo
        .committer()
        .ok_or_else(|| anyhow!("committer identity is not configured"))??
        .to_owned()?;

    let (message, author) = match mode {
        Mode::Pick => (BString::from(body), based_on.author()?.to_owned()?),
        Mode::Revert => {
            let author = repo
                .author()
                .ok_or_else(|| anyhow!("author identity is not configured"))??
                .to_owned()?;
            (revert_message(body, based_on.id), author)
        }
    };

    let commit = gix::objs::Commit {
        message,
        tree,
        author,
        committer,
        encoding: None,
        parents: std::iter::once(parent).collect(),
        extra_headers,
    };
    Ok(repo.write_object(&commit)?.detach())
}

/// `sequencer_format_revert_message` with `use_commit_reference == false`, for a
/// non-merge commit (git refuses to replay merges before reaching this point).
///
/// The subject is the first line of `body`. A subject already of the form
/// `Revert "<x>"` — but not `Revert "Revert "<x>""` — flips to `Reapply`, which
/// is how repeated reverts read in stock git.
fn revert_message(body: &[u8], commit: ObjectId) -> BString {
    let subject = match body.iter().position(|&b| b == b'\n') {
        Some(nl) => &body[..nl],
        None => body,
    };

    let mut out: Vec<u8> = Vec::new();
    match subject.strip_prefix(b"Revert \"".as_slice()) {
        Some(orig) if !orig.starts_with(b"Revert \"") => {
            out.extend_from_slice(b"Reapply \"");
            out.extend_from_slice(orig);
            out.push(b'\n');
        }
        _ => {
            out.extend_from_slice(b"Revert \"");
            out.extend_from_slice(subject);
            out.extend_from_slice(b"\"\n");
        }
    }
    out.extend_from_slice(b"\nThis reverts commit ");
    out.extend_from_slice(commit.to_string().as_bytes());
    out.extend_from_slice(b".\n");
    out.into()
}
