use anyhow::Result;
use gix::bstr::{BStr, BString, ByteSlice};
use gix::commit::describe::SelectRef;
use gix::glob::wildmatch::Mode;
use gix::revision::plumbing::describe::{Options as DescribeOptions, Outcome};
use gix::ObjectId;
use std::borrow::Cow;
use std::fmt::Display;
use std::process::ExitCode;

use super::{Arg, LongOpt};

/// `cmd_describe()`'s `struct option options[]` (builtin/describe.c:660-684), in
/// table order, as [`super::resolve_long`] reads it. Every entry is a plain
/// `OPT_BOOL`/`OPT_INTEGER`/`OPT_STRING_LIST`/`OPT_CALLBACK` with no
/// `PARSE_OPT_NONEG`, so all of them negate; `--abbrev`, `--dirty` and
/// `--broken` are `PARSE_OPT_OPTARG`.
const LONG_OPTS: &[LongOpt] = &[
    LongOpt { name: "contains", neg: true, arg: Arg::None },
    LongOpt { name: "debug", neg: true, arg: Arg::None },
    LongOpt { name: "all", neg: true, arg: Arg::None },
    LongOpt { name: "tags", neg: true, arg: Arg::None },
    LongOpt { name: "long", neg: true, arg: Arg::None },
    LongOpt { name: "first-parent", neg: true, arg: Arg::None },
    LongOpt { name: "abbrev", neg: true, arg: Arg::Optional },
    LongOpt { name: "exact-match", neg: true, arg: Arg::None },
    LongOpt { name: "candidates", neg: true, arg: Arg::Required },
    LongOpt { name: "match", neg: true, arg: Arg::Required },
    LongOpt { name: "exclude", neg: true, arg: Arg::Required },
    LongOpt { name: "always", neg: true, arg: Arg::None },
    LongOpt { name: "dirty", neg: true, arg: Arg::Optional },
    LongOpt { name: "broken", neg: true, arg: Arg::Optional },
];

