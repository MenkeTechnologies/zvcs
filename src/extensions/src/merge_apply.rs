//! Shared three-way tree merge + worktree/index application — the core behind
//! `git merge` (of diverged histories), `cherry-pick`, `revert`, and `rebase`
//! picks.
//!
//! Ported from git's merge-ort application path: a three-way [`merge_trees`]
//! produces the merged tree (conflict markers embedded for unresolved paths); the
//! merged tree is checked out over the *changed* subset of the worktree (so
//! unrelated local files are never touched); and, on conflict, the returned index
//! carries the unmerged stage 1/2/3 entries. The `Auto-merging` / `CONFLICT (…)`
//! lines git prints during the merge are rendered by [`crate::merge_msg`] — the
//! one renderer every merge verb shares — in its permissive mode, so a conflict
//! class whose git text is not ported degrades to the plain content notice
//! rather than aborting a merge whose worktree has already moved.
//!
//! [`three_way_merge_guarded`] adds the last step of
//! `merge_switch_to_result()`: the `unpack_trees()` pass that refuses the
//! checkout — rather than overwrite it — when local work sits on a path the
//! merge touches. Callers that gate on a dirty worktree themselves keep using
//! the unguarded entry points.
//!
//! [`merge_trees`]: gix::Repository::merge_trees
//!
//! [`StrategyOptions`] is the `-X`/`--strategy-option` half: a port of
//! merge-ort's `parse_merge_opt()` plus the `match-trees.c` tree shifting that
//! `-Xsubtree[=<prefix>]` drives and the `xdl_recmatch()` whitespace rules
//! `-Xignore-*` drives (those live in [`crate::merge_ws`], shared with
//! `merge-tree`). Every branch of `parse_merge_opt()` is honoured, so the only
//! `-X` that fails is one git itself rejects.

use anyhow::{anyhow, Result};
// The `Auto-merging` / `CONFLICT (…)` lines below go through git's stdout
// buffer, so a caller that armed it (`merge`) keeps them in step with its own
// stdout. A caller that has not (`stash apply`, `am`, `pull`, `merge-octopus`)
// never buffers, and these stay unbuffered writes exactly as before.
use crate::cstdio::println;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::diff::blob::Algorithm;
use gix::hash::ObjectId;
use gix::index::entry::{Mode, Stat};
use gix::merge::blob::builtin_driver::text::ConflictStyle;

/// What [`three_way_merge_guarded`] did: the merge was applied, or the checkout
/// that would have applied it was refused because it would have clobbered local
/// work. A refusal prints nothing and moves nothing — `merge_switch_to_result()`
/// runs its `checkout()` before `merge_display_update_messages()` and `return`s
/// on failure, so the `Auto-merging`/`CONFLICT` lines the merge produced are
/// dropped along with the merge itself.
// One of these is produced per merge, on the stack, and both variants are
// consumed immediately — boxing the applied side would only add an allocation.
#[allow(clippy::large_enum_variant)]
pub enum Merged {
    Applied(Applied),
    Refused(crate::merge_guard::Clobber),
}

/// The result of applying a three-way merge to the worktree and index.
pub struct Applied {
    /// The merged tree, with conflict markers embedded for unresolved paths.
    pub tree_id: ObjectId,
    /// Paths left with unresolved conflicts; empty on a clean merge.
    pub conflicts: Vec<BString>,
    /// The resulting index — clean stage-0 entries on a clean merge, or with the
    /// unmerged stage 1/2/3 entries applied on conflict. **Not yet written**; the
    /// caller writes it after deciding whether to commit or record merge state.
    pub index: gix::index::File,
    /// The `Auto-merging <path>` / `CONFLICT (<kind>): Merge conflict in <path>`
    /// lines this merge produced, in order, whether or not `show_msgs` let them
    /// be printed.
    ///
    /// They are returned as well as printed because git's decision to show them
    /// is not always taken before the merge: the sequencer computes
    /// `show_output = !is_rebase_i(opts) || !result.clean` *after*
    /// `merge_incore_nonrecursive()` (sequencer.c:783), and `do_merge()` does the
    /// same with `if (ret <= 0) fputs(o.obuf.buf, stdout)` (sequencer.c:4360-4361)
    /// — that is what makes `git rebase -Xours` silent when the option resolves
    /// every hunk and noisy when it does not. Such a caller passes
    /// `show_msgs = false` and prints these itself.
    pub messages: Vec<String>,
    /// The rename limit `diff_warn_rename_limit()` reports after the messages
    /// (merge-ort.c:4890-4891), or `0`: merge-ort's `renames.needed_limit`, for a caller
    /// that prints [`messages`](Self::messages) itself.
    pub needed_rename_limit: usize,
}

/// `merge_switch_to_result()`'s last act: record the merged tree as `AUTO_MERGE`
/// (merge-ort.c:4950, the `write_auto_merge` region).
///
/// git writes it for **every** result merge-ort checks out — clean or
/// conflicted, committed or not — which is why `.git/AUTO_MERGE` survives a
/// successful `git cherry-pick <commit>` and a `git merge` that a refused
/// checkout aborted, and why `git rev-parse AUTO_MERGE` resolves in both. It is
/// removed only by `remove_merge_branch_state()` (branch.c:829) and
/// `sequencer_post_commit_cleanup()`, which is why a merge that goes on to
/// *commit* leaves none.
///
/// One function rather than a `fs::write` at each merge site: git has exactly
/// one, and copies of the same three lines is how most of them came to be
/// missing — `merge`, `pull`, `rebase`, `merge-recursive`, `merge-subtree` and
/// `stash apply` all left the file unwritten while `cherry-pick` wrote it.
///
/// **Called by each merge site rather than from [`three_way_merge`] itself.**
/// This module's tree-merge is used by two kinds of caller: the ones that stand
/// in for merge-ort (`merge`, `pull`, `cherry-pick`, `rebase`'s picks, `stash
/// apply`) and the ones that stand in for something else git implements with
/// `read-tree`/`merge-index` — `git-merge-octopus.sh` above all, which leaves no
/// `AUTO_MERGE` because no merge-ort ever runs. Writing from inside would put
/// the file where git has none. The wrappers also return *before*
/// `merge_switch_to_result()` in cases this port still merges through:
/// `merge_ort_nonrecursive()` short-circuits on `merge_base == merge`
/// ("Already up to date."), which is why a `git stash apply` of an
/// untracked-only stash writes nothing.
///
/// `refs_update_ref(…, "", "AUTO_MERGE", …, REF_NO_DEREF, …)` through
/// [`crate::refstore::state_ref_write`]: the loose root ref file in a files
/// repository, a record in the worktree's stack in a reftable one.
pub fn write_auto_merge(repo: &gix::Repository, tree_id: ObjectId) -> Result<()> {
    crate::refstore::state_ref_write(repo, "AUTO_MERGE", &crate::refstore::StateRef::Object(tree_id), "")
}

/// The paths the index still holds at a non-zero stage, in index order and
/// without repeats — what `append_conflicts_hint()` lists under `# Conflicts:`.
///
/// ```c
/// for (i = 0; i < istate->cache_nr;) {
///         const struct cache_entry *ce = istate->cache[i++];
///         if (ce_stage(ce)) {
///                 strbuf_commented_addf(msgbuf, comment_line_str, "\t%s\n", ce->name);
///                 while (i < istate->cache_nr &&
///                        !strcmp(ce->name, istate->cache[i]->name))
///                         i++;
///         }
/// }
/// ```
///
/// (sequencer.c:721-744.) The list is the **index's**, not the message
/// renderer's, and the two are not the same list: a rename/rename leaves three
/// unmerged paths (the shared source and both destinations) behind one
/// `CONFLICT (rename/rename)` line, and a directory rename leaves the carried
/// file at its *new* name behind a `CONFLICT (file location)` line that names
/// both. Deriving the hint from the printed conflicts — as `rebase` and
/// `cherry-pick` did — therefore wrote a `# Conflicts:` block stock never
/// writes, into `MERGE_MSG`, `rebase-merge/message` and from there into the
/// commit a `--continue` makes.
pub fn unmerged_paths(index: &gix::index::File) -> Vec<BString> {
    let backing = index.path_backing().to_owned();
    let mut paths: Vec<BString> = Vec::new();
    for entry in index.entries() {
        if entry.stage() == gix::index::entry::Stage::Unconflicted {
            continue;
        }
        let path = entry.path_in(&backing).to_owned();
        if paths.last() != Some(&path) {
            paths.push(path);
        }
    }
    paths
}

/// `append_conflicts_hint()` (sequencer.c): append the `Conflicts:` block for
/// `paths` (see [`unmerged_paths`]) to a stopped pick's `MERGE_MSG`.
///
/// ```c
/// if (cleanup_mode == COMMIT_MSG_CLEANUP_SCISSORS) {
///         strbuf_addch(msgbuf, '\n');
///         wt_status_append_cut_line(msgbuf);
///         strbuf_addstr(msgbuf, comment_line_str);
/// }
/// strbuf_addch(msgbuf, '\n');
/// strbuf_commented_addf(msgbuf, comment_line_str, "Conflicts:\n");
/// ```
///
/// Under `--cleanup=scissors` the hint goes below a cut line
/// (`wt_status_append_cut_line()`, wt-status.c), because everything after that
/// line is what the final commit strips. The bare comment string after the cut
/// line is what turns the following `'\n'` into a lone `#` line.
pub fn append_conflicts_hint(msg: &mut Vec<u8>, paths: &[BString], comment: &str, scissors: bool) {
    if scissors {
        msg.push(b'\n');
        for line in [
            "------------------------ >8 ------------------------",
            "Do not modify or remove the line above.",
            "Everything below it will be ignored.",
        ] {
            msg.extend_from_slice(comment.as_bytes());
            msg.push(b' ');
            msg.extend_from_slice(line.as_bytes());
            msg.push(b'\n');
        }
        msg.extend_from_slice(comment.as_bytes());
    }
    msg.push(b'\n');
    msg.extend_from_slice(comment.as_bytes());
    msg.extend_from_slice(b" Conflicts:\n");
    for path in paths {
        msg.extend_from_slice(comment.as_bytes());
        msg.push(b'\t');
        msg.extend_from_slice(path);
        msg.push(b'\n');
    }
}

/// `opts->default_msg_cleanup == COMMIT_MSG_CLEANUP_SCISSORS` as `git_sequencer_config()` leaves
/// it when no `--cleanup` was given: every `commit.cleanup` value is applied in configuration
/// order, an unrecognized one is skipped (git only warns), so the last recognized one wins.
pub fn config_cleanup_is_scissors(repo: &gix::Repository) -> bool {
    let Some(values) = repo.config_snapshot().strings("commit.cleanup") else {
        return false;
    };
    let recognized = ["verbatim", "whitespace", "strip", "scissors"];
    values
        .iter()
        .map(|v| v.to_string())
        .filter(|v| recognized.contains(&v.as_str()))
        .last()
        .is_some_and(|v| v == "scissors")
}

/// Remove the worktree file `path` names, then `rmdir` every directory the
/// removal may have emptied, deepest first.
///
/// `unlink_entry()` (entry.c:592-607) does not stop at the file: it ends in
/// `schedule_dir_for_removal(ce->name, ce_namelen(ce))`, and `unpack_trees()`
/// closes its checkout with `remove_scheduled_dirs()` (unpack-trees.c:470).
/// `do_remove_scheduled_dirs()` (symlinks.c:284-298) walks the scheduled path
/// from the deepest component upwards, `rmdir`-ing each one and stopping at the
/// first that does not go — which is exactly "delete the parents the file was
/// the last thing in". Removing only the file left an empty directory standing
/// where stock leaves nothing: `git merge-recursive main -- main alien` between
/// unrelated roots dropped `src/lib.rs` and kept `src/`.
///
/// The directory the process started in is never removed (symlinks.c:288-291, :303-305);
/// [`crate::worktree::prune_empty_dirs`] compares it by realpath, so a relative work-tree
/// path (`../src` from inside `src`) is recognised as the cwd.
pub fn remove_worktree_entry(repo: &gix::Repository, path: &BStr) {
    let Some(full) = repo.workdir_path(path) else {
        return;
    };
    if std::fs::remove_file(&full).is_err() {
        return;
    }
    let Some(workdir) = repo.workdir() else {
        return;
    };
    crate::worktree::prune_empty_dirs(workdir, &full);
}

