//! `git shortlog` — summarize `git log` output, grouped by author or committer.
//!
//! A port of git's `builtin/shortlog.c` together with the pieces of
//! `revision.c` that shortlog leans on (its option loop hands every option it
//! does not own to `handle_revision_opt`), plus the two output helpers:
//! `strbuf_add_wrapped_text()` / `strbuf_add_indented_text()` from `utf8.c`
//! (the `-w` line wrapper, shared with every other caller through
//! [`crate::utf8`], so a subject is measured in `git_wcwidth()` columns and
//! non-UTF-8 bytes take git's `assume_utf8` retry) and `split_ident_line()` from
//! `ident.c` (the `Name <email>` splitter the stdin path and
//! `--group=trailer:<tok>` both run their idents through). The commit walk, the mailmap and the ref
//! iteration come from the vendored gitoxide crates.
//!
//! Covered, byte-for-byte against stock git 2.55:
//!   * default long format — `<ident> (<n>):` followed by one indented subject
//!     per commit, oldest first, then a blank line.
//!   * `-s`/`--summary`, `-n`/`--numbered`, `-e`/`--email`, `-c`/`--committer`.
//!   * `-w[<width>[,<indent1>[,<indent2>]]]` — the real wrap algorithm.
//!   * `--group=author|committer|trailer:<tok>|format:<fmt>`, `--group <field>`,
//!     repeated to build git's group bitfield (a commit filed under each field,
//!     deduped per commit as git does), `--no-group`, and the `unknown group
//!     type` / `with stdin is not supported` (single and multiple) failures.
//!     A trailer value shaped like an ident is mailmapped and reduced to the
//!     bare name unless `-e` asked for the address (`parse_ident()`), which is
//!     also what lets its key collide with the author group's and be deduped.
//!   * `--format=<fmt>` — builtin format names are ignored (git only consults
//!     `--format` when it is a *user* format), user formats are expanded. The
//!     format, and each `--group=format:` key, goes through `pretty.c`'s one
//!     expander, shared with `log` and `rev-list`, so every placeholder, the
//!     column and wrap atoms and the `%+`/`%-`/`% ` magic behave as they do there.
//!   * `--date=<fmt>` — validated the way `parse_date_format()` validates it.
//!   * `--abbrev[=<n>]` / `--no-abbrev` — `revs->abbrev`, which `%h`, `%t` and
//!     `%p` render through. The value is clamped to `[MINIMUM_ABBREV, hexsz]`
//!     with no error for a malformed number, and `--no-abbrev` is the whole name.
//!   * revision selection: `<rev>`, `^<rev>`, `<a>..<b>`, `<a>...<b>`,
//!     `<rev>^@` / `<rev>^!` / `<rev>^-[<n>]`, `--not`,
//!     `--all`, `--branches[=<glob>]`, `--tags[=<glob>]`, `--remotes[=<glob>]`,
//!     `--glob=<glob>`, `--exclude=<glob>`, `--ignore-missing`, `--reflog`
//!     (`add_reflogs_to_pending()`: the old and the new id of every entry of
//!     every reflog, HEAD's log first and then each log file below
//!     `$GIT_DIR/logs`, in the unsorted order git's `dir_iterator` reports).
//!   * walk limiting: `--max-count=<n>`/`-<n>`, `--skip=<n>`, `--first-parent`,
//!     `--merges`/`--no-merges`, `--min-parents`/`--max-parents` and their
//!     `--no-` forms, `--since`/`--after`/`--until`/`--before`, `--boundary`,
//!     `--reverse`, `--ancestry-path`, `--date-order`/`--topo-order` and
//!     `--author-date-order` (`REV_SORT_BY_AUTHOR_DATE`).
//!   * path-limited traversal: `<rev>... [--] <path>...`. Everything after `--`
//!     is a pathspec, and without one the first positional that names a file
//!     rather than a revision starts it (`setup_revisions()`'s filename
//!     fallback, see `filename_fallback`); when a revision is pending, a commit is shown iff its diff
//!     against a parent touched a matching path (git's TREESAME test) — a merge
//!     iff it differs from *every* parent, a root commit iff its tree contains a
//!     match, `--first-parent` limiting a merge to its first parent. When no
//!     revision is pending the pathspecs are inert and shortlog reads stdin,
//!     exactly as git does.
//!   * the diff options `setup_revisions()` hands `diff_opt_parse()`
//!     (`-p`, `--stat`, `-M`, `-S <string>`, `--output=<file>`, …), with
//!     `diff_merges_parse_opts()`, `-r`, `-t` and `-v` ahead of them: accepted
//!     and checked as `diff_setup_done()` checks them, with the three effects a
//!     tally can see — `--output` takes the output, `--follow` turns path
//!     limiting off, and `--find-object` and the separate and remerge
//!     `--diff-merges` styles walk full history. A cluster a diff option
//!     stops part-way through is left over, or reported unknown, as the rest
//!     of the cluster.
//!   * message/ident filtering: `--grep`, `--author`, `--committer` (past
//!     `--end-of-options`), each stuck or with its value in the next word,
//!     `--all-match`,
//!     `--invert-grep`, `-i`/`--regexp-ignore-case`, and the dialect selectors
//!     `-F`/`--fixed-strings`, `-E`/`--extended-regexp`, `-P`/`--perl-regexp`,
//!     `--basic-regexp` (see the regex note below).
//!   * the stdin mode git falls into when nothing lands in the pending object
//!     set and stdin is not a terminal.
//!   * exit codes and streams: 0 on success, 128 for the `fatal:` paths, 129
//!     for `-h` (usage on stdout), for an unknown option (usage on stderr),
//!     for `option ... takes no value`, for an unknown `--group` type and for a
//!     malformed `-w` argument.
//!
//!   * history simplification: `--full-history`, `--sparse`/`--dense` and
//!     `--simplify-merges`, through the shared [`super::simplify`] port of
//!     `try_to_simplify_commit()`, `simplify_merges()` and `rewrite_parents()`.
//!     `--simplify-merges` also implies `--topo-order` and turns on parent
//!     rewriting, so `%p`/`%P` print the simplified ancestry and a TREESAME merge
//!     between two relevant commits stays in the output.
//!     `--simplify-by-decoration` is the same passes with `rev_compare_tree()`
//!     asking whether a commit is decorated (revision.c:789-805), which with
//!     no pathspec is the whole question.
//!
//! Not covered — each `bail!`s rather than emitting output that would diverge:
//! `--bisect`, `--alternate-refs`, `--exclude-hidden`,
//! and `--boundary` combined with
//! `--skip`/`--max-count` (git appends boundary commits to the tail of the
//! revision stream, where a limit can truncate them; that interaction is not
//! modelled here). git accepts every one of the unported *option* flags in that
//! list at parse time and only acts on it after parsing every option and
//! resolving every revision, so their bail is *deferred*: an earlier or later
//! `fatal:`/usage error on the same line (e.g. `--bisect --date=v1` → `fatal:
//! unknown date format v1`, exit 128) is reproduced with git's exact exit code,
//! and the unported-flag bail fires only when git itself would have succeeded.
//! `--exclude-first-parent-only` is accepted only when it is
//! provably a no-op — that is, when nothing reachable from the excluded tips is
//! a merge — and bails otherwise.
//!
//! `--grep`/`--author` patterns are compiled to byte regexes through the
//! `regex` crate (`regex::bytes`, `unicode(false)` so matching is byte-oriented
//! like git's `regexec`). git's default dialect is POSIX basic (BRE): its
//! escaped operators (`\(` `\+` `\{` `\|` …) are translated to the crate's bare
//! forms and vice versa; `-E`/`--extended-regexp` and `-P`/`--perl-regexp` pass
//! the pattern through unchanged; `-F`/`--fixed-strings` escapes it to a
//! literal. The last dialect flag on the line wins, as in git's `grep_config`.
//! (`--committer=<pattern>` reaches the revision layer only past
//! `--end-of-options`: before it `committer` is one of shortlog's own boolean
//! options, so git rejects the `=<value>` spelling outright.)
//! Because the crate's regex engine is not glibc/BSD `regcomp` nor PCRE2, an
//! exotic pattern can diverge from git; the common BRE/ERE/literal cases match.
//!
//! Known deviations, both confined to inputs stock git treats specially:
//!   * `-w` measures a code point as one display column, where git uses
//!     `wcwidth()`. Wrapping differs only for subjects containing wide (CJK) or
//!     zero-width characters, or for text that is not valid UTF-8.
//!   * `--remove-empty` is accepted but does nothing. It only matters for a merge
//!     whose parent adds every path the pathspec names, where git treats that
//!     parent as a root and stops walking behind it.

use anyhow::{anyhow, bail, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{IsTerminal, Read, Write};
use std::process::ExitCode;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::hash::ObjectId;

use crate::revfilter::{compile_patterns, Dialect};
use super::diff_color;

/// `cmd_shortlog()`'s `struct option options[]` (builtin/shortlog.c), in table
/// order, as [`super::resolve_long`] reads it.
///
/// It is deliberately only these five. `cmd_shortlog()` steps `parse_options_step()`
/// over this table and routes every `PARSE_OPT_UNKNOWN` to `parse_revision_opt()`
/// (builtin/shortlog.c:430-445), which is `revision.c`'s hand-written argv walk and
/// abbreviates nothing — so the revision options `git shortlog` also accepts must
/// stay exact-match, and are absent here on purpose.
const LONG_OPTS: &[super::LongOpt] = &[
    super::LongOpt { name: "committer",                   neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "numbered",                    neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "summary",                     neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "email",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "group",                       neg: true,  arg: super::Arg::Required },
];
/// The `usage_with_options` block git prints for `-h`, and again after every
/// `error: unknown option ...`. It ends with a blank line.
const USAGE: &str = "\
usage: git shortlog [<options>] [<revision-range>] [[--] <path>...]
   or: git log --pretty=short | git shortlog [<options>]

    -c, --[no-]committer  group by committer rather than author
    -n, --[no-]numbered   sort output according to the number of commits per author
    -s, --[no-]summary    suppress commit descriptions, only provides commit count
    -e, --[no-]email      show the email address of each author
    -w[<w>[,<i1>[,<i2>]]] linewrap output
    --[no-]group <field>  group by field

";

/// git's `wrap_arg_usage`, printed verbatim when `-w`'s argument is malformed.
const WRAP_ARG_USAGE: &str = "-w[<width>[,<indent1>[,<indent2>]]]";

const DEFAULT_WRAPLEN: usize = 76;
const DEFAULT_INDENT1: usize = 6;
const DEFAULT_INDENT2: usize = 9;

/// Parsed command-line options for a single `shortlog` invocation.
struct Opts {
    summary: bool,  // -s: print counts only
    numbered: bool, // -n: sort by descending commit count
    email: bool,    // -e: include the email in the group key
    wrap_lines: bool,
    wrap: usize, // -w width; 0 means "indent but never wrap"
    in1: usize,  // -w indent for the first line of an entry
    in2: usize,  // -w indent for continuation lines
    reverse: bool,
    /// git's `log->groups` bitfield: every group field a commit is filed under.
    /// Author and committer at most once each; any number of trailer/format
    /// fields. Empty means "author".
    groups: Vec<GroupBy>,
    /// `--format=<user format>`; `None` when git would use the subject.
    user_format: Option<String>,
    /// The raw `--date=<fmt>` value, threaded to `%cd`/`%ad` expansion. `None`
    /// leaves those placeholders on git's default (ctime-like) format.
    date_format: Option<String>,
    /// `revs->abbrev` from `--abbrev[=<n>]` / `--no-abbrev`, which `cmd_shortlog()`
    /// copies into `ctx.abbrev` (builtin/shortlog.c:461) for `%h`/`%t`/`%p`.
    /// `None` is git's `DEFAULT_ABBREV` sentinel — the `core.abbrev` default.
    abbrev: Option<usize>,
}

/// `--abbrev[=<n>]` / `--no-abbrev` as the command line gave it, held until the
/// repository's hash width is known. git's `DEFAULT_ABBREV` sentinel — the
/// `core.abbrev` default — is the absence of this value.
enum AbbrevArg {
    /// `--no-abbrev`: `revs->abbrev = 0` (revision.c:2639-2640), which every id
    /// placeholder renders as the whole name.
    Full,
    /// `--abbrev=<n>`, unclamped (revision.c:2643-2648 clamps against `hexsz`).
    Len(String),
}

/// git's `log->groups` bitfield, reduced to the single group this port accepts.
#[derive(Clone, PartialEq, Eq)]
enum GroupBy {
    Author,
    Committer,
    Trailer(String),
    Format(String),
}

/// One grouped identity: how many commits it owns, and (unless `-s`) their
/// subjects in walk order, i.e. newest first.
#[derive(Default)]
struct Group {
    count: usize,
    onelines: Vec<BString>,
}

/// Which ref namespace a pseudo-option selects.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefKind {
    All,
    Branches,
    Tags,
    Remotes,
    Glob,
}

/// A revision-selecting argument, kept in command-line order because `--not`
/// and `--exclude` are positional: they only affect what follows them.
enum RevAction {
    Rev(String),
    Not,
    Exclude(String),
    Refs {
        kind: RefKind,
        pattern: Option<String>,
    },
    /// `--reflog`, whose pending objects are also positional: `--not` before it
    /// files them on the excluded side.
    Reflog,
}

/// Which walk order was requested. git's default is a plain commit-date queue;
/// `--date-order`, `--topo-order` and `--author-date-order` additionally keep
/// parents behind children, the first two ranking the ready set by commit date
/// and the last by author date (`REV_SORT_BY_AUTHOR_DATE`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    Default,
    Date,
    Topo,
    AuthorDate,
}

/// The `rev_info` fields shortlog's walk actually reads.
struct Filters {
    min_parents: usize,
    max_parents: Option<usize>,
    first_parent: bool,
    exclude_first_parent_only: bool,
    /// `handle_revision_opt()`'s count-and-age fields, parsed by
    /// [`crate::revopt`] so shortlog agrees with every other walking verb on the
    /// spellings, the argv arithmetic and the conflict diagnostics.
    counts: crate::revopt::Counts,
    grep: Vec<String>,
    author: Vec<String>,
    /// `--committer=<pattern>`, which only reaches `handle_revision_opt()` past
    /// `--end-of-options`.
    committer: Vec<String>,
    all_match: bool,
    invert_grep: bool,
    ignore_case: bool,
    dialect: Dialect,
    boundary: bool,
    ancestry_path: bool,
    order: Order,
    /// `revs.grep_filter`: the `--grep`/`--author` patterns compiled to byte
    /// regexes, filled in after the parse loop once the final dialect and `-i` are
    /// known. `cmd_shortlog()` reads its mailmap into `log->mailmap`, never
    /// `rev.mailmap`, so `commit_match()` greps the recorded identities.
    commit_filter: crate::revfilter::CommitFilter,
}

/// One commit as produced by the walk, before any per-commit filtering.
struct WalkItem {
    id: ObjectId,
    parents: Vec<ObjectId>,
}