/// `git describe` — name a commit from the tags (or refs) in its past.
///
/// Backed by gitoxide's `gix_revision::describe()` primitive, which implements
/// git's candidate-walk algorithm; the candidate map and the traversal graph are
/// built here rather than by gix's `commit().describe()` platform, because both
/// have to be reachable — the map for `--match`/`--exclude`, the graph for the
/// walk's own error reporting (see [`ReportUnreadableParents`]). Output matches
/// stock `git describe`: a bare `<tag>` on an exact match, otherwise
/// `<tag>-<depth>-g<shorthash>`, with an optional `-dirty` suffix.
///
/// Supported forms:
/// ```text
///   * `git describe [<commit-ish>...]`  — default target is `HEAD`
///   * `--tags`                          — consider lightweight tags too
///   * `--all`                           — consider every ref (incl. branches),
///                                         printed with its `refs/`-stripped path
///                                         (`heads/main`, `tags/v1`) like git
///   * `--long`                          — always emit the long form
///   * `--always`                        — fall back to the abbreviated hash
///   * `--first-parent`                  — only follow the first parent
///   * `--dirty[=<mark>]`                — append `-dirty` (or `<mark>`, verbatim) if the worktree is dirty
///   * `--abbrev=<n>`                    — hex digits for the hash (`0` prints the tag only)
///   * `--candidates=<n>`                — number of candidate tags to weigh
///   * `--exact-match`                   — only print when a tag points directly at the commit
///   * `--match=<pattern>`               — only consider names matching the glob (repeatable)
///   * `--exclude=<pattern>`             — drop names matching the glob (repeatable)
///   * `--contains`                      — find the tag that comes *after* the commit
///                                         (git's `name-rev` reverse-ancestry walk)
///   * `git describe <blob>`             — name the commit that introduced the blob,
///                                         suffixed with `:<path>`
///   * `--broken[=<mark>]`               — forks `update-index --refresh` and
///                                         `diff-index --quiet HEAD --`: the *dirty* mark
///                                         for a dirty tree, `<mark>` for a child that dies
/// ```
///
/// `--match`/`--exclude` are ports of `builtin/describe.c:get_name()`: the candidate
/// `name_by_oid` map is built here from the repo's refs filtered by `wildmatch`
/// ([`build_names`], which stands in for the platform's own `SelectRef::names()`
/// whether or not a glob is in play). `--contains` is not implemented here at all:
/// `cmd_describe()` builds a `name-rev --peel-tag --name-only --no-undefined [...]`
/// argument vector and calls `cmd_name_rev()` with it (builtin/describe.c:703-752),
/// and so does [`run_contains`]. The `<blob>` form ports `describe_blob()`'s
/// `--objects --in-commit-order --reverse` walk.
///
/// Failure paths follow git exactly (see `builtin/describe.c`): option errors
/// exit 129 with `error:` on stderr, every `fatal:` exits 128, and the four
/// distinct "cannot name this commit" messages are kept apart because they tell
/// the user different things.
pub fn describe(args: &[String]) -> Result<ExitCode> {
    let mut all = false;
    let mut tags = false;
    let mut long = false;
    let mut always = false;
    let mut first_parent = false;
    let mut contains = false;
    let mut max_candidates: usize = 10;
    // Raw `--abbrev` value, still signed: git clamps it late and treats 0 specially.
    let mut abbrev: Option<i64> = None;
    let mut debug = false;
    // `.defval = (intptr_t) "-dirty"` / `"-broken"` on two `PARSE_OPT_OPTARG`
    // `OPTION_STRING`s (builtin/describe.c:667-684): the mark is appended *verbatim*,
    // leading dash included, so `--dirty=-modified` is `<name>-modified` and
    // `--dirty=X` is `<name>X`.
    let mut dirty: Option<String> = None;
    let mut broken: Option<String> = None;
    // OPT_STRING_LIST accumulators: patterns are OR-ed, excludes are AND-ed.
    let mut match_pats: Vec<BString> = Vec::new();
    let mut exclude_pats: Vec<BString> = Vec::new();
    let mut revs: Vec<&str> = Vec::new();

    let mut it = args.iter();
    let mut no_more_options = false;
    while let Some(arg) = it.next() {
        let a = arg.as_str();
        if no_more_options || !a.starts_with('-') || a == "-" {
            revs.push(a);
            continue;
        }
        // `--end-of-options` ends the options as `--` does, matched by `strcmp()`
        // before any long-option lookup and dropped since describe's
        // `parse_options()` passes no `PARSE_OPT_KEEP_UNKNOWN_OPT`
        // (parse-options.c:1119-1124, builtin/describe.c:651).
        if a == "--end-of-options" {
            no_more_options = true;
            continue;
        }
        // Resolve the long name the way `parse_long_opt()` resolves it, so a
        // unique abbreviation reaches the arm its full spelling reaches.
        if let Some(code) = super::long_takes_no_value(a, LONG_OPTS) {
            return Ok(code);
        }
        let resolved = match super::canonical_long(a, LONG_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(a, &first, &second, USAGE))
            }
        };
        let a = resolved.as_ref();
        match a {
            "--" => no_more_options = true,
            "--all" => all = true,
            "--no-all" => all = false,
            "--tags" => tags = true,
            "--no-tags" => tags = false,
            "--long" => long = true,
            "--no-long" => long = false,
            "--always" => always = true,
            "--no-always" => always = false,
            "--first-parent" => first_parent = true,
            "--no-first-parent" => first_parent = false,
            "--contains" => contains = true,
            "--no-contains" => contains = false,
            "--exact-match" => max_candidates = 0,
            "--no-exact-match" => max_candidates = 10,
            "--dirty" => dirty = Some("-dirty".to_string()),
            "--no-dirty" => dirty = None,
            "--broken" => broken = Some("-broken".to_string()),
            "--no-broken" => broken = None,
            // A bare `--abbrev` restores the repo-sized default; `--no-abbrev` is 0.
            "--abbrev" => abbrev = None,
            "--no-abbrev" => abbrev = Some(0),
            "--debug" => debug = true,
            "--no-debug" => debug = false,
            "--candidates" => match it.next() {
                Some(v) => match opt_integer("candidates", v) {
                    Ok(n) => max_candidates = n.max(0) as usize,
                    Err(code) => return Ok(code),
                },
                None => return missing_value_error("candidates"),
            },
            // `OPT_INTEGER` unset writes 0 (`case OPTION_INTEGER: if (unset)
            // value = 0`), which is the same "no candidate walk" state
            // `--exact-match` selects.
            "--no-candidates" => max_candidates = 0,
            "--match" => match it.next() {
                Some(v) => match_pats.push(BString::from(v.as_str())),
                None => return missing_value_error("match"),
            },
            "--no-match" => match_pats.clear(),
            "--exclude" => match it.next() {
                Some(v) => exclude_pats.push(BString::from(v.as_str())),
                None => return missing_value_error("exclude"),
            },
            "--no-exclude" => exclude_pats.clear(),
            _ if a.starts_with("--dirty=") => dirty = Some(a["--dirty=".len()..].to_string()),
            _ if a.starts_with("--broken=") => broken = Some(a["--broken=".len()..].to_string()),
            // git parses `--abbrev`'s value with C `strtol` into an `int`
            // (`parse_opt_abbrev_cb`): it errors only on missing digits or
            // trailing garbage, silently saturates on overflow, then truncates
            // the `long` result to 32 bits before its own clamp. Reject-on-error
            // matches git's 129; the truncated value flows through `hex_len`'s
            // clamp (negatives/1..3 -> 4, >hexsz -> hexsz) and the `--abbrev=0`
            // tag-only path exactly as git's post-strtol clamp does.
            _ if a.starts_with("--abbrev=") => match parse_c_int(&a["--abbrev=".len()..]) {
                Some(n) => abbrev = Some(n),
                None => return numerical_value_error("abbrev"),
            },
            _ if a.starts_with("--candidates=") => {
                match opt_integer("candidates", &a["--candidates=".len()..]) {
                    Ok(n) => max_candidates = n.max(0) as usize,
                    Err(code) => return Ok(code),
                }
            }
            _ if a.starts_with("--match=") => match_pats.push(BString::from(&a["--match=".len()..])),
            _ if a.starts_with("--exclude=") => {
                exclude_pats.push(BString::from(&a["--exclude=".len()..]))
            }
            // parse_options_step() answers `-h` on stdout at exit 0 — no
            // `error:` line, because it is not a rejection.
            // `--help-all` reaches the same renderer with USAGE_FULL, which this
            // table renders identically: it has no `PARSE_OPT_HIDDEN` entry.
            "-h" | "--help-all" => return Ok(super::show_usage(USAGE)),
            _ => return unknown_arg_error(a),
        }
    }

    // git rejects this combination while still parsing, before touching the repo.
    if long && abbrev == Some(0) {
        return fatal("options '--long' and '--abbrev=0' cannot be used together");
    }

    // git's `--contains` short-circuits into name-rev *before* the dirty check and
    // the "No names found" gate, so those never apply to it (`builtin/describe.c`).
    if contains {
        return run_contains(&revs, all, always, &match_pats, &exclude_pats);
    }

    // `--all` wins the ref selection; `--tags` only widens tags to unannotated ones.
    let select = if all {
        SelectRef::AllRefs
    } else if tags {
        SelectRef::AllTags
    } else {
        SelectRef::AnnotatedTags
    };
    let filter = Filter { all, match_pats, exclude_pats };

    // An object cache saves ~40% of walk time and is otherwise harmless.
    let mut repo = crate::setup::discover()?;
    repo.object_cache_size_if_unset(4 * 1024 * 1024);

    // git's first bail: with nothing to name from and no hash fallback, stop before
    // walking. The selector decides what counts as a name — under the default only
    // tags are collected, but unannotated ones still count towards "some name exists".
    // With `--match`/`--exclude`, this is `names.nr` *after* filtering, so a pattern
    // that excludes every ref reproduces git's "No names found" (not the per-commit
    // "No tags can describe").
    if !always && !has_any_name(&repo, select, &filter)? {
        return fatal("No names found, cannot describe anything.");
    }

    // `} else if (dirty) { die(…, "--dirty"); } else if (broken) { die(…, "--broken"); }`
    // (builtin/describe.c:786-790): both are about the work tree, so neither can name a
    // commit to describe. These branches come after the "No names found" gate
    // (builtin/describe.c:722-723), which therefore wins when no ref names anything.
    if !revs.is_empty() {
        if dirty.is_some() {
            return fatal("option '--dirty' and commit-ishes cannot be used together");
        }
        if broken.is_some() {
            return fatal("option '--broken' and commit-ishes cannot be used together");
        }
    }

    // ```c
    // if (argc == 0) {
    //         if (broken) {
    //                 strvec_pushv(&cp.args, update_index_args);
    //                 cp.git_cmd = 1; cp.no_stdin = 1; cp.no_stdout = 1;
    //                 run_command(&cp);
    //                 …
    //                 strvec_pushv(&cp.args, diff_index_args);
    //                 …
    //                 if (!dirty)
    //                         dirty = "-dirty";
    //
    //                 switch (run_command(&cp)) {
    //                 case 0:  suffix = NULL;   break;
    //                 case 1:  suffix = dirty;  break;
    //                 default: suffix = broken;         /* diff-index aborted abnormally */
    //                 }
    //         } else if (dirty) {
    // ```
    //
    // (builtin/describe.c:726-756.) The suffix is settled after the "No names
    // found" gate above (:722-724). `--broken` forks `git update-index --unmerged
    // -q --refresh` and `git diff-index --quiet HEAD --`, stdout closed and stderr
    // inherited, and reads only the second child's status: a child that dies — from
    // a cwd inside `.git`, where neither has a work tree, both print `fatal: this
    // operation must be run in a work tree` — earns the broken mark, not a fatal.
    // The check is over tracked changes only: untracked files never make describe
    // report dirty.
    //
    // The in-process `--dirty` arm (builtin/describe.c:756-766) starts with
    // `refresh_index(REFRESH_QUIET|REFRESH_UNMERGED)`, whose first `ce_compare_data()`
    // asks attributes and so dies on an `--attr-source` / `GIT_ATTR_SOURCE` naming no
    // tree-ish — see [`super::read_tree::StatCtx::refresh_dies_on_attr_source`].
    // `REFRESH_UNMERGED` skips conflicted paths silently.
    let dirty_mark = match (&dirty, &broken) {
        (None, None) => None,
        (mark, Some(broken_mark)) => {
            let mark = mark.clone().unwrap_or_else(|| "-dirty".to_string());
            run_git_child(&["update-index", "--unmerged", "-q", "--refresh"]);
            match run_git_child(&["diff-index", "--quiet", "HEAD", "--"]) {
                0 => None,
                1 => Some(mark),
                _ => Some(broken_mark.clone()),
            }
        }
        (Some(mark), None) => {
            // `setup_work_tree(the_repository)` opens the arm (builtin/describe.c:760),
            // so from a cwd inside `.git` `--dirty` dies where `--broken` only marks.
            if !repo.workdir().is_some_and(|wt| wt.is_dir()) {
                return Err(crate::fatal::need_work_tree());
            }
            let index = repo.index_or_empty()?;
            if let Some(death) = super::read_tree::StatCtx::refresh_dies_on_attr_source(&repo, &index, |_| true)? {
                return death.die();
            }
            // `setup_revisions()` over `diff-index --quiet HEAD --` (builtin/describe.c:
            // 768-771) comes before describe("HEAD"), so on an unborn branch its
            // handle_revision_arg() refusal, `bad revision 'HEAD'` (revision.c:3119-3120), is
            // the fatal rather than describe()'s `Not a valid object name HEAD`.
            if repo.head_id().is_err() {
                return fatal("bad revision 'HEAD'");
            }
            dirty_or_die_at_unusable_gitlink(&repo, &index)?.then_some(mark.clone())
        }
    };

    let opts = Options {
        select,
        prefix_names: all,
        long,
        always,
        first_parent,
        max_candidates,
        abbrev,
        dirty_mark,
        debug,
    };

    // Default target is HEAD; otherwise each positional commit-ish, in order.
    // git dies on the first one it cannot handle, so a failure stops the loop.
    //
    // The default is spelled as the literal argument it is: `cmd_describe()` ends
    // in `describe("HEAD", 1)` (`builtin/describe.c:784`), the very function the
    // positional loop calls (`:790`), so the bare form takes the same
    // `repo_get_oid()` route and the same diagnostics. That matters on an unborn
    // `HEAD`, where `repo_get_oid()` fails and `describe()` dies with
    // `Not a valid object name HEAD` (`builtin/describe.c:571`, exit 128).
    // Peeling `HEAD` separately reported gitoxide's "does not have any commits"
    // instead, which is neither git's wording nor git's exit code.
    let targets: Vec<&str> = if revs.is_empty() { vec!["HEAD"] } else { revs.to_vec() };
    for rev in &targets {
        // ```c
        // static void describe(const char *arg, int last_one)
        // {
        //         …
        //         if (debug)
        //                 fprintf(stderr, _("describe %s\n"), arg);
        // ```
        //
        // (`builtin/describe.c:565-569`.) The very first thing `describe()` does,
        // ahead of resolving the operand — so it is printed even for a name that
        // turns out not to be a valid object.
        if opts.debug {
            eprintln!("describe {rev}");
        }
        // `repo_get_oid` takes a full-length hex name as the id without
        // consulting the odb, so an absent-but-well-formed id is *not* an
        // invalid object name here; it fails below, where neither
        // `lookup_commit_reference_gently` nor `odb_read_object_info` can
        // produce anything for it.
        let Some(id) = crate::objname::resolve(&repo, rev) else {
            return fatal(format!("Not a valid object name {rev}"));
        };
        // git names a commit (tags peel through) directly; a blob is routed to
        // the tree-path search; anything else is fatal (`builtin/describe.c`).
        match repo.find_object(id).ok().and_then(|obj| obj.peel_to_commit().ok()) {
            Some(commit) => {
                if let Some(code) = describe_one(&repo, &commit, &opts, &filter)? {
                    return Ok(code);
                }
            }
            None => {
                let blob = repo.find_object(id).ok().filter(|o| o.kind == gix::object::Kind::Blob);
                let Some(obj) = blob else {
                    return fatal(format!("{rev} is neither a commit nor blob"));
                };
                if let Some(code) = describe_blob(&repo, obj.id, &opts, &filter)? {
                    return Ok(code);
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The `<blob>` form: a port of `builtin/describe.c:describe_blob()`.
///
/// git walks `HEAD`'s history with `--objects --in-commit-order --reverse` and names
/// the first (oldest) commit whose object set contains the blob, appending `:<path>`
/// — the blob's path in that commit's tree. Reproduced here by walking oldest-first
/// and scanning each commit's tree for the blob, then describing that commit with the
/// active options. An unreachable blob is git's fatal.
fn describe_blob(
    repo: &gix::Repository,
    blob: ObjectId,
    opts: &Options,
    filter: &Filter,
) -> Result<Option<ExitCode>> {
    let head = repo.head_commit()?;
    // `--objects --in-commit-order --reverse HEAD`: the *default* walk — commit-date
    // order, newest first — reversed. Taking the walk oldest-first instead is not the
    // same order when commits share a timestamp, and it named a different commit for a
    // blob every one of them carries. gitoxide's own default is breadth-first, which is
    // not git's order at all once two branches meet.
    let mut order: Vec<ObjectId> = Vec::new();
    let walk = repo
        .rev_walk(Some(head.id))
        .sorting(gix::revision::walk::Sorting::ByCommitTime(Default::default()));
    for info in walk.all()? {
        order.push(info?.id);
    }
    for oid in order.into_iter().rev() {
        let commit = repo.find_object(oid)?.try_into_commit()?;
        let mut path = BString::default();
        if find_blob_path(repo, commit.tree_id()?.detach(), blob, &mut path)? {
            return match describe_commit_to_string(repo, &commit, opts, filter)? {
                Ok(s) => {
                    println!("{s}:{}", path.to_str_lossy());
                    Ok(None)
                }
                Err(code) => Ok(Some(code)),
            };
        }
    }
    Ok(Some(fatal(format!("blob '{blob}' not reachable from HEAD"))?))
}

/// The path `process_object()` first reports `blob` under inside `tree`.
///
/// `traverse_commit_list()` hands each commit's objects to `process_object()` through
/// `process_tree()` (list-objects.c), which reads the entries in stored order and
/// recurses into a subtree the moment it meets one — depth-first. So a blob at both
/// `a/x` and `a0` is `a/x`: the `a` tree sorts before `a0` and is entered first. A
/// breadth-first scan answered with the top-level path instead. On a hit, `path` holds
/// the answer; on a miss it is left as it was given.
fn find_blob_path(
    repo: &gix::Repository,
    tree: ObjectId,
    blob: ObjectId,
    path: &mut BString,
) -> Result<bool> {
    let tree = repo.find_tree(tree)?;
    for entry in tree.iter() {
        let entry = entry?;
        let len = path.len();
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(entry.filename());
        let found = match entry.mode().kind() {
            gix::object::tree::EntryKind::Tree => {
                find_blob_path(repo, entry.object_id(), blob, path)?
            }
            gix::object::tree::EntryKind::Commit => false,
            _ => entry.object_id() == blob,
        };
        if found {
            return Ok(true);
        }
        path.truncate(len);
    }
    Ok(false)
}

/// Everything the per-commit walk needs, resolved once for the whole invocation.
struct Options {
    select: SelectRef,
    /// `--all`: names print as their `refs/`-stripped path rather than shortened.
    prefix_names: bool,
    long: bool,
    always: bool,
    first_parent: bool,
    max_candidates: usize,
    abbrev: Option<i64>,
    dirty_mark: Option<String>,
    /// `--debug`: `describe.c` narrates the search on stderr.
    debug: bool,
}

/// `--match`/`--exclude` glob filter, a port of the accept-test in
/// `builtin/describe.c:get_name()`.
struct Filter {
    all: bool,
    match_pats: Vec<BString>,
    exclude_pats: Vec<BString>,
}

impl Filter {
    fn is_active(&self) -> bool {
        !self.match_pats.is_empty() || !self.exclude_pats.is_empty()
    }

    /// Whether the candidate map may keep `full`, for a filter that may not be
    /// active. With no `--match`/`--exclude` git never reaches its accept test at
    /// all, so an inactive filter admits everything the `SelectRef` selected —
    /// which is what makes [`build_names`] a stand-in for gix's own
    /// `SelectRef::names()` in both cases.
    fn admits(&self, full: &BStr) -> bool {
        !self.is_active() || self.accepts(full)
    }

    /// git's `get_name()` accept test, keyed on a full ref name. Only meaningful
    /// while `is_active()`; `path_to_match` is the ref's short form (`refs/tags/`,
    /// or under `--all` `refs/heads/`/`refs/remotes/`, stripped) exactly as git's
    /// `skip_prefix` chain computes it — including git's rule that with patterns
    /// present `--all` accepts only tags/heads/remotes.
    fn accepts(&self, full: &BStr) -> bool {
        let path_to_match: &BStr = if let Some(rest) = full.strip_prefix(b"refs/tags/") {
            rest.as_bstr()
        } else if self.all {
            if let Some(rest) = full.strip_prefix(b"refs/heads/") {
                rest.as_bstr()
            } else if let Some(rest) = full.strip_prefix(b"refs/remotes/") {
                rest.as_bstr()
            } else {
                return false;
            }
        } else {
            return false;
        };

        // Exclude wins first: any exclude glob that matches drops the ref.
        for pat in &self.exclude_pats {
            if gix::glob::wildmatch(pat.as_bstr(), path_to_match, Mode::empty()) {
                return false;
            }
        }
        // With match globs present, at least one must match.
        if !self.match_pats.is_empty() {
            let matched = self
                .match_pats
                .iter()
                .any(|pat| gix::glob::wildmatch(pat.as_bstr(), path_to_match, Mode::empty()));
            if !matched {
                return false;
            }
        }
        true
    }
}

/// Run the describe walk for a single already-resolved commit and print its name.
///
/// `Ok(None)` means the name was printed; `Ok(Some(code))` is git's fatal exit for
/// this commit, which stops the caller from describing any later commit-ish.
fn describe_one(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    opts: &Options,
    filter: &Filter,
) -> Result<Option<ExitCode>> {
    match describe_commit_to_string(repo, commit, opts, filter)? {
        Ok(s) => {
            println!("{s}");
            Ok(None)
        }
        Err(code) => Ok(Some(code)),
    }
}

/// Resolve and format a single commit into its `git describe` string, or return the
/// fatal exit code (message already emitted) for git's "cannot name this" cases.
///
/// Split out from [`describe_one`] so the `<blob>` form can reuse the exact commit
/// describe and append `:<path>` to it, matching `builtin/describe.c:describe_blob()`.
fn describe_commit_to_string(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    opts: &Options,
    filter: &Filter,
) -> Result<std::result::Result<String, ExitCode>> {
    let exact_only = opts.max_candidates == 0;
    // With --exact-match git dies rather than falling back to the hash, so the
    // fallback is withheld here and applied by hand below.
    let fallback = opts.always && !exact_only;
    let id = commit.id();
    let commit_oid = commit.id;

    // Always the low-level primitive: the higher `SelectRef` platform builds its
    // own name map (so a glob filter cannot reach it) *and* its own graph (so the
    // parent-lookup reporting `describe_commit()` gets from `repo_parse_commit()`
    // cannot reach it either). [`build_names`] covers both selector cases, and
    // [`resolve`] owns the graph.
    // ```c
    // n = find_commit_name(&cmit->object.oid);
    // if (n && (tags || all || n->prio == 2)) {
    //         … display_name(n); … return;
    // }
    // …
    // if (debug)
    //         fprintf(stderr, _("No exact match on refs or tags, searching to describe\n"));
    // ```
    //
    // (`builtin/describe.c:571-600`.) The line is the boundary between the two
    // halves of `describe_commit()`: a name sitting on the commit itself is printed
    // without any search, and everything below it is the candidate walk. The gate
    // is exactly "is this commit in the name map", because the map only ever holds
    // the priorities the selector admits.
    let exact_match = (opts.debug || exact_only)
        && build_names(repo, opts.select, filter)?.contains_key(&commit_oid);
    // ```c
    // if (!max_candidates)
    //         die(_("no tag exactly matches '%s'"), oid_to_hex(&cmit->object.oid));
    // if (debug)
    //         fprintf(stderr, _("No exact match on refs or tags, searching to describe\n"));
    // ```
    //
    // (`builtin/describe.c:596-600`.) `--exact-match` is `max_candidates = 0`, and
    // its refusal sits *between* the two halves: after the early return for a name
    // sitting on the commit, and before the line that announces the search. So
    // `describe --exact-match --debug` on an unnamed commit prints the `fatal:` and
    // nothing else — the search it would have described never starts.
    if exact_only && !exact_match {
        return Ok(Err(fatal(format!("no tag exactly matches '{commit_oid}'"))?));
    }
    if opts.debug && !exact_match {
        eprintln!("No exact match on refs or tags, searching to describe");
    }
    let outcome = resolve(
        repo,
        &commit_oid,
        opts.select,
        filter,
        opts.max_candidates,
        fallback,
        opts.first_parent,
        Reporting::On,
    )?;

    let outcome = match outcome {
        Some(o) => o,
        None => {
            if exact_only {
                return Ok(Err(fatal(format!("no tag exactly matches '{commit_oid}'"))?));
            }
            // Distinguish "there are lightweight tags you are ignoring" from "there
            // is nothing reachable at all" the way git does: re-run the same walk
            // with unannotated tags admitted (still honoring the glob filter) and
            // see whether that finds a name.
            //
            // git counts `unannotated_cnt` inside the single walk it already ran,
            // so this second one is the port's own bookkeeping and must stay
            // silent: reporting from it would print the walk's `error:` lines
            // twice for one `git describe`.
            let unannotated_would_help = opts.select == SelectRef::AnnotatedTags && {
                resolve(
                    repo,
                    &commit_oid,
                    SelectRef::AllTags,
                    filter,
                    opts.max_candidates,
                    false,
                    opts.first_parent,
                    Reporting::Off,
                )?
                .is_some()
            };
            let code = if unannotated_would_help {
                fatal(format!(
                    "No annotated tags can describe '{commit_oid}'.\nHowever, there were unannotated tags: try --tags."
                ))?
            } else {
                fatal(format!(
                    "No tags can describe '{commit_oid}'.\nTry --always, or create some tags."
                ))?
            };
            return Ok(Err(code));
        }
    };

    // Both halves of `describe_commit()` that print nothing get here too: the exact
    // match returns at `builtin/describe.c:582` before the narration starts, and
    // `--always` with no candidate returns at `:420` before the block below it. Only
    // a walk that actually produced a candidate table is narrated.
    if opts.debug && !exact_match && !outcome.candidates.is_empty() {
        narrate(repo, &outcome, opts, filter)?;
    }
    Ok(Ok(format_outcome(repo, outcome, &id, opts)?))
}

/// `--debug`'s second half: the candidate table and the walk's totals.
///
/// ```c
/// if (debug) {
///         static int label_width = -1;
///         if (label_width < 0) {
///                 int i, w;
///                 for (i = 0; i < ARRAY_SIZE(prio_names); i++) {
///                         w = strlen(_(prio_names[i]));
///                         if (label_width < w) label_width = w;
///                 }
///         }
///         for (cur_match = 0; cur_match < match_cnt; cur_match++) {
///                 struct possible_tag *t = &all_matches[cur_match];
///                 fprintf(stderr, " %-*s %8d %s\n",
///                         label_width, _(prio_names[t->name->prio]),
///                         t->depth, t->name->path);
///         }
///         fprintf(stderr, _("traversed %lu commits\n"), seen_commits);
///         if (gave_up_on) {
///                 fprintf(stderr,
///                         _("found %i tags; gave up search at %s\n"),
///                         max_candidates,
///                         oid_to_hex(&gave_up_on->object.oid));
///         }
/// }
/// ```
///
/// (`builtin/describe.c:506-529`, with `prio_names[] = { "head", "lightweight",
/// "annotated" }` at `:63-65`.) `label_width` is the widest of those three, so the
/// column is eleven characters wide; the depth column is eight, right aligned.
///
/// `finished search at` is printed earlier, from inside the walk (`:398-400`), and
/// the walk reports the commit it broke on so the line can be replayed here in
/// git's order — ahead of the table, which is written after the walk has ended.
///
/// The name in each row is `t->name->path`: the ref path with `refs/tags/` stripped,
/// or under `--all` only `refs/`. It is *not* the name inside an annotated tag
/// object, which is what the describe string itself uses — a lightweight ref at an
/// annotated tag shows as the ref here and as the tag's own name in the output.
fn narrate(
    repo: &gix::Repository,
    outcome: &Outcome<'static>,
    opts: &Options,
    filter: &Filter,
) -> Result<()> {
    if let Some(id) = &outcome.finished_search_at {
        eprintln!("finished search at {id}");
    }
    let prio_by_oid = build_names_with_prio(repo, opts.select, filter)?;
    for candidate in &outcome.candidates {
        let prio = prio_by_oid.get(&candidate.id).map_or(0, |(_, prio)| *prio);
        let label = match prio {
            2 => "annotated",
            1 => "lightweight",
            _ => "head",
        };
        let path = match opts.prefix_names {
            true => prefixed_name(repo, candidate.name.as_ref())
                .unwrap_or_else(|| candidate.name.as_ref().to_owned()),
            false => candidate.name.as_ref().to_owned(),
        };
        eprintln!(" {label:<11} {:>8} {path}", candidate.depth);
    }
    eprintln!("traversed {} commits", outcome.commits_seen);
    if let Some(id) = &outcome.gave_up_on {
        eprintln!("found {} tags; gave up search at {id}", opts.max_candidates);
    }
    Ok(())
}

/// Whether this walk is the one whose object lookups git would have reported on.
#[derive(Copy, Clone, PartialEq, Eq)]
enum Reporting {
    On,
    Off,
}

/// `repo_parse_commit()`'s reporting, attached to the object lookup the walk was
/// going to make anyway.
///
/// `describe_commit()` calls `repo_parse_commit(the_repository, p)` on every parent
/// of every commit it pops and **ignores the return** (builtin/describe.c:279 and
/// `:429`):
///
/// ```c
/// while (parents) {
///         struct commit *p = parents->item;
///         repo_parse_commit(the_repository, p);
/// ```
///
/// So the walk does not stop for a parent it cannot read — but
/// `parse_commit_gently()` has already spoken on the way past: `error("Could not
/// read %s")` when the object is absent, `error("Object %s not a commit")` when it
/// is present and is something else. Both are stderr side effects with no bearing
/// on the exit code, which is decided later by whether a candidate was found. A
/// graft naming a parent the repository does not have is the everyday way to see
/// one.
///
/// gix's traversal has the same non-fatal shape — `Graph::insert_parents()` skips
/// a parent `try_lookup()` cannot resolve — but it is silent, and it lives in
/// `gix-revwalk`, below this crate. So the reporting is spliced in at the one
/// place the walk asks the object database: the `gix_object::Find` the graph is
/// built on. Nothing about what the traversal *does* with the answer changes,
/// which is exactly what separates this from the aborting lookups `log`,
/// `rev-list` and `merge-base` need — those must fail on a missing object, this
/// one must not.
struct ReportUnreadableParents<'a> {
    repo: &'a gix::Repository,
}

impl gix::objs::Find for ReportUnreadableParents<'_> {
    fn try_find<'a>(
        &self,
        id: &gix::hash::oid,
        buffer: &'a mut Vec<u8>,
    ) -> std::result::Result<Option<gix::objs::Data<'a>>, gix::objs::find::Error> {
        let found = gix::objs::Find::try_find(self.repo, id, buffer)?;
        match &found {
            None => eprintln!("error: Could not read {id}"),
            Some(data) if data.kind != gix::object::Kind::Commit => {
                eprintln!("error: Object {id} not a commit");
            }
            Some(_) => {}
        }
        Ok(found)
    }
}