/// Three-way merge `ours_tree` and `theirs_tree` against `base_tree`.
///
/// Prints git's `Auto-merging` / `CONFLICT (…)` lines, checks the merged tree out
/// over the changed subset of the worktree, and returns the merged tree plus the
/// (unwritten) index. `old_index` is the pre-merge index, used both to limit the
/// checkout to changed paths and to reuse stat data for unchanged ones.
pub fn three_way_merge(
    repo: &gix::Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    old_index: &gix::index::File,
    labels: gix::merge::blob::builtin_driver::text::Labels<'_>,
    should_interrupt: &AtomicBool,
) -> Result<Applied> {
    three_way_merge_verbose(
        repo,
        base_tree,
        ours_tree,
        theirs_tree,
        old_index,
        labels,
        should_interrupt,
        true,
    )
}

/// [`three_way_merge`] with git's `show_msgs` switch made explicit.
///
/// `merge-ort-wrappers.c` computes `show_msgs = !!opt->verbosity` and passes it
/// to `merge_switch_to_result()`, so a caller that reads `merge.verbosity` (only
/// `git merge` does — the sequencer's picks print unconditionally) can silence
/// the `Auto-merging` / `CONFLICT (…)` block by passing `false`. Everything else
/// — the merged tree, the conflicted index, the worktree update — is unchanged.
#[allow(clippy::too_many_arguments)]
pub fn three_way_merge_verbose(
    repo: &gix::Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    old_index: &gix::index::File,
    labels: gix::merge::blob::builtin_driver::text::Labels<'_>,
    should_interrupt: &AtomicBool,
    show_msgs: bool,
) -> Result<Applied> {
    three_way_merge_with_options(
        repo,
        base_tree,
        ours_tree,
        theirs_tree,
        old_index,
        labels,
        should_interrupt,
        show_msgs,
        &StrategyOptions::default(),
    )
}

/// [`three_way_merge_verbose`] with the `-X`/`--strategy-option` knobs applied.
///
/// `xopts` is the parsed result of git's `parse_merge_opt()`; it decides the
/// blob merge's conflict resolution (`-Xours`/`-Xtheirs`), the diff algorithm,
/// rename detection, `merge.renormalize`, and whether *their* tree and the base
/// are shifted first (`-Xsubtree[=<prefix>]`).
#[allow(clippy::too_many_arguments)]
pub fn three_way_merge_with_options(
    repo: &gix::Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    old_index: &gix::index::File,
    labels: gix::merge::blob::builtin_driver::text::Labels<'_>,
    should_interrupt: &AtomicBool,
    show_msgs: bool,
    xopts: &StrategyOptions,
) -> Result<Applied> {
    three_way_merge_with_options_recursive(
        repo,
        base_tree,
        ours_tree,
        theirs_tree,
        old_index,
        labels,
        should_interrupt,
        show_msgs,
        xopts,
        &[],
        0,
        None,
    )
}

/// [`three_way_merge_with_options`] carrying what the merge-base recursion already had to
/// say, in the same message list as this merge's own — see
/// [`three_way_merge_guarded_recursive`], which is this with the checkout guard armed.
#[allow(clippy::too_many_arguments)]
pub fn three_way_merge_with_options_recursive(
    repo: &gix::Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    old_index: &gix::index::File,
    labels: gix::merge::blob::builtin_driver::text::Labels<'_>,
    should_interrupt: &AtomicBool,
    show_msgs: bool,
    xopts: &StrategyOptions,
    inner: &[crate::merge_msg::Message],
    inner_needed_rename_limit: usize,
    inner_attr_root: Option<Option<ObjectId>>,
) -> Result<Applied> {
    let merged = merge_and_apply(
        repo,
        base_tree,
        ours_tree,
        theirs_tree,
        old_index,
        labels,
        should_interrupt,
        show_msgs,
        xopts,
        None,
        None,
        inner,
        inner_needed_rename_limit,
        inner_attr_root,
    )?;
    let Merged::Applied(applied) = merged else {
        unreachable!("no worktree tree was handed over, so no checkout guard ran")
    };
    Ok(applied)
}

/// [`three_way_merge_with_options`] with git's checkout guard armed.
///
/// `worktree_tree` is the tree the worktree currently holds (`HEAD` for a
/// merge). Before the merged tree is written out, the move from that tree to the
/// merged one is put through [`crate::merge_guard::verify_two_way`] — the
/// `unpack_trees()` pass `merge_switch_to_result()` ends with — so local work
/// the merge would overwrite stops it instead of being lost. Paths outside the
/// merge's footprint are never consulted, so unrelated local edits survive.
#[allow(clippy::too_many_arguments)]
pub fn three_way_merge_guarded(
    repo: &gix::Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    old_index: &gix::index::File,
    labels: gix::merge::blob::builtin_driver::text::Labels<'_>,
    should_interrupt: &AtomicBool,
    show_msgs: bool,
    xopts: &StrategyOptions,
    worktree_tree: ObjectId,
) -> Result<Merged> {
    merge_and_apply(
        repo,
        base_tree,
        ours_tree,
        theirs_tree,
        old_index,
        labels,
        should_interrupt,
        show_msgs,
        xopts,
        Some(worktree_tree),
        None,
        &[],
        0,
        None,
    )
}

/// [`three_way_merge_guarded`] carrying what the merge-base recursion already had to say.
///
/// `inner` are the messages a recursive merge base produced, already prefixed with git's
/// `"  From inner merge:"` — see [`crate::porcelain::merge::virtual_base_tree_reporting`]. They
/// belong in the same list as this merge's own, because merge-ort keeps both in one
/// `opt->priv->conflicts` map keyed by path: the recursion writes into it first and
/// `clear_or_reinit_internal_opts()` leaves it alone between bases (merge-ort.c:766-772), so
/// `merge_display_update_messages()` sorts the paths once and prints each path's messages in the
/// order they were made — the inner merge's before the outer merge's. Passing them here rather
/// than printing them at the call site is what puts them in that order instead of ahead of
/// everything; it also keeps them unprinted when the checkout guard refuses, as git's are.
#[allow(clippy::too_many_arguments)]
pub fn three_way_merge_guarded_recursive(
    repo: &gix::Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    old_index: &gix::index::File,
    labels: gix::merge::blob::builtin_driver::text::Labels<'_>,
    should_interrupt: &AtomicBool,
    show_msgs: bool,
    xopts: &StrategyOptions,
    worktree_tree: ObjectId,
    inner: &[crate::merge_msg::Message],
    inner_needed_rename_limit: usize,
    inner_attr_root: Option<Option<ObjectId>>,
) -> Result<Merged> {
    merge_and_apply(
        repo,
        base_tree,
        ours_tree,
        theirs_tree,
        old_index,
        labels,
        should_interrupt,
        show_msgs,
        xopts,
        Some(worktree_tree),
        None,
        inner,
        inner_needed_rename_limit,
        inner_attr_root,
    )
}

/// [`three_way_merge_verbose`] with git's `--conflict=<style>` applied to the
/// markers this merge writes.
///
/// git threads the style through `ll_merge()`'s `struct ll_merge_options`, where
/// `--conflict=diff3`/`zdiff3` is a per-invocation override of
/// `merge.conflictStyle` — the same knob, one layer up. This is the entry point
/// for the `git checkout -m`/`git switch -m` stash re-apply, which is a real
/// three-way merge and therefore has to mark up in the style the switch asked
/// for; the `<paths>` form of `checkout` merges blob by blob and sets the style
/// on `builtin_driver::text` directly.
///
/// `None` leaves `merge.conflictStyle` alone. `-Xours`/`-Xtheirs` still win over
/// it, as in git: `recursive_variant` resolves conflicting hunks outright, so
/// there are no markers left for a style to shape.
#[allow(clippy::too_many_arguments)]
pub fn three_way_merge_styled(
    repo: &gix::Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    old_index: &gix::index::File,
    labels: gix::merge::blob::builtin_driver::text::Labels<'_>,
    should_interrupt: &AtomicBool,
    show_msgs: bool,
    style: Option<ConflictStyle>,
) -> Result<Applied> {
    let merged = merge_and_apply(
        repo,
        base_tree,
        ours_tree,
        theirs_tree,
        old_index,
        labels,
        should_interrupt,
        show_msgs,
        &StrategyOptions::default(),
        None,
        style,
        &[],
        0,
        None,
    )?;
    let Merged::Applied(applied) = merged else {
        unreachable!("no worktree tree was handed over, so no checkout guard ran")
    };
    Ok(applied)
}

/// `--conflict=<style>` / `merge.conflictStyle` as git spells it. Returns `None`
/// for anything else, which is a caller's error to report.
pub fn conflict_style(name: &str) -> Option<ConflictStyle> {
    Some(match name {
        "merge" => ConflictStyle::Merge,
        "diff3" => ConflictStyle::Diff3,
        "zdiff3" => ConflictStyle::ZealousDiff3,
        _ => return None,
    })
}

/// `git_xmerge_config()`'s `merge.conflictstyle` arm (xdiff-interface.c):
///
/// ```c
/// if (!strcmp(var, "merge.conflictstyle")) {
///         if (!value)
///                 return error(_("'%s' is not a boolean"), var);
///         if (!strcmp(value, "diff3")) …
///         else if (!strcmp(value, "zdiff3")) …
///         else if (!strcmp(value, "merge")) …
///         else
///                 return error(_("unknown style '%s' given for '%s'"), value, var);
/// ```
///
/// It is a *config callback*, so it runs while the configuration is being read —
/// before the options are parsed, before a strategy is chosen and before a byte
/// of output. A negative return from a callback is turned into a second line by
/// `configset_iter()`, which is why the refusal is two lines and names where the
/// value came from:
///
/// ```text
/// error: unknown style 'nonsense' given for 'merge.conflictstyle'
/// fatal: unable to parse 'merge.conflictstyle' from command-line config
/// ```
///
/// (measured against git 2.55.0, exit 128, empty stdout). A value gitoxide
/// silently fell back on instead let `-c merge.conflictStyle=nonsense git merge`
/// perform the whole merge and exit 1.
///
/// Being a callback, it also validates **every** occurrence in configuration
/// order rather than the last-value-wins one, which is why this walks
/// [`crate::config::walk_config`] rather than reading the snapshot.
pub fn validate_conflict_style(repo: &gix::Repository) -> Result<(), crate::default_config::Rejection> {
    use crate::default_config::Rejection;

    for v in crate::config::walk_config(repo) {
        if v.key != "merge.conflictstyle" {
            continue;
        }
        let error = match &v.value {
            // `config_error_nonbool()`'s wording for a valueless `[merge]
            // conflictstyle` line.
            None => format!("'{}' is not a boolean", v.key),
            Some(raw) if conflict_style(raw).is_none() => {
                format!("unknown style '{raw}' given for '{}'", v.key)
            }
            Some(_) => continue,
        };
        return Err(Rejection::Reported {
            errors: vec![error],
            fatal: v.origin.die_linenr(&v.key),
        });
    }
    Ok(())
}

/// `repo.merge_trees()` for the verbs that run merge-ort, with merge-ort's first
/// `git_check_attr()` in front of it.
///
/// `handle_content_merge()` calls `ll_merge()` for every blob both sides changed, and the
/// attribute lookup there runs `compute_default_attr_source()`: an `--attr-source` (or
/// `GIT_ATTR_SOURCE`) naming nothing resolvable is `die(_("bad --attr-source or
/// GIT_ATTR_SOURCE"))` (attr.c:1201-1228). That happens while the merge is still collecting,
/// before it writes a blob, a tree or a message, so nothing of the merge may reach the object
/// store. gix writes the merged blob as it merges, hence the dry run: when the source is bad the
/// merge is first run against an in-memory object store, and a content merge in it is the fatal.
/// A merge with no content to merge goes on to run for real.
pub(crate) fn merge_trees<'r>(
    repo: &'r gix::Repository,
    base: impl AsRef<gix::hash::oid>,
    ours: impl AsRef<gix::hash::oid>,
    theirs: impl AsRef<gix::hash::oid>,
    labels: gix::merge::blob::builtin_driver::text::Labels<'_>,
    options: gix::merge::tree::Options,
) -> Result<gix::merge::tree::Outcome<'r>> {
    if let Some(message) = crate::porcelain::bad_default_attr_source(repo) {
        let scratch = repo.clone().with_object_memory();
        let dry = scratch.merge_trees(base.as_ref(), ours.as_ref(), theirs.as_ref(), labels, options.clone())?;
        if crate::merge_msg::runs_content_merge(&dry.conflicts) {
            return Err(crate::fatal::die(message.to_owned()));
        }
    }
    Ok(repo.merge_trees(base, ours, theirs, labels, options)?)
}