pub fn shortlog(args: &[String]) -> Result<ExitCode> {
    // Dispatch hands us argv with the subcommand at index 0.
    let argv: &[String] = match args.first() {
        Some(a) if a == "shortlog" => &args[1..],
        _ => args,
    };

    let mut opts = Opts {
        summary: false,
        numbered: false,
        email: false,
        wrap_lines: false,
        wrap: DEFAULT_WRAPLEN,
        in1: DEFAULT_INDENT1,
        in2: DEFAULT_INDENT2,
        reverse: false,
        groups: Vec::new(),
        user_format: None,
        date_format: None,
        abbrev: None,
    };

    let mut filters = Filters {
        min_parents: 0,
        max_parents: None,
        first_parent: false,
        exclude_first_parent_only: false,
        counts: crate::revopt::Counts::default(),
        grep: Vec::new(),
        author: Vec::new(),
        committer: Vec::new(),
        all_match: false,
        invert_grep: false,
        ignore_case: false,
        dialect: Dialect::Basic,
        boundary: false,
        ancestry_path: false,
        order: Order::Default,
        commit_filter: crate::revfilter::CommitFilter::default(),
    };

    // `--group` is a bitfield in git; only a single field is ported, so track
    // the two plain bits plus at most one trailer/format field and reject any
    // combination that would make git emit more than one record per commit.
    let mut group_author = false;
    let mut group_committer = false;
    let mut group_special: Vec<GroupBy> = Vec::new();

    let mut actions: Vec<RevAction> = Vec::new();
    // Each action's command-line spelling, parallel to `actions`: the filename
    // fallback refuses a pseudo-option in the tail by its text.
    let mut action_args: Vec<String> = Vec::new();
    let mut ignore_missing = false;
    // `revs->dense` / `revs->simplify_history` / `revs->simplify_merges`, the
    // three knobs the shared [`super::simplify`] passes read.
    let mut dense = true;
    let mut full_history = false;
    let mut simplify_merges = false;
    // `revs->simplify_by_decoration`, which also sets `revs->prune` with no
    // pathspec at all (revision.c:2445-2452).
    let mut simplify_by_decoration = false;
    // Raw pathspecs collected after a `--` separator, in command-line order.
    let mut pathspecs: Vec<Vec<u8>> = Vec::new();

    // git accepts these options but this port cannot reproduce their behavior
    // (bisect/alternate-refs/exclude-hidden change the pending set;
    // simplify-merges changes the walk). git accepts each at
    // parse time and only acts on it after it has parsed every option and
    // resolved every revision — so a `fatal:`/usage error elsewhere on the line
    // is reported first. The bail is therefore deferred: recorded here, acted on
    // only after the parse loop and the revision-resolution loop have had their
    // chance to emit git's exact exit code. Holds the first such flag as written.
    let mut unsupported: Option<String> = None;
    let mut abbrev_arg: Option<AbbrevArg> = None;

    // Once git has consumed any option other than a ref-selecting pseudo-option,
    // the argv slot its error reporter reads has moved on, and a later unknown
    // option is reported as the literal text `(null)`. Reproduced from git 2.55;
    // `--all`, `--branches`, `--tags`, `--remotes`, `--glob`, `--exclude`,
    // `--not` and bare revisions do not arm it, everything else does.
    let mut argv_consumed = false;
    // `--end-of-options` was read, and the first word setup_revisions() would
    // then leave unparsed; see the loop below.
    let mut options_done = false;
    let mut leftover: Option<String> = None;
    // What `handle_revision_opt()`'s `diff_merges_parse_opts()` and
    // `diff_opt_parse()` arms made of the words they claimed; see
    // [`revision_fallback`].
    let mut diff_merges = DiffMerges::default();
    let mut diffopt = super::diff_opt_parse::DiffOpts::default();
    let mut full_diff = false;
    // `--find-object` resolves its value while the option is parsed (diff.c:5510),
    // so the repository is looked up ahead of the loop.
    let mut repo = crate::setup::discover().ok();

    // `setup_revisions()`'s `seen_dashdash`, found in a scan of the whole
    // argument vector before anything is resolved.
    let seen_dashdash = argv.iter().any(|a| a == "--");

    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        i += 1;

        if a == "--" {
            // git stops option parsing at `--`; everything past it — even tokens
            // that look like options or revisions — is a pathspec.
            pathspecs.extend(argv[i..].iter().map(|s| s.as_bytes().to_vec()));
            break;
        }
        // `--end-of-options` ends parse_options_step() and is consumed there
        // (parse-options.c:1119-1124, no PARSE_OPT_KEEP_UNKNOWN_OPT), so every word
        // after it reaches setup_revisions() alone: shortlog's own options and
        // unknown ones are left over for `error: unrecognized argument: %s`
        // (builtin/shortlog.c:457-459).
        if !options_done && a == "--end-of-options" {
            options_done = true;
            continue;
        }
        if a.len() < 2 || !a.starts_with('-') {
            // `handle_revision_arg_1()` refuses a bare `..` before
            // `handle_dotdot()` sees it: it is the pathspec for the parent
            // directory, not `HEAD..HEAD`. See
            // [`crate::objname::is_parent_directory_pathspec`].
            if crate::objname::is_parent_directory_pathspec(a, seen_dashdash) {
                pathspecs.push(a.as_bytes().to_vec());
            } else {
                actions.push(RevAction::Rev(a.to_string()));
                action_args.push(a.to_string());
            }
            continue;
        }

        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates and never takes
        // an `=<value>`, which is why it is absent from [`LONG_OPTS`] and
        // checked here instead. shortlog's table has no `PARSE_OPT_HIDDEN`
        // entry, so `USAGE_FULL` renders the same block `-h` prints.
        if !options_done && a == "--help-all" {
            return Ok(super::show_usage(USAGE));
        }

        // Respell a unique abbreviation as the name it resolves to, so `--numb`
        // reaches the same arm as `--numbered`. `cmd_shortlog()` drives
        // `parse_options_step()` over its own five-entry table and hands whatever
        // that table does not claim to `parse_revision_opt()`, which does no
        // abbreviating — so a name outside [`LONG_OPTS`] must come back untouched,
        // which is exactly what the resolver does.
        let canonical;
        // Asked only before `--end-of-options`: the check prints its refusal as it
        // finds it, and past that point shortlog's table is out of reach.
        if !options_done {
            if let Some(code) = super::long_takes_no_value(a, LONG_OPTS) {
                return Ok(code);
            }
        }
        let a = match super::canonical_long(a, LONG_OPTS) {
            _ if options_done => a,
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(a, &first, &second, USAGE))
            }
        };

        if let Some(long) = a.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };

            // shortlog's own option table. A boolean of git's rejects `=value`.
            // Past `--end-of-options` the table is out of reach: the word goes to
            // `setup_revisions()`, where `--summary` is a diff option and the rest
            // are left over.
            let native_bool = !options_done && matches!(
                name,
                "committer"
                    | "no-committer"
                    | "numbered"
                    | "no-numbered"
                    | "summary"
                    | "no-summary"
                    | "email"
                    | "no-email"
            );
            if native_bool {
                if value.is_some() {
                    eprintln!("error: option `{name}' takes no value");
                    return Ok(ExitCode::from(129));
                }
                match name {
                    "committer" => group_committer = true,
                    "no-committer" => group_committer = false,
                    "numbered" => opts.numbered = true,
                    "no-numbered" => opts.numbered = false,
                    "summary" => opts.summary = true,
                    "no-summary" => opts.summary = false,
                    "email" => opts.email = true,
                    _ => opts.email = false,
                }
                argv_consumed = true;
                continue;
            }

            if !options_done && name == "group" {
                let field = match value {
                    Some(v) => v.to_string(),
                    None => match argv.get(i) {
                        Some(v) => {
                            i += 1;
                            v.clone()
                        }
                        None => {
                            eprintln!("error: option `group' requires a value");
                            return Ok(ExitCode::from(129));
                        }
                    },
                };
                // `strcasecmp()` for the two ident groups, a case-sensitive
                // `skip_prefix()` for `trailer:` and `format:`
                // (`builtin/shortlog.c:335-344`).
                match field.as_str() {
                    f if f.eq_ignore_ascii_case("author") => group_author = true,
                    f if f.eq_ignore_ascii_case("committer") => group_committer = true,
                    _ if field.starts_with("trailer:") => {
                        group_special.push(GroupBy::Trailer(field["trailer:".len()..].to_string()));
                    }
                    _ if field.starts_with("format:") => {
                        group_special.push(GroupBy::Format(field["format:".len()..].to_string()));
                    }
                    // git's fallback: a group value that carries a `%` is an
                    // implicit format, exactly as if written `format:<value>`.
                    _ if field.contains('%') => {
                        group_special.push(GroupBy::Format(field.clone()));
                    }
                    other => {
                        eprintln!("error: unknown group type: {other}");
                        return Ok(ExitCode::from(129));
                    }
                }
                argv_consumed = true;
                continue;
            }
            if !options_done && name == "no-group" {
                group_author = false;
                group_committer = false;
                group_special.clear();
                argv_consumed = true;
                continue;
            }

            // Ref-selecting pseudo-options. These are the ones that leave git's
            // error reporter pointing at the real argv slot.
            let pseudo = match name {
                "all" if value.is_none() => Some(RevAction::Refs {
                    kind: RefKind::All,
                    pattern: None,
                }),
                "branches" => Some(RevAction::Refs {
                    kind: RefKind::Branches,
                    pattern: value.map(str::to_string),
                }),
                "tags" => Some(RevAction::Refs {
                    kind: RefKind::Tags,
                    pattern: value.map(str::to_string),
                }),
                "remotes" => Some(RevAction::Refs {
                    kind: RefKind::Remotes,
                    pattern: value.map(str::to_string),
                }),
                "glob" if value.is_some() => Some(RevAction::Refs {
                    kind: RefKind::Glob,
                    pattern: value.map(str::to_string),
                }),
                "exclude" if value.is_some() => {
                    Some(RevAction::Exclude(value.unwrap_or_default().to_string()))
                }
                "not" if value.is_none() => Some(RevAction::Not),
                "reflog" if value.is_none() => Some(RevAction::Reflog),
                _ => None,
            };
            if let Some(action) = pseudo {
                actions.push(action);
                action_args.push(a.to_string());
                continue;
            }
            if matches!(name, "bisect" | "alternate-refs" | "exclude-hidden") {
                // git accepts these; defer the bail so a later parse-time fatal
                // (e.g. `--date=v1`) or a bad revision still reports git's code.
                // `handle_revision_pseudo_opt()` owns them, so — like the ref
                // selectors above — they leave git's error reporter pointing at
                // the real argv slot and must not arm `argv_consumed`.
                if unsupported.is_none() {
                    unsupported = Some(a.to_string());
                }
                continue;
            }

            // The count-and-age arm of `handle_revision_opt()`, which
            // `parse_revision_opt()` reaches for every word shortlog's own table
            // does not claim (builtin/shortlog.c:444). Every one of these takes
            // its value attached *or* in the next argv slot, because
            // `parse_long_opt()` (diff.c:5380-5399) accepts both.
            match apply_count_opt(argv, i - 1, &mut filters) {
                Some(Ok(consumed)) => {
                    i += consumed - 1;
                    argv_consumed = true;
                    continue;
                }
                Some(Err(code)) => return Ok(code),
                None => {}
            }

            // `--date`, `--author`, `--committer` and `--grep` take their value
            // through `parse_long_opt()` as well (revision.c:2702-2724), so a bare
            // spelling takes the next word. `--committer` gets here only past
            // `--end-of-options`; before it, shortlog's own table claims it.
            let (name, value) = match (name, value) {
                ("date" | "author" | "committer" | "grep", None) => {
                    match argv[..revision_args_end(argv, i - 1, options_done)].get(i) {
                        Some(next) => {
                            i += 1;
                            (name, Some(next.as_str()))
                        }
                        None => {
                            eprintln!("fatal: Option '--{name}' requires a value");
                            return Ok(ExitCode::from(128));
                        }
                    }
                }
                given => given,
            };

            // Everything else is a revision-walk option.
            match (name, value) {
                ("min-parents", Some(v)) => match int_arg(v) {
                    // A negative floor admits every commit, exactly like zero.
                    Ok(n) => filters.min_parents = n.max(0) as usize,
                    Err(code) => return Ok(code),
                },
                ("max-parents", Some(v)) => match int_arg(v) {
                    // git's sentinel: a negative ceiling means "no maximum".
                    Ok(n) => filters.max_parents = (n >= 0).then_some(n as usize),
                    Err(code) => return Ok(code),
                },
                ("no-min-parents", None) => filters.min_parents = 0,
                ("no-max-parents", None) => filters.max_parents = None,
                ("merges", None) => filters.min_parents = 2,
                ("no-merges", None) => filters.max_parents = Some(1),
                ("first-parent", None) => filters.first_parent = true,
                ("exclude-first-parent-only", None) => filters.exclude_first_parent_only = true,
                // `handle_revision_opt()`'s last arm hands whatever it does not
                // claim to `diff_opt_parse()` (revision.c:2720-2724), which is
                // how the colour family reaches a command that renders no diff.
                // Nothing shortlog prints is coloured, so each is accepted and
                // inert — but the values are still checked, because
                // `diff_opt_parse` checks them before anything is resolved.
                ("color" | "no-color", None) => {}
                ("color", Some(v)) => {
                    if diff_color::parse_color_when(v).is_none() {
                        eprintln!(
                            "error: option `color' expects \"always\", \"auto\", or \"never\""
                        );
                        return Ok(ExitCode::from(129));
                    }
                }
                ("color-moved" | "no-color-moved", None) => {}
                ("color-moved", Some(v)) => {
                    if diff_color::parse_color_moved(v).is_none() {
                        eprintln!(
                            "error: color moved setting must be one of 'no', 'default', \
                             'blocks', 'zebra', 'dimmed-zebra', 'plain'"
                        );
                        eprintln!("error: bad --color-moved argument: {v}");
                        return Ok(ExitCode::from(129));
                    }
                }
                ("color-words", _) => {}
                // `revs->children` builds a child map and `--objects`/`--unpacked`
                // widen the *object* walk; a commit tally reads neither, so all
                // three are accepted and change nothing.
                ("children" | "objects" | "unpacked", None) => {}
                // `revs->rewrite_parents = 1; revs->print_parents = 1;`
                // (revision.c:2491-2493): parent rewriting changes the parents a
                // commit is shown with, not which commits are walked, so like
                // `--children` it leaves the tally as it was.
                ("parents", None) => {}
                // `get_commit_format(NULL, revs)` and `get_commit_format("oneline",
                // revs)` (revision.c:2594-2597, :2648-2652) both set a built-in
                // format, so a `--format=<user>` before them stops applying and
                // shortlog goes back to the subject line (builtin/shortlog.c:461).
                ("pretty" | "oneline", None) => opts.user_format = None,
                // `revision_opts_finish()`'s companion check in
                // `setup_revisions()`: a reflog pattern with no reflog walk is
                // refused before any revision is resolved, and shortlog runs the
                // same `setup_revisions()` (builtin/shortlog.c:455). The walk
                // itself is not ported, so only the refusal is answered here —
                // `--walk-reflogs` still falls through to the deferred bail.
                ("grep-reflog", _)
                    if !argv
                        .iter()
                        .any(|w| w == "--walk-reflogs" || w == "-g" || w == "--reflog") =>
                {
                    eprintln!("fatal: the option '--grep-reflog' requires '--walk-reflogs'");
                    return Ok(ExitCode::from(128));
                }
                ("author", Some(v)) => filters.author.push(v.to_string()),
                ("committer", Some(v)) => filters.committer.push(v.to_string()),
                ("grep", Some(v)) => filters.grep.push(v.to_string()),
                ("all-match", None) => filters.all_match = true,
                ("invert-grep", None) => filters.invert_grep = true,
                ("regexp-ignore-case", None) => filters.ignore_case = true,
                ("fixed-strings", None) => filters.dialect = Dialect::Fixed,
                // Regex-dialect selectors, last-wins like git's `grep_config`.
                // The pattern is compiled through the `regex` crate after the
                // loop, so the dialect only decides how the pattern text is read.
                ("basic-regexp", None) => filters.dialect = Dialect::Basic,
                ("extended-regexp", None) => filters.dialect = Dialect::Extended,
                ("perl-regexp", None) => filters.dialect = Dialect::Perl,
                ("boundary", None) => filters.boundary = true,
                ("ancestry-path", None) => filters.ancestry_path = true,
                ("reverse", None) => opts.reverse = true,
                ("date-order", None) => filters.order = Order::Date,
                ("topo-order", None) => filters.order = Order::Topo,
                ("author-date-order", None) => filters.order = Order::AuthorDate,
                // `revs->simplify_merges = 1; revs->topo_order = 1;
                //  revs->rewrite_parents = 1; revs->simplify_history = 0;`
                // The sort *order* is untouched — `--simplify-merges` only forces
                // the walk to be topological, which is already what an unset
                // `--date-order`/`--author-date-order` means, so an order named
                // anywhere on the line still wins.
                ("simplify-merges", None) => {
                    simplify_merges = true;
                    full_history = true;
                }
                // `--simplify-merges` with `rev_compare_tree()` asking about
                // decorations instead of paths (revision.c:789-805, 2445-2452).
                ("simplify-by-decoration", None) => {
                    simplify_by_decoration = true;
                    simplify_merges = true;
                    full_history = true;
                }
                ("ignore-missing", None) => ignore_missing = true,
                // History-simplification modes. `--dense` is the default;
                // `--sparse` clears `revs->dense`, which stops an ordinary commit
                // from ever being TREESAME and turns off the display filter.
                ("dense", None) => dense = true,
                ("sparse", None) => dense = false,
                ("full-history", None) => full_history = true,
                // `--remove-empty` (`revs->remove_empty_trees`) is not ported; it
                // only bites a merge whose parent introduces every matching path.
                ("remove-empty", None) => {}
                // `handle_revision_opt()`'s display switches (revision.c:2575-2668).
                // Each only sets a `rev_info` field that `show_log()` and
                // `log_tree_diff()` read, and `cmd_shortlog()` takes nothing from
                // `rev` but the format kind, the abbreviation, the output file and
                // the date mode (builtin/shortlog.c:460-463), so all are accepted
                // and change nothing. `--expand-tabs=<n>` still dies on a value
                // `strtol_i()` refuses (revision.c:2579-2583).
                (
                    "log-size" | "abbrev-commit" | "no-abbrev-commit" | "show-signature"
                    | "no-show-signature" | "expand-tabs" | "no-expand-tabs" | "show-notes"
                    | "notes" | "no-notes" | "standard-notes" | "no-standard-notes"
                    | "show-notes-by-default" | "show-linear-break" | "encode-email-headers"
                    | "no-encode-email-headers" | "root" | "no-commit-id" | "always",
                    None,
                ) => {}
                // `revs->full_diff` (revision.c:2692-2694) keeps the pathspec out of
                // `revs->diffopt`, which `diff_setup_done()` reads for `--follow`.
                ("full-diff", None) => full_diff = true,
                ("show-linear-break" | "show-notes" | "notes", Some(_)) => {}
                ("expand-tabs", Some(v)) => {
                    if !crate::revopt::strtol_i(v).is_some_and(|n| n >= 0) {
                        eprintln!("fatal: '{v}': not a non-negative integer");
                        return Ok(ExitCode::from(128));
                    }
                }
                // `revs->date_mode.type = DATE_RELATIVE` (revision.c:2660-2662),
                // the date mode `%ad`/`%cd` read.
                ("relative-date", None) => opts.date_format = Some("relative".to_string()),
                ("date", Some(fmt)) => {
                    if !is_known_date_format(fmt) {
                        eprintln!("fatal: unknown date format {fmt}");
                        return Ok(ExitCode::from(128));
                    }
                    opts.date_format = Some(fmt.to_string());
                }
                ("format" | "pretty", Some(arg)) => match parse_pretty(arg) {
                    Ok(Some(user)) => opts.user_format = user,
                    Ok(None) => {
                        eprintln!("fatal: invalid --pretty format: {arg}");
                        return Ok(ExitCode::from(128));
                    }
                    // A `pretty.<name>` alias chain that loops names the format
                    // rather than the option value (pretty.c:156-158).
                    Err(cycle) => {
                        eprintln!("fatal: {}", cycle.message());
                        return Ok(ExitCode::from(128));
                    }
                },
                // `handle_revision_opt()` (revision.c:2639-2648). `--abbrev`
                // restores git's `DEFAULT_ABBREV` sentinel, `--no-abbrev` zeroes
                // `revs->abbrev` (which every id placeholder reads as "the whole
                // name"), and `--abbrev=<n>` is clamped to
                // `[MINIMUM_ABBREV, hexsz]` with no error for a bad number.
                ("abbrev", None) => abbrev_arg = None,
                ("no-abbrev", None) => abbrev_arg = Some(AbbrevArg::Full),
                ("abbrev", Some(v)) => abbrev_arg = Some(AbbrevArg::Len(v.to_string())),
                _ => match revision_fallback(
                    repo.as_ref(),
                    &argv[i - 1..revision_args_end(argv, i - 1, options_done)],
                    &mut diff_merges,
                    &mut diffopt,
                ) {
                    Fallback::Took(words) => i += words - 1,
                    Fallback::Exit(code) => return Ok(code),
                    Fallback::Unknown(word) if options_done => {
                        leftover.get_or_insert(word);
                    }
                    Fallback::Unknown(word) => return Ok(unknown_option(&word, argv_consumed)),
                },
            }
            argv_consumed = true;
            continue;
        }

        // `-<digits>` is git's `--max-count` shorthand, not a short-option
        // cluster. `isdigit(arg[1])` is the whole test (revision.c:2366), so
        // `-1x` enters the arm and dies in `parse_count`.
        let body = &a[1..];
        if body.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            match apply_count_opt(argv, i - 1, &mut filters) {
                Some(Ok(_)) => {
                    argv_consumed = true;
                    continue;
                }
                Some(Err(code)) => return Ok(code),
                None => {}
            }
        }

        // Single-letter revision-walk options, which shortlog does not own.
        if single_letter_opt(a, &mut filters) {
            argv_consumed = true;
            continue;
        }

        // Past `--end-of-options` no cluster is split: handle_revision_opt() takes
        // the word whole (`-n <n>`), hands it to `diff_opt_parse()`, or leaves it
        // over as that parser left it in argv.
        if options_done {
            match apply_count_opt(argv, i - 1, &mut filters) {
                Some(Ok(consumed)) => i += consumed - 1,
                Some(Err(code)) => return Ok(code),
                None => match revision_fallback(
                    repo.as_ref(),
                    &argv[i - 1..revision_args_end(argv, i - 1, options_done)],
                    &mut diff_merges,
                    &mut diffopt,
                ) {
                    Fallback::Took(words) => i += words - 1,
                    Fallback::Exit(code) => return Ok(code),
                    Fallback::Unknown(word) => {
                        leftover.get_or_insert(word);
                    }
                },
            }
            continue;
        }
        // A cluster of short options. `-w` takes an optional *attached* argument,
        // so it swallows whatever remains of the cluster.
        for (off, c) in body.char_indices() {
            match c {
                'c' => group_committer = true,
                'n' => opts.numbered = true,
                's' => opts.summary = true,
                'e' => opts.email = true,
                'w' => {
                    let rest = &body[off + 1..];
                    let arg = if rest.is_empty() { None } else { Some(rest) };
                    if !parse_wrap_args(&mut opts, arg) {
                        eprintln!("error: {WRAP_ARG_USAGE}");
                        return Ok(ExitCode::from(129));
                    }
                    break;
                }
                'h' => {
                    return Ok(super::show_usage(USAGE));
                }
                // `parse_options_step()` rewrites `ctx->argv[0]` to `-<rest of
                // the cluster>` before returning PARSE_OPT_UNKNOWN, so what
                // `parse_revision_opt()` sees for `-n2` is `-2`
                // (builtin/shortlog.c:430-445). That is how `-n2` is both
                // `--numbered` and `--max-count=2`, and `-sp` both `--summary`
                // and `--patch`. The rest of argv follows the rewritten word, so
                // an option that takes a separate value takes the next one.
                _ => {
                    let mut rest = vec![format!("-{}", &body[off..])];
                    rest.extend_from_slice(&argv[i..]);
                    match apply_count_opt(&rest, 0, &mut filters) {
                        Some(Ok(consumed)) => i += consumed - 1,
                        Some(Err(code)) => return Ok(code),
                        None if single_letter_opt(&rest[0], &mut filters) => {}
                        None => match revision_fallback(repo.as_ref(), &rest, &mut diff_merges, &mut diffopt) {
                            Fallback::Took(words) => i += words - 1,
                            Fallback::Exit(code) => return Ok(code),
                            Fallback::Unknown(word) => return Ok(unknown_option(&word, argv_consumed)),
                        },
                    }
                    break;
                }
            }
        }
        argv_consumed = true;
    }

    // Collect every requested group field. git's `groups` is a bitfield, so the
    // author and committer bits are set at most once each regardless of how many
    // times they were named, while trailer/format fields accumulate. An empty
    // set means author. Field order is irrelevant to output: the final records
    // are re-sorted by `render`, and per-commit dedup keys on the string.
    let mut group_fields: Vec<GroupBy> = Vec::new();
    if group_author {
        group_fields.push(GroupBy::Author);
    }
    if group_committer {
        group_fields.push(GroupBy::Committer);
    }
    group_fields.extend(group_special);
    if group_fields.is_empty() {
        group_fields.push(GroupBy::Author);
    }
    opts.groups = group_fields;

    // `--simplify-merges` sets `revs->topo_order` without touching
    // `revs->sort_order`, whose default is already `REV_SORT_IN_GRAPH_ORDER` —
    // so on its own it walks exactly as `--topo-order` does, and yields to an
    // explicit `--date-order`/`--author-date-order` wherever that appeared.
    if simplify_merges && filters.order == Order::Default {
        filters.order = Order::Topo;
    }

    // `revision.c` clamps `--abbrev=<n>` against the repository's hash width, so
    // the value can only be resolved once the repository is open. Outside one,
    // `cmd_shortlog()` pins SHA-1 (builtin/shortlog.c:421-422).
    opts.abbrev = abbrev_arg.map(|arg| {
        let hexsz = repo
            .as_ref()
            .map_or(40, |repo| repo.object_hash().len_in_hex());
        match arg {
            AbbrevArg::Full => hexsz,
            AbbrevArg::Len(v) => crate::abbrev::parse_abbrev_arg(&v, hexsz),
        }
    });
    // `revs->abbrev` is the length every id placeholder asks
    // `repo_find_unique_abbrev()` for. Pushing it into the repository's config as
    // `core.abbrev` is how `git log` hands the same knob to the shared expander.
    if let (Some(repo), Some(n)) = (repo.as_mut(), opts.abbrev) {
        let mut config = repo.config_snapshot_mut();
        config.append_config(Some(format!("core.abbrev={n}")), gix::config::Source::Cli)?;
        config.commit()?;
    }
    // Outside a repository shortlog reads stdin and never reaches `commit_match()`.
    filters.commit_filter.output_encoding = repo.as_ref().map_or_else(
        || "UTF-8".to_string(),
        |repo| crate::revfilter::log_output_encoding(repo, None),
    );
    let mailmap = repo
        .as_ref()
        .map(|repo| crate::mailmap::Mailmap::read(Some(repo)))
        .unwrap_or_else(|| crate::mailmap::Mailmap::read(None));

    // git's revision setup runs outside a repository too (shortlog can read
    // stdin), but rejects any positional argument there — a revision, a `^rev`
    // or a pathspec — with a usage error, exactly as `setup_revisions` does.
    if repo.is_none() && (!actions.is_empty() || !pathspecs.is_empty()) {
        eprint!("error: too many arguments given outside repository\n{USAGE}");
        return Ok(ExitCode::from(129));
    }

    // `parse_pathspec()` runs inside `setup_revisions()`, so a rejected element
    // is fatal here — ahead of the walk, and ahead of the stdin fallback that a
    // pending-less `git shortlog -- ..` would otherwise take instead.
    if let Some(repo) = repo.as_ref() {
        if let Some(msg) = crate::pathspec::parse_pathspec_fatal(repo, &pathspecs) {
            eprintln!("fatal: {msg}");
            return Ok(ExitCode::from(128));
        }
    }

    // Build git's pending object set in command-line order.
    // `revs->pending` entries that never become commits — a tree or a blob named
    // on the command line. They count towards "was anything given?" without
    // contributing a tip.
    let mut pending_objects = 0usize;
    let mut tips: Vec<ObjectId> = Vec::new();
    let mut hidden: Vec<ObjectId> = Vec::new();
    let mut excludes: Vec<String> = Vec::new();
    let mut negate = false;

    let mut operands: Option<super::revarg::Operands> = None;
    for (at, action) in actions.iter().enumerate() {
        let repo = repo
            .as_ref()
            .expect("outside-repository positional args were already rejected");
        match action {
            RevAction::Not => negate = !negate,
            RevAction::Exclude(pattern) => excludes.push(pattern.clone()),
            RevAction::Refs { kind, pattern } => {
                let table = operands.get_or_insert_with(|| operand_table(repo, ignore_missing));
                let selected = match select_refs(repo, table, *kind, pattern.as_deref(), &excludes, negate)? {
                    Ok(ids) => ids,
                    Err(died) => return Ok(died.exit()),
                };
                let sink = if negate { &mut hidden } else { &mut tips };
                pending_objects += selected.iter().filter(|id| id.is_none()).count();
                sink.extend(selected.into_iter().flatten());
                excludes.clear();
            }
            // `add_reflogs_to_pending()` reads no ref pattern, so — unlike the
            // selectors above — it neither consults nor clears `--exclude`.
            RevAction::Reflog => {
                let selected = reflog_pending(repo)?;
                let sink = if negate { &mut hidden } else { &mut tips };
                sink.extend(selected);
            }
            RevAction::Rev(spec) => {
                // Everything `get_oid_basic()` writes to stderr for one operand:
                // the ambiguous-refname block and then the reflog-reach warning,
                // in git's order, with `handle_dotdot_1()`'s `||` short-circuit
                // across a range's two endpoints. The resolutions below then run
                // quiet — they are the same names again, and git resolves once.
                super::log::warn_operand(repo, spec, true);
                let _quiet = crate::objname::AmbiguityWarnings::off();
                let flags = super::revarg::Flags { not: negate, cant_be_filename: seen_dashdash, committish: false };
                let table = operands.get_or_insert_with(|| operand_table(repo, ignore_missing));
                match table.revision_arg(spec, flags) {
                    Err(died) => return Ok(died.exit()),
                    Ok(super::revarg::Answer::Pended(pends)) => {
                        for pend in pends {
                            match pend.commit {
                                Some(id) if pend.uninteresting => hidden.push(id),
                                Some(id) => tips.push(id),
                                // `handle_commit()` drops it, but it was pended.
                                None => pending_objects += 1,
                            }
                        }
                        continue;
                    }
                    Ok(super::revarg::Answer::Unresolved) if seen_dashdash || !super::log::spec_is_path(repo, spec) => {
                        return Ok(fatal_rev(repo, spec, seen_dashdash));
                    }
                    Ok(_) => {}
                }
                // `handle_revision_arg_1()`'s parent-mark block, which
                // `cmd_shortlog()` reaches through the same `setup_revisions()`:
                // `<rev>^@` pends the parents alone and claims the operand, while
                // `<rev>^!` and `<rev>^-<n>` pend the selected parents with
                // `flags ^ (UNINTERESTING | BOTTOM)` and put the truncated name
                // back into `arg` for the ordinary path below. See
                // [`crate::objname::parents_only`] for the C.
                let spec: &str = match crate::objname::parents_only(spec) {
                    crate::objname::ParentsOnly::Absent => spec,
                    // `strtol_i()` refused the `<n>` before `add_parents_only()`
                    // was reached, so nothing is resolved and nothing is pended.
                    crate::objname::ParentsOnly::BadParent => return Ok(fatal_rev(repo, spec, seen_dashdash)),
                    crate::objname::ParentsOnly::Mark { base, nth, replaces } => {
                        let sense = if replaces { negate } else { !negate };
                        let mut queued: Vec<(ObjectId, bool)> = Vec::new();
                        let mut queue =
                            |_name: &str, id: ObjectId, not: bool| queued.push((id, not));
                        match crate::objname::add_parents_only(repo, base, sense, nth, &mut queue) {
                            // `get_reference()`'s `die(_("bad object %s"), name)`,
                            // naming the base without its leading `^`.
                            crate::objname::Parents::BadObject => {
                                let name = crate::objname::uninteresting_mark(base).0;
                                eprintln!("fatal: bad object {name}");
                                return Ok(ExitCode::from(128));
                            }
                            // `return 0` leaves `arg` alone, so the operand keeps
                            // its mark and cannot resolve.
                            crate::objname::Parents::None => {
                                if ignore_missing {
                                    continue;
                                }
                                return Ok(fatal_rev(repo, spec, seen_dashdash));
                            }
                            crate::objname::Parents::Queued => {}
                        }
                        for (id, not) in queued {
                            if not {
                                hidden.push(id);
                            } else {
                                tips.push(id);
                            }
                        }
                        // `^@` claimed the operand outright.
                        if replaces {
                            continue;
                        }
                        base
                    }
                };
                // `handle_commit()`'s tree and blob arms pend the object and
                // return NULL: no commit, no error, but one more entry in
                // `revs->pending`. Checked ahead of every shape below because it
                // applies to `^<tree>` too, and because the count is what stops
                // the empty-revision branch from reading stdin.
                if crate::objname::names_non_commit(repo, spec) {
                    pending_objects += 1;
                    continue;
                }
                if let Some(rest) = spec.strip_prefix('^') {
                    match resolve(repo, rest) {
                        Some(id) => {
                            // `verify_non_filename()` (revision.c:2156-2157) with
                            // the `^` already consumed by
                            // `handle_revision_arg_1()`.
                            if let Some(code) =
                                super::log::non_filename_fatal(repo, rest, seen_dashdash)
                            {
                                return Ok(code);
                            }
                            if negate {
                                tips.push(id)
                            } else {
                                hidden.push(id)
                            }
                        }
                        None if ignore_missing => {}
                        None => return Ok(fatal_rev(repo, spec, seen_dashdash)),
                    }
                } else if let Some((left, right)) = spec.split_once("...") {
                    let left = if left.is_empty() { "HEAD" } else { left };
                    let right = if right.is_empty() { "HEAD" } else { right };
                    let Some((a, b)) = resolve_range(repo, left, right) else {
                        if ignore_missing {
                            continue;
                        }
                        match filename_fallback(repo, &actions[at + 1..], &action_args[at + 1..], spec, seen_dashdash) {
                            Some(Ok(tail)) => {
                                pathspecs.extend(tail);
                                break;
                            }
                            Some(Err(code)) => return Ok(code),
                            None => return Ok(fatal_rev(repo, spec, seen_dashdash)),
                        }
                    };
                    // `handle_dotdot_1()` restores the separator before its own
                    // `verify_non_filename()` (revision.c:2024-2028), so the whole
                    // token is checked rather than either endpoint.
                    if let Some(code) = super::log::non_filename_fatal(repo, spec, seen_dashdash) {
                        return Ok(code);
                    }
                    // `a...b` is both tips with every merge base excluded.
                    for base in repo.merge_bases_many(a, &[b])? {
                        hidden.push(base.detach());
                    }
                    tips.push(a);
                    tips.push(b);
                } else if let Some((left, right)) = spec.split_once("..") {
                    let left = if left.is_empty() { "HEAD" } else { left };
                    let right = if right.is_empty() { "HEAD" } else { right };
                    let Some((a, b)) = resolve_range(repo, left, right) else {
                        if ignore_missing {
                            continue;
                        }
                        match filename_fallback(repo, &actions[at + 1..], &action_args[at + 1..], spec, seen_dashdash) {
                            Some(Ok(tail)) => {
                                pathspecs.extend(tail);
                                break;
                            }
                            Some(Err(code)) => return Ok(code),
                            None => return Ok(fatal_rev(repo, spec, seen_dashdash)),
                        }
                    };
                    if let Some(code) = super::log::non_filename_fatal(repo, spec, seen_dashdash) {
                        return Ok(code);
                    }
                    if negate {
                        tips.push(a);
                        hidden.push(b);
                    } else {
                        hidden.push(a);
                        tips.push(b);
                    }
                } else {
                    match resolve(repo, spec) {
                        Some(id) => {
                            if let Some(code) =
                                super::log::non_filename_fatal(repo, spec, seen_dashdash)
                            {
                                return Ok(code);
                            }
                            if negate {
                                hidden.push(id)
                            } else {
                                tips.push(id)
                            }
                        }
                        None if ignore_missing => {}
                        None => match filename_fallback(repo, &actions[at + 1..], &action_args[at + 1..], spec, seen_dashdash) {
                            Some(Ok(tail)) => {
                                pathspecs.extend(tail);
                                break;
                            }
                            Some(Err(code)) => return Ok(code),
                            None => return Ok(fatal_rev(repo, spec, seen_dashdash)),
                        },
                    }
                }
            }
        }
    }

    // The tail of `setup_revisions()` once every operand is resolved
    // (revision.c:3192-3212): `--find-object` clears `revs->simplify_history`,
    // `--follow` keeps `revs->prune` off so the pathspec limits nothing, then
    // `diff_merges_setup_revs()` and `diff_setup_done()` refuse what they refuse.
    // Outside a repository `cmd_shortlog()` never calls `setup_revisions()`
    // (builtin/shortlog.c:457).
    if repo.is_some() {
        if diffopt.objfind() || diff_merges.no_simplify_history {
            full_history = true;
        }
        if let Err(message) = diff_merges.setup_revs() {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
        let diff_pathspec: &[Vec<u8>] = if full_diff { &[] } else { &pathspecs };
        if let Err(message) = diffopt.setup_done(diff_pathspec) {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
        if diffopt.follow_renames() {
            pathspecs.clear();
        }
    }

    // Compile the message/ident patterns to byte regexes once the dialect and `-i` are
    // final, as `setup_revisions()` does after it has resolved every revision operand
    // (`compile_grep_patterns()`), so an unknown revision is reported ahead of a bad
    // pattern. git's default is POSIX basic; `-E`/`-P` extended/perl,
    // `-F` a literal. A pattern that cannot compile is git's fatal regcomp error.
    filters.commit_filter.grep_res = compile_patterns(
        &filters.grep,
        filters.dialect,
        filters.ignore_case,
        crate::revfilter::Origin::CommandLine,
    )?;
    filters.commit_filter.author_res = compile_patterns(
        &filters.author,
        filters.dialect,
        filters.ignore_case,
        crate::revfilter::Origin::Header,
    )?;
    filters.commit_filter.committer_res = compile_patterns(
        &filters.committer,
        filters.dialect,
        filters.ignore_case,
        crate::revfilter::Origin::Header,
    )?;
    filters.commit_filter.all_match = filters.all_match;
    filters.commit_filter.invert_grep = filters.invert_grep;

    // Both option parsing and revision resolution above have now had their
    // chance to emit git's exact `fatal:`/usage exit code in argv order. Only if
    // none did do we surface a git-valid-but-unported flag as our own failure —
    // never producing wrong output for a feature we cannot execute.
    // `if (setup_revisions(argc, argv, &rev, NULL) != 1) { error(_("unrecognized
    // argument: %s"), argv[1]); usage_with_options(...); }` (builtin/shortlog.c:457-459),
    // after every revision has resolved and every pattern compiled.
    if let Some(arg) = leftover {
        eprint!("error: unrecognized argument: {arg}\n{USAGE}");
        return Ok(ExitCode::from(129));
    }
    if let Some(flag) = unsupported {
        bail!("unsupported flag {flag:?}");
    }

    // git: "assume HEAD if from a tty" — only when nothing else is pending.
    let mut pending = tips.len() + hidden.len() + pending_objects;
    if pending == 0 && std::io::stdin().is_terminal() {
        if let Some(repo) = repo.as_ref() {
            if let Ok(mut head) = repo.head() {
                if let Ok(Some(id)) = head.try_peel_to_id() {
                    tips.push(id.detach());
                    pending += 1;
                }
            }
        }
    }

    // `prepare_revision_walk()` starts with `handle_commit()` over the pending list.
    if let Some(Err(died)) = operands.as_mut().map(super::revarg::Operands::prepare) {
        return Ok(died.exit());
    }

    let mut groups: BTreeMap<BString, Group> = BTreeMap::new();

    if pending == 0 {
        // git checks the multi-group case first, then the single trailer/format
        // cases; the stdin reader only understands author/committer headers.
        if opts.groups.len() > 1 {
            eprintln!("fatal: using multiple --group options with stdin is not supported");
            return Ok(ExitCode::from(128));
        }
        match opts.groups.first() {
            Some(GroupBy::Trailer(_)) => {
                eprintln!("fatal: using --group=trailer with stdin is not supported");
                return Ok(ExitCode::from(128));
            }
            Some(GroupBy::Format(_)) => {
                eprintln!("fatal: using --group=format with stdin is not supported");
                return Ok(ExitCode::from(128));
            }
            _ => {}
        }
        read_from_stdin(&mut groups, &mailmap, &opts)?;
    } else if !tips.is_empty() {
        let repo = repo.as_ref().expect("tips can only come from a repository");

        if filters.ancestry_path && hidden.is_empty() {
            eprintln!("fatal: --ancestry-path given but there are no bottom commits");
            return Ok(ExitCode::from(128));
        }
        // `--exclude-first-parent-only` narrows the *marking*, not the walk:
        // `mark_parents_uninteresting()` stops at each excluded commit's first
        // parent. gix's `with_hidden` has no such mode — it paints every parent —
        // so the closure is taken here and the walker is left to walk the whole
        // history, with the excluded commits dropped from its result.
        let fp_excluded = if filters.exclude_first_parent_only && !hidden.is_empty() {
            Some(super::log::ancestor_closure_opt(repo, &hidden, true)?)
        } else {
            None
        };
        if filters.boundary && (filters.counts.skip != 0 || filters.counts.max_count.is_some()) {
            bail!("`--boundary` combined with `--skip`/`--max-count` is not ported");
        }
        // The pathspec set, parsed once for the whole walk by the shared engine —
        // magic (`:(exclude)`, `:(glob)`, `:(icase)`, …) included.
        let mut specs = if pathspecs.is_empty() && !simplify_by_decoration {
            None
        } else {
            Some(super::log::PathspecMatcher::new(repo, &pathspecs)?)
        };

        // `cmd_shortlog()` drains `get_revision()` into its author table and prints
        // nothing until the walk ends, so a parent it cannot read leaves no output
        // at all — only the two lines and 128. See [`super::log::WalkAbort`].
        let (items, abort) = match &fp_excluded {
            Some(_) => walk(repo, &tips, &[], &filters)?,
            None => walk(repo, &tips, &hidden, &filters)?,
        };
        let items: Vec<WalkItem> = match &fp_excluded {
            Some(excluded) => items.into_iter().filter(|it| !excluded.contains(&it.id)).collect(),
            None => items,
        };
        // `revs->max_age`, cut as [`crate::revopt::Ages::cut_max_age`] describes.
        // The walk is limited by an UNINTERESTING pending commit
        // (revision.c:431-436), by `topo_order` (revision.c:3195-3196) and by
        // `--ancestry-path` and `--simplify-by-decoration` (revision.c:2438-2483).
        let ages = filters.counts.ages();
        let items = match ages.max_age {
            None => items,
            Some(_) => {
                let limited = !hidden.is_empty()
                    || filters.order != Order::Default
                    || filters.ancestry_path
                    || simplify_by_decoration;
                let parents_of: std::collections::HashMap<ObjectId, Vec<ObjectId>> = items
                    .iter()
                    .map(|it| {
                        let followed = match filters.first_parent {
                            true => &it.parents[..it.parents.len().min(1)],
                            false => &it.parents[..],
                        };
                        (it.id, followed.to_vec())
                    })
                    .collect();
                let dates: std::collections::HashMap<ObjectId, i64> = items
                    .iter()
                    .map(|it| (it.id, super::rev_list::commit_date(repo, it.id)))
                    .collect();
                let walked: Vec<ObjectId> = items.iter().map(|it| it.id).collect();
                let kept = ages.cut_max_age(
                    &walked,
                    &tips,
                    limited,
                    |id| parents_of.get(id).cloned().unwrap_or_default(),
                    |id| dates.get(id).copied().unwrap_or(0),
                );
                let mut by_id: std::collections::HashMap<ObjectId, WalkItem> =
                    items.into_iter().map(|it| (it.id, it)).collect();
                kept.iter().filter_map(|id| by_id.remove(id)).collect()
            }
        };
        if let Some(abort) = abort {
            // A pathspec puts `try_to_simplify_commit()` (revision.c:1182) ahead of
            // `process_parents()`'s parent loop, and its tree diff hits the
            // unreadable parent first — see [`super::log::WalkAbort::die_simplify`].
            // A limited walk read it inside `prepare_revision_walk()`.
            let limited = !hidden.is_empty() || filters.ancestry_path || simplify_by_decoration;
            return Ok(match pathspecs.is_empty() {
                true if limited => abort.die_setup(),
                true => abort.die_traverse(),
                false => abort.die_simplify(),
            });
        }
        let items = if filters.ancestry_path {
            keep_ancestry_path(items, &hidden)
        } else {
            items
        };

        // History simplification runs over the *finished* walk, not per commit:
        // `try_to_simplify_commit()` inside `limit_list()`, then
        // `simplify_merges()` over the whole limited list. Only afterwards does
        // `get_commit_action()` decide commit by commit.
        let simplification =
        {
            // `get_name_decoration()` loads every ref with no filter
            // (log-tree.c:94-98).
            let decorations = match simplify_by_decoration {
                true => Some(super::log::build_decorations(
                    repo,
                    &super::log::DecorationFilter::unfiltered(),
                )?),
                false => None,
            };
            let mut diff = specs.as_mut().map(|specs| PathDiff {
                repo,
                specs,
                decorations: decorations.as_ref(),
                pathspec: !pathspecs.is_empty(),
            });
            simplify_walk(repo, &items, &tips, diff.as_mut(), dense, full_history, simplify_merges, &filters)?
        };

        // `None` for the ancestry means "the commit's own parents", which is what
        // every walk without a path limit shows.
        let mut kept: Vec<(ObjectId, Option<Vec<ObjectId>>)> = Vec::new();
        for item in &items {
            // The parent list every later test reads is the one simplification
            // left behind — `--no-merges -- <path>` counts pruned parents, and
            // `%p` prints rewritten ones.
            let (counted, shown_parents) = match &simplification {
                Some(s) => match s.get(&item.id) {
                    Some(entry) => (entry.simplified.as_slice(), Some(entry.display.clone())),
                    // Dropped by the simplification, or no longer reachable
                    // through the pruned parent lists — git never walked it.
                    None => continue,
                },
                None => (item.parents.as_slice(), None),
            };
            if !parent_count_matches(counted.len(), &filters) {
                continue;
            }
            let commit = super::log::commit_buffer(repo, item.id)?;
            if !time_matches(&commit, &filters)? {
                continue;
            }
            if !filters.commit_filter.matches(&commit)? {
                continue;
            }
            kept.push((item.id, shown_parents));
        }

        if filters.boundary {
            kept.extend(boundary_commits(&items).into_iter().map(|id| (id, None)));
        }

        // `--max-count-oldest` keeps the *last* `max_count` commits of the walk,
        // still in walk order: `retrieve_oldest_commits()` (revision.c:4596-4657)
        // drains the walk through a two-list window and hands the survivors back
        // in the order they were produced. `--skip` cannot accompany it
        // (revision.c:2353-2355), so the two slices never compose.
        let drop_front = match (filters.counts.max_count_oldest, filters.counts.max_count) {
            (true, Some(max)) => kept.len().saturating_sub(max),
            _ => filters.counts.skip,
        };
        let selected = kept
            .into_iter()
            .skip(drop_front)
            .take(if filters.counts.max_count_oldest {
                usize::MAX
            } else {
                filters.counts.max_count.unwrap_or(usize::MAX)
            });

        let selected: Vec<(ObjectId, Option<Vec<ObjectId>>)> = selected.collect();
        // Reading each commit, applying the mailmap and expanding its record are
        // per-commit work with no shared state, so they run across the thread
        // pool; only the tally itself is sequential, and it must stay in walk
        // order because that is the order records appear under each author.
        for (idents, oneline) in commit_records(repo, &selected, &mailmap, &opts)? {
            for ident in idents {
                insert_one_record(&mut groups, &opts, ident, oneline.as_bstr());
            }
        }
    }
    // Otherwise: revisions were named but none resolved to a positive tip
    // (e.g. only `^<rev>`), which git renders as empty output.

    let mut out: Vec<u8> = Vec::new();
    render(&groups, &opts, &mut out);
    // `log.file = rev.diffopt.file` (builtin/shortlog.c:462): `--output` sends
    // the tally to the file it opened.
    match diffopt.output_file.as_mut() {
        Some(file) => file.write_all(&out)?,
        None => std::io::stdout().write_all(&out)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// git's `error: unknown option ...` path: the message, then the usage block,
/// both on stderr, exit 129.
/// `handle_revision_opt()`'s single-letter grep switches (revision.c:2728-2736):
/// `-i`, and the `-F`/`-E`/`-P` dialect selectors, last one winning. Whole words
/// only — `strcmp()`, never a cluster.
fn single_letter_opt(word: &str, filters: &mut Filters) -> bool {
    match word {
        "-i" => filters.ignore_case = true,
        "-F" => filters.dialect = Dialect::Fixed,
        "-E" => filters.dialect = Dialect::Extended,
        "-P" => filters.dialect = Dialect::Perl,
        _ => return false,
    }
    true
}

/// Where the words a revision option may take a value from end. Before
/// `--end-of-options` `parse_revision_opt()` hands `handle_revision_opt()` the
/// rest of parse-options' argv, `--` included; past it `setup_revisions()` has
/// already cut its argv at the first `--` (revision.c:3015-3033).
fn revision_args_end(argv: &[String], at: usize, options_done: bool) -> usize {
    match options_done {
        false => argv.len(),
        true => (at..argv.len()).find(|&j| argv[j] == "--").unwrap_or(argv.len()),
    }
}

/// What [`revision_fallback`] made of a word.
enum Fallback {
    /// Claimed, taking this many words.
    Took(usize),
    /// Refused, with the diagnostic already on stderr.
    Exit(ExitCode),
    /// Not a revision option: the word as it was left in argv, which
    /// `parse_options_step()` may have rewritten to the unparsed rest of a cluster.
    Unknown(String),
}

/// The tail of `handle_revision_opt()` (revision.c:2583-2593, :2758-2762) for a
/// word nothing above claimed: `-r` and `-t`, `diff_merges_parse_opts()`, `-v`,
/// and last `diff_opt_parse()`, which takes the whole diff option table. None of
/// these change what shortlog prints except where [`DiffMerges`] and
/// [`DiffOpts`](super::diff_opt_parse::DiffOpts) say so.
fn revision_fallback(
    repo: Option<&gix::Repository>,
    args: &[String],
    diff_merges: &mut DiffMerges,
    diffopt: &mut super::diff_opt_parse::DiffOpts,
) -> Fallback {
    use super::diff_opt_parse::Step;

    let word = args[0].as_str();
    match word {
        "-r" | "-t" | "-v" => return Fallback::Took(1),
        "-m" => diff_merges.set_separate(),
        "-c" | "--cc" => diff_merges.set_combined(),
        "--dd" => diff_merges.set_separate(),
        "--remerge-diff" => diff_merges.set_remerge_diff(),
        "--no-diff-merges" => diff_merges.suppress(),
        "--combined-all-paths" => diff_merges.combined_all_paths = true,
        _ => match crate::revopt::long_opt("diff-merges", args, 0) {
            Some(Err(message)) => {
                eprintln!("fatal: {message}");
                return Fallback::Exit(ExitCode::from(128));
            }
            Some(Ok((style, words))) => {
                if !diff_merges.set(style) {
                    eprintln!("fatal: invalid value for '--diff-merges': '{style}'");
                    return Fallback::Exit(ExitCode::from(128));
                }
                return Fallback::Took(words);
            }
            None => {
                return match super::diff_opt_parse::diff_opt_parse_in(repo, args, diffopt) {
                    Step::Took(words) => Fallback::Took(words),
                    Step::Exit(code) => Fallback::Exit(code),
                    Step::Unknown => Fallback::Unknown(diffopt.rewritten_arg.take().unwrap_or_else(|| word.to_string())),
                }
            }
        },
    }
    Fallback::Took(1)
}

/// The `struct rev_info` fields `diff_merges_parse_opts()` (diff-merges.c:119-151)
/// sets that a commit tally can observe: `revs->simplify_history`, which the
/// separate and remerge styles clear and nothing sets back, and the pair
/// `diff_merges_setup_revs()` checks (diff-merges.c:178-185).
#[derive(Default)]
struct DiffMerges {
    combine_merges: bool,
    combined_all_paths: bool,
    no_simplify_history: bool,
}

impl DiffMerges {
    /// `suppress()`: every style flag off, `--combined-all-paths` included.
    fn suppress(&mut self) {
        self.combine_merges = false;
        self.combined_all_paths = false;
    }

    /// `set_separate()`, which `-m` reaches through `set_to_default` — shortlog
    /// reads no `log.diffMerges` — and `set_first_parent()` through it.
    fn set_separate(&mut self) {
        self.suppress();
        self.no_simplify_history = true;
    }

    /// `set_combined()` / `set_dense_combined()`.
    fn set_combined(&mut self) {
        self.suppress();
        self.combine_merges = true;
    }

    /// `set_remerge_diff()`.
    fn set_remerge_diff(&mut self) {
        self.suppress();
        self.no_simplify_history = true;
    }

    /// `set_diff_merges()` through `func_by_opt()`; false for a style it does not
    /// know.
    fn set(&mut self, style: &str) -> bool {
        match style {
            "off" | "none" => self.suppress(),
            "1" | "first-parent" | "separate" | "m" | "on" => self.set_separate(),
            "c" | "combined" | "cc" | "dense-combined" => self.set_combined(),
            "r" | "remerge" => self.set_remerge_diff(),
            _ => return false,
        }
        true
    }

    /// `diff_merges_setup_revs()`'s refusal.
    fn setup_revs(&self) -> Result<(), String> {
        match self.combined_all_paths && !self.combine_merges {
            true => Err("--combined-all-paths makes no sense without -c or --cc".to_string()),
            false => Ok(()),
        }
    }
}

fn unknown_option(arg: &str, argv_consumed: bool) -> ExitCode {
    let shown = if argv_consumed { "(null)" } else { arg };
    eprint!("error: unknown option `{shown}'\n{USAGE}");
    ExitCode::from(129)
}

/// Peel `spec` to a commit id, or `None` when it names no commit.
///
/// Goes through [`crate::objname::resolve`] rather than `rev_parse_single()`
/// alone, so `get_oid_basic()`'s first branch applies here as it does everywhere
/// else: a full-length hex *is* the object id, decided before any ref lookup, and
/// a repository that also has a ref by that name earns the `warning: refname …
/// is ambiguous.` git prints. Resolving through the object database alone never
/// reached that warning, because it answers with an object and never looks at the
/// ref store at all.
///
/// The `find_object` that follows keeps the old answer for a name that resolves
/// to an object the repository does not have: `None`, so [`fatal_rev`] renders
/// git's `bad object <name>` for it instead of this walking off with an id it
/// cannot read.
fn resolve(repo: &gix::Repository, spec: &str) -> Option<ObjectId> {
    // Quiet: the caller has already run `warn_operand()` over the same token, and
    // `get_oid_basic()` is reached once per operand.
    let id = crate::objname::resolve_quiet(repo, spec)?;
    let object = repo.find_object(id).ok()?;
    Some(object.peel_to_commit().ok()?.id)
}

/// Both endpoints of a range operand, resolved the way `handle_dotdot_1()`
/// resolves them:
///
/// ```c
/// if (repo_get_oid_with_context(r, a, oc_flags, &a_oid, &a_oc) ||
///     repo_get_oid_with_context(r, b, oc_flags, &b_oid, &b_oc))
///         return -1;
/// ```
///
/// The `||` short-circuits, so a left endpoint that does not resolve means the
/// right one is never looked at — and so never earns the `warning: refname … is
/// ambiguous.` its own resolution would have printed. `<hex>..nosuch` warns once
/// in stock 2.55.0 while `nosuch..<hex>` is silent, and evaluating both
/// [`resolve`] calls as a pair (which Rust does eagerly) got that backwards.
///
/// [`super::log::warn_operand`] already models the pair, including the short
/// circuit, and the caller has run it before reaching here — so this only has to
/// keep the two resolutions in the same order, which `?` between them does.
fn resolve_range(
    repo: &gix::Repository,
    left: &str,
    right: &str,
) -> Option<(ObjectId, ObjectId)> {
    Some((resolve(repo, left)?, resolve(repo, right)?))
}

/// git's `setup_revisions` failure for a revision argument: the fatal block on
/// stderr, exit code 128. git names the whole argument, not the half of a range
/// that failed.
///
/// Which block it is depends on how the argument failed, and only the repository
/// can say: a range whose endpoints resolved but whose objects are missing is
/// `Invalid revision range`, a full-length hex name the database does not have is
/// `bad object`, a `^` that is neither is `bad revision`, and everything else is
/// the three-line "ambiguous argument". The shared renderers draw all of them, so
/// shortlog does not have its own reading of the rules.
///
/// [`super::log::early_revision_fatal`] comes first because it covers the two
/// shapes git dies on *inside* `handle_revision_arg()` — where shortlog's
/// resolver, which asks the object database, reports a failure git never had.
/// `cant_be_filename` is `setup_revisions()`'s own `seen_dashdash`, scanned over
/// the whole vector (revision.c:2852-2854): a `--` written after the operand
/// still stands the filename check down for it.
fn fatal_rev(repo: &gix::Repository, spec: &str, cant_be_filename: bool) -> ExitCode {
    // `get_oid_basic()` reads a ref without touching the object it names, so a ref
    // pointing at something the database does not have resolves and then dies in
    // `get_reference()`: `die(_("bad object %s"), name)` (revision.c:389-400).
    // [`super::log::early_revision_fatal`] only knows the full-hex spelling of that
    // shape, because that is the one every other verb can reach.
    let bare = spec.strip_prefix('^').unwrap_or(spec);
    if let Some(id) = crate::objname::resolve_quiet(repo, bare) {
        if repo.find_object(id).is_err() {
            // The name RESOLVED, so `handle_revision_arg_1()` has already run
            // `verify_non_filename()` on it (revision.c:2156-2157) by the time
            // `get_reference()` misses the object: a worktree file of the same
            // name is "both revision and filename", not `bad object`.
            if let Some(code) = super::log::non_filename_fatal(repo, bare, cant_be_filename) {
                return code;
            }
            eprintln!("fatal: bad object {bare}");
            return ExitCode::from(128);
        }
    }
    let message = super::log::early_revision_fatal(repo, spec, cant_be_filename)
        .unwrap_or_else(|| super::log::bad_revision_message_in_gated(repo, spec, cant_be_filename));
    eprint!("{message}");
    ExitCode::from(128)
}

/// `setup_revisions()`'s filename fallback, for an operand that did not resolve:
///
/// ```c
/// if (handle_revision_arg(arg, revs, flags, revarg_opt)) {
///         int j;
///         if (seen_dashdash || *arg == '^')
///                 die("bad revision '%s'", arg);
///         for (j = i; j < argc; j++)
///                 verify_filename(the_repository, revs->prefix, argv[j], j == i);
///         strvec_pushv(&prune_data, argv + i);
///         break;
/// }
/// ```
///
/// (revision.c:3117-3132.) `None` is "not a path either": the caller dies with
/// [`fatal_rev`]'s diagnosis, which is what `verify_filename(…, 1)` and the
/// deaths inside `handle_revision_arg()` print. `Some(Ok(_))` is the operand and
/// every positional after it, which become the pathspec. The tail is still in
/// argv order, so a pseudo-option there (`--all`, `--not`, …) reaches
/// `verify_filename()` too and is refused as an option; `j == i` is false for
/// the tail, so a missing path in it says `no such path in the working tree`.
fn filename_fallback(
    repo: &gix::Repository,
    tail: &[RevAction],
    tail_args: &[String],
    operand: &str,
    seen_dashdash: bool,
) -> Option<Result<Vec<Vec<u8>>, ExitCode>> {
    if seen_dashdash
        || operand.starts_with('^')
        || super::log::early_revision_fatal(repo, operand, false).is_some()
        || !super::log::spec_is_path(repo, operand)
    {
        return None;
    }
    let mut paths = vec![operand.as_bytes().to_vec()];
    for (action, arg) in tail.iter().zip(tail_args) {
        let is_path = matches!(action, RevAction::Rev(_)) && super::log::spec_is_path(repo, arg);
        if !is_path {
            if let Some(msg) = crate::setup::verify_filename(arg, false) {
                eprintln!("fatal: {msg}");
                return Some(Err(ExitCode::from(128)));
            }
        }
        paths.push(arg.as_bytes().to_vec());
    }
    Some(Ok(paths))
}

/// Parse an option's integer argument the way git does: the whole string must be
/// a decimal integer in C `int` range (so `INT_MAX` parses, `INT_MAX + 1` and
/// `0x10` do not), and a leading `-` is allowed. Failure is
/// `fatal: '<value>': not an integer`, exit 128. Callers map git's negative
/// sentinels (`--max-count=-1` → unlimited, `--skip=-1` → skip nothing, …).
/// Run [`crate::revopt::Counts::parse`] over `argv[at]`, folding the result into
/// `filters`, so shortlog reaches `handle_revision_opt()`'s count-and-age arm
/// through the same code every other history-walking verb does.
///
/// `None` is "not one of those options". The `Err` is git's `die()`, which is
/// always exit 128 — these run inside `parse_revision_opt()`, below
/// parse-options' 129.
fn apply_count_opt(argv: &[String], at: usize, filters: &mut Filters) -> Option<Result<usize, ExitCode>> {
    match filters.counts.parse(argv, at)? {
        Err(message) => {
            eprintln!("fatal: {message}");
            Some(Err(ExitCode::from(128)))
        }
        Ok(hit) => Some(Ok(hit.consumed)),
    }
}

fn int_arg(value: &str) -> Result<i32, ExitCode> {
    value.parse::<i32>().map_err(|_| {
        eprintln!("fatal: '{value}': not an integer");
        ExitCode::from(128)
    })
}

/// git's `parse_date_format()`, reduced to the accept/reject decision. This
/// only validates the `--date=<fmt>` spelling; [`expand_format`] renders the
/// mode through the shared `show_date()` port.
fn is_known_date_format(fmt: &str) -> bool {
    let fmt = fmt.strip_prefix("auto:").unwrap_or(fmt);
    if fmt.starts_with("format:") || fmt.starts_with("format-local:") {
        return true;
    }
    let base = fmt.strip_suffix("-local").unwrap_or(fmt);
    matches!(
        base,
        "relative"
            | "human"
            | "iso8601"
            | "iso"
            | "iso8601-strict"
            | "iso-strict"
            | "rfc2822"
            | "rfc"
            | "short"
            | "default"
            | "raw"
            | "unix"
            | "local"
    )
}

/// git's `get_commit_format()` (pretty.c:190-222). `Ok(Some(None))` is a built-in
/// format, which shortlog ignores; `Ok(Some(Some(f)))` is a user format it expands
/// per commit; `Ok(None)` is the `invalid --pretty format` failure; `Err` is the
/// `pretty.<name>` alias loop.
///
/// The three shortcuts (`format:`, an empty value or a `tformat:` prefix, a `%`)
/// are tried in git's order and never consult config; everything else goes to the
/// shared format table, which is what makes `--pretty=one` `oneline`, matches a
/// name case-blind, and picks up `pretty.<name>`.
///
/// `None` for the repository: shortlog parses its options before it discovers one
/// (it can be run outside a repository entirely), so the resolver does the
/// discovery — git reaches the same config through the lazy `setup_commit_formats()`
/// inside `find_commit_format()`.
fn parse_pretty(
    arg: &str,
) -> Result<Option<Option<String>>, super::pretty_formats::AliasCycle> {
    if let Some(rest) = arg.strip_prefix("format:") {
        return Ok(Some(Some(rest.to_string())));
    }
    if arg.is_empty() {
        return Ok(Some(Some(String::new())));
    }
    if let Some(rest) = arg.strip_prefix("tformat:") {
        return Ok(Some(Some(rest.to_string())));
    }
    if arg.contains('%') {
        return Ok(Some(Some(arg.to_string())));
    }
    Ok(match super::pretty_formats::resolve(None, arg)? {
        None => None,
        // Every built-in but `reference` prints through its own printer, which
        // shortlog does not use; `reference` is a `CMIT_FMT_USERFORMAT` in git and
        // is left with the rest here rather than being expanded, which is where
        // this port still differs from stock.
        Some(super::pretty_formats::Resolved::Builtin(_)) => Some(None),
        Some(super::pretty_formats::Resolved::User { format, .. }) => Some(Some(format)),
    })
}

// git's `approxidate()`, which `--since`/`--until` reach through the revision machinery
// (`revision.c:2383`). Shared with every other verb that takes a date argument.
use crate::date::approxidate;

/// git's `--glob`/`--branches`/`--tags`/`--remotes` ref expansion, including
/// the implicit `/*` `for_each_glob_ref_in()` appends to a plain prefix.
///
/// `Err(<name>)` is `handle_one_ref()`'s `get_reference()` refusing a ref whose
/// object `parse_object()` cannot read — `die(_("bad object %s"), path)`. `path`
/// is the name the iterator reported, which `for_each_branch_ref()` and its
/// siblings trim of their namespace while `--all` and `--glob` do not.
fn select_refs(
    repo: &gix::Repository,
    operands: &mut super::revarg::Operands,
    kind: RefKind,
    pattern: Option<&str>,
    excludes: &[String],
    negate: bool,
) -> Result<std::result::Result<Vec<Option<ObjectId>>, super::revarg::Died>> {
    let namespace = match kind {
        RefKind::Branches => Some("refs/heads/"),
        RefKind::Tags => Some("refs/tags/"),
        RefKind::Remotes => Some("refs/remotes/"),
        RefKind::All | RefKind::Glob => None,
    };

    // Without a pattern git walks a whole namespace (`for_each_ref_in`) rather
    // than matching a glob, which is why a nested branch is included too.
    let include: Include = match (namespace, pattern) {
        (Some(ns), None) => Include::Prefix(ns.to_string()),
        (Some(ns), Some(p)) => Include::Glob(implied_trailing_glob(&format!("{ns}{p}"))),
        (None, Some(p)) => Include::Glob(implied_trailing_glob(&qualify(p))),
        (None, None) => Include::Prefix("refs/".to_string()),
    };
    // For a namespaced selector git prefixes the exclude patterns too, which is
    // why `--exclude=feature --branches` works and `--exclude=refs/heads/feature`
    // does not. Exclude patterns are matched as given — no implied `/*`.
    let exclude_globs: Vec<String> = excludes
        .iter()
        .map(|p| match namespace {
            Some(ns) => format!("{ns}{p}"),
            None => qualify(p),
        })
        .collect();

    let mut out = Vec::new();
    for reference in repo.references()?.all()? {
        let Ok(reference) = reference else { continue };
        let name = reference.name().as_bstr().to_owned();
        let included = match &include {
            Include::Prefix(prefix) => name.starts_with_str(prefix),
            Include::Glob(glob) => glob_matches(glob, name.as_bstr()),
        };
        if !included {
            continue;
        }
        if exclude_globs
            .iter()
            .any(|g| glob_matches(g, name.as_bstr()))
        {
            continue;
        }
        let reported = match namespace {
            Some(ns) => name.to_str_lossy().strip_prefix(ns).unwrap_or_default().to_string(),
            None => name.to_str_lossy().into_owned(),
        };
        // `get_reference()` before any peeling: a ref whose id the database does
        // not have ends the command, naming the ref.
        let target = match reference.try_id() {
            Some(id) => id.detach(),
            None => match reference.into_fully_peeled_id() {
                Ok(id) => id.detach(),
                Err(_) => continue,
            },
        };
        match operands.one_ref(&reported, target, negate) {
            Err(died) => return Ok(Err(died)),
            Ok(super::revarg::Answer::Pended(pends)) => out.extend(pends.into_iter().map(|pend| pend.commit)),
            Ok(_) => {}
        }
    }
    // `--all` is "every ref under refs/, plus HEAD", in that order.
    if kind == RefKind::All {
        if let Ok(id) = repo.head_id() {
            match operands.one_ref("HEAD", id.detach(), negate) {
                Err(died) => return Ok(Err(died)),
                Ok(super::revarg::Answer::Pended(pends)) => out.extend(pends.into_iter().map(|pend| pend.commit)),
                Ok(_) => {}
            }
        }
    }
    Ok(Ok(out))
}

/// The object table `setup_revisions()` reads every operand through; `shortlog`
/// takes nothing but ids from it, so it has it answer them all.
fn operand_table(repo: &gix::Repository, ignore_missing: bool) -> super::revarg::Operands {
    let mut table = super::revarg::Operands::new(repo);
    table.ignore_missing = ignore_missing;
    table.always = true;
    table
}

/// git's `add_reflogs_to_pending()`: the old and the new id of every entry of
/// every reflog, in the order `revision.c` visits them — see
/// [`super::prune::add_reflogs_to_pending`], which also reports a reflog naming
/// a pruned commit. Each id is then peeled to the commit it names, as
/// `handle_commit()` does with a tag.
pub(super) fn reflog_pending(repo: &gix::Repository) -> Result<Vec<ObjectId>> {
    let ids = super::prune::add_reflogs_to_pending(repo, false, super::prune::PrunedReflogWarning::Print)?;
    Ok(ids
        .into_iter()
        .filter_map(|id| repo.find_object(id).ok()?.peel_to_commit().ok().map(|c| c.id))
        .collect())
}

/// How a ref selector decides membership: a whole namespace, or a glob.
enum Include {
    Prefix(String),
    Glob(String),
}

/// git prepends `refs/` to a `--glob`/`--exclude` pattern that lacks it.
fn qualify(pattern: &str) -> String {
    if pattern.starts_with("refs/") {
        pattern.to_string()
    } else {
        format!("refs/{pattern}")
    }
}

/// `for_each_glob_ref_in()` completes a pattern that carries no glob special
/// with `/*`, so `--glob=refs/heads` reaches the branches below it.
fn implied_trailing_glob(pattern: &str) -> String {
    if pattern.bytes().any(|b| matches!(b, b'*' | b'?' | b'[')) {
        return pattern.to_string();
    }
    if pattern.ends_with('/') {
        format!("{pattern}*")
    } else {
        format!("{pattern}/*")
    }
}

fn glob_matches(pattern: &str, name: &BStr) -> bool {
    gix::glob::wildmatch(
        pattern.as_bytes().as_bstr(),
        name,
        gix::glob::wildmatch::Mode::NO_MATCH_SLASH_LITERAL,
    )
}

/// Run the commit walk in the requested order.
fn walk(
    repo: &gix::Repository,
    tips: &[ObjectId],
    hidden: &[ObjectId],
    filters: &Filters,
) -> Result<(Vec<WalkItem>, Option<super::log::WalkAbort>)> {
    // Every order walks the same list: `prepare_revision_walk()` runs
    // `limit_list()` — the commit-date traversal below — and only then
    // `sort_in_topological_order(&revs->commits, revs->sort_order)`, so
    // `--topo-order`, `--date-order` and `--author-date-order` all resort that one
    // list rather than traversing differently.
    let (walked, abort) = super::log::walk_range(repo, tips, hidden, filters.first_parent)?;
    let mut items: Vec<WalkItem> = walked.into_iter().map(|(id, parents)| WalkItem { id, parents }).collect();
    // `sort_in_topological_order()`'s `sort_order`: `--topo-order` ranks the ready
    // set by nothing but the graph, `--date-order` by committer date and
    // `--author-date-order` by author date, which is `record_author_date()` feeding
    // `compare_commits_by_author_date()`. In every case parents stay behind their
    // children; only the tie-break differs.
    if filters.order != Order::Default {
        let ids: Vec<ObjectId> = items.iter().map(|item| item.id).collect();
        let parents_of: std::collections::HashMap<ObjectId, Vec<ObjectId>> = items
            .iter()
            .map(|item| (item.id, item.parents.clone()))
            .collect();
        let dates: Option<std::collections::HashMap<ObjectId, i64>> = match filters.order {
            Order::Date => Some(
                ids.iter().map(|id| (*id, super::rev_list::commit_date(repo, *id))).collect(),
            ),
            Order::AuthorDate => {
                Some(ids.iter().map(|id| (*id, author_date(repo, *id))).collect())
            }
            Order::Default | Order::Topo => None,
        };
        // `--first-parent` narrows the sort's edges only when a commit-graph with
        // generation numbers is present: `prepare_revision_walk()` then picks
        // `init_topo_walk()`, which breaks after each commit's first parent, over
        // `sort_in_topological_order()`, which has no `rev_info` and counts every
        // parent (revision.c, commit.c).
        let first_parent = filters.first_parent && repo.commit_graph().is_ok();
        let edges: std::collections::HashMap<ObjectId, Vec<ObjectId>> = match first_parent {
            true => parents_of
                .iter()
                .map(|(id, ps)| (*id, ps.iter().take(1).copied().collect()))
                .collect(),
            false => parents_of.clone(),
        };
        let sorted = super::rev_list::topo_sort(&ids, &edges, dates.as_ref());
        let mut by_id: std::collections::HashMap<ObjectId, WalkItem> =
            items.into_iter().map(|item| (item.id, item)).collect();
        items = sorted
            .into_iter()
            .filter_map(|id| by_id.remove(&id))
            .collect();
    }
    Ok((items, abort))
}

/// The author timestamp `--author-date-order` ranks a commit by, which is git's
/// `record_author_date()`: the epoch seconds off the `author` header with the
/// zone offset ignored. A commit whose header cannot be read keeps the slab's
/// zero, so it sorts oldest.
fn author_date(repo: &gix::Repository, id: ObjectId) -> i64 {
    repo.find_commit(id)
        .ok()
        .and_then(|commit| commit.author().ok().map(|a| a.seconds()))
        .unwrap_or(0)
}

/// git's `--ancestry-path`: keep only commits that descend from a bottom
/// commit. Iterated to a fixed point because the walk order is not guaranteed
/// to present a child before its parent when commit times tie.
fn keep_ancestry_path(items: Vec<WalkItem>, bottoms: &[ObjectId]) -> Vec<WalkItem> {
    let mut on_path: HashSet<ObjectId> = bottoms.iter().copied().collect();
    loop {
        let mut grew = false;
        for item in &items {
            if on_path.contains(&item.id) {
                continue;
            }
            if item.parents.iter().any(|p| on_path.contains(p)) {
                on_path.insert(item.id);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    items
        .into_iter()
        .filter(|item| on_path.contains(&item.id) && !bottoms.contains(&item.id))
        .collect()
}

/// The commits git shows for `--boundary`: parents of walked commits that the
/// walk itself never reached, in the order they were first seen.
fn boundary_commits(items: &[WalkItem]) -> Vec<ObjectId> {
    let walked: HashSet<ObjectId> = items.iter().map(|item| item.id).collect();
    let mut seen: HashSet<ObjectId> = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        for parent in &item.parents {
            if !walked.contains(parent) && seen.insert(*parent) {
                out.push(*parent);
            }
        }
    }
    out
}


/// git's `--min-parents`/`--max-parents` gate.
fn parent_count_matches(parents: usize, filters: &Filters) -> bool {
    if parents < filters.min_parents {
        return false;
    }
    match filters.max_parents {
        Some(max) => parents <= max,
        None => true,
    }
}

/// `get_commit_action()`'s `--until` and `--since-as-filter` tests
/// (revision.c:4252-4257). `--since` itself cut the walk before this ran.
fn time_matches(commit: &gix::Commit<'_>, filters: &Filters) -> Result<bool> {
    let ages = filters.counts.ages();
    if ages.min_age.is_none() && ages.max_age_as_filter.is_none() {
        return Ok(true);
    }
    Ok(!ages.ignores(commit.time()?.seconds))
}


/// The group key(s) a commit files under, across every requested group field.
/// git iterates its `groups` bitfield and (for `--group=trailer`/`format`) each
/// configured token, inserting one record per key while a per-commit `strset`
/// dedups identical strings — so a commit whose author equals its committer is
/// counted once under both `--group=author --group=committer`. A trailer field
/// can contribute zero keys (no such trailer) or several (repeated trailers).
/// The group keys and record text for each commit, in the given order.
///
/// One commit's record does not depend on any other's, so the batch runs across
/// the thread pool with each worker owning a repository handle (not `Sync`). The
/// caller's order is preserved because a group's records are printed in walk
/// order.
fn commit_records(
    repo: &gix::Repository,
    ids: &[(ObjectId, Option<Vec<ObjectId>>)],
    mailmap: &crate::mailmap::Mailmap,
    opts: &Opts,
) -> Result<Vec<(Vec<BString>, BString)>> {
    // Sixteen commits per worker: one record is a single object read plus a
    // format expansion, so the batch has to be sizeable to repay a thread.
    let workers = crate::threads::count(ids.len(), 16);
    // `ctx.output_encoding = get_log_output_encoding()` (builtin/shortlog.c:251).
    let output_encoding = crate::revfilter::log_output_encoding(repo, None);
    let output_encoding = output_encoding.as_str();
    if workers <= 1 {
        return ids
            .iter()
            .map(|(id, parents)| one_record(repo, *id, parents.as_deref(), mailmap, opts, output_encoding))
            .collect();
    }

    let cursor = std::sync::atomic::AtomicUsize::new(0);
    let mut done: Vec<(usize, (Vec<BString>, BString))> = Vec::with_capacity(ids.len());
    let mut failure: Option<anyhow::Error> = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let proto = repo.clone();
            let cursor = &cursor;
            #[allow(clippy::type_complexity)] // per-worker (index, (authors, key)) result rows
            handles.push(scope.spawn(move || -> Result<Vec<(usize, (Vec<BString>, BString))>> {
                let repo = proto;
                let mut mine = Vec::new();
                loop {
                    let i = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((id, parents)) = ids.get(i) else { break };
                    mine.push((i, one_record(&repo, *id, parents.as_deref(), mailmap, opts, output_encoding)?));
                }
                Ok(mine)
            }));
        }
        for h in handles {
            match h.join() {
                Ok(Ok(mine)) => done.extend(mine),
                Ok(Err(e)) => {
                    failure.get_or_insert(e);
                }
                Err(_) => {
                    failure.get_or_insert_with(|| anyhow::anyhow!("shortlog worker panicked"));
                }
            }
        }
    });
    if let Some(e) = failure {
        return Err(e);
    }

    done.sort_by_key(|(i, _)| *i);
    Ok(done.into_iter().map(|(_, rec)| rec).collect())
}

/// One commit's group keys and its record text.
///
/// `parents` is the ancestry `%p`/`%P` report — the simplified one under a path
/// limit, since git rewrites `commit->parents` in place before formatting.
/// `None` means the commit's own parents, which is every walk without one.
fn one_record(
    repo: &gix::Repository,
    id: ObjectId,
    parents: Option<&[ObjectId]>,
    mailmap: &crate::mailmap::Mailmap,
    opts: &Opts,
    output_encoding: &str,
) -> Result<(Vec<BString>, BString)> {
    let commit = super::log::commit_buffer(repo, id)?;
    // Every key and the default record text come from
    // `repo_format_commit_message()` (builtin/shortlog.c:231, 257), which expands
    // against the commit re-coded to UTF-8 and converts the result to the log
    // output encoding (pretty.c:1734, 2026-2046). Only a commit that carries an
    // `encoding` header, or an output encoding other than UTF-8, has anything to
    // convert.
    let recode = commit.decode()?.encoding.is_some()
        || !super::mailinfo::same_encoding("UTF-8", output_encoding);
    let utf8 = match recode {
        false => None,
        true => {
            let mut utf8 = repo.find_commit(id)?;
            super::log::logmsg_reencode(&mut utf8.data, "UTF-8");
            Some(utf8)
        }
    };
    let to_output = |text: BString| -> BString {
        let mut text: Vec<u8> = text.into();
        if recode {
            super::log::user_format_to_output_encoding(&mut text, output_encoding);
        }
        text.into()
    };
    let idents = group_keys(repo, utf8.as_ref().unwrap_or(&commit), parents, mailmap, opts, &to_output)?;

    // git computes the record text once and substitutes `<none>` when it comes
    // out empty.
    let oneline = if opts.summary {
        BString::default()
    } else {
        let text = match &opts.user_format {
            Some(fmt) => {
                expand_format(repo, &commit, parents, fmt, opts)?
            }
            None => to_output(utf8.as_ref().unwrap_or(&commit).message()?.summary().into_owned()),
        };
        if text.is_empty() {
            BString::from("<none>")
        } else {
            text
        }
    };
    Ok((idents, oneline))
}

fn group_keys(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    parents: Option<&[ObjectId]>,
    mailmap: &crate::mailmap::Mailmap,
    opts: &Opts,
    // Into the log output encoding; a `--group=format:` key is already there.
    convert: &dyn Fn(BString) -> BString,
) -> Result<Vec<BString>> {
    let mut keys: Vec<BString> = Vec::new();
    let push = |key: BString, keys: &mut Vec<BString>| {
        if !keys.contains(&key) {
            keys.push(key);
        }
    };
    for group in &opts.groups {
        match group {
            GroupBy::Author => push(
                convert(format_ident(commit.author()?.trim(), mailmap, opts.email)),
                &mut keys,
            ),
            GroupBy::Committer => push(
                convert(format_ident(commit.committer()?.trim(), mailmap, opts.email)),
                &mut keys,
            ),
            GroupBy::Format(fmt) => push(
                expand_format(repo, commit, parents, fmt, opts)?,
                &mut keys,
            ),
            GroupBy::Trailer(token) => {
                let message = commit.message()?;
                if let Some(body) = message.body() {
                    for trailer in body
                        .trailers()
                        .filter(|t| t.token.eq_ignore_ascii_case(token.as_bytes()))
                    {
                        // `insert_records_from_trailers()` runs the value
                        // through `parse_ident()` first (builtin/shortlog.c:200):
                        // a value shaped like `Name <mail>` is mailmapped and
                        // reduced to the bare name unless `-e` asked for the
                        // address. A value that does not split is grouped raw.
                        let value = trailer.value.as_ref();
                        let key = match split_ident_line(value) {
                            Some((name, email)) => format_ident(
                                gix::actor::SignatureRef {
                                    name,
                                    email,
                                    time: "",
                                },
                                mailmap,
                                opts.email,
                            ),
                            None => BString::from(value.to_vec()),
                        };
                        push(convert(key), &mut keys);
                    }
                }
            }
        }
    }
    Ok(keys)
}

/// `repo_format_commit_message()` over the `pretty_print_context` that
/// `shortlog_add_commit()` builds (builtin/shortlog.c:243-251): a user format
/// with `ctx.abbrev` from `revs->abbrev`, `ctx.date_mode` from `--date=<fmt>` and
/// nothing else set. It is what both `--format=<fmt>` and each
/// `--group=format:<fmt>` expand through (:231, :257), so it is `pretty.c`'s one
/// expander — the same one `git log` and `git rev-list` use — rather than a
/// placeholder table of its own. `revs->abbrev` reaches it as the `core.abbrev`
/// the repository was opened with (see [`shortlog`]).
fn expand_format(
    repo: &gix::Repository,
    commit: &gix::Commit<'_>,
    parents: Option<&[ObjectId]>,
    fmt: &str,
    opts: &Opts,
) -> Result<BString> {
    let date_mode = match opts.date_format.as_deref() {
        None => super::log::DateMode::Default,
        Some(spec) => super::log::parse_date_mode(spec)
            .ok_or_else(|| anyhow!("unknown date format {spec}"))?,
    };
    let pretty = super::log::Pretty::User(fmt.to_string());
    let parents = ancestry(commit, parents);
    Ok(super::log::rev_list_pretty_body(
        repo,
        commit,
        &pretty,
        &date_mode,
        &parents,
        None,
        ">",
        &crate::revfilter::log_output_encoding(repo, None),
    )?.into())
}

/// The parent list `%p`/`%P` print: the simplified one when a path limit produced
/// it, and the commit's own otherwise.
fn ancestry(commit: &gix::Commit<'_>, parents: Option<&[ObjectId]>) -> Vec<ObjectId> {
    match parents {
        Some(list) => list.to_vec(),
        None => commit.parent_ids().map(|id| id.detach()).collect(),
    }
}

/// Port of `parse_uint()` from `builtin/shortlog.c` (`builtin/shortlog.c:279-293`):
///
/// ```c
/// ul = strtoul(*arg, &endp, 10);
/// if (*endp && *endp != comma)
///         return -1;
/// if (ul > INT_MAX)
///         return -1;
/// ret = *arg == endp ? defval : (int)ul;
/// *arg = *endp ? endp + 1 : endp;
/// ```
///
/// `strtoul()` skips leading white space and takes a sign, so `-w+20` and
/// `-w-0` are widths; a negated non-zero value wraps to a huge one and, like a
/// value past `INT_MAX` (`-w2147483648`), fails the range check. An empty
/// field falls back to `defval`. Returns `None` on a malformed field.
fn parse_uint<'a>(arg: &mut &'a str, comma: Option<char>, defval: usize) -> Option<usize> {
    // Copy the slice out first so `rest` does not borrow through `arg`.
    let s: &'a str = arg;
    let b = s.as_bytes();
    let mut i = b.iter().take_while(|c| matches!(c, b' ' | b'\t'..=b'\r')).count();
    let negative = b.get(i) == Some(&b'-');
    if matches!(b.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    // `endp` is `*arg` itself when no digit was converted.
    let (endp, ul) = match digits {
        0 => (0, 0u64),
        _ => {
            let ul = s[i..i + digits].parse::<u64>().unwrap_or(u64::MAX);
            (i + digits, if negative { ul.wrapping_neg() } else { ul })
        }
    };
    let rest = &s[endp..];
    if rest.chars().next().is_some_and(|c| Some(c) != comma) {
        return None;
    }
    if ul > i32::MAX as u64 {
        return None;
    }
    let value = if endp == 0 { defval } else { ul as usize };
    *arg = if rest.is_empty() { rest } else { &rest[1..] };
    Some(value)
}


/// Port of `parse_wrap_args()`. Returns `false` when the argument is malformed,
/// which git reports as `error: -w[<width>[,<indent1>[,<indent2>]]]`.
fn parse_wrap_args(opts: &mut Opts, arg: Option<&str>) -> bool {
    opts.wrap_lines = true;
    let Some(arg) = arg else {
        opts.wrap = DEFAULT_WRAPLEN;
        opts.in1 = DEFAULT_INDENT1;
        opts.in2 = DEFAULT_INDENT2;
        return true;
    };

    let mut cursor = arg;
    let (Some(wrap), Some(in1), Some(in2)) = (
        parse_uint(&mut cursor, Some(','), DEFAULT_WRAPLEN),
        parse_uint(&mut cursor, Some(','), DEFAULT_INDENT1),
        parse_uint(&mut cursor, None, DEFAULT_INDENT2),
    ) else {
        return false;
    };
    opts.wrap = wrap;
    opts.in1 = in1;
    opts.in2 = in2;

    // git rejects a width that cannot even fit its own indent.
    if wrap != 0 && ((in1 != 0 && wrap <= in1) || (in2 != 0 && wrap <= in2)) {
        return false;
    }
    true
}

/// The group key: the mailmap-resolved name, plus ` <email>` under `-e`.
/// This is git's `%aN` / `%aN <%aE>` (or the `%c*` pair for `--committer`).
fn format_ident(
    sig: gix::actor::SignatureRef<'_>,
    mailmap: &crate::mailmap::Mailmap,
    email: bool,
) -> BString {
    // `insert_one_record()` (shortlog.c:111): `map_user()` over the pair.
    let (mut mapped_name, mut mapped_email): (&[u8], &[u8]) = (sig.name, sig.email);
    mailmap.map_user(&mut mapped_email, &mut mapped_name);

    let mut out = BString::from(mapped_name.to_vec());
    if email {
        out.push(b' ');
        out.push(b'<');
        out.extend_from_slice(mapped_email);
        out.push(b'>');
    }
    out
}

/// Port of `insert_one_record()`: strip a `[PATCH...]` prefix and any framing
/// whitespace off `oneline`, then file it under `ident`.
fn insert_one_record(
    groups: &mut BTreeMap<BString, Group>,
    opts: &Opts,
    ident: BString,
    oneline: &BStr,
) {
    // Both arrive as C strings (`const char *ident, const char *oneline`,
    // builtin/shortlog.c:57-59), so a NUL a format put in either ends it there.
    let c_str = |s: &[u8]| -> usize { s.iter().position(|&b| b == 0).unwrap_or(s.len()) };
    let mut ident = ident;
    let end = c_str(&ident);
    ident.truncate(end);
    let oneline = &oneline[..c_str(oneline)];
    let entry = groups.entry(ident).or_default();
    entry.count += 1;
    if opts.summary {
        return;
    }

    // Skip any leading whitespace, including any blank lines.
    let mut s = oneline.as_bytes();
    while s.first().is_some_and(|&b| is_space(b)) {
        s = &s[1..];
    }
    if s.starts_with(b"[PATCH") {
        let eol = s.iter().position(|&b| b == b'\n').unwrap_or(s.len());
        if let Some(eob) = s.iter().position(|&b| b == b']') {
            if eob < eol {
                s = &s[eob + 1..];
            }
        }
    }
    while s.first().is_some_and(|&b| is_space(b) && b != b'\n') {
        s = &s[1..];
    }

    // git runs `format_subject(&subject, oneline, " ")` — the stored record is
    // the folded subject, not the raw expansion. This drops each line's trailing
    // whitespace/newline and stops at the first blank line, so `%B`'s trailing
    // "\n" (and any body past a blank line) does not leak into the output.
    entry.onelines.push(format_subject(s));
}

/// Port of `format_subject()` (pretty.c): fold `msg` into a single subject line,
/// joining non-blank lines with a space and stopping at the first blank line.
/// `is_blank_line` trims trailing ASCII whitespace off each line, so a lone
/// "first\n" collapses to "first".
fn format_subject(mut msg: &[u8]) -> BString {
    let mut sb = BString::default();
    let mut first = true;
    while !msg.is_empty() {
        // get_one_line(): length through the next '\n' inclusive, else to end.
        let linelen = msg
            .iter()
            .position(|&b| b == b'\n')
            .map_or(msg.len(), |p| p + 1);
        let line = &msg[..linelen];
        msg = &msg[linelen..];
        // is_blank_line(): trailing-whitespace-trimmed length; empty ⇒ blank ⇒ stop.
        let mut end = line.len();
        while end > 0 && line[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        if end == 0 {
            break;
        }
        if !first {
            sb.push(b' ');
        }
        sb.extend_from_slice(&line[..end]);
        first = false;
    }
    sb
}

/// Port of `shortlog_output()`.
fn render(groups: &BTreeMap<BString, Group>, opts: &Opts, out: &mut Vec<u8>) {
    // The map is already in strcmp order, which is git's default. `-n` re-sorts
    // it stably by descending count, so ties keep the alphabetic order.
    let mut entries: Vec<(&BString, &Group)> = groups.iter().collect();
    if opts.numbered {
        entries.sort_by_key(|x| std::cmp::Reverse(x.1.count));
    }

    for (ident, group) in entries {
        if opts.summary {
            out.extend_from_slice(format!("{:6}\t", group.count).as_bytes());
            out.extend_from_slice(ident);
            out.push(b'\n');
            continue;
        }

        out.extend_from_slice(ident);
        out.extend_from_slice(format!(" ({}):\n", group.count).as_bytes());
        // Oldest first: git walks its per-ident list back to front. `--reverse`
        // already reversed the stream that built the list, so it cancels out.
        let ordered: Vec<&BString> = if opts.reverse {
            group.onelines.iter().collect()
        } else {
            group.onelines.iter().rev().collect()
        };
        for msg in ordered {
            if opts.wrap_lines {
                crate::utf8::strbuf_add_wrapped_text(
                    out,
                    msg,
                    opts.in1 as i32,
                    opts.in2 as i32,
                    opts.wrap as i32,
                );
            } else {
                out.extend_from_slice(b"      ");
                out.extend_from_slice(msg);
            }
            out.push(b'\n');
        }
        out.push(b'\n');
    }
}

/// Port of `read_from_stdin()`: scan piped `git log` output for ident headers,
/// then take the first non-blank line of the message body as the subject.
fn read_from_stdin(
    groups: &mut BTreeMap<BString, Group>,
    mailmap: &crate::mailmap::Mailmap,
    opts: &Opts,
) -> Result<()> {
    let mut buf = Vec::new();
    std::io::stdin().read_to_end(&mut buf)?;

    // Only a single author/committer group reaches stdin mode; multiple groups
    // and trailer/format groups are rejected before this point.
    let by_committer = matches!(opts.groups.first(), Some(GroupBy::Committer));
    let matches: [&[u8]; 2] = if by_committer {
        [&b"Commit: "[..], &b"committer "[..]]
    } else {
        [&b"Author: "[..], &b"author "[..]]
    };

    let mut lines = LinesLf { data: &buf, pos: 0, eof: false };
    // `ident` and `oneline` are two strbufs that live across the whole loop
    // (builtin/shortlog.c:121-123), and a read at end of input leaves them as
    // they were, so a record cut short by the end of the input keeps the last
    // line either one read.
    let mut ident = Vec::new();
    let mut oneline = Vec::new();
    while lines.getline(&mut ident) {
        let Some(ident_line) = matches.iter().find_map(|prefix| ident.strip_prefix(*prefix)) else {
            continue;
        };
        let ident_line = BString::from(ident_line.to_vec());

        // Discard the remaining headers, up to the blank separator line.
        while lines.getline(&mut oneline) && !oneline.is_empty() {}
        // Discard blank lines; the first non-blank one is the subject.
        while lines.getline(&mut oneline) && oneline.is_empty() {}

        // git skips records whose ident it cannot split.
        let Some((name, email)) = split_ident_line(ident_line.as_bstr()) else {
            continue;
        };
        let sig = gix::actor::SignatureRef {
            name,
            email,
            time: "",
        };
        let mapped = format_ident(sig, mailmap, opts.email);
        insert_one_record(groups, opts, mapped, oneline.as_bstr());
    }
    Ok(())
}

/// `strbuf_getline_lf()` over stdin, end-of-file state included.
struct LinesLf<'a> {
    data: &'a [u8],
    pos: usize,
    /// `feof(stdin)`.
    eof: bool,
}

impl LinesLf<'_> {
    /// `strbuf_getwholeline()`'s getdelim() branch (strbuf.c:642-685) and the
    /// `'\n'` strip of `strbuf_getline_lf()`. Once the stream is at end of file
    /// the call returns EOF with `sb` untouched (strbuf.c:646-647); the read
    /// that first finds nothing left empties it (strbuf.c:680-684). A last line
    /// with no newline is returned and sets end of file, as getdelim() does.
    fn getline(&mut self, sb: &mut Vec<u8>) -> bool {
        if self.eof {
            return false;
        }
        let rest = &self.data[self.pos..];
        if rest.is_empty() {
            self.eof = true;
            sb.clear();
            return false;
        }
        let len = match rest.iter().position(|&b| b == b'\n') {
            Some(nl) => nl + 1,
            None => {
                self.eof = true;
                rest.len()
            }
        };
        self.pos += len;
        sb.clear();
        sb.extend_from_slice(rest[..len].strip_suffix(b"\n").unwrap_or(&rest[..len]));
        true
    }
}

/// Port of `split_ident_line()` reduced to what shortlog reads off it: the name
/// (trailing whitespace trimmed) and the email between the first `<` and the
/// first `>` after it. `None` when the line carries no `<...>` pair, which is
/// the `-1` git treats as "skip this record".
fn split_ident_line(line: &BStr) -> Option<(&BStr, &BStr)> {
    let bytes = line.as_bytes();
    let lt = bytes.iter().position(|&b| b == b'<')?;
    let gt = lt + 1 + bytes[lt + 1..].iter().position(|&b| b == b'>')?;

    let mut name_end = lt;
    while name_end > 0 && is_space(bytes[name_end - 1]) {
        name_end -= 1;
    }
    Some((bytes[..name_end].as_bstr(), bytes[lt + 1..gt].as_bstr()))
}

/// C's `isspace()` for the "C" locale.
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// `rev_compare_tree()` for the shared simplification passes, over shortlog's own
/// tree comparison so there is one pathspec engine in play and not two.
struct PathDiff<'a> {
    repo: &'a gix::Repository,
    specs: &'a mut super::log::PathspecMatcher,
    /// The decorations `--simplify-by-decoration` asks about, if it was given.
    decorations: Option<&'a super::log::Decorations>,
    /// `revs->prune_data.nr != 0`.
    pathspec: bool,
}