/// Resolve a commit through the low-level `gix_revision::describe()` primitive with
/// a caller-built candidate map, so `--match`/`--exclude` filtering can be applied
/// before the walk (the `SelectRef` platform builds the map internally, unfiltered)
/// and so the walk's parent lookups can be reported on — see
/// [`ReportUnreadableParents`] for why that has to happen here.
#[expect(clippy::too_many_arguments)]
fn resolve(
    repo: &gix::Repository,
    commit_oid: &ObjectId,
    select: SelectRef,
    filter: &Filter,
    max_candidates: usize,
    fallback: bool,
    first_parent: bool,
    reporting: Reporting,
) -> Result<Option<Outcome<'static>>> {
    let with_prio = build_names_with_prio(repo, select, filter)?;
    // `n->prio == 2`: the candidates that arm the walk's early stop
    // (builtin/describe.c:436-437 and `:446`). Under `--tags`/`--all` a lightweight
    // tag or a branch is a candidate that does *not* arm it.
    let annotated_names: gix::hashtable::HashSet<ObjectId> = with_prio
        .iter()
        .filter(|(_, (_, prio))| *prio == 2)
        .map(|(id, _)| *id)
        .collect();
    let name_by_oid: gix::hashtable::HashMap<ObjectId, Cow<'static, BStr>> =
        with_prio.into_iter().map(|(id, (name, _))| (id, name)).collect();
    // git's `names` hashmap holds *every* ref `get_name()` admits, lightweight tags
    // included ("we still remember lightweight ones, only to give hints in an error
    // message", builtin/describe.c:219-222) — while `name_by_oid` holds only the
    // priorities `select` turns into candidates. The walk's
    // `match_cnt == hashmap_get_size(&names)` stop (builtin/describe.c:418-419) reads
    // the former, so it gets the wide count: every filtered ref under `--all`, every
    // filtered tag otherwise.
    let names_total = build_names(
        repo,
        match select {
            SelectRef::AllRefs => SelectRef::AllRefs,
            _ => SelectRef::AllTags,
        },
        filter,
    )?
    .len();
    let cache = repo.commit_graph_if_enabled()?;
    let options = DescribeOptions {
        name_by_oid,
        max_candidates,
        fallback_to_oid: fallback,
        first_parent,
        names_total: Some(names_total),
        annotated_names: Some(annotated_names),
    };
    // The reporting graph is `Repository::revision_graph()` with the object
    // lookups wrapped; the graft table has to come along either way, or the walk
    // would follow the recorded parents instead of the grafted ones.
    let outcome = match reporting {
        Reporting::On => {
            let mut graph = gix::revwalk::Graph::new(ReportUnreadableParents { repo }, cache.as_ref())
                .with_grafts(Some(repo.commit_grafts().clone()));
            gix::revision::plumbing::describe(commit_oid, &mut graph, options)
        }
        Reporting::Off => {
            let mut graph =
                repo.revision_graph::<gix::revision::plumbing::describe::Flags>(cache.as_ref());
            gix::revision::plumbing::describe(commit_oid, &mut graph, options)
        }
    }
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(outcome)
}