/// The shared body: merge the trees, report, then (unless the guard refuses)
/// move the worktree and index onto the result.
#[allow(clippy::too_many_arguments)]
fn merge_and_apply(
    repo: &gix::Repository,
    base_tree: ObjectId,
    ours_tree: ObjectId,
    theirs_tree: ObjectId,
    old_index: &gix::index::File,
    labels: gix::merge::blob::builtin_driver::text::Labels<'_>,
    should_interrupt: &AtomicBool,
    show_msgs: bool,
    xopts: &StrategyOptions,
    guard: Option<ObjectId>,
    // `--conflict=<style>`: the per-invocation override of
    // `merge.conflictStyle`, or `None` to leave the configured style alone.
    style: Option<ConflictStyle>,
    // Messages a recursive merge base already made, to be printed alongside this merge's own;
    // empty for every merge that had a single base or was not asked to report the recursion.
    inner: &[crate::merge_msg::Message],
    // The `renames.needed_limit` those recursive merges left, `0` without them.
    inner_needed_rename_limit: usize,
    // The root `.gitattributes` those recursive merges left attr.c's stack built with, if they
    // renormalized and asked for attributes; this merge converts with it rather than building its
    // own (attr.c:910-913, 982-1006).
    inner_attr_root: Option<Option<ObjectId>>,
) -> Result<Merged> {
    // `merge_ort_nonrecursive_internal()` (merge-ort.c) shifts *their* tree and
    // the merge base to match the shape of *our* tree, before any merge info is
    // collected — the merged tree therefore comes out in our shape.
    let (base_tree, theirs_tree) = match &xopts.subtree_shift {
        Some(prefix) => (
            shift_tree_object(repo, ours_tree, base_tree, prefix.as_ref())?,
            shift_tree_object(repo, ours_tree, theirs_tree, prefix.as_ref())?,
        ),
        None => (base_tree, theirs_tree),
    };

    let renormalized = renormalized_repo(repo, xopts)?;
    let repo = renormalized.as_ref().unwrap_or(repo);

    // `opt->branch1`/`opt->branch2`, needed again below to attribute a
    // conflicting path to the operand git names it after. `Labels` borrows, and
    // the merge call consumes it, so take owned copies first.
    let label1 = labels.current.unwrap_or_default().to_string();
    let label2 = labels.other.unwrap_or_default().to_string();

    let mut merge = merge_trees(
        repo,
        base_tree,
        ours_tree,
        theirs_tree,
        labels,
        // `git merge` and every sequencer verb that reaches here go through
        // `init_ui_merge_options()`, so `diff.algorithm` applies.
        tree_merge_options(repo, xopts, style, true)?.with_renormalize_attr_root(inner_attr_root),
    )?;
    let tree_id = merge.tree.write()?.detach();

    // git's merge-ort emits an `Auto-merging <path>` line for every blob merge it
    // actually runs, then the conflict notice for each class it could not
    // resolve. The lines are collected rather than printed here because merge-ort
    // collects them too — `path_msg()` appends to `opt->priv->output` and only
    // `merge_display_update_messages()` flushes it, which
    // `merge_switch_to_result()` reaches *after* its checkout.
    //
    // Rendering runs through [`crate::merge_msg`], shared with `merge-tree`,
    // `merge-recursive` and `merge-subtree`, in its permissive mode: this caller
    // has a worktree to move, so a class whose git text is not ported degrades to
    // the plain content notice rather than aborting a merge that already happened.
    let unresolved = gix::merge::tree::TreatAsUnresolved::git();
    let conflicts: Vec<BString> = merge
        .conflicts
        .iter()
        .filter(|c| c.is_unresolved(unresolved))
        .map(crate::merge_msg::conflict_location)
        .collect();
    // Operand 1 is *our* tree as merged, not as spelled: `-Xsubtree` shifts the
    // other two onto its shape, so this is the tree the conflicts are reported
    // against.
    let mut rendered = crate::merge_msg::render(
        repo,
        &merge.conflicts,
        &label1,
        &label2,
        crate::merge_msg::Operand1::Tree(ours_tree),
        unresolved,
        crate::merge_msg::Strictness::Approximate,
    )?;
    if !inner.is_empty() {
        // `merge_display_update_messages()` sorts the *paths* once and then prints each path's
        // list in the order `path_msg()` appended to it (merge-ort.c:4830-4875). The recursion
        // appended first, into the same map, so a stable sort of `inner ++ outer` by primary
        // path is that order exactly: one interleaved run per path, inner lines ahead of the
        // outer lines for the same path.
        let mut combined = inner.to_vec();
        combined.append(&mut rendered);
        combined.sort_by(|a, b| a.paths[0].cmp(&b.paths[0]));
        rendered = combined;
    }
    let messages: Vec<String> = rendered
        .into_iter()
        // These are printed with `println!`, so drop the newline git's `puts()` adds.
        .map(|m| m.text.trim_end_matches('\n').to_owned())
        .collect();

    // `merge_switch_to_result()` ends in `checkout()`, an `unpack_trees()` from
    // the worktree's current tree to the merged one — which refuses rather than
    // overwrite local work on any path the merge touches. A refused checkout
    // `return`s straight away, so the collected messages are never displayed: the
    // merge did not happen, and saying `Auto-merging f` before `Aborting` would
    // claim it did.
    let mut attr_root = merge.renormalize_attr_root;
    if let Some(worktree_tree) = guard {
        let clobber = match renormalizes(repo) {
            true => {
                let (clobber, compared) =
                    crate::merge_guard::verify_two_way_checkout_direction(repo, worktree_tree, tree_id, old_index, attr_root)?;
                // The stack a comparison built there is the one `check_updates()` keeps.
                if compared && attr_root.is_none() {
                    attr_root = Some(index_attr_root(old_index));
                }
                clobber
            }
            false => crate::merge_guard::verify_two_way(repo, worktree_tree, tree_id, old_index)?,
        };
        if !clobber.is_empty() {
            return Ok(Merged::Refused(clobber));
        }
    }

    if show_msgs {
        for line in &messages {
            println!("{line}");
        }
        // `merge_display_update_messages()` ends in
        //
        // ```c
        // /* Also include needed rename limit adjustment now */
        // diff_warn_rename_limit("merge.renamelimit",
        //                        opti->renames.needed_limit, 0);
        // ```
        //
        // (merge-ort.c:4879-4881), and `diff_warn_rename_limit()` opens with a
        // bare `fflush(stdout)` *before* it decides whether it has anything to
        // warn about (diff.c:7038-7049). So every merge-ort merge that displays
        // its messages flushes stdout right here, whatever the rename limit was.
        //
        // That incidental flush is what orders `git merge 2>&1 | …` for stock:
        // without it the `Auto-merging`/`CONFLICT` block sits in the stdio
        // buffer until `exit()` and every stderr line — `Recorded preimage for
        // '<path>'` (rerere.c), `Automatic merge went well; stopped before
        // committing as requested` (builtin/merge.c:1869) — overtakes it.
        // [`crate::cstdio`] models that buffer, so it has to model the flush.
        crate::cstdio::flush();
        // `renames.needed_limit` only ever grows while merge-ort recurses into virtual
        // merge bases (merge-ort.c:3472-3473), so the warning names the larger.
        gix::diff::diffcore_rename::Warnings {
            needed_rename_limit: merge.needed_rename_limit.max(inner_needed_rename_limit),
            degraded_cc_to_c: false,
        }
        .emit("merge.renamelimit");
    }

    let mut index = update_worktree_to_tree(
        repo,
        old_index,
        tree_id,
        &conflicts,
        attr_root,
        should_interrupt,
    )?;
    // `checkout()`'s `unpack_trees()` succeeded (merge-ort.c:4643), which marks the index
    // `updated_workdir` (unpack-trees.c:2096) for the `post-index-change` hook its writer runs.
    crate::index_racy::mark_updated_workdir();
    crate::unpack_sparse::check_updates();
    // Every merge-shaped verb — `merge` and its strategies, `pull`, `am`, `rebase`,
    // `cherry-pick`, `revert`, `stash apply`, `checkout`'s autostash — reaches its
    // finished index through this one function and then writes it, so this is where
    // git's parting `cache_tree_update(&o->internal.result, WRITE_TREE_SILENT |
    // WRITE_TREE_REPAIR)` belongs (unpack-trees.c:2088-2092). Doing it here rather
    // than at each writer is what keeps the twelve of them from drifting apart.
    //
    // It runs on the **clean** result, before the conflict entries are applied,
    // because that is where git's runs. `merge_switch_to_result()` does the two in
    // this order (merge-ort.c):
    //
    // 1. `checkout(opt, head, result->tree)` — an `unpack_trees()` onto the
    //    as-merged-as-possible tree, whose tail is the `cache_tree_update()` above.
    //    Every path is stage 0 at that moment, so `verify_cache()` passes and the
    //    extension is rebuilt in full, *including nodes for directories the
    //    pre-merge index did not have*.
    // 2. `record_conflicted_index_entries()` — which swaps each conflicted path's
    //    stage-0 entry for its stage 1/2/3 ones and ends with
    //    `remove_marked_cache_entries(index, 1)` (merge-ort.c:4509), the `1` being
    //    `invalidate_cache_tree`: each removed path is invalidated on its way out.
    //
    // Running the repair *after* the conflicts instead made it a no-op —
    // `verify_cache()` refuses an unmerged entry (cache-tree.c:218-234) and
    // `cache_tree_update()` returns before touching `istate->cache_tree` — so all
    // that survived was whatever the pre-merge index carried. A conflicting
    // `git rebase --onto alien main~1` between unrelated roots showed the gap: the
    // merged tree adds `src/`, which the `alien` index has no node for, so stock's
    // `TREE:15(<root>=-1/1 src=-1/0)` came out as `TREE:6(<root>=-1/0)`.
    crate::porcelain::write_tree::carry_and_repair_cache_tree(repo, old_index, &mut index);
    if !conflicts.is_empty() {
        merge.index_changed_after_applying_conflicts(
            &mut index,
            unresolved,
            gix::merge::tree::apply_index_entries::RemovalMode::Prune,
        );
        // `remove_marked_cache_entries(index, 1)`: the stage-0 entry each
        // conflicted path had is gone, and its node — and every node above it —
        // goes invalid with it.
        for path in unmerged_paths(&index) {
            index.invalidate_path_in_tree(path.as_ref());
        }
        crate::porcelain::write_tree::prepare_offset_table(repo, &mut index);
    }

    Ok(Merged::Applied(Applied {
        tree_id,
        conflicts,
        index,
        messages,
        needed_rename_limit: merge.needed_rename_limit.max(inner_needed_rename_limit),
    }))
}