impl super::simplify::TreeDiff for PathDiff<'_> {
    fn differs(&mut self, commit: ObjectId, parent: Option<ObjectId>) -> Result<bool> {
        // `rev_compare_tree()` (revision.c:789-805): a decorated commit differs from
        // every parent and an undecorated one, with no pathspec, from none. A root
        // goes through `rev_same_tree_as_empty()` instead, which never asks.
        if let (Some(decorations), Some(_)) = (self.decorations, parent) {
            if decorations.decorates(&commit) {
                return Ok(true);
            }
            if !self.pathspec {
                return Ok(false);
            }
        }
        let Some(tree) = commit_tree(self.repo, commit) else {
            return Ok(false);
        };
        let parent_tree = parent.and_then(|id| commit_tree(self.repo, id));
        diff_touches_path(self.repo, parent_tree, tree, self.specs)
    }
}

/// What history simplification decided about one walked commit.
struct Simplified {
    /// `commit->parents` as `try_to_simplify_commit()` and `simplify_merges()`
    /// left it. This is the list `get_commit_action()` counts, so it is what
    /// `--min-parents`/`--max-parents`/`--merges` see.
    simplified: Vec<ObjectId>,
    /// The same list after `rewrite_parents()`, which is what `%p`/`%P` print.
    display: Vec<ObjectId>,
}