/// Build the `name_by_oid` candidate map for `select`, dropping refs the glob filter
/// rejects. This mirrors gix's `SelectRef::names()` (the priority/time tie-breaks and
/// the "more recent wins on id collision" hashmap semantics are load-bearing) with
/// `Filter::accepts()` — git's `get_name()` accept test — spliced into the iteration.
///
/// The priority rides along because `--debug` prints it: git's candidate table names
/// each entry `head`/`lightweight`/`annotated` from `n->prio`, and the walk itself
/// only ever sees the name.
fn build_names_with_prio(
    repo: &gix::Repository,
    select: SelectRef,
    filter: &Filter,
) -> Result<gix::hashtable::HashMap<ObjectId, (Cow<'static, BStr>, u8)>> {
    let platform = repo.references()?;
    let map = match select {
        SelectRef::AnnotatedTags => {
            // Only annotated tags become prio-2 candidates. git's test is
            // `peel_iterated_oid()` followed by `is_annotated = !oideq(oid, &peeled)`
            // (`builtin/describe.c:198-204`): the ref is annotated when the object it
            // names is *not* the object it peels to, and the peel runs all the way
            // down. A tag object whose target is another tag object — the `outer` →
            // `inner` chain — therefore still records the commit at the bottom, and a
            // *lightweight* ref pointing at a tag object counts as annotated too.
            // Stopping after a single `tag.target_id()` hop lost both, which is why
            // `describe --match 'outer*'` used to answer "No annotated tags can
            // describe" where stock answers `outer-2-g<oid>`.
            let mut tags: Vec<(ObjectId, i64, Cow<'static, BStr>)> = platform
                .tags()?
                .filter_map(Result::ok)
                .filter_map(|mut r| {
                    if !filter.admits(r.name().as_bstr()) {
                        return None;
                    }
                    let target_id = r.target().try_id().map(ToOwned::to_owned)?;
                    let peeled = r.peel_to_id().ok()?.detach();
                    if peeled == target_id {
                        return None;
                    }
                    // `lookup_commit_reference_gently()` in `describe_commit()`: only a
                    // peel that lands on a commit ever enters the walk's name map, so a
                    // tag on a blob or a tree drops out here.
                    repo.find_object(peeled).ok()?.try_into_commit().ok()?;
                    let tag = repo.find_object(target_id).ok()?.try_into_tag().ok()?;
                    let tag_time = tag
                        .tagger()
                        .ok()
                        .and_then(|s| s.map(|s| s.seconds()))
                        .unwrap_or(0);
                    let name: Cow<'static, BStr> = Cow::Owned(r.name().shorten().to_owned());
                    Some((peeled, tag_time, name))
                })
                .collect();
            // Sort by time ascending, then name descending; later entries overwrite
            // earlier ones when collected into the hashmap.
            tags.sort_by(|(_, a_time, a_name), (_, b_time, b_name)| {
                a_time.cmp(b_time).then_with(|| b_name.cmp(a_name))
            });
            tags.into_iter()
                .map(|(id, _, name)| (id, (name, 2u8)))
                .collect()
        }
        SelectRef::AllTags | SelectRef::AllRefs => {
            let mut refs: Vec<(ObjectId, u8, i64, Cow<'static, BStr>)> = match select {
                SelectRef::AllRefs => platform.all()?,
                _ => platform.tags()?,
            }
            .filter_map(Result::ok)
            .filter_map(|mut r| {
                if !filter.admits(r.name().as_bstr()) {
                    return None;
                }
                let target_id = r.target().try_id().map(ToOwned::to_owned);
                let peeled = r.peel_to_id().ok()?.detach();
                // ```c
                // if (is_annotated)      prio = 2;
                // else if (is_tag)       prio = 1;
                // else                   prio = 0;
                // ```
                //
                // (builtin/describe.c:224-229, with `is_tag` being `refs/tags/`.) Under
                // `--all` a lightweight tag still outranks a branch pointing at the same
                // commit, which is what `add_to_known_names()`' `e->prio < prio` keeps.
                let is_tag = r.name().as_bstr().starts_with(b"refs/tags/");
                let (prio, tag_time): (u8, i64) = match target_id {
                    Some(tid) if peeled != tid => {
                        let tag = repo.find_object(tid).ok()?.try_into_tag().ok()?;
                        let tag_time =
                            tag.tagger().ok().and_then(|s| s.map(|s| s.seconds())).unwrap_or(0);
                        (2, tag_time)
                    }
                    _ if is_tag => (1, 0),
                    _ => (0, 0),
                };
                let name: Cow<'static, BStr> = Cow::Owned(r.name().shorten().to_owned());
                Some((peeled, prio, tag_time, name))
            })
            .collect();
            // By priority, then time ascending, then name descending; later entries
            // overwrite earlier ones on collection into the hashmap.
            refs.sort_by(|(_, a_prio, a_time, a_name), (_, b_prio, b_time, b_name)| {
                a_prio
                    .cmp(b_prio)
                    .then_with(|| a_time.cmp(b_time))
                    .then_with(|| b_name.cmp(a_name))
            });
            refs.into_iter()
                .map(|(id, prio, _, name)| (id, (name, prio)))
                .collect()
        }
    };
    Ok(map)
}

/// [`build_names_with_prio`] reduced to the `name_by_oid` map the walk takes.
fn build_names(
    repo: &gix::Repository,
    select: SelectRef,
    filter: &Filter,
) -> Result<gix::hashtable::HashMap<ObjectId, Cow<'static, BStr>>> {
    Ok(build_names_with_prio(repo, select, filter)?
        .into_iter()
        .map(|(id, (name, _))| (id, name))
        .collect())
}