/// Check out `new_tree_id` over the worktree, touching only entries that differ
/// from `old`, deleting worktree files the new tree drops, and returning the
/// target index (with fresh stats, **unwritten**).
///
/// `conflicts` are the paths `record_conflicted_index_entries()` turns into stages afterwards.
/// `attr_root` is the root `.gitattributes` a renormalizing merge left attr.c's stack built with
/// (see [`gix::merge::tree::Outcome::renormalize_attr_root`]).
fn update_worktree_to_tree(
    repo: &gix::Repository,
    old: &gix::index::File,
    new_tree_id: ObjectId,
    conflicts: &[BString],
    attr_root: Option<Option<ObjectId>>,
    should_interrupt: &AtomicBool,
) -> Result<gix::index::File> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| anyhow!("bare repository has no worktree to update"))?
        .to_owned();

    let mut old_map: HashMap<BString, (ObjectId, Mode, Stat)> =
        HashMap::with_capacity(old.entries().len());
    {
        let backing = old.path_backing();
        for e in old.entries() {
            old_map.insert(e.path_in(backing).to_owned(), (e.id, e.mode, e.stat));
        }
    }

    let mut new_index = repo.index_from_tree(&new_tree_id)?;
    // Check out only the entries that actually changed from the old index.
    let mut subset = repo.index_from_tree(&new_tree_id)?;
    subset.remove_entries(|_, path, entry| match old_map.get(&path.to_owned()) {
        Some((oid, mode, _)) => *oid == entry.id && *mode == entry.mode,
        None => false,
    });

    let new_paths: HashSet<BString> = {
        let backing = new_index.path_backing();
        new_index
            .entries()
            .iter()
            .map(|e| e.path_in(backing).to_owned())
            .collect()
    };
    let mut removals: Vec<BString> = {
        let backing = old.path_backing();
        old.entries()
            .iter()
            .map(|e| e.path_in(backing).to_owned())
            .filter(|p| !new_paths.contains(p))
            .collect()
    };

    let sparse = crate::unpack_sparse::SparseCheckout::begin(repo, true, unpack_opts());
    let sparse_result = sparse_checkout_update(
        repo,
        sparse.as_ref(),
        old,
        &new_index,
        new_tree_id,
        conflicts,
        &old_map,
        &mut subset,
        &mut removals,
    )?;

    // `check_updates()` unlinks every `CE_WT_REMOVE` entry, files tracked before the merge but
    // absent from the new tree, before it writes anything (unpack-trees.c:462-470), so a
    // `.gitattributes` the merge drops is gone by the time the checkout reads attributes.
    for path in &removals {
        remove_worktree_entry(repo, path.as_ref());
    }

    let opts = check_updates_options(repo, &new_index, attr_root)?;
    let odb = repo.objects.clone().into_arc()?;
    let discard_files = gix::progress::Discard;
    let discard_bytes = gix::progress::Discard;
    crate::worktree::checkout_subset(
        &mut subset,
        workdir.as_path(),
        odb,
        &discard_files,
        &discard_bytes,
        should_interrupt,
        opts,
    )?;

    // Backfill stats: from the just-checked-out subset for changed paths, or from
    // the old index for entries left unchanged.
    // The id and mode ride along with the stat: a stat may only be stamped on an entry that
    // records the *same content that was written*. Stamping it unconditionally is how an entry
    // ends up naming one blob while carrying another file's stat, which makes a real difference
    // invisible to `status`, `diff` and `add` — git's own rule is the same (`ce_mark_uptodate()`
    // is reached only for the entry `checkout_entry()` just wrote).
    let subset_stats: HashMap<BString, (ObjectId, Mode, Stat)> = {
        let backing = subset.path_backing();
        subset
            .entries()
            .iter()
            .map(|e| (e.path_in(backing).to_owned(), (e.id, e.mode, e.stat)))
            .collect()
    };
    {
        let backing = new_index.path_backing().to_owned();
        for e in new_index.entries_mut() {
            let path = e.path_in(&backing).to_owned();
            if let Some((_, _, stat)) =
                subset_stats.get(&path).filter(|(id, mode, _)| *id == e.id && *mode == e.mode)
            {
                e.stat = *stat;
            } else if let Some((oid, mode, stat)) = old_map.get(&path) {
                if *oid == e.id && *mode == e.mode {
                    e.stat = *stat;
                }
            }
        }
    }
    // And the up-to-date marks with them: `keep_entry()` adds the source index's own entry,
    // flags and all, and `checkout_entry()` marks what it writes (`ce_mark_uptodate()`). An
    // entry the refresh before the merge verified is not racily clean in the index the merge
    // writes, and must not become a stand-in in a split index.
    {
        use gix::index::entry::Flags;
        let verified: HashSet<BString> = {
            let backing = old.path_backing();
            old.entries()
                .iter()
                .filter(|e| e.flags.contains(Flags::UPTODATE) && e.stage_raw() == 0)
                .map(|e| e.path_in(backing).to_owned())
                .collect()
        };
        let skipped: HashSet<BString> = {
            let backing = old.path_backing();
            old.entries()
                .iter()
                .filter(|e| e.flags.contains(Flags::SKIP_WORKTREE) && e.stage_raw() == 0)
                .map(|e| e.path_in(backing).to_owned())
                .collect()
        };
        let sparse = crate::merge_guard::sparse_patterns(repo).is_some();
        let backing = new_index.path_backing().to_owned();
        for e in new_index.entries_mut() {
            let path = e.path_in(&backing).to_owned();
            let kept = old_map.get(&path).is_some_and(|(id, mode, _)| *id == e.id && *mode == e.mode);
            if kept && verified.contains(&path) {
                e.flags.insert(Flags::UPTODATE);
            }
            // `keep_entry()` keeps the entry's `CE_SKIP_WORKTREE` too, and outside a sparse
            // checkout so does `merged_entry()`, which migrates it from the entry it replaces
            // (unpack-trees.c:2616-2617) with no `apply_sparse_checkout()` after it (:1931-1932).
            if skipped.contains(&path) && (kept || !sparse) {
                e.flags.insert(Flags::SKIP_WORKTREE | Flags::EXTENDED);
            }
        }
    }
    // In a sparse checkout every entry's bit is the sparse loops' verdict.
    if let Some(result) = &sparse_result {
        crate::unpack_sparse::carry_skip_worktree_bits(result, &mut new_index);
    }
    crate::worktree::carry_written_stat(&subset, &mut new_index);

    new_index.remove_tree();
    // merge-ort's `checkout()` runs `unpack_trees()` with `src_index == dst_index`, so the
    // result keeps the source index's timestamp and shared half (unpack-trees.c:1941-1957),
    // and `merged_entry()`'s fresh entries stand on no shared entry. Without this every
    // merge-shaped verb wrote a split index back whole.
    new_index.inherit_split_index(old);
    new_index.unshare_entries_built_from_trees(old);
    // A sparse index stays collapsed through the merge, its sparse directories carried onto
    // the merged tree's.
    new_index.inherit_sparse_index(old);
    crate::sparse_index::retarget_virtual_sparse_dirs(repo, &mut new_index, new_tree_id);
    Ok(new_index)
}

/// The checkout options of the `check_updates()` an `unpack_trees()` onto `result` ends in,
/// writing over an existing worktree.
///
/// `check_updates()` reads attributes with `GIT_ATTR_CHECKOUT` (unpack-trees.c:456): from the
/// index being checked out, `o->result` (unpack-trees.c:438), and else from the worktree
/// (attr.c:852-855). That index is the whole target tree, not the subset of it a caller writes.
/// `attr_root` is the root `.gitattributes` a renormalizing merge left attr.c's stack built with
/// ([`gix::merge::tree::Outcome::renormalize_attr_root`]), `None` for every other unpack.
pub(crate) fn check_updates_options(
    repo: &gix::Repository,
    result: &gix::index::State,
    attr_root: Option<Option<ObjectId>>,
) -> Result<gix::worktree::state::checkout::Options> {
    let mut opts =
        repo.checkout_options(gix::worktree::stack::state::attributes::Source::IdMappingThenWorktree)?;
    opts.destination_is_initially_empty = false;
    opts.overwrite_existing = true;
    opts.attribute_id_mappings = Some(checkout_attribute_files(result, opts.fs.ignore_case, attr_root));
    Ok(opts)
}

/// The attribute stack `GIT_ATTR_CHECKOUT` reads for `index`: its `.gitattributes` and then the
/// worktree's (attr.c:852-855), with the root frame `attr_root` as [`checkout_attribute_files`]
/// takes it.
pub(crate) fn checkout_attribute_stack(
    repo: &gix::Repository,
    index: &gix::index::State,
    attr_root: Option<Option<ObjectId>>,
) -> Result<gix::worktree::Stack> {
    let mut stack =
        repo.attributes_only(index, gix::worktree::stack::state::attributes::Source::IdMappingThenWorktree)?;
    let ignore_case = repo.config_snapshot().boolean("core.ignoreCase").unwrap_or(false);
    stack.set_id_mappings(checkout_attribute_files(index, ignore_case, attr_root));
    Ok((*stack).clone())
}

/// The root frame `bootstrap_attr_stack()` builds from `index` under `GIT_ATTR_CHECKOUT`: its
/// `.gitattributes`, or `None` for the worktree's (attr.c:936-938, 852-855).
pub(crate) fn index_attr_root(index: &gix::index::State) -> Option<ObjectId> {
    checkout_attribute_files(index, false, None)
        .into_iter()
        .find(|(path, _)| path.as_slice() == b".gitattributes")
        .map(|(_, id)| id)
}

/// Whether the merge `repo` runs renormalizes: `merge.renormalize`, which `-X[no-]renormalize`
/// has already overridden (see [`with_renormalize`]).
pub(crate) fn renormalizes(repo: &gix::Repository) -> bool {
    repo.config_snapshot().boolean("merge.renormalize").unwrap_or(false)
}

/// The `.gitattributes` blobs a checkout of `index` reads attributes from, sorted by path.
///
/// `read_attr_from_index()` reads `index` (attr.c:823-839), whose `.gitattributes` entries are
/// selected as `id_mappings_from_index()` selects them. Its root frame is the exception when a
/// merge renormalized and asked for attributes: `attr_root` was built then, and with the direction
/// still `GIT_ATTR_CHECKOUT` neither `git_attr_set_direction()` (attr.c:682-691) nor
/// `prepare_attr_stack()`, which never pops the root (attr.c:982-1006), rebuilds it. `Some(None)`
/// is a root read from the worktree, which no mapping leaves the stack to do.
fn checkout_attribute_files(
    index: &gix::index::State,
    ignore_case: bool,
    attr_root: Option<Option<ObjectId>>,
) -> Vec<(BString, ObjectId)> {
    const NAME: &[u8] = b".gitattributes";
    let backing = index.path_backing();
    let mut files: Vec<(BString, ObjectId)> = index
        .entries()
        .iter()
        .filter(|e| e.mode == Mode::FILE && matches!(e.stage_raw(), 0 | 2))
        .filter_map(|e| {
            let path = e.path_in(backing);
            let basename = path.rfind_byte(b'/').map_or(&path[..], |pos| &path[pos + 1..]);
            let is_attributes = match ignore_case {
                true => basename.eq_ignore_ascii_case(NAME),
                false => basename == NAME,
            };
            is_attributes.then(|| (path.to_owned(), e.id))
        })
        .collect();
    if let Some(root) = attr_root {
        files.retain(|(path, _)| path.as_slice() != NAME);
        if let Some(id) = root {
            files.push((NAME.into(), id));
            files.sort_by(|a, b| a.0.cmp(&b.0));
        }
    }
    files
}

/// The options of the `unpack_trees()` merge-ort's `checkout()` and `checkout_fast_forward()`
/// run, as far as its sparse loops read them: `setup_unpack_trees_porcelain(&opts, "merge")`
/// (merge-ort.c:4618, merge.c:101), and no `o->reset`, `o->quiet` or `o->preserve_ignored`
/// (merge-ort.c:4632-4635; the sequencer passes `checkout_fast_forward()` `overwrite_ignore`, merge.c:91).
pub(crate) fn unpack_opts() -> crate::unpack_sparse::Opts {
    crate::unpack_sparse::Opts {
        porcelain: true,
        ..Default::default()
    }
}