/// git's history simplification over a finished walk: the commits
/// `get_commit_action()` still shows, each with its two parent lists.
///
/// `None` when neither a pathspec nor `--simplify-by-decoration` is in play, so
/// `diff` is `None` too. That is `revs->prune == 0`, and every one
/// of the three passes is then a no-op — which is why `--simplify-merges` on its
/// own changes nothing but the walk order.
///
/// The passes cannot run inside the per-commit loop: `simplify_merges()` needs the
/// whole limited list before it can rewrite any parent, and `limit_list()` has
/// already finished pruning by then.
#[allow(clippy::too_many_arguments)] // one argument per `rev_info` field the passes read
fn simplify_walk(
    repo: &gix::Repository,
    items: &[WalkItem],
    tips: &[ObjectId],
    diff: Option<&mut PathDiff<'_>>,
    dense: bool,
    full_history: bool,
    simplify_merges: bool,
    filters: &Filters,
) -> Result<Option<HashMap<ObjectId, Simplified>>> {
    let Some(diff) = diff else {
        return Ok(None);
    };
    let first_parent = filters.first_parent;
    // Relevance is `!(flags & UNINTERESTING)`, and an excluded commit never
    // enters the walk, so the walked set is exactly the relevant one.
    let walked: HashSet<ObjectId> = items.iter().map(|item| item.id).collect();
    let mode = super::simplify::Mode {
        dense,
        simplify_history: !full_history,
        first_parent,
    };
    let mut info: HashMap<ObjectId, super::simplify::Classified> =
        HashMap::with_capacity(items.len());
    for item in items {
        info.insert(
            item.id,
            super::simplify::classify(item.id, &item.parents, &walked, mode, &mut *diff)?,
        );
    }

    // `limit_list()` only ever queues the parents the scan left behind, so a
    // commit the pruned lists no longer reach was never in `revs->commits`.
    let mut reachable: HashSet<ObjectId> = HashSet::with_capacity(items.len());
    let mut stack: Vec<ObjectId> = tips.to_vec();
    while let Some(id) = stack.pop() {
        if !reachable.insert(id) {
            continue;
        }
        if let Some(classified) = info.get(&id) {
            stack.extend(classified.parents.iter().copied());
        }
    }

    let mut out: HashMap<ObjectId, Simplified> = HashMap::new();
    if !simplify_merges {
        for item in items {
            if !reachable.contains(&item.id) {
                continue;
            }
            let Some(classified) = info.get(&item.id) else { continue };
            // Nothing here sets `revs->rewrite_parents`, so `want_ancestry()` is
            // false and a TREESAME commit is simply dropped.
            if !super::simplify::shows(
                classified.treesame,
                &classified.parents,
                &walked,
                true,
                dense,
                false,
            ) {
                continue;
            }
            out.insert(
                item.id,
                Simplified {
                    simplified: classified.parents.clone(),
                    display: classified.parents.clone(),
                },
            );
        }
        return Ok(Some(out));
    }

    let order: Vec<ObjectId> =
        items.iter().map(|item| item.id).filter(|id| reachable.contains(id)).collect();
    let live: HashSet<ObjectId> = order.iter().copied().collect();
    let simplified = super::simplify::merge_simplify(repo, &order, &info, first_parent)?;
    let ancestry = super::simplify::Ancestry {
        walked: &live,
        treesame: &simplified.treesame,
        parents: &simplified.parents,
        first_parent,
    };
    for id in &order {
        if !simplified.kept(id) {
            continue;
        }
        let parents = simplified.parents.get(id).cloned().unwrap_or_default();
        let treesame = simplified.treesame.get(id).copied().unwrap_or(false);
        // `--simplify-merges` sets `revs->rewrite_parents`, so `want_ancestry()`
        // holds and a TREESAME merge between two relevant commits stays in the
        // output to tie the topology together.
        if !super::simplify::shows(treesame, &parents, &live, true, dense, true) {
            continue;
        }
        // `simplify_commit()` runs `rewrite_parents()` only when the history is
        // dense; `--sparse` shows the list `simplify_one()` produced.
        let display = if dense { ancestry.rewrite(&parents) } else { parents.clone() };
        out.insert(*id, Simplified { simplified: parents, display });
    }
    Ok(Some(out))
}