/// Format an already-resolved outcome into git's describe string.
fn format_outcome(
    repo: &gix::Repository,
    mut outcome: Outcome<'static>,
    id: &gix::Id<'_>,
    opts: &Options,
) -> Result<String> {
    // gix shortens ref names (`refs/heads/main` -> `main`); `--all` wants git's
    // form, which only strips `refs/`. Rewrite before formatting so the long form
    // (`heads/main-2-gabc1234`) picks the prefixed name up as well.
    // ```c
    // if (n->tag && !n->name_checked) {
    //         if (strcmp(n->tag->tag, all ? n->path + 5 : n->path))
    //                 warning(_("tag '%s' is externally known as '%s'"),
    //                         all ? n->path + 5 : n->path, n->tag->tag);
    //         n->name_checked = 1;
    // }
    //
    // if (n->tag) {
    //         if (all) strbuf_addstr(&dst, "tags/");
    //         strbuf_addstr(&dst, n->tag->tag);
    // } else {
    //         strbuf_addstr(&dst, n->path);
    // }
    // ```
    //
    // (`display_name()`, builtin/describe.c:112-134.) An annotated tag is printed
    // under the name recorded *inside* the tag object, not under the ref that
    // reached it — so a lightweight `refs/tags/light-to-tag` pointing at an
    // annotated tag object whose own name is `inner` describes as `inner`, with a
    // warning naming both. gitoxide carries the ref name through instead, which
    // printed `light-to-tag-2-g725c7d5` where stock prints `inner-2-g725c7d5`.
    //
    // `misnamed` and `tagged` are `n->misnamed` and `get_tagged_oid(n->tag)`, which
    // decide `append_suffix()` below. The warning names `n->path`, the ref less
    // `refs/tags/`, or under --all less `refs/` only (`get_name()`, :155-160).
    let mut misnamed = false;
    let mut tagged: Option<gix::ObjectId> = None;
    if let Some(name) = outcome.name.as_deref() {
        if let Some((embedded, target)) = annotated_tag_name(repo, name) {
            tagged = Some(target);
            if embedded != name {
                let path = match opts.prefix_names {
                    true => format!("tags/{name}"),
                    false => name.to_string(),
                };
                // `n->name_checked` (builtin/describe.c:304-311) lives on the
                // commit_name for the whole process, so `describe A B` warns
                // about a misnamed tag once, however many arguments it names.
                static NAME_CHECKED: std::sync::Mutex<std::collections::BTreeSet<String>> =
                    std::sync::Mutex::new(std::collections::BTreeSet::new());
                if NAME_CHECKED.lock().map_or(true, |mut seen| seen.insert(path.clone())) {
                    eprintln!(
                        "warning: tag '{}' is externally known as '{}'",
                        path, embedded
                    );
                }
                misnamed = true;
            }
            let shown: BString = match opts.prefix_names {
                true => {
                    let mut b = BString::from(b"tags/".to_vec());
                    b.extend_from_slice(&embedded);
                    b
                }
                false => embedded,
            };
            outcome.name = Some(Cow::Owned(shown));
        }
    }
    if opts.prefix_names {
        let prefixed = outcome
            .name
            .as_deref()
            // Already carries git's `tags/` prefix when it came off a tag object.
            .filter(|name| !name.starts_with(b"tags/"))
            .and_then(|name| prefixed_name(repo, name));
        if let Some(full) = prefixed {
            outcome.name = Some(Cow::Owned(full));
        }
    }

    // ```c
    // /* exact match */
    // append_name(n, dst);
    // if (n->misnamed || longformat)
    //         append_suffix(0, n->tag ? get_tagged_oid(n->tag) : &cmit->object.oid, dst);
    // …
    // append_name(all_matches[0].name, dst);
    // if (all_matches[0].name->misnamed || abbrev)
    //         append_suffix(all_matches[0].depth, &cmit->object.oid, dst);
    // ```
    //
    // (builtin/describe.c:343-346, :493-495.) Only the exact match reaches depth
    // 0, and its tail names the object the tag points at: the commit, or for a tag
    // of a tag the inner tag. A misnamed tag keeps its tail even under --abbrev=0,
    // where `repo_find_unique_abbrev(oid, 0)` is the whole hex.
    let mut out = match &outcome.name {
        Some(name) if misnamed || (outcome.depth == 0 && tagged.is_some() && opts.long) => {
            let exact = outcome.depth == 0;
            let oid = match exact {
                true => tagged.unwrap_or(outcome.id),
                false => outcome.id,
            };
            let hex = match opts.abbrev {
                Some(0) => oid.to_string(),
                _ => {
                    use gix::prelude::ObjectIdExt as _;
                    let attached = oid.attach(repo);
                    let len = hex_len(&attached, opts.abbrev)?;
                    oid.to_hex_with_len(len).to_string()
                }
            };
            format!("{name}-{}-g{hex}", outcome.depth)
        }
        _ if opts.abbrev == Some(0) => match &outcome.name {
            Some(name) => name.to_string(),
            // Only reachable via --always, where git prints the id in full.
            None => outcome.id.to_string(),
        },
        _ => {
            let hex = hex_len(id, opts.abbrev)?;
            let mut format = outcome.into_format(hex);
            format.long(opts.long);
            format.to_string()
        }
    };

    if let Some(mark) = &opts.dirty_mark {
        out.push_str(mark);
    }

    Ok(out)
}