/// The sparse half of the `unpack_trees()` merge-ort's `checkout()` runs (merge-ort.c:4611-4645)
/// and `checkout_fast_forward()` alike: with the porcelain messages installed, in a sparse
/// checkout its sparse loops settle the result before anything is written or removed
/// (unpack-trees.c:1931-1936, :2035-2075). The entries the merge keeps carry the source entry's
/// stat into them, which `verify_uptodate_sparse()` compares against the file.
///
/// `sparse` is the pattern list the unpack loaded ([`crate::unpack_sparse::SparseCheckout::begin`]
/// with [`unpack_opts`]), which `unpack_trees()` does before its merge function looks at a single
/// entry (unpack-trees.c:1931-1936). `subset` holds the entries the checkout is to write and
/// `removals` the paths it is to unlink; both are narrowed to what `apply_sparse_checkout()`
/// left. `None` is `o->skip_sparse_checkout`, both left alone; otherwise the result whose
/// skip-worktree bits the new index takes ([`crate::unpack_sparse::carry_skip_worktree_bits`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn sparse_checkout_update(
    repo: &gix::Repository,
    sparse: Option<&crate::unpack_sparse::SparseCheckout>,
    old: &gix::index::File,
    new_index: &gix::index::File,
    new_tree_id: ObjectId,
    conflicts: &[BString],
    old_map: &HashMap<BString, (ObjectId, Mode, Stat)>,
    subset: &mut gix::index::File,
    removals: &mut Vec<BString>,
) -> Result<Option<gix::index::State>> {
    Ok(match sparse {
        Some(sparse) => {
            let mut result: gix::index::State = (**new_index).clone();
            {
                let backing = result.path_backing().to_owned();
                for e in result.entries_mut() {
                    if let Some((oid, mode, stat)) = old_map.get(e.path_in(&backing)) {
                        if *oid == e.id && *mode == e.mode {
                            e.stat = *stat;
                        }
                    }
                }
            }
            let mut update: std::collections::BTreeSet<BString> = {
                let backing = subset.path_backing();
                subset.entries().iter().map(|e| e.path_in(backing).to_owned()).collect()
            };
            let mut remove: std::collections::BTreeSet<BString> = removals.iter().cloned().collect();
            sparse.apply(repo, old, &mut result, &mut update, &mut remove)?;
            // `record_conflicted_index_entries()` (merge-ort.c:4714-4726): "Clean paths with
            // CE_SKIP_WORKTREE set will not be written to the working tree by the
            // unpack_trees() call in checkout() [...] Thus, we need override the
            // CE_SKIP_WORKTREE bit and manually write those files to the working disk here."
            {
                let backing = result.path_backing();
                for e in result.entries() {
                    let path = e.path_in(backing);
                    if e.flags.contains(gix::index::entry::Flags::SKIP_WORKTREE)
                        && conflicts.iter().any(|c| c.as_slice() == path.as_bytes())
                    {
                        update.insert(path.to_owned());
                    }
                }
            }
            *subset = repo.index_from_tree(&new_tree_id)?;
            subset.remove_entries(|_, path, _| !update.contains(path));
            *removals = remove.into_iter().collect();
            Some(result)
        }
        None => None,
    })
}

// ---------------------------------------------------------------------------
// `-X` / `--strategy-option` — a port of merge-ort's `parse_merge_opt()`
// ---------------------------------------------------------------------------

/// merge-ort's `recursive_variant`: which side wins a conflicting hunk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Variant {
    /// `-Xours`.
    Ours,
    /// `-Xtheirs`.
    Theirs,
}

/// The subset of merge-ort's `struct merge_options` that `-X` can reach.
///
/// Each field is `None`/`0` when no `-X` set it, in which case the repository
/// configuration decides, exactly as in git.
#[derive(Clone, Debug, Default)]
pub struct StrategyOptions {
    /// `-Xours` / `-Xtheirs`.
    pub variant: Option<Variant>,
    /// `-Xsubtree` (an empty prefix — shift automatically) or
    /// `-Xsubtree=<prefix>` (shift by the named prefix).
    pub subtree_shift: Option<BString>,
    /// `-Xhistogram` / `-Xdiff-algorithm=<algo>`.
    pub diff_algorithm: Option<Algorithm>,
    /// `-Xrenormalize` / `-Xno-renormalize`.
    pub renormalize: Option<bool>,
    /// `-Xno-renames` / `-Xfind-renames[=<n>]` / `-Xrename-threshold=<n>`.
    pub detect_renames: Option<bool>,
    /// `opt->xdl_opts & XDF_WHITESPACE_FLAGS` — the `-Xignore-*-space*` /
    /// `-Xignore-cr-at-eol` family. `parse_merge_opt()` ORs each into the same
    /// word (merge-ort.c:5567-5574), so more than one can be in force; which one
    /// then decides is `crate::merge_ws::canonicalize_for`'s job.
    pub xdl_opts: u32,
    /// merge-ort's `rename_score`, on git's `0..=MAX_SCORE` scale. `0` means
    /// "unset", which diffcore reads as `DEFAULT_RENAME_SCORE` (50%).
    pub rename_score: u32,
}

/// git's `#define MAX_SCORE 60000.0` (diffcore.h) — a rename score of
/// `MAX_SCORE` is a 100% similarity requirement.
const MAX_SCORE: f64 = 60000.0;

/// git's `DEFAULT_RENAME_SCORE` (diffcore.h), the similarity `diffcore_rename()`
/// falls back to when `rename_score` is left at 0.
const DEFAULT_RENAME_SCORE: f64 = 30000.0;

/// Why a `-X <value>` did not take effect.
///
/// Every branch of `parse_merge_opt()` (merge-ort.c:5541-5598) is honoured here,
/// so git's own refusal is the only way to fail.
#[derive(Debug)]
pub enum StrategyOptionError {
    /// git's own `parse_merge_opt()` rejects it.
    Unknown(String),
}

impl std::fmt::Display for StrategyOptionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // `die(_("unknown strategy option: -X%s"), …)` in builtin/merge.c.
            StrategyOptionError::Unknown(spec) => write!(f, "unknown strategy option: -X{spec}"),
        }
    }
}

impl StrategyOptions {
    /// Apply every `-X <value>` in order, as `try_merge_strategy()` does.
    pub fn parse(specs: &[String]) -> std::result::Result<Self, StrategyOptionError> {
        Self::parse_from(Self::default(), specs)
    }

    /// [`parse`](Self::parse) on top of a seed the strategy already set.
    ///
    /// `try_merge_strategy()` assigns `o.subtree_shift = ""` for `-s subtree`
    /// *before* the `for (x = 0; x < xopts.nr; x++) parse_merge_opt(…)` loop
    /// (builtin/merge.c:815-822), so `-s subtree -Xsubtree=<prefix>` ends up with
    /// the explicit prefix rather than the automatic shift.
    pub fn parse_from(
        seed: Self,
        specs: &[String],
    ) -> std::result::Result<Self, StrategyOptionError> {
        let mut out = seed;
        for spec in specs {
            out.apply(spec)?;
        }
        Ok(out)
    }

    /// One `parse_merge_opt()` call (merge-ort.c), kept in the C's branch order.
    fn apply(&mut self, s: &str) -> std::result::Result<(), StrategyOptionError> {
        let unknown = || StrategyOptionError::Unknown(s.to_owned());

        if s.is_empty() {
            return Err(unknown());
        } else if s == "ours" {
            self.variant = Some(Variant::Ours);
        } else if s == "theirs" {
            self.variant = Some(Variant::Theirs);
        } else if s == "subtree" {
            self.subtree_shift = Some(BString::default());
        } else if let Some(arg) = s.strip_prefix("subtree=") {
            self.subtree_shift = Some(BString::from(arg));
        } else if s == "patience" {
            self.diff_algorithm = Some(Algorithm::Patience);
        } else if s == "histogram" {
            self.diff_algorithm = Some(Algorithm::Histogram);
        } else if let Some(arg) = s.strip_prefix("diff-algorithm=") {
            match parse_algorithm_value(arg) {
                Some(algo) => self.diff_algorithm = Some(algo),
                None => return Err(unknown()),
            }
        } else if s == "ignore-space-change" {
            self.xdl_opts |= crate::merge_ws::XDF_IGNORE_WHITESPACE_CHANGE;
        } else if s == "ignore-all-space" {
            self.xdl_opts |= crate::merge_ws::XDF_IGNORE_WHITESPACE;
        } else if s == "ignore-space-at-eol" {
            self.xdl_opts |= crate::merge_ws::XDF_IGNORE_WHITESPACE_AT_EOL;
        } else if s == "ignore-cr-at-eol" {
            self.xdl_opts |= crate::merge_ws::XDF_IGNORE_CR_AT_EOL;
        } else if s == "renormalize" {
            self.renormalize = Some(true);
        } else if s == "no-renormalize" {
            self.renormalize = Some(false);
        } else if s == "no-renames" {
            self.detect_renames = Some(false);
        } else if s == "find-renames" {
            self.detect_renames = Some(true);
            self.rename_score = 0;
        } else if let Some(arg) = s
            .strip_prefix("find-renames=")
            .or_else(|| s.strip_prefix("rename-threshold="))
        {
            let (score, consumed) = parse_rename_score(arg.as_bytes());
            if consumed != arg.len() {
                return Err(unknown());
            }
            self.rename_score = score;
            self.detect_renames = Some(true);
        } else {
            return Err(unknown());
        }
        Ok(())
    }
}

/// `parse_algorithm_value()` (diff.c). `None` is git's `-1`, the value it
/// rejects; every name it accepts maps onto a `gix-imara-diff` algorithm.
fn parse_algorithm_value(value: &str) -> Option<Algorithm> {
    if value.eq_ignore_ascii_case("myers") || value.eq_ignore_ascii_case("default") {
        Some(Algorithm::Myers)
    } else if value.eq_ignore_ascii_case("minimal") {
        Some(Algorithm::MyersMinimal)
    } else if value.eq_ignore_ascii_case("patience") {
        Some(Algorithm::Patience)
    } else if value.eq_ignore_ascii_case("histogram") {
        Some(Algorithm::Histogram)
    } else {
        None
    }
}

/// `parse_rename_score()` (diff.c:6344-6377, v2.55.0): read `<num>[.<frac>][%]`
/// and scale it onto git's `MAX_SCORE`. Returns the score and how many bytes
/// were consumed, since the caller rejects trailing garbage.
///
/// The scale is a power of ten counted over **every** digit, which is what makes
/// an unsuffixed number a fraction with the point in front of it: `40` is `.40`,
/// `055` is `.055`, `100` is `.100`. A `.` restarts the count — `scale = 1` in
/// the C's own `if ( !dot && ch == '.' )` arm — so the digits before the point
/// stop counting and `0.6` is `.6`, not `.06`.
pub(crate) fn parse_rename_score(cp: &[u8]) -> (u32, usize) {
    let (mut num, mut scale) = (0u64, 1u64);
    let mut dot = false;
    let mut at = 0usize;
    loop {
        match cp.get(at) {
            Some(b'.') if !dot => {
                scale = 1;
                at += 1;
                dot = true;
            }
            Some(b'%') => {
                scale = if dot { scale * 100 } else { 100 };
                at += 1; // `%` is always at the end
                break;
            }
            Some(c @ b'0'..=b'9') => {
                if scale < 100_000 {
                    scale *= 10;
                    num = num * 10 + u64::from(c - b'0');
                }
                at += 1;
            }
            _ => break,
        }
    }
    let score = if num >= scale {
        MAX_SCORE
    } else {
        MAX_SCORE * num as f64 / scale as f64
    };
    (score as u32, at)
}

/// `-Xrenormalize`/`-Xno-renormalize` override the `merge.renormalize` config
/// that decides the blob pipeline mode, which `Repository::merge_resource_cache`
/// reads from the repository — so the override goes into an in-memory config
/// layer on a private clone of the repo. `None` means there was nothing to
/// override and the caller's own repo stands.
pub(crate) fn renormalized_repo(
    repo: &gix::Repository,
    xopts: &StrategyOptions,
) -> Result<Option<gix::Repository>> {
    with_renormalize(repo, xopts.renormalize)
}

/// [`renormalized_repo`] for a verb with its own `-X` parser: `renormalize` is `-Xrenormalize`
/// (`Some(true)`) or `-Xno-renormalize` (`Some(false)`), the later one winning (merge-ort.c:5585-5588).
pub(crate) fn with_renormalize(repo: &gix::Repository, renormalize: Option<bool>) -> Result<Option<gix::Repository>> {
    let Some(on) = renormalize else {
        return Ok(None);
    };
    let mut with_override = repo.clone();
    {
        let mut config = with_override.config_snapshot_mut();
        config.append_config(Some(format!("merge.renormalize={on}")), gix::config::Source::Cli)?;
        config.commit()?;
    }
    Ok(Some(with_override))
}