/// Whether the diff turning `old_tree` (empty when `None`) into `new_tree` touches
/// the pathspec set. Rename tracking is off so a rename shows as a deletion and
/// an addition, letting either endpoint's path match.
fn diff_touches_path(
    repo: &gix::Repository,
    old_tree: Option<ObjectId>,
    new_tree: ObjectId,
    specs: &mut super::log::PathspecMatcher,
) -> Result<bool> {
    let Some(new) = tree_object(repo, new_tree) else {
        return Ok(false);
    };
    let old = old_tree
        .and_then(|id| tree_object(repo, id))
        .unwrap_or_else(|| repo.empty_tree());

    // The diff has to be RECURSIVE for the pathspec to see real file paths: a
    // tree-level walk reports `src` where the change is `src/gen/table.rs`, and
    // `:(exclude)src/gen` then excludes nothing, because `src` is not what the spec
    // names. `diff_tree_to_tree` is the same file-granular diff `log` decides
    // TREESAME with, so the two can never disagree.
    let changes = repo
        .diff_tree_to_tree(Some(&old), Some(&new), gix::diff::Options::default())
        .map_err(|e| anyhow!("{e}"))?;
    Ok(changes
        .iter()
        .filter(|c| !super::log::change_is_tree(c))
        .any(|c| specs.matches(super::log::change_path(c))))
}

/// The tree id of a commit object, or `None` if it is missing or not a commit.
fn commit_tree(repo: &gix::Repository, id: ObjectId) -> Option<ObjectId> {
    let object = repo.find_object(id).ok()?;
    if object.kind != gix::object::Kind::Commit {
        return None;
    }
    Some(object.into_commit().tree_id().ok()?.detach())
}

/// The entries of a tree object, or `None` if it is missing or not a tree.
fn tree_object(repo: &gix::Repository, id: ObjectId) -> Option<gix::Tree<'_>> {
    let object = repo.find_object(id).ok()?;
    if object.kind != gix::object::Kind::Tree {
        return None;
    }
    Some(object.into_tree())
}