/// git's abbreviation clamp: below `MINIMUM_ABBREV` it widens to 4, above the hash
/// width it saturates, and an absent value means "let the repo size decide".
///
/// `--abbrev=<n>` is a **floor**, not a width: `describe_commit()` renders the tail
/// with `repo_find_unique_abbrev(oid, abbrev)`, which starts at `n` and widens
/// until the prefix names one object. On a repository where two objects share four
/// hex characters, stock `git describe --always --abbrev=4` prints five for the
/// colliding id and four for every other. Cutting at `n` printed the ambiguous
/// four.
fn hex_len(id: &gix::Id<'_>, abbrev: Option<i64>) -> Result<usize> {
    let full = id.kind().len_in_hex();
    Ok(match abbrev {
        Some(n) => {
            let floor = (n.max(4) as usize).min(full);
            crate::abbrev::unique_abbrev(id.repo, &id.detach(), floor).len()
        }
        None => id.shorten()?.hex_len(),
    })
}

/// `--dirty`'s `run_diff_index(&revs, 0)` over `diff-index --quiet HEAD --`
/// (builtin/describe.c:768-779): whether the work tree differs from `HEAD`.
///
/// The walk goes in path order and `oneway_diff()` stops at the first path that
/// queued a change (`diff_can_quit_early()`, diff-lib.c:550-553, diff.c:7539-7544).
/// Every path it reaches first passes through `get_stat_data()` (diff-lib.c:320-345),
/// whose `match_stat_with_submodule()` dies in `is_submodule_modified()` on a gitlink
/// whose `<path>/.git` is no git directory — so that gitlink is fatal unless a change
/// sorts ahead of it. `submodule.<name>.ignore=dirty|all` keeps the call from
/// happening (diff-lib.c:93-104).
fn dirty_or_die_at_unusable_gitlink(repo: &gix::Repository, index: &gix::index::File) -> Result<bool> {
    use gix::submodule::config::Ignore;
    let mut ignore = super::diff_index::GitlinkIgnore::from_submodule_config(repo);
    let unusable = super::worktree_filespec::unusable_gitlinks(repo, index, |p| {
        !matches!(ignore.get(&p.to_owned()), Ignore::Dirty | Ignore::All)
    });
    let Some((first, message)) = unusable.first() else {
        return Ok(repo.is_dirty()?);
    };
    let ahead = |p: &BStr| p < first.as_bstr();

    let head_tree_id = repo.head_tree_id_or_empty()?;
    let mut staged_ahead = false;
    repo.tree_index_status(
        &head_tree_id,
        index,
        None,
        gix::status::tree_index::TrackRenames::Disabled,
        |change, _, _| {
            if ahead(change.location()) {
                staged_ahead = true;
                return Ok::<_, std::convert::Infallible>(std::ops::ControlFlow::Break(()));
            }
            Ok(std::ops::ControlFlow::Continue(()))
        },
    )?;
    if staged_ahead {
        return Ok(true);
    }

    // The worktree side, with the gitlinks git would die on left out so that the
    // comparison of every other path can finish; only a change ahead of the first
    // one decides anything.
    let excluded: Vec<BString> = unusable
        .iter()
        .map(|(path, _)| {
            let mut spec = BString::from(":(exclude,literal)");
            spec.extend_from_slice(path);
            spec
        })
        .collect();
    let iter = repo
        .status(gix::features::progress::Discard)?
        .index_worktree_rewrites(None)
        .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
        .index_worktree_options_mut(|opts| {
            opts.dirwalk_options = None;
        })
        .into_index_worktree_iter(excluded)?;
    for item in iter {
        if ahead(item?.rela_path()) {
            return Ok(true);
        }
    }
    crate::git_fatal!("{message}")
}