/// merge-ort's diff algorithm for a merge with no `-X` of its own.
///
/// `init_merge_options()` opens with `opt->xdl_opts = DIFF_WITH_ALG(opt,
/// HISTOGRAM_DIFF)` (merge-ort.c:5502), so **every** merge is a histogram diff
/// unless something moves it — not a Myers one, which is what gitoxide's
/// configuration cache defaults to and what this port inherited on every merge
/// that did not spell an algorithm out. On a fixture where the two disagree,
/// stock 2.55.0 with no configuration writes the same conflicted blob as
/// `-Xhistogram` and this port wrote `-Xdiff-algorithm=myers`'s.
///
/// `diff.algorithm` then replaces it **only for the `ui` callers**
/// (merge-ort.c:5472-5480) — `init_ui_merge_options()`, used by `git merge`
/// (builtin/merge.c:814), `cherry-pick`/`revert`/`rebase` (sequencer.c:764,
/// 4348), `am` (builtin/am.c:1640), `stash` (builtin/stash.c:696) and
/// `log --remerge-diff` (log-tree.c:1052). `merge-tree`
/// (builtin/merge-tree.c:593) and `merge-recursive`/`merge-subtree`
/// (builtin/merge-recursive.c:37) take `init_basic_merge_options()` and never
/// read the key at all: measured, stock's `merge-recursive` writes the same
/// bytes under `diff.algorithm=patience` as under no configuration, while
/// `git merge` writes different ones.
///
/// An unparseable value is left alone here. git rejects it in the configuration
/// layer, before any verb runs (`error: unknown value for config
/// 'diff.algorithm': …` plus a `fatal:` naming the config source, exit 128),
/// which is not this function's to reproduce.
pub(crate) fn merge_diff_algorithm(repo: &gix::Repository, ui: bool) -> Algorithm {
    if !ui {
        return Algorithm::Histogram;
    }
    repo.config_snapshot()
        .string("diff.algorithm")
        .and_then(|v| parse_algorithm_value(&v.to_str_lossy()))
        .unwrap_or(Algorithm::Histogram)
}

/// `init_merge_options()` → `merge_recursive_config()` (merge-ort.c:5453-5493): the
/// targeted lookups it makes before the `git_xmerge_config` walk, each of which dies on
/// a value it cannot read, so an unreadable one ends every merge that builds its options.
///
/// ```c
/// repo_config_get_int(opt->repo, "merge.verbosity", &opt->verbosity);
/// repo_config_get_int(opt->repo, "diff.renamelimit", &opt->rename_limit);
/// repo_config_get_int(opt->repo, "merge.renamelimit", &opt->rename_limit);
/// repo_config_get_bool(opt->repo, "merge.renormalize", &renormalize);
/// if (!repo_config_get_string(opt->repo, "diff.renames", &value))
///         opt->detect_renames = git_config_rename("diff.renames", value);
/// if (!repo_config_get_string(opt->repo, "merge.renames", &value))
///         opt->detect_renames = git_config_rename("merge.renames", value);
/// if (!repo_config_get_string(opt->repo, "merge.directoryrenames", &value)) { … }
/// ```
///
/// Each reads the last value only. The ints go through `git_config_int()` and
/// `die_bad_number()` (config.c:1191-1236), whose message names the file. The rename
/// keys are `git_config_rename()` (diff.c:211-218): `copies`/`copy`, then
/// `git_config_bool()` (config.c:1304-1310), whose `bad boolean config value` names no
/// origin; its integer half is `git_parse_int()`, so a value past `int` range, an
/// overflowing `k`/`m`/`g` suffix or a word like `always` is not a boolean. The string
/// reads refuse a valueless key through `config_error_nonbool()` and
/// `git_die_config()` (config.c:2383-2392). `merge.directoryrenames` accepts any value
/// it is given ("avoid erroring on values from future versions of git"). The `ui` read of
/// `diff.algorithm` that follows is [`ui_diff_algorithm_check`].
pub(crate) fn merge_recursive_config_error(repo: &gix::Repository) -> Option<crate::default_config::Rejection> {
    use crate::default_config::Rejection;

    for key in ["merge.verbosity", "diff.renameLimit", "merge.renameLimit"] {
        if let Err(msg) = crate::config::config_int(repo, key) {
            return Some(Rejection::Die(msg));
        }
    }
    let bad_bool = |raw: &str, key: &str| Rejection::Die(format!("bad boolean config value '{raw}' for '{key}'"));
    // `git_config_bool(var, NULL)` is true, so only a valued spelling can fail.
    if let Some(Some(raw)) = crate::config::last_value_implicit(repo, "merge.renormalize") {
        if crate::optint::maybe_bool(&raw).is_none() {
            return Some(bad_bool(&raw, "merge.renormalize"));
        }
    }
    for key in ["diff.renames", "merge.renames", "merge.directoryrenames"] {
        match crate::config::last_value_implicit(repo, key) {
            None => {}
            Some(None) => {
                return Some(Rejection::Reported {
                    errors: vec![format!("missing value for '{key}'")],
                    fatal: crate::config::die_config_linenr(Some(repo), key),
                });
            }
            Some(Some(raw)) => {
                let copies = raw.eq_ignore_ascii_case("copies") || raw.eq_ignore_ascii_case("copy");
                if key != "merge.directoryrenames" && !copies && crate::optint::maybe_bool(&raw).is_none() {
                    return Some(bad_bool(&raw, key));
                }
            }
        }
    }
    None
}


/// `init_ui_merge_options()` reads `diff.algorithm` and dies on a name
/// `parse_algorithm_value()` rejects (merge-ort.c:5472-5480), whatever `-X` says later:
/// `fatal: unknown value for config 'diff.algorithm': <value>` at 128, with no
/// config-source suffix. `merge` never gets here with one, its configuration layer refuses
/// it first; `cherry-pick` and `revert` reach it on every pick, clean or not.
/// The read is `repo_config_get_string()`, so a valueless `diff.algorithm` is refused
/// before any name is parsed: `error: missing value for 'diff.algorithm'` and
/// `git_die_config()`'s origin line (config.c:2383-2392).
pub(crate) fn ui_diff_algorithm_check(repo: &gix::Repository) -> Result<()> {
    match ui_diff_algorithm_refusal(repo) {
        Some(rejection) => Err(rejection.into_error()),
        None => Ok(()),
    }
}

/// [`ui_diff_algorithm_check`]'s refusal, unprinted.
pub(crate) fn ui_diff_algorithm_refusal(repo: &gix::Repository) -> Option<crate::default_config::Rejection> {
    use crate::default_config::Rejection;

    match crate::config::last_value_implicit(repo, "diff.algorithm")? {
        None => Some(Rejection::Reported {
            errors: vec!["missing value for 'diff.algorithm'".to_string()],
            fatal: crate::config::die_config_linenr(Some(repo), "diff.algorithm"),
        }),
        Some(raw) if parse_algorithm_value(&raw).is_none() => {
            Some(Rejection::Die(format!("unknown value for config 'diff.algorithm': {raw}")))
        }
        Some(_) => None,
    }
}

/// `Repository::tree_merge_options()` with the `-X` knobs folded in.
///
/// Shared with the strategy *plumbing* (`git merge-recursive` and its three
/// alias names), which receives the same options — `try_merge_command()`
/// re-spells each `-X<value>` as `--<value>` on their command line, and
/// `cmd_merge_recursive` feeds them to the very same `parse_merge_opt()`
/// (builtin/merge-recursive.c:55-58). `ui` is the one thing that does *not*
/// carry across: see [`merge_diff_algorithm`].
pub(crate) fn tree_merge_options(
    repo: &gix::Repository,
    xopts: &StrategyOptions,
    style: Option<ConflictStyle>,
    ui: bool,
) -> Result<gix::merge::tree::Options> {
    use gix::merge::plumbing::blob::builtin_driver::{binary, text};

    if let Some(rejection) = merge_recursive_config_error(repo) {
        return Err(rejection.into_error());
    }
    // `merge_recursive_config()` reads `diff.algorithm` under `ui` before its
    // `repo_config(git_xmerge_config)` walk (merge-ort.c:5481-5492).
    if ui {
        ui_diff_algorithm_check(repo)?;
    }

    // `merge.conflictStyle` is read *here*, where the merge engine's options are
    // built, not while the configuration is parsed — which is what decides when
    // an unusable value is fatal. Measured against git 2.55.0 with
    // `-c merge.conflictStyle=nonsense`: `git merge <ref>` writes `ORIG_HEAD`
    // and *then* dies at 128, while `Already up to date.`, a fast-forward,
    // `git status` and `git diff` all succeed — none of them reaches a real
    // three-way merge. `git merge-tree` and `git cherry-pick` die like `merge`.
    validate_conflict_style(repo).map_err(|r| r.into_error())?;

    let mut opts: gix::merge::plumbing::tree::Options = repo.tree_merge_options()?.into();

    // Set unconditionally: leaving it to gitoxide's configuration cache is what
    // made an unconfigured merge a Myers merge, and a `diff.algorithm=patience`
    // one a histogram merge (the cache reports patience as unimplemented and
    // silently falls back, even though this tree's `gix-imara-diff` has it).
    opts.blob_merge.text.diff_algorithm = xopts
        .diff_algorithm
        .unwrap_or_else(|| merge_diff_algorithm(repo, ui));

    // `--conflict=<style>` is git's per-invocation override of
    // `merge.conflictStyle` (`git_xmerge_config()` seeds the default;
    // `parse_opt_conflict()` replaces it for this run only). Only the style is
    // replaced — `conflict.marker_size`, which `merge.conflictStyle` never
    // touches, keeps whatever the configuration gave it.
    //
    // Both fields have to move. `blob_merge_options()` fills
    // `text.style` from the configuration (gix/src/repository/merge.rs:82) and
    // `Rendering::style()` prefers that field over the one inside
    // `Conflict::Keep` (gix-merge/src/blob/builtin_driver/text/mod.rs:169-176),
    // so patching only `Conflict::Keep` left the configured value winning and
    // the flag inert. Leaving `style` at `None` still lets the configured value
    // through untouched, which is what keeps `-c merge.conflictStyle=diff3`
    // working.
    if let Some(style) = style {
        if let text::Conflict::Keep { style: current, .. } = &mut opts.blob_merge.text.conflict {
            *current = style;
        }
        opts.blob_merge.text.style = Some(style);
    }

    // `xpp.flags & XDF_WHITESPACE_FLAGS`: the text driver interns lines by the
    // class `xdl_recmatch()` would put them in, so the rule arrives as the
    // canonical image rather than as a comparison. See `crate::merge_ws`.
    opts.blob_merge.text.canonicalize = crate::merge_ws::canonicalize_for(xopts.xdl_opts);

    // `recursive_variant`: merge-ort resolves *every* conflicting hunk, binary
    // blob and symlink towards the chosen side rather than writing markers.
    if let Some(variant) = xopts.variant {
        let (binary, text) = match variant {
            Variant::Ours => (binary::ResolveWith::Ours, text::Conflict::ResolveWithOurs),
            Variant::Theirs => (binary::ResolveWith::Theirs, text::Conflict::ResolveWithTheirs),
        };
        opts.blob_merge.resolve_binary_with = Some(binary);
        opts.blob_merge.text.conflict = text;
        opts.symlink_conflicts = Some(binary);
    }

    match xopts.detect_renames {
        Some(false) => opts.rewrites = None,
        Some(true) => {
            let mut rewrites = opts.rewrites.unwrap_or_default();
            // `diffcore_rename()` reads an unset (`0`) score as DEFAULT_RENAME_SCORE.
            let score = if xopts.rename_score == 0 {
                DEFAULT_RENAME_SCORE
            } else {
                f64::from(xopts.rename_score)
            };
            rewrites.percentage = Some((score / MAX_SCORE) as f32);
            opts.rewrites = Some(rewrites);
        }
        None => {}
    }

    Ok(opts.into())
}

// ---------------------------------------------------------------------------
// `-Xsubtree[=<prefix>]` — a port of match-trees.c
// ---------------------------------------------------------------------------

/// One entry of a raw tree object, with the offset of its binary object id so
/// that [`splice_tree`] can overwrite it in place the way git's C does.
struct RawEntry<'a> {
    mode: u32,
    name: &'a [u8],
    id: ObjectId,
    id_at: usize,
}

/// `S_ISDIR()` on a tree entry mode.
fn is_dir(mode: u32) -> bool {
    mode & 0o170000 == 0o040000
}

/// `S_ISLNK()` on a tree entry mode.
fn is_lnk(mode: u32) -> bool {
    mode & 0o170000 == 0o120000
}

/// `fill_tree_desc_strict()`: the raw bytes of a tree, or git's own diagnostics.
fn read_tree(repo: &gix::Repository, id: ObjectId) -> Result<Vec<u8>> {
    let object = repo
        .find_object(id)
        .map_err(|_| anyhow!("unable to read tree ({id})"))?;
    if object.kind != gix::object::Kind::Tree {
        anyhow::bail!("{id} is not a tree");
    }
    Ok(object.data.clone())
}

/// Split a raw tree object into its entries, in stored (`base_name_compare`) order.
fn parse_tree<'a>(data: &'a [u8], hash_len: usize) -> Result<Vec<RawEntry<'a>>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < data.len() {
        let space = data[at..]
            .iter()
            .position(|&b| b == b' ')
            .ok_or_else(|| anyhow!("corrupt tree object"))?
            + at;
        let mode = std::str::from_utf8(&data[at..space])
            .ok()
            .and_then(|s| u32::from_str_radix(s, 8).ok())
            .ok_or_else(|| anyhow!("corrupt tree object"))?;
        let nul = data[space + 1..]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| anyhow!("corrupt tree object"))?
            + space
            + 1;
        let id_at = nul + 1;
        if id_at + hash_len > data.len() {
            anyhow::bail!("corrupt tree object");
        }
        out.push(RawEntry {
            mode,
            name: &data[space + 1..nul],
            id: ObjectId::from_bytes_or_panic(&data[id_at..id_at + hash_len]),
            id_at,
        });
        at = id_at + hash_len;
    }
    Ok(out)
}

/// `base_name_compare()` (read-cache.c): plain byte order, except that a tree
/// entry sorts as though its name ended in `/`.
fn base_name_compare(name1: &[u8], mode1: u32, name2: &[u8], mode2: u32) -> std::cmp::Ordering {
    let len = name1.len().min(name2.len());
    let cmp = name1[..len].cmp(&name2[..len]);
    if cmp != std::cmp::Ordering::Equal {
        return cmp;
    }
    let byte_at = |name: &[u8], mode: u32| -> u8 {
        match name.get(len) {
            Some(&c) => c,
            None if is_dir(mode) => b'/',
            None => 0,
        }
    };
    byte_at(name1, mode1).cmp(&byte_at(name2, mode2))
}

/// `score_missing()`.
fn score_missing(mode: u32) -> i32 {
    if is_dir(mode) {
        -1000
    } else if is_lnk(mode) {
        -500
    } else {
        -50
    }
}

/// `score_differs()`.
fn score_differs(mode1: u32, mode2: u32) -> i32 {
    if is_dir(mode1) != is_dir(mode2) {
        -100
    } else if is_lnk(mode1) != is_lnk(mode2) {
        -50
    } else {
        -5
    }
}

/// `score_matches()`.
fn score_matches(mode1: u32, mode2: u32) -> i32 {
    if is_dir(mode1) != is_dir(mode2) {
        -100
    } else if is_lnk(mode1) != is_lnk(mode2) {
        -50
    } else if is_dir(mode1) {
        1000
    } else if is_lnk(mode1) {
        500
    } else {
        250
    }
}

/// `score_trees()`: how similar two trees are, one shared merge walk deep.
fn score_trees(repo: &gix::Repository, hash1: ObjectId, hash2: ObjectId) -> Result<i32> {
    let hash_len = repo.object_hash().len_in_bytes();
    let one_buf = read_tree(repo, hash1)?;
    let two_buf = read_tree(repo, hash2)?;
    let one = parse_tree(&one_buf, hash_len)?;
    let two = parse_tree(&two_buf, hash_len)?;

    let (mut i, mut j) = (0usize, 0usize);
    let mut score = 0i32;
    loop {
        let cmp = match (one.get(i), two.get(j)) {
            (Some(a), Some(b)) => base_name_compare(a.name, a.mode, b.name, b.mode),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => break,
        };
        match cmp {
            std::cmp::Ordering::Less => {
                score += score_missing(one[i].mode);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                score += score_missing(two[j].mode);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                score += if one[i].id == two[j].id {
                    score_matches(one[i].mode, two[j].mode)
                } else {
                    score_differs(one[i].mode, two[j].mode)
                };
                i += 1;
                j += 1;
            }
        }
    }
    Ok(score)
}

/// `match_trees()`: find the subtree of `hash1` that best resembles `hash2`,
/// recording its path in `best_match`.
fn match_trees(
    repo: &gix::Repository,
    hash1: ObjectId,
    hash2: ObjectId,
    best_score: &mut i32,
    best_match: &mut BString,
    base: &BStr,
    recurse_limit: u32,
) -> Result<()> {
    let hash_len = repo.object_hash().len_in_bytes();
    let one_buf = read_tree(repo, hash1)?;
    for entry in parse_tree(&one_buf, hash_len)? {
        if !is_dir(entry.mode) {
            continue;
        }
        let score = score_trees(repo, entry.id, hash2)?;
        if *best_score < score {
            let mut path = BString::from(base.to_vec());
            path.extend_from_slice(entry.name);
            *best_match = path;
            *best_score = score;
        }
        if recurse_limit > 0 {
            let mut newbase = BString::from(base.to_vec());
            newbase.extend_from_slice(entry.name);
            newbase.push(b'/');
            match_trees(
                repo,
                entry.id,
                hash2,
                best_score,
                best_match,
                newbase.as_ref(),
                recurse_limit - 1,
            )?;
        }
    }
    Ok(())
}

/// `splice_tree()`: `oid1` has a subdirectory at `prefix`; write out the tree
/// that results from replacing it with `oid2`.
///
/// Like the C, this rewrites the object id in place in the raw tree buffer, so
/// entry order, modes and padding are preserved byte for byte.
fn splice_tree(
    repo: &gix::Repository,
    oid1: ObjectId,
    prefix: &BStr,
    oid2: ObjectId,
) -> Result<ObjectId> {
    let hash_len = repo.object_hash().len_in_bytes();
    let (top, subpath) = match prefix.iter().position(|&b| b == b'/') {
        Some(at) => (&prefix[..at], &prefix[at + 1..]),
        None => (&prefix[..], &prefix[prefix.len()..]),
    };

    let mut buf = read_tree(repo, oid1).map_err(|_| anyhow!("cannot read tree {oid1}"))?;
    let found = parse_tree(&buf, hash_len)?
        .into_iter()
        .find(|e| e.name == top)
        .map(|e| (e.mode, e.id, e.id_at));
    let (mode, current, id_at) = found.ok_or_else(|| {
        anyhow!(
            "entry {} not found in tree {oid1}",
            top.as_bstr()
        )
    })?;
    if !is_dir(mode) {
        anyhow::bail!("entry {} in tree {oid1} is not a tree", top.as_bstr());
    }

    let rewrite_with = if subpath.is_empty() {
        oid2
    } else {
        splice_tree(repo, current, subpath.as_bstr(), oid2)?
    };
    buf[id_at..id_at + hash_len].copy_from_slice(rewrite_with.as_bytes());

    use gix::objs::Write;
    repo.objects
        .write_buf(gix::object::Kind::Tree, &buf)
        .map_err(|e| anyhow!("unable to write tree: {e}"))
}

/// `get_tree_entry()`: resolve a slash-separated path inside a tree.
fn get_tree_entry(
    repo: &gix::Repository,
    tree: ObjectId,
    path: &BStr,
) -> Result<Option<(ObjectId, u32)>> {
    let hash_len = repo.object_hash().len_in_bytes();
    // `find_tree_entry()` (tree-walk.c) consumes one trailing `/`: after a
    // directory entry matches, a remainder of exactly `/` ends the walk on that
    // entry (`if (++entrylen == namelen)`), which it reaches only past
    // `if (!S_ISDIR(*mode)) break`, so `src/` names the `src` tree while
    // `file/` names nothing. Every other empty component — leading, or doubled —
    // is a name no tree entry carries, and is left to fail in the walk below.
    let (path, needs_dir) = match path.strip_suffix(b"/") {
        Some(rest) if !rest.is_empty() => (rest.as_bstr(), true),
        _ => (path, false),
    };
    let mut current = tree;
    let mut mode = 0o040000u32;
    for component in path.split(|&b| b == b'/') {
        if !is_dir(mode) {
            return Ok(None);
        }
        let buf = read_tree(repo, current)?;
        let found = parse_tree(&buf, hash_len)?
            .into_iter()
            .find(|e| e.name == component)
            .map(|e| (e.id, e.mode));
        match found {
            Some((id, m)) => {
                current = id;
                mode = m;
            }
            None => return Ok(None),
        }
    }
    if needs_dir && !is_dir(mode) {
        return Ok(None);
    }
    Ok(Some((current, mode)))
}

/// `shift_tree()`: come up with a version of `hash2` whose shape resembles
/// `hash1`, either by burying it under fake directories or by picking a subtree
/// out of it.
fn shift_tree(
    repo: &gix::Repository,
    hash1: ObjectId,
    hash2: ObjectId,
    depth_limit: u32,
) -> Result<ObjectId> {
    // "NEEDSWORK: this limits the recursion depth to hardcoded value '2'".
    let depth_limit = if depth_limit == 0 { 2 } else { depth_limit };

    let base = score_trees(repo, hash1, hash2)?;
    let (mut add_score, mut del_score) = (base, base);
    let mut add_prefix = BString::default();
    let mut del_prefix = BString::default();

    // Does a subtree of *one* resemble two? Then two needs prefixing.
    match_trees(
        repo,
        hash1,
        hash2,
        &mut add_score,
        &mut add_prefix,
        BStr::new(b""),
        depth_limit,
    )?;
    // Does a subtree of *two* resemble one? Then pick that subtree out of two.
    match_trees(
        repo,
        hash2,
        hash1,
        &mut del_score,
        &mut del_prefix,
        BStr::new(b""),
        depth_limit,
    )?;

    if add_score < del_score {
        if del_prefix.is_empty() {
            return Ok(hash2);
        }
        return match get_tree_entry(repo, hash2, del_prefix.as_ref())? {
            Some((id, _)) => Ok(id),
            None => Err(anyhow!("cannot find path {del_prefix} in tree {hash2}")),
        };
    }
    if add_prefix.is_empty() {
        return Ok(hash2);
    }
    splice_tree(repo, hash1, add_prefix.as_ref(), hash2)
}

/// `shift_tree_by()`: the user named the prefix, but not which side it applies
/// to, so try both and keep the more plausible one.
fn shift_tree_by(
    repo: &gix::Repository,
    hash1: ObjectId,
    hash2: ObjectId,
    shift_prefix: &BStr,
) -> Result<ObjectId> {
    let sub1 = get_tree_entry(repo, hash1, shift_prefix)?.filter(|(_, mode)| is_dir(*mode));
    let sub2 = get_tree_entry(repo, hash2, shift_prefix)?.filter(|(_, mode)| is_dir(*mode));

    let mut candidate = u8::from(sub1.is_some()) | (u8::from(sub2.is_some()) << 1);
    if candidate == 3 {
        let (sub1, sub2) = (sub1.expect("set").0, sub2.expect("set").0);
        let mut best_score = score_trees(repo, hash1, hash2)?;
        candidate = 0;
        let score = score_trees(repo, sub1, hash2)?;
        if score > best_score {
            candidate = 1;
            best_score = score;
        }
        if score_trees(repo, sub2, hash1)? > best_score {
            candidate = 2;
        }
    }

    match candidate {
        // Bury two under `shift_prefix` so it lines up with one.
        1 => splice_tree(repo, hash1, shift_prefix, hash2),
        // Lift `shift_prefix` out of two so it lines up with one.
        2 => Ok(sub2.expect("set").0),
        // Neither is plausible — do not shift.
        _ => Ok(hash2),
    }
}