/// Does any ref the selector would collect (after glob filtering) exist at all?
///
/// This is git's `names.nr` test. Under the default selector git still collects
/// unannotated tags into `names` (they just lose the candidate contest later), so
/// a repo with only lightweight tags is *not* "no names found". With a glob filter,
/// only refs that pass `get_name()`'s accept test count, matching git's post-filter
/// `names.nr`.
fn has_any_name(repo: &gix::Repository, select: SelectRef, filter: &Filter) -> Result<bool> {
    let platform = repo.references()?;
    let mut iter = match select {
        SelectRef::AllRefs => platform.all()?,
        SelectRef::AllTags | SelectRef::AnnotatedTags => platform.tags()?,
    };
    if !filter.is_active() {
        return Ok(iter.next().is_some());
    }
    for r in iter.filter_map(Result::ok) {
        if filter.accepts(r.name().as_bstr()) {
            return Ok(true);
        }
    }
    Ok(false)
}

// ---------------------------------------------------------------------------
// `--contains`: git delegates it to name-rev.
// ---------------------------------------------------------------------------

/// The `--contains` path.
///
/// `cmd_describe()` does not implement `--contains` at all; it builds a name-rev
/// argument vector and calls `cmd_name_rev()` with it
/// (builtin/describe.c:703-752):
///
/// ```c
/// strvec_pushl(&args, "name-rev",
///              "--peel-tag", "--name-only", "--no-undefined", NULL);
/// if (always)
///         strvec_push(&args, "--always");
/// if (!all)
///         strvec_push(&args, "--tags");
///
/// for_each_string_list_item(item, &patterns)
///         strvec_pushf(&args, "--refs=refs/tags/%s", item->string);
/// for_each_string_list_item(item, &exclude_patterns)
///         strvec_pushf(&args, "--exclude=refs/tags/%s", item->string);
///
/// if (all) {
///         … the same two loops again for refs/heads/ and refs/remotes/ …
/// }
///
/// if (argc)
///         strvec_pushv(&args, argv);
/// else
///         strvec_push(&args, "HEAD");
///
/// ret = cmd_name_rev(args.nr, argv_copy, prefix, the_repository);
/// ```
///
/// So the port delegates the same way, to [`crate::porcelain::name_rev`]. A second
/// copy of the name-rev walk used to live here; it disagreed with stock git on
/// every tie in the tip table, because `name_tips()` orders that table with an
/// *unstable* `QSORT` (builtin/name-rev.c:460) whose permutation the standalone
/// port reproduces by calling the platform `qsort` itself, and a re-implementation
/// cannot reproduce by construction. Three annotated tags created in one second on
/// one commit are exactly such a tie, and which one stock names depends on the rest
/// of the tip table: measured against 2.55.0 in two repositories differing only in
/// the refs around that tie group, stock answered `test2^0` in one and `A2^0` in the
/// other, while the stable re-implementation answered `A2^0` in both.
fn run_contains(
    revs: &[&str],
    all: bool,
    always: bool,
    match_pats: &[BString],
    exclude_pats: &[BString],
) -> Result<ExitCode> {
    let mut args: Vec<String> = vec![
        "--peel-tag".into(),
        "--name-only".into(),
        "--no-undefined".into(),
    ];
    if always {
        args.push("--always".into());
    }
    if !all {
        args.push("--tags".into());
    }

    // `refs/tags/` unconditionally; the other two prefixes only under `--all`, and
    // in git's order: every `--refs` for a prefix, then every `--exclude` for it.
    let push_prefix = |prefix: &str, args: &mut Vec<String>| {
        for p in match_pats {
            args.push(format!("--refs={prefix}{p}"));
        }
        for p in exclude_pats {
            args.push(format!("--exclude={prefix}{p}"));
        }
    };
    push_prefix("refs/tags/", &mut args);
    if all {
        push_prefix("refs/heads/", &mut args);
        push_prefix("refs/remotes/", &mut args);
    }

    if revs.is_empty() {
        args.push("HEAD".into());
    } else {
        args.extend(revs.iter().map(|r| (*r).to_string()));
    }

    crate::porcelain::name_rev(&args)
}