/// `merge_ort_internal()`'s base consolidation (merge-ort.c:5327-5375) with the
/// subtree shift threaded through it.
///
/// git builds the virtual merge base by merging the bases pairwise, and the shift
/// lives in `merge_ort_nonrecursive_internal()` (merge-ort.c:5243-5248) — which
/// every level of that recursion reaches. `Repository::virtual_merge_base` has no
/// notion of the shift and cannot carry one into its own recursion, which is why
/// this walk is spelled out rather than delegated.
///
/// `repo` **must** have object memory enabled. git's virtual commits are
/// `alloc_commit_node()`s that never reach the object store
/// (`make_virtual_commit()`, merge-ort.c:5006-5015); they are written here only so
/// `merge_bases_many()` can walk *through* their parents, and the caller is
/// expected to persist everything except the commits.
///
/// `bases` is in git's `commit_list` order — `merge_ort_generic()` builds `ca` with
/// `commit_list_insert()`, which prepends, so the last `<base>` on the command line
/// is the head of the list and the one `pop_commit()` takes first.
///
/// The second element is the root `.gitattributes` a renormalizing merge of the bases built
/// attr.c's stack with, which the outer merge keeps (attr.c:910-913, 982-1006): see
/// [`gix::merge::tree::Options::with_renormalize_attr_root`].
pub(crate) fn shifted_virtual_base_tree(
    repo: &gix::Repository,
    bases: &[ObjectId],
    shift: &BStr,
    options: &gix::merge::tree::Options,
) -> Result<(ObjectId, Option<Option<ObjectId>>)> {
    let mut attr_root = None;
    let tree = consolidate_bases(repo, bases, shift, options, 1, &mut attr_root)?.0;
    Ok((tree, attr_root))
}

/// The loop `merge_ort_internal()` runs over its merge bases, returning the tree it
/// settled on and the (virtual) commit that names it.
///
/// `inner_depth` is `opt->priv->call_depth` *inside* the loop: the C brackets each
/// iteration with `opt->priv->call_depth++` / `--` (merge-ort.c:5350-5368), so every
/// base merges one level below the caller and not one below its predecessor.
///
/// `attr_root` is the root `.gitattributes` the first renormalizing merge of the recursion
/// bootstrapped attr.c's one stack with; every later merge keeps it (attr.c:910-913, 982-1006).
fn consolidate_bases(
    repo: &gix::Repository,
    bases: &[ObjectId],
    shift: &BStr,
    options: &gix::merge::tree::Options,
    inner_depth: u8,
    attr_root: &mut Option<Option<ObjectId>>,
) -> Result<(ObjectId, Option<ObjectId>)> {
    let mut iter = bases.iter().copied();
    let mut merged_commit = iter.next();
    // "if there is no common ancestor, use an empty tree" (merge-ort.c:5330-5334).
    let mut merged_tree = match merged_commit {
        Some(c) => repo.find_commit(c)?.tree_id()?.detach(),
        None => ObjectId::empty_tree(repo.object_hash()),
    };
    for next in iter {
        let prev = match merged_commit {
            Some(c) => c,
            None => write_virtual_commit(repo, None, merged_tree)?,
        };
        merged_tree = merge_ort_internal(repo, None, prev, next, shift, options, inner_depth, attr_root)?;
        // `commit_list_insert(prev, …); commit_list_insert(next, …)` — the virtual
        // commit's two parents, which is what lets the *next* iteration find a
        // merge base for it.
        merged_commit = Some(write_virtual_commit(repo, Some((prev, next)), merged_tree)?);
    }
    Ok((merged_tree, merged_commit))
}

/// `merge_ort_internal()` (merge-ort.c:5303-5395) reduced to the tree it produces.
///
/// `merge_bases` is `None` for the C's `NULL`, which means "compute them here";
/// `depth` is the `call_depth` the final, non-recursive merge runs at.
#[allow(clippy::too_many_arguments)]
fn merge_ort_internal(
    repo: &gix::Repository,
    merge_bases: Option<Vec<ObjectId>>,
    h1: ObjectId,
    h2: ObjectId,
    shift: &BStr,
    options: &gix::merge::tree::Options,
    depth: u8,
    attr_root: &mut Option<Option<ObjectId>>,
) -> Result<ObjectId> {
    let bases = match merge_bases {
        Some(bases) => bases,
        None => {
            // `repo_get_merge_bases()` followed by `commit_list_reverse()`
            // (merge-ort.c:5316-5322).
            let mut found: Vec<ObjectId> = repo
                .merge_bases_many(h1, &[h2])?
                .into_iter()
                .map(|id| id.detach())
                .collect();
            found.reverse();
            found
        }
    };
    let (base_tree, _) = consolidate_bases(repo, &bases, shift, options, depth + 1, attr_root)?;

    // `merge_ort_nonrecursive_internal()`: the shift aligns the *remote* and the
    // *base* onto the head, at every level (merge-ort.c:5243-5248).
    let side1 = repo.find_commit(h1)?.tree_id()?.detach();
    let side2 = repo.find_commit(h2)?.tree_id()?.detach();
    let side2 = shift_tree_object(repo, side1, side2, shift)?;
    let base_tree = shift_tree_object(repo, side1, base_tree, shift)?;

    // `saved_b1/saved_b2` are swapped for "Temporary merge branch 1"/"2" around
    // the recursive call (merge-ort.c:5354-5356).
    let labels = gix::merge::blob::builtin_driver::text::Labels {
        ancestor: None,
        current: Some(BStr::new(b"Temporary merge branch 1")),
        other: Some(BStr::new(b"Temporary merge branch 2")),
    };
    let mut outcome = repo.merge_trees(
        base_tree,
        side1,
        side2,
        labels,
        virtual_ancestor_options(options, depth).with_renormalize_attr_root(*attr_root),
    )?;
    *attr_root = outcome.renormalize_attr_root;
    Ok(outcome.tree.write()?.detach())
}

/// The options a merge-base merge runs under: `merge_3way()`'s
/// `if (opt->priv->call_depth) { ll_opts.virtual_ancestor = 1; ll_opts.variant = 0; }`
/// plus the marker widening `handle_content_merge()` asks for
/// (`opt->priv->call_depth * 2` on top of the configured seven, merge-ort.c:4337).
///
/// A merge-base merge keeps its content conflicts — the blob recorded in the virtual
/// ancestor is the one *with* the markers — so `-X ours`/`-X theirs` does not reach
/// here, and an undecidable tree conflict resolves to the ancestor.
fn virtual_ancestor_options(
    options: &gix::merge::tree::Options,
    depth: u8,
) -> gix::merge::tree::Options {
    use gix::merge::plumbing::blob::builtin_driver::{binary, text};

    let mut opts: gix::merge::plumbing::tree::Options = options.clone().into();
    if depth == 0 {
        return opts.into();
    }
    opts.tree_conflicts = Some(gix::merge::plumbing::tree::ResolveWith::Ancestor);
    opts.blob_merge.is_virtual_ancestor = true;
    if !matches!(opts.blob_merge.text.conflict, text::Conflict::Keep { .. }) {
        opts.blob_merge.text.conflict = text::Conflict::Keep {
            style: Default::default(),
            marker_size: text::Conflict::DEFAULT_MARKER_SIZE
                .try_into()
                .expect("non-zero default"),
        };
    }
    opts.blob_merge.resolve_binary_with = Some(binary::ResolveWith::Ancestor);
    opts.symlink_conflicts = Some(binary::ResolveWith::Ancestor);
    opts.marker_size_multiplier = depth;
    opts.into()
}

/// `make_virtual_commit()` (merge-ort.c:5006-5015) made addressable.
///
/// git allocates the commit and never writes it; `merge_bases_many()` here can only
/// walk objects the database can hand back, so the commit goes into the caller's
/// in-memory store. `parents` is `None` for the "no common ancestor" commit, which
/// git builds over the empty tree with no parents at all.
fn write_virtual_commit(
    repo: &gix::Repository,
    parents: Option<(ObjectId, ObjectId)>,
    tree: ObjectId,
) -> Result<ObjectId> {
    let (parent_ids, template) = match parents {
        // gix's own virtual commits copy the first parent's headers and replace the
        // parents and the tree, which keeps every field valid without inventing one.
        Some((a, b)) => (vec![a, b], Some(a)),
        None => (Vec::new(), None),
    };
    let mut commit = match template {
        Some(id) => repo.find_commit(id)?.decode()?.to_owned()?,
        None => gix::objs::Commit {
            tree,
            parents: Default::default(),
            author: virtual_signature(),
            committer: virtual_signature(),
            encoding: None,
            message: "ancestor".into(),
            extra_headers: Vec::new(),
        },
    };
    commit.tree = tree;
    commit.parents = parent_ids.into();
    Ok(repo.write_object(&commit)?.detach())
}

/// The identity on the one virtual commit that has no commit to copy from. It never
/// leaves the in-memory store, so only its shape matters.
fn virtual_signature() -> gix::actor::Signature {
    gix::actor::Signature {
        name: "merge-recursive".into(),
        email: "merge-recursive@example.invalid".into(),
        time: gix::date::Time::new(0, 0),
    }
}

/// `shift_tree_object()` (merge-ort.c): the entry point `-Xsubtree` uses.
///
/// Shared with `merge-tree`, which runs its own merge rather than going through
/// [`merge_and_apply`] but shifts exactly the same way, because
/// `merge_ort_nonrecursive_internal()` is the single place git shifts from.
pub(crate) fn shift_tree_object(
    repo: &gix::Repository,
    one: ObjectId,
    two: ObjectId,
    subtree_shift: &BStr,
) -> Result<ObjectId> {
    if subtree_shift.is_empty() {
        shift_tree(repo, one, two, 0)
    } else {
        shift_tree_by(repo, one, two, subtree_shift)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `base_name_compare()`'s only real rule: a tree entry compares as though
    /// its name ended in `/`, which is why `score_trees()` can walk two trees in
    /// lockstep without re-sorting them.
    #[test]
    fn base_name_compare_treats_dirs_as_slash_suffixed() {
        const DIR: u32 = 0o040000;
        const REG: u32 = 0o100644;
        assert_eq!(base_name_compare(b"a", REG, b"a", DIR), std::cmp::Ordering::Less);
        assert_eq!(base_name_compare(b"a", DIR, b"a", REG), std::cmp::Ordering::Greater);
        assert_eq!(base_name_compare(b"a", DIR, b"a", DIR), std::cmp::Ordering::Equal);
        assert_eq!(base_name_compare(b"ab", REG, b"a", REG), std::cmp::Ordering::Greater);
        assert_eq!(base_name_compare(b"a", REG, b"ab", REG), std::cmp::Ordering::Less);
    }

    /// The three scoring tables from `match-trees.c:13-53`, which decide which
    /// way `-Xsubtree` shifts and are therefore what a wrong constant would
    /// silently mis-merge on.
    #[test]
    fn tree_similarity_scores_match_git() {
        const DIR: u32 = 0o040000;
        const LNK: u32 = 0o120000;
        const REG: u32 = 0o100644;

        assert_eq!(score_missing(DIR), -1000);
        assert_eq!(score_missing(LNK), -500);
        assert_eq!(score_missing(REG), -50);

        assert_eq!(score_differs(DIR, REG), -100);
        assert_eq!(score_differs(LNK, REG), -50);
        assert_eq!(score_differs(REG, REG), -5);

        assert_eq!(score_matches(DIR, REG), -100);
        assert_eq!(score_matches(LNK, REG), -50);
        assert_eq!(score_matches(DIR, DIR), 1000);
        assert_eq!(score_matches(LNK, LNK), 500);
        assert_eq!(score_matches(REG, REG), 250);
    }
}