/// Map a gix-shortened ref name back to git's `--all` spelling: the full name with
/// only `refs/` stripped. On a name collision git's `replace_name()` order applies —
/// annotated tag, then lightweight tag, then anything else.
/// The name recorded inside the annotated tag object `short` names, or `None` when
/// `refs/tags/<short>` is not a ref that reaches one.
///
/// This is `n->tag->tag` in [`display_name`'s](https://git-scm.com/) terms: the
/// `tag ` header of the object, which a tag can be *created* with and then have
/// the ref renamed out from under, and which `git describe` prefers over the ref
/// name in every case where the two disagree.
fn annotated_tag_name(repo: &gix::Repository, short: &BStr) -> Option<(BString, gix::ObjectId)> {
    let reference = repo.find_reference(format!("refs/tags/{short}").as_str()).ok()?;
    let target = reference.target().try_id()?.to_owned();
    let tag = repo.find_object(target).ok()?.try_into_tag().ok()?;
    let decoded = tag.decode().ok()?;
    Some((BString::from(decoded.name.to_vec()), decoded.target()))
}

fn prefixed_name(repo: &gix::Repository, short: &BStr) -> Option<BString> {
    let platform = repo.references().ok()?;
    let mut best: Option<(u8, BString)> = None;
    for r in platform.all().ok()?.filter_map(Result::ok) {
        if r.name().shorten() != short {
            continue;
        }
        let full: &[u8] = r.name().as_bstr();
        let Some(rest) = full.strip_prefix(b"refs/") else {
            continue;
        };
        let prio = if full.starts_with(b"refs/tags/") {
            // Annotated tags point at a tag object; lightweight ones at the commit.
            let annotated = r
                .try_id()
                .and_then(|id| repo.find_object(id.detach()).ok())
                .is_some_and(|obj| obj.kind == gix::object::Kind::Tag);
            if annotated {
                2
            } else {
                1
            }
        } else {
            0
        };
        let better = match &best {
            Some((best_prio, _)) => prio > *best_prio,
            None => true,
        };
        if better {
            best = Some((prio, BString::from(rest.to_vec())));
        }
    }
    best.map(|(_, name)| name)
}

/// Parse a numeric option value the way git's `--abbrev` does: C `strtol` into a
/// 32-bit `int`.
///
/// Faithful to `parse_opt_abbrev_cb` in git's `parse-options-cb.c`:
/// ```text
///   * optional leading whitespace, then an optional `+`/`-`, then decimal digits;
///   * `None` (git's `error: … expects a numerical value`, exit 129) is returned
///     only when no digit is consumed or non-digit bytes trail the number
///     (e.g. ``, `abc`, `0x10`, `12abc`, `8 `);
///   * overflow does not error, and the `long` is narrowed to the low 32 bits
///     by the assignment to `int` (see [`crate::abbrev::parse_opt_abbrev_value`],
///     which owns those quirks). The caller stores this and lets `hex_len`
///     apply git's later `MINIMUM_ABBREV`/`hexsz` clamp.
/// ```
fn parse_c_int(s: &str) -> Option<i64> {
    crate::abbrev::parse_opt_abbrev_value(s).map(i64::from)
}

/// git's fatal convention: `fatal: <msg>` on stderr, exit 128.
fn fatal(msg: impl Display) -> Result<ExitCode> {
    eprintln!("fatal: {msg}");
    Ok(ExitCode::from(128))
}

/// git's parse-options convention for an unrecognized flag: the error, then the
/// full usage block, exit 129.
fn unknown_option_error(name: &str) -> Result<ExitCode> {
    eprintln!("error: unknown option `{name}'");
    eprint!("{USAGE}");
    Ok(ExitCode::from(129))
}

/// `PARSE_OPT_UNKNOWN` (parse-options.c:889-898), which names a *switch* when
/// the rejected argument was a short one:
///
/// ```c
/// if (ctx.argv[0][1] == '-') {
///         error(_("unknown option `%s'"), ctx.argv[0] + 2);
/// } else if (isascii(*ctx.opt)) {
///         error(_("unknown switch `%c'"), *ctx.opt);
/// } else {
///         error(_("unknown non-ascii option in string: `%s'"), ctx.argv[0]);
/// }
/// ```
///
/// `git describe -Z` therefore says `unknown switch \`Z'`, not `unknown option`;
/// this command has no short options of its own beyond `-h`, so the first
/// character of the argument is always the one it names.
fn unknown_arg_error(arg: &str) -> Result<ExitCode> {
    match arg.strip_prefix("--") {
        Some(body) => unknown_option_error(body),
        None => {
            let c = arg[1..].chars().next().unwrap_or_default();
            match c.is_ascii() {
                true => unknown_option_switch(&format!("unknown switch `{c}'")),
                false => unknown_option_switch(&format!(
                    "unknown non-ascii option in string: `{arg}'"
                )),
            }
        }
    }
}

/// The same stderr-plus-usage shape as [`unknown_option_error`], for a message
/// that is already fully rendered.
fn unknown_option_switch(msg: &str) -> Result<ExitCode> {
    eprintln!("error: {msg}");
    eprint!("{USAGE}");
    Ok(ExitCode::from(129))
}

/// parse-options' message for a malformed `OPT_INTEGER`-style value (no usage block).
fn numerical_value_error(name: &str) -> Result<ExitCode> {
    eprintln!("error: option `{name}' expects a numerical value");
    Ok(ExitCode::from(129))
}

/// parse-options' message for a value-taking option given without its value.
fn missing_value_error(name: &str) -> Result<ExitCode> {
    eprintln!("error: option `{name}' requires a value");
    Ok(ExitCode::from(129))
}

/// `OPT_INTEGER` through the shared `parse-options` grammar, so `--candidates`
/// reads base-0 and `k`/`m`/`g` values the way stock git does. Whichever of
/// git's three diagnostics applies is printed, then exit 129.
fn opt_integer(name: &str, value: &str) -> std::result::Result<i64, ExitCode> {
    crate::optint::integer(&crate::optint::long_opt(name), value).map_err(|e| {
        eprintln!("error: {e}");
        ExitCode::from(129)
    })
}

const USAGE: &str = "\
usage: git describe [--all] [--tags] [--contains] [--abbrev=<n>] [<commit-ish>...]
   or: git describe [--all] [--tags] [--contains] [--abbrev=<n>] --dirty[=<mark>]
   or: git describe <blob>

    --[no-]contains       find the tag that comes after the commit
    --[no-]debug          debug search strategy on stderr
    --[no-]all            use any ref
    --[no-]tags           use any tag, even unannotated
    --[no-]long           always use long format
    --[no-]first-parent   only follow first parent
    --[no-]abbrev[=<n>]   use <n> digits to display object names
    --[no-]exact-match    only output exact matches
    --[no-]candidates <n> consider <n> most recent tags (default: 10)
    --[no-]match <pattern>
                          only consider tags matching <pattern>
    --[no-]exclude <pattern>
                          do not consider tags matching <pattern>
    --[no-]always         show abbreviated commit object as fallback
    --[no-]dirty[=<mark>] append <mark> on dirty working tree (default: \"-dirty\")
    --[no-]broken[=<mark>]
                          append <mark> on broken working tree (default: \"-broken\")

";

/// `run_command()` on a `cp.git_cmd = 1; cp.no_stdin = 1; cp.no_stdout = 1;` child
/// (builtin/describe.c:729-741): stdin and stdout on `/dev/null`, stderr inherited,
/// after `start_command()`'s `fflush(NULL)` (run-command.c:743). The answer is
/// `wait_or_whine()`'s: the exit status, `-1` when the child could not be started,
/// and `128 + signo` for a child killed by a signal (run-command.c:574-585).
fn run_git_child(args: &[&str]) -> i32 {
    use std::process::{Command, Stdio};
    let Ok(exe) = crate::hosted::git_exe() else {
        return -1;
    };
    crate::cstdio::before_spawn();
    let status = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status();
    match status {
        Ok(status) => status.code().unwrap_or_else(|| {
            use std::os::unix::process::ExitStatusExt;
            status.signal().map_or(-1, |sig| sig + 128)
        }),
        Err(_) => -1,
    }
}
