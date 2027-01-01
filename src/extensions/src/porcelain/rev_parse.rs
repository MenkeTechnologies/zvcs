//! `git rev-parse` — argument-order-sensitive revision and flag translation.
//!
//! The shape of stock `rev-parse` is a single left-to-right scan over `argv`.
//! Display options (`--short`, `--symbolic`, `--abbrev-ref`, …) mutate state as
//! they are encountered, so an argument is rendered with whatever options were
//! in effect *at its position*: `--branches --symbolic` prints object ids while
//! `--symbolic --branches` prints names. Repository queries (`--git-dir`,
//! `--show-toplevel`, …) print at their position. This module keeps that scan.
//!
//! `--verify` (which `--short` turns on implicitly) changes the flow: revisions
//! are counted rather than printed, a non-revision argument aborts immediately,
//! and the single surviving revision is printed *after* the scan using the final
//! option state. That is why `--verify HEAD --symbolic` prints `HEAD`.
//!
//! `--` is the end-of-options separator: every following token is a pathspec,
//! echoed verbatim under `DO_NONFLAGS` with no worktree existence check and never
//! interpreted as a flag or counted as a revision (git sets `as_is = 2`). The
//! `--` token itself is echoed when `DO_FLAGS`/`DO_REVS` are still in effect.
//!
//! Range revspecs are expanded at their position: `a..b` prints `b` then `^a`;
//! `a...b` prints `b`, `a`, then `^<merge-base>` for each merge base — matching
//! stock git's left-to-right emission.
//!
//! The parent shorthands expand at their position too, through
//! `try_parent_shorthands()` (`builtin/rev-parse.c:328-390`) rather than the
//! object-name parser: `<rev>^!` prints the rev and `^<parent>` per parent,
//! `<rev>^@` prints the parents alone, and `<rev>^-[<n>]` prints the rev and the
//! one selected parent. They run *after* the range split and before the single
//! name is resolved, they are not gated on `--verify`, and the `<n>` is
//! `strtoul` here rather than the walk's `strtol_i`. An operand that still
//! carries one of the three marks when the ordinary resolution is reached cannot
//! resolve at all — `get_oid_1()` has no case for them.
//!
//! Implemented: `--verify`, `-q`/`--quiet`, `--short[=n]`,
//! `--abbrev-ref[=(strict|loose)]`, `--symbolic`, `--symbolic-full-name`,
//! `--git-dir`, `--absolute-git-dir`, `--git-common-dir`, `--show-toplevel`,
//! `--is-inside-work-tree`, `--is-inside-git-dir`, `--is-bare-repository`,
//! `--show-cdup`, `--show-prefix`, `--show-object-format[=<mode>]`,
//! `--show-ref-format`, `--all`, `--branches[=<glob>]`, `--tags[=<glob>]`,
//! `--remotes[=<glob>]`, `--glob=<glob>`, `--exclude=<pattern>`, plus revision
//! and path arguments.
//!
//! Also implemented, and none of them a revision query: the whole `--parseopt`
//! mode (with `--keep-dashdash`, `--stop-at-non-option` and `--stuck-long`) over a
//! port of `parse-options.c`, `--sq-quote`, `--local-env-vars`,
//! `--resolve-git-dir <path>`, `--git-path <name>`, `--shared-index-path`,
//! `--path-format=(absolute|relative)`, `--disambiguate=<prefix>` and the four
//! date rewrites `--since=`/`--after=`/`--before=`/`--until=`.
//!
//! `--path-format=` is scan state like every display option, so it governs only the
//! path queries written *after* it; the rendering it selects is
//! [`print_path`], a port of `builtin/rev-parse.c:656-703`.
//!
//! The ref-set family goes through the same
//! [`crate::porcelain::log::RefSelection`] the revision walkers use, which is
//! `refs_for_each_ref_ext()`'s rule: the pattern is matched against the *whole*
//! refname with `wildmatch(…, 0)`, the namespace is trimmed afterwards, and
//! `--exclude` is tested against the trimmed name. `handle_ref_opt()` clears the
//! exclusion list once the walk that consumed it is done.
//!
//! `--prefix <dir>` replaces `startup_info->prefix` through
//! [`crate::setup::set_startup_prefix`], so every later path echo, existence check,
//! `:./<path>` lookup and prefix-relative query reads the new value. Options
//! `cmd_rev_parse()` does *not* recognize —
//! `--help`, `--all-objects` and a `-h` past the first argument among them —
//! are echoed through `show_flag()`'s `DO_FLAGS` /
//! `DO_REVS`-or-`DO_NOREV` gate, which `--revs-only`, `--no-revs`, `--flags` and
//! `--no-flags` narrow — which is what git itself does with them.

use anyhow::Result;
use std::io::Write;
use std::ops::ControlFlow;
use std::process::ExitCode;

use crate::advice::Advice;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::hash::ObjectId;
use gix::prelude::ObjectIdExt;
use gix::refs::TargetRef;

/// How a revision's *name* is rendered, when it is rendered instead of its id.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sym {
    /// Render the object id.
    No,
    /// `--symbolic`: echo the argument as close to the input as possible.
    AsIs,
    /// `--symbolic-full-name`: render the full ref name, or nothing if not a ref.
    Full,
}

/// The `--exclude=<pattern>` list `handle_ref_opt()` consumes and then clears.

/// What the full revspec grammar (`rev_parse`) made of an argument the
/// single-object parser could not resolve.
#[derive(Clone, Copy)]
enum Parsed {
    /// A range/merge revspec, expanded to both endpoints at this position.
    Range(RangeSpec),
    /// A single object: `reversed` marks a `^rev` exclude, which prints `^<id>`.
    Single { id: ObjectId, reversed: bool },
}

/// A resolved range revspec, ready to emit at its position in the scan.
#[derive(Clone, Copy)]
enum RangeSpec {
    /// `from..to`: prints `to`, then `^from`.
    Range { from: ObjectId, to: ObjectId },
    /// `theirs...ours`: prints `ours`, `theirs`, then `^<merge-base>` per base.
    Merge { theirs: ObjectId, ours: ObjectId },
}

struct Opts {
    verify: bool,
    quiet: bool,
    /// `None` = full hex, `Some(0)` = `core.abbrev`/auto length, `Some(n)` = `n` hex chars.
    abbrev: Option<usize>,
    sym: Sym,
    abbrev_ref: bool,
    /// `abbrev_ref_strict` (`builtin/rev-parse.c:54`). `None` is git's default,
    /// `repo_settings_get_warn_ambiguous_refs()`; `--abbrev-ref=strict` and
    /// `--abbrev-ref=loose` pin it (`builtin/rev-parse.c:917-930`).
    abbrev_ref_strict: Option<bool>,
    /// git's `static int filter = ~0` (`builtin/rev-parse.c:38-41`): which of
    /// [`DO_REVS`], [`DO_NOREV`], [`DO_FLAGS`] and [`DO_NONFLAGS`] may still print.
    /// Only ever narrowed — by `--revs-only`, `--no-revs`, `--flags`,
    /// `--no-flags`, and by `--verify`/`--short`, which clear
    /// `DO_FLAGS | DO_NOREV`.
    filter: u8,
    /// `--path-format=(absolute|relative)`, git's `enum format_type format`
    /// (`builtin/rev-parse.c:721`). It is plain scan state, so it governs only the
    /// path-printing options that come *after* it on the command line.
    format: Format,
    /// `output_sq` (`builtin/rev-parse.c:55`), set by `--sq`: every value
    /// `show()` prints is shell-quoted onto one line instead of one per line.
    sq: bool,
    /// git's `show_type` (`builtin/rev-parse.c:47`), flipped by every `--not`
    /// (:905-908). `show_with_type()` prints the `^` when a revision's own type
    /// differs from it (:135-140), so under an odd number of `--not`s a plain
    /// revision gains the caret and a `^rev` exclude loses it.
    not: bool,
    /// git's `static const char *def` (`builtin/rev-parse.c:43`), set by
    /// `--default <rev>`. Every `show_rev()` that gets past the `DO_REVS` filter
    /// clears it (:146-148); [`show_default`] prints what is left.
    def: std::cell::RefCell<Option<String>>,
    /// `output_prefix` (`builtin/rev-parse.c:715`), set by `--prefix <dir>`
    /// (:838-845): from then on `show_file()` echoes a path as
    /// `prefix_filename(startup_info->prefix, arg)` instead of verbatim.
    output_prefix: bool,
}

/// `#define DO_REVS 1` … `#define DO_NONFLAGS 8` (`builtin/rev-parse.c:38-41`).
const DO_REVS: u8 = 1;
const DO_NOREV: u8 = 2;
const DO_FLAGS: u8 = 4;
const DO_NONFLAGS: u8 = 8;

impl Opts {
    /// `show_flag()`'s gate (`builtin/rev-parse.c:193-203`): flags at all, and
    /// then `DO_REVS` for a flag [`is_rev_argument`] claims, `DO_NOREV` otherwise.
    fn shows_flag(&self, arg: &str) -> bool {
        let kind = if is_rev_argument(arg) { DO_REVS } else { DO_NOREV };
        self.filter & DO_FLAGS != 0 && self.filter & kind != 0
    }

    /// `show_file()`'s gate (`builtin/rev-parse.c:253-256`).
    fn shows_files(&self) -> bool {
        self.filter & (DO_NONFLAGS | DO_NOREV) == DO_NONFLAGS | DO_NOREV
    }
}

/// `is_rev_argument()` (`builtin/rev-parse.c:59-106`): the flags that belong to
/// the revision walk rather than to output formatting. An entry ending in `=`
/// matches by prefix, the rest exactly, and `-<digit>` is the old `head -N`.
fn is_rev_argument(arg: &str) -> bool {
    const REV_ARGS: &[&str] = &[
        "--all",
        "--bisect",
        "--dense",
        "--branches=",
        "--branches",
        "--header",
        "--ignore-missing",
        "--max-age=",
        "--max-count=",
        "--min-age=",
        "--no-merges",
        "--min-parents=",
        "--no-min-parents",
        "--max-parents=",
        "--no-max-parents",
        "--objects",
        "--objects-edge",
        "--parents",
        "--pretty",
        "--remotes=",
        "--remotes",
        "--glob=",
        "--sparse",
        "--tags=",
        "--tags",
        "--topo-order",
        "--date-order",
        "--unpacked",
    ];
    let bytes = arg.as_bytes();
    if bytes.first() == Some(&b'-') && bytes.get(1).is_some_and(u8::is_ascii_digit) {
        return true;
    }
    REV_ARGS
        .iter()
        .any(|s| arg == *s || (s.ends_with('=') && arg.starts_with(s)))
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            verify: false,
            quiet: false,
            abbrev: None,
            sym: Sym::No,
            abbrev_ref: false,
            abbrev_ref_strict: None,
            filter: DO_REVS | DO_NOREV | DO_FLAGS | DO_NONFLAGS,
            format: Format::Default,
            sq: false,
            not: false,
            def: std::cell::RefCell::new(None),
            output_prefix: false,
        }
    }
}

pub fn rev_parse(args: &[String]) -> Result<ExitCode> {
    // `show_usage_if_asked(argc, argv, builtin_rev_parse_usage)`
    // (builtin/rev-parse.c:723) is the first statement of `cmd_rev_parse`: a
    // lone `-h` goes to stdout at exit 0, before the repository is opened. `-h`
    // anywhere else is not help — rev-parse has no parse-options table, so it
    // falls through to the ordinary argument handling.
    if let Some(code) = super::show_usage_if_asked(args, USAGE) {
        return Ok(code);
    }

    // ```c
    // if (argc > 1 && !strcmp("--parseopt", argv[1]))
    //         return cmd_parseopt(argc - 1, argv + 1, prefix);
    //
    // if (argc > 1 && !strcmp("--sq-quote", argv[1]))
    //         return cmd_sq_quote(argc - 2, argv + 2);
    // ```
    //
    // (`builtin/rev-parse.c:725-729`.) Both are whole *modes*, recognized only in
    // the first argument slot and never entered from anywhere else in the scan:
    // `git rev-parse HEAD --sq-quote` echoes the flag instead. Neither opens a
    // repository.
    // ```c
    // /* No options; just report on whether we're in a git repo or not. */
    // if (argc == 1) {
    //         setup_git_directory(the_repository);
    //         repo_config(the_repository, git_default_config, NULL);
    //         return 0;
    // }
    // ```
    //
    // (builtin/rev-parse.c:740-745.) The report *is* the exit status: bare
    // `git rev-parse` prints nothing and answers 0 inside a repository, and
    // whatever `setup_git_directory()` dies with outside one. This port used to
    // answer 0 either way, which made the no-operand form useless as the
    // repository test it exists to be.
    if args.is_empty() {
        if let Some(code) = crate::setup::discovery_gitfile_gate() {
            return Ok(code);
        }
        let Ok(repo) = crate::setup::discover() else {
            eprintln!("fatal: {}", crate::fatal::no_repository_walked());
            return Ok(ExitCode::from(128));
        };
        if let Some(message) = crate::setup::core_worktree_chdir_error(&repo) {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
        return Ok(ExitCode::SUCCESS);
    }

    match args.first().map(String::as_str) {
        Some("--parseopt") => return parseopt(&args[1..]),
        Some("--sq-quote") => {
            let mut buf = Vec::new();
            sq_quote_argv(&mut buf, &args[1..]);
            buf.push(b'\n');
            std::io::stdout().write_all(&buf)?;
            return Ok(ExitCode::SUCCESS);
        }
        // ```c
        // if (argc > 1 && !strcmp("-h", argv[1]))
        //         usage(builtin_rev_parse_usage);
        // ```
        //
        // (`builtin/rev-parse.c:731-732`.) A leading `-h` with more behind it is
        // the usage block on stderr at 129, before any repository is opened. Only
        // `argv[1]` is tested: a `-h` anywhere later is no option of
        // `cmd_rev_parse()` and is echoed through `show_flag()` like any other.
        Some("-h") => {
            eprint!("{USAGE}");
            return Ok(ExitCode::from(129));
        }
        _ => {}
    }

    // ```c
    // if (!seen_end_of_options) {
    //         if (!strcmp(arg, "--local-env-vars")) { … continue; }
    //         if (!strcmp(arg, "--resolve-git-dir")) { … continue; }
    // }
    //
    // /* The rest of the options require a git repository. */
    // if (!did_repo_setup) {
    //         prefix = setup_git_directory(the_repository);
    // ```
    //
    // (`builtin/rev-parse.c:757-780`.) Repository setup is lazy and happens on the
    // first argument that is *not* one of those two, so a command made only of them
    // answers outside a repository. This port opens the repository up front, so the
    // leading run of pre-setup options is drained here first; any later occurrence
    // is answered by the scan below, where the repository is already open — which is
    // the same order git prints them in.
    let mut start = 0usize;
    while start < args.len() {
        match args[start].as_str() {
            "--local-env-vars" => {
                print_local_env_vars(&mut std::io::stdout())?;
                start += 1;
            }
            "--resolve-git-dir" => {
                let Some(dir) = args.get(start + 1) else {
                    eprintln!("fatal: --resolve-git-dir requires an argument");
                    return Ok(ExitCode::from(128));
                };
                if !print_resolved_git_dir(&mut std::io::stdout(), dir)? {
                    return Ok(ExitCode::from(128));
                }
                start += 2;
            }
            _ => break,
        }
    }
    let args = &args[start..];
    // With nothing left, `did_repo_setup` never becomes 1 and no repository is ever
    // opened — which is what lets `git rev-parse --local-env-vars` answer outside one.
    if args.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }

    // The first argument past those two is where `setup_git_directory()` runs; for an explicit
    // `$GIT_DIR` naming no repository that is the refusal dispatch skipped for a leading
    // pre-setup option.
    if start > 0 {
        if let Some(code) = crate::setup::explicit_git_dir_gate("rev-parse", args) {
            return Ok(code);
        }
    }
    // The first argument past those two is where `setup_git_directory()` runs, and
    // with it the walk's refusal of a `.git` file it cannot follow.
    if let Some(code) = crate::setup::discovery_gitfile_gate() {
        return Ok(code);
    }

    // `setup_git_directory()` looks at `$GIT_DIR` before it walks upwards, so
    // `git --git-dir=<path> rev-parse <rev>` resolves against THAT repository.
    // Plain discovery ignores the variable and silently answers about whatever
    // repository the current directory happens to sit in — a wrong object id
    // rather than an error.
    // `setup::discover` also applies the `-c <key>=<value>` overrides, which a
    // direct `gix` call drops — without it `rev-parse` answers about a differently
    // configured repository than every verb that discovers the normal way.
    let repo = match crate::setup::discover() {
        Ok(repo) => repo,
        Err(_) => {
            eprintln!("fatal: not a git repository (or any of the parent directories): .git");
            return Ok(ExitCode::from(128));
        }
    };

    // `setup_explicit_git_dir()` walks to a relative `core.worktree` rather than
    // computing it, so a value naming a directory that is not there ends the command
    // before it prints anything.
    if let Some(message) = crate::setup::core_worktree_chdir_error(&repo) {
        eprintln!("fatal: {message}");
        return Ok(ExitCode::from(128));
    }

    // Everything `print_path()` needs out of a setup this port does not perform.
    let mut paths = PathCtx::new(&repo);

    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    let mut o = Opts::default();
    // The single revision `--verify` mode holds back until the scan finishes.
    // The `bool` is git's "reversed" flag: a `^rev` exclude prints `^<id>`.
    let mut held: Option<(ObjectId, BString, bool)> = None;
    let mut revs = 0usize;
    // Once a path argument is seen, every later argument is a path too.
    let mut as_is = false;
    // The object table every operand's reads share.
    let mut operands: Option<super::revarg::Operands> = None;
    // Set by an explicit `--`: git's `as_is = 2`. Every later token is a pathspec
    // echoed verbatim with no existence check and no flag interpretation.
    let mut dashdash = false;
    // git's `seen_end_of_options` (`builtin/rev-parse.c:720`): once
    // `--end-of-options` has been read, `if (!seen_end_of_options && *arg == '-')`
    // (:795) stops standing between a leading `-` and the revision parser, so
    // `git rev-parse --verify --end-of-options -tricky` names the branch
    // `-tricky` instead of reading it as options.
    let mut seen_end_of_options = false;
    // `ref_excludes` in `builtin/rev-parse.c`: `--exclude=<pattern>` accumulates
    // here and the next ref walk both applies and clears it.
    let mut ref_excludes: Vec<String> = Vec::new();
    // `ref_excludes.hidden_refs` (`revision.h`), filled by `--exclude-hidden=`;
    // `Some` is `hidden_refs_configured`. Cleared with the `--exclude` list by
    // the next ref walk.
    let mut hidden_refs: Option<Vec<String>> = None;
    // git's `has_dashdash`, decided by a scan of the whole argument vector before
    // the loop starts (`builtin/rev-parse.c:717-722`):
    //
    // ```c
    // for (i = 1; i < argc; i++) {
    //         if (!strcmp(argv[i], "--")) {
    //                 has_dashdash = 1;
    //                 break;
    //         }
    // }
    // ```
    //
    // It is not positional: a separator anywhere makes an operand *in front of
    // it* revision-only, so `git rev-parse main^{blob} --` dies with
    // `bad revision` before echoing anything, where the same operand without a
    // separator is echoed and then diagnosed as a path.
    let has_dashdash = args.iter().any(|a| a == "--");

    // An index loop rather than a `for`: `--resolve-git-dir` and `--git-path` take
    // the *next* argv entry as their value (`argv[++i]`), which the scan has to be
    // able to skip.
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        // After an explicit `--`, everything is a pathspec: echo it (when paths
        // are being echoed) and move on. No existence check, no flag parsing.
        if dashdash {
            show_file(&mut out, &repo, &o, arg, o.output_prefix)?;
            continue;
        }

        // `--` terminates options:
        //
        // ```c
        // if (filter & (DO_FLAGS | DO_REVS))
        //         show_file(arg, 0);
        // ```
        //
        // (`builtin/rev-parse.c:787-793`), and `show_file()` itself prints only
        // under `DO_NONFLAGS | DO_NOREV` — so `--verify`/`--short` and
        // `--revs-only` swallow the separator while `--no-flags` keeps it.
        if !as_is && arg == "--" {
            if o.filter & (DO_FLAGS | DO_REVS) != 0 {
                show_file(&mut out, &repo, &o, arg, false)?;
            }
            dashdash = true;
            continue;
        }

        // ```c
        // if (!strcmp(arg, "--end-of-options")) {
        //         seen_end_of_options = 1;
        //         if (filter & (DO_FLAGS | DO_REVS))
        //                 show_file(arg, 0);
        //         continue;
        // }
        // ```
        //
        // (`builtin/rev-parse.c:1147-1152`) — echoed under the same rule as `--`,
        // so it appears in the plain listing and is swallowed by `--verify`.
        // Unlike `--` it ends only the *options*: what follows is still read as
        // revisions and paths.
        if !as_is && !seen_end_of_options && arg == "--end-of-options" {
            if o.filter & (DO_FLAGS | DO_REVS) != 0 {
                show_file(&mut out, &repo, &o, arg, false)?;
            }
            seen_end_of_options = true;
            continue;
        }

        // The options that print at their position and need more than the option
        // table: the two pre-setup ones (reached here when they were not part of the
        // leading run), the two that consume `argv[++i]`, and the ones that read the
        // repository or the clock.
        if !as_is && !seen_end_of_options && arg.starts_with('-') && arg.len() > 1 {
            match positional_option(&mut out, &repo, &mut paths, &mut o, arg, args.get(i))? {
                Positional::NotMine => {}
                Positional::Consumed => continue,
                Positional::ConsumedValue => {
                    i += 1;
                    continue;
                }
                Positional::Fatal => {
                    out.flush()?;
                    return Ok(ExitCode::from(128));
                }
            }
        }

        if !as_is && !seen_end_of_options && arg.len() > 1 && arg.starts_with('-') {
            match option(&mut o, arg)? {
                Opt::Consumed => {}
                Opt::Query(q) => {
                    if let Some(code) = query(&mut out, &repo, &paths, &o, q)? {
                        out.flush()?;
                        return Ok(code);
                    }
                }
                Opt::Exclude(pattern) => ref_excludes.push(pattern),
                Opt::ExcludeHidden(section) => {
                    match exclude_hidden_refs(&mut out, &repo, &section, hidden_refs.is_some())? {
                        Ok(patterns) => hidden_refs = Some(patterns),
                        Err(code) => return Ok(code),
                    }
                }
                Opt::Refs(kind, pattern) => {
                    // ```c
                    // if (ref_excludes.hidden_refs_configured)
                    //         return error(_("options '%s' and '%s' cannot be used together"),
                    //                      "--exclude-hidden", "--branches");
                    // ```
                    // (`builtin/rev-parse.c:958-979`), likewise for `--tags` and
                    // `--remotes`: a `return error()` out of `cmd_rev_parse()`,
                    // which `git` turns into exit 255.
                    use crate::porcelain::log::RefSelector;
                    let option = match kind {
                        RefSelector::Branches => Some("--branches"),
                        RefSelector::Tags => Some("--tags"),
                        RefSelector::Remotes => Some("--remotes"),
                        RefSelector::All | RefSelector::Glob => None,
                    };
                    if let (Some(option), Some(_)) = (option, &hidden_refs) {
                        out.flush()?;
                        eprintln!("error: options '--exclude-hidden' and '{option}' cannot be used together");
                        return Ok(ExitCode::from(255));
                    }
                    let hidden = hidden_refs.take();
                    // `handle_ref_opt()` ends in `clear_ref_exclusions()`, and so
                    // does the `--all` branch: the exclusion list lives only until
                    // the next ref walk. `git rev-parse --exclude=side --branches
                    // --branches` therefore prints `main main side`.
                    let selection = crate::porcelain::log::RefSelection::new(
                        0,
                        kind,
                        pattern.as_deref(),
                        std::mem::take(&mut ref_excludes),
                        false,
                    );
                    // `show_reference()` is `show_rev(NORMAL, oid, refname)` and
                    // nothing else (`builtin/rev-parse.c:198-204`), where `refname`
                    // is the name the walk *trimmed*: `for_each_ref_in(prefix, …)`
                    // passes `trim = strlen(prefix)`, so `--branches` hands
                    // `show_rev()` `main`, not `refs/heads/main`. That matters under
                    // `--symbolic-full-name`/`--abbrev-ref`, which then re-resolve
                    // the short name through `dwim_ref()` — and a short name that
                    // more than one `ref_rev_parse_rules` spelling matches is
                    // `error("refname '%s' is ambiguous")` with nothing on stdout.
                    // Handing the full name straight through would have skipped that
                    // resolution and printed a ref stock git refuses to name.
                    for (echo, _full, id) in collect_refs(&repo, &selection)? {
                        // `ref_excluded()`'s second half (`revision.c:1551-1565`),
                        // on the name the walk handed `show_reference()`.
                        if ref_hidden(hidden.as_deref(), echo.to_str().unwrap_or_default()) {
                            continue;
                        }
                        show_rev(&mut out, &repo, &o, &id, Some(echo.as_bstr()), None, false)?;
                    }
                }
                Opt::Bisect => {
                    if let Some(code) = show_bisect_refs(&mut out, &repo, &paths, &o, &ref_excludes, hidden_refs.as_deref())? {
                        out.flush()?;
                        return Ok(code);
                    }
                }
                Opt::Unknown => {
                    if o.shows_flag(arg) {
                        show(&mut out, &o, arg.as_bytes())?;
                    }
                }
                Opt::Fatal => {
                    out.flush()?;
                    return Ok(ExitCode::from(128));
                }
            }
            continue;
        }

        // `if (show_file(arg, output_prefix) && as_is < 2)
        //         verify_filename(prefix, arg, 0);` (`builtin/rev-parse.c:751-753`):
        // a path that is not printed is not checked either.
        if as_is {
            if !show_file(&mut out, &repo, &o, arg, o.output_prefix)? {
                continue;
            }
            // `verify_filename(prefix, arg, 0)` opens with
            // `if (*arg == '-') die(_("option '%s' must come before non-option arguments"), arg);`
            // (setup.c:287-288): past the first path an option spelling is
            // refused as misplaced, never looked up as a file.
            if let Some(code) = die_on_option_in_path_position(&mut out, arg)? {
                return Ok(code);
            }
            if !crate::setup::looks_like_pathspec(arg) && !is_worktree_path(&repo, arg) {
                out.flush()?;
                eprintln!(
                    "fatal: {arg}: no such path in the working tree.\n\
                     Use 'git <command> -- <path>...' to specify paths that do not exist locally."
                );
                return Ok(ExitCode::from(128));
            }
            continue;
        }

        // ```c
        // /* Not a flag argument */
        // if (try_difference(arg))
        //         continue;
        // if (try_parent_shorthands(arg))
        //         continue;
        // ```
        //
        // (`builtin/rev-parse.c:1158-1162`.) The parent shorthands are decided
        // *before* the operand is resolved as a single name, so a name they claim
        // never reaches `repo_get_oid_with_flags()` at all.
        let table = operands.get_or_insert_with(|| super::revarg::Operands::new(&repo));
        match try_parent_shorthands(&mut out, &repo, &o, table, arg)? {
            Ok(true) => continue,
            Ok(false) => {}
            Err(died) => {
                out.flush()?;
                return Ok(died.exit());
            }
        }
        // `try_difference()` gave the operand up after it had printed both ends.
        let mut declined = false;
        // An object that had to be read to resolve the operand could not be.
        let mut unreadable = false;

        // An empty argument is never a revision and never a path, even though
        // joining it onto the worktree root would name the root itself.
        let resolved = if arg.is_empty() {
            None
        } else {
            // `try_difference()` runs ahead of the plain resolution and resolves
            // each endpoint with `repo_get_oid_committish()`, joined by `&&` — so
            // a range warns once per endpoint, and not at all for the second one
            // when the first failed to resolve.
            let ranged = crate::objname::split_range(arg).is_some();
            match crate::objname::split_range(arg) {
                Some(range) => {
                    warn_ambiguous_refname(&repo, range.a, o.quiet);
                    if let ControlFlow::Break(code) =
                        warn_reflog_reach(&mut out, &repo, range.a, o.quiet)?
                    {
                        return Ok(code);
                    }
                    // `repo_get_oid_committish()` passes no `GET_OID_QUIETLY`, so its
                    // `get_short_oid()` reports whatever `--quiet` said
                    // (builtin/rev-parse.c:302).
                    eprint!("{}", crate::objname::short_oid_report(&repo, range.a, Some("committish"), false));
                    // `peel_onion()`'s `error()` and its fallback, from the same
                    // `repo_get_oid_committish()` call and without
                    // `GET_OID_QUIETLY` for the same reason.
                    if let ControlFlow::Break(code) = warn_peel_type(&mut out, &repo, range.a, false)? {
                        return Ok(code);
                    }
                    // The endpoint has already been warned about on the line
                    // above; this is the same resolution, not a second operand.
                    let a = match table.get_oid(range.a, Some("committish")) {
                        Ok(a) => a,
                        Err(died) => {
                            out.flush()?;
                            return Ok(died.exit());
                        }
                    };
                    let a_resolved = a.is_some() || crate::objname::resolves_committish_quietly(&repo, range.a);
                    if a_resolved {
                        warn_ambiguous_refname(&repo, range.b, o.quiet);
                        if let ControlFlow::Break(code) =
                            warn_reflog_reach(&mut out, &repo, range.b, o.quiet)?
                        {
                            return Ok(code);
                        }
                        eprint!("{}", crate::objname::short_oid_report(&repo, range.b, Some("committish"), false));
                        if let ControlFlow::Break(code) = warn_peel_type(&mut out, &repo, range.b, false)? {
                            return Ok(code);
                        }
                    }
                    if let Some(a) = a.filter(|_| arg != "..") {
                        match try_difference(&mut out, &repo, &o, table, a, &range)? {
                            Ok(Difference::Claimed) => continue,
                            Ok(Difference::Declined) => declined = true,
                            Ok(Difference::Unresolved) => {}
                            Err(code) => {
                                out.flush()?;
                                return Ok(code);
                            }
                        }
                    }
                }
                None => {
                    // `cmd_rev_parse()` advances past the exclusion mark before
                    // it resolves (`builtin/rev-parse.c:1165-1169`):
                    //
                    // ```c
                    // name = arg;
                    // type = NORMAL;
                    // if (*arg == '^') { name++; type = REVERSED; }
                    // if (!repo_get_oid_with_flags(the_repository, name, &oid, flags)) {
                    // ```
                    //
                    // so `get_oid_basic()` measures the name without the caret
                    // and both of its warnings are due for `^<40-hex-ref>` and
                    // `^<ref>@{<date>}`. The range endpoints above keep theirs:
                    // `try_difference()` cuts at the `..` and hands
                    // `repo_get_oid_committish()` the endpoint as written.
                    let name = crate::objname::uninteresting_mark(arg).0;
                    // `interpret_branch_mark()`'s `die()` happens inside
                    // `get_oid()`, before rev-parse has a failed operand to
                    // report, so it replaces the "ambiguous argument" block rather
                    // than preceding it (`refs.c`, via `substitute_branch_name()`).
                    // `--quiet` is `flags |= GET_OID_QUIETLY`
                    // (builtin/rev-parse.c:866-870), which reaches
                    // `interpret_branch_mark()` as
                    // `nonfatal_dangling_mark = !fatal`
                    // (`fatal = !(flags & GET_OID_QUIETLY)`, object-name.c:686,
                    // passed on at :744-748). With it set the mark is not a
                    // `die()` at all — it returns -1 (object-name.c:1456-1462),
                    // the operand merely fails to resolve, and rev-parse ends on
                    // `die_no_single_rev(quiet)`'s silent exit 1 or, without
                    // `--verify`, on the ordinary `ambiguous argument` block.
                    // Except behind a prefix rewrite: `reinterpret()` hands the
                    // spliced name back to `repo_interpret_branch_name()` with
                    // options holding `.allowed` alone (object-name.c:1376-1400),
                    // so `nonfatal_dangling_mark` is gone and `@{-1}@{u}` or
                    // `@@{u}` still dies under `--quiet`.
                    let reinterpreted = crate::objname::prefix_rewrite(
                        &repo,
                        crate::objname::ambiguity_base_of(name),
                    )
                    .is_some();
                    if !o.quiet || reinterpreted {
                        if let Some(message) = crate::objname::upstream_mark_fatal(&repo, name) {
                            out.flush()?;
                            eprintln!("fatal: {message}");
                            return Ok(ExitCode::from(128));
                        }
                    }
                    warn_ambiguous_refname(&repo, name, o.quiet);
                    if let ControlFlow::Break(code) =
                        warn_reflog_reach(&mut out, &repo, name, o.quiet)?
                    {
                        return Ok(code);
                    }
                    if let ControlFlow::Break(code) =
                        warn_peel_type(&mut out, &repo, name, o.quiet)?
                    {
                        return Ok(code);
                    }
                }
            }
            // `name`, not `arg`. `cmd_rev_parse()` advances past the exclusion
            // mark and hands `repo_get_oid_with_flags()` what is left
            // (`builtin/rev-parse.c:1163-1169`), so every rule below this point —
            // the full-hex short circuit, `repo_dwim_log()`'s reflog branch and
            // the revspec grammar alike — is applied to the caret-stripped name.
            // Resolving `arg` instead left `git rev-parse '^HEAD@{1}'` to
            // `repo_dwim_log("^HEAD")`, which cannot match because
            // `check_refname_format()` bans `^`, so stock's `^<oid>` came back as
            // `fatal: ambiguous argument`. A range keeps its caret: it was
            // claimed by `try_difference()` two lines above the strip.
            let name = match ranged {
                true => arg.as_str(),
                false => crate::objname::uninteresting_mark(arg).0,
            };
            // The `~<n>`, `^<n>` and `^{<type>}` steps read objects, and the commit
            // a `~<n>` or `^<n>` lands on is not one of them.
            let mut navigated = None;
            if !ranged && name.contains(['~', '^']) {
                match table.get_oid_checked(name, crate::objname::disambiguate_filter(&repo)) {
                    Ok((id, failed)) => {
                        navigated = id;
                        unreadable = id.is_none() && failed;
                    }
                    Err(died) => {
                        out.flush()?;
                        return Ok(died.exit());
                    }
                }
            }
            // A full-length hex name *is* the object id and short-circuits ahead
            // of every database lookup, so it answers even for an object that is
            // not present — see [`crate::objname::full_hex`].
            navigated.or_else(|| crate::objname::full_hex(&repo, name)).or_else(|| {
                if unreadable {
                    return None;
                }
                // `get_oid_basic()` resolves `<ref>@{<n>}` itself, through
                // `repo_dwim_log()` rather than gitoxide's ref lookup — which
                // answers for names git rejects and rejects names git answers.
                // The test is on the *reduced* name, not on the operand: a
                // `^{…}`, `~<n>` or `:<path>` suffix is applied to whatever the
                // reader answered, never folded into the selector.
                if crate::objname::resolves_through_reflog(name) {
                    crate::objname::reflog_spec_oid(&repo, name)
                } else if carries_walk_mark(name) {
                    None
                } else {
                    // `repo_get_oid()`'s own tail, not a second spelling of it:
                    // a bare `rev_parse_single()` here missed
                    // `get_oid_with_context_1()`'s `:/<text>` arm, so
                    // `git rev-parse :/<pattern>` answered with gitoxide's pick
                    // instead of the most recent commit by date.
                    crate::objname::resolve_quiet(&repo, name)
                }
            })
            // `show_rev(type, &oid, name)` (`builtin/rev-parse.c:1177`): the mark
            // decides the `^` prefix and the echoed name is the stripped one.
            .map(|id| (id, name, !ranged && name.len() < arg.len()))
        };

        // A reflog ordinal past the end of an existing ref's log is its own
        // `die()` inside `get_oid()`, ahead of any path interpretation — nothing
        // has been echoed yet at this point, which is what keeps stdout empty.
        if resolved.is_none() {
            // `get_short_oid()`'s ambiguity report, which `get_oid_1()` reaches
            // last (`object-name.c:1134`) and so speaks only for a name nothing
            // else resolved — before rev-parse's own "ambiguous argument"/"Needed
            // a single revision". `--quiet` is git's `GET_OID_QUIETLY`, which
            // silences it (`builtin/rev-parse.c:1010`).
            // A range's name is the whole token, which no frame reads as hex.
            crate::objname::report_short_oid(
                &repo,
                crate::objname::uninteresting_mark(arg).0,
                crate::objname::disambiguate_filter(&repo),
                o.quiet,
            );
            // `peel_onion()`'s `error()` is *not* raised here. It comes out of the
            // resolution itself — [`warn_peel_type`] above — because `get_oid_1()`
            // carries on after it and the operand may still answer, which is how
            // stock prints the line and then exits 0 for
            // `HEAD@{<old date>}^{blob}`. `die_verify_filename()`'s second
            // resolution repeats it further down.
            //
            // `prefix_path()` dies while `get_oid_with_context_1()` is
            // still rewriting the path arm, so nothing has been echoed yet.
            if let Some(message) = crate::objpath::relative_path_fatal(&repo, arg) {
                out.flush()?;
                eprintln!("fatal: {message}");
                return Ok(ExitCode::from(128));
            }
            // `read_ref_at()`'s two `die()`s — the ordinal past the end of the log
            // and `!cb.reccnt`, a log file that exists but holds no entries — are
            // *not* raised here. They fire inside `get_oid_basic()`, i.e. during
            // the resolution, which is `warn_reflog_reach()` above: raising them
            // from this block instead let `HEAD@{99}^{commit}` resolve through
            // `get_oid_1()`'s fallback first and answer where stock dies, and put
            // the operand on stdout via `show_file()` before the message.
        }

        match resolved {
            // `show_rev(type, &oid, name)` (`builtin/rev-parse.c:1177`): `type` is
            // `REVERSED` when the operand opened with `^`, and the name echoed by
            // `--symbolic`/`--abbrev-ref` is the one the caret was taken off.
            Some((id, name, reversed)) => {
                if o.verify {
                    revs += 1;
                    held = Some((id, BString::from(name.as_bytes()), reversed));
                } else {
                    show_rev(
                        &mut out,
                        &repo,
                        &o,
                        &id,
                        Some(name.as_bytes().as_bstr()),
                        None,
                        reversed,
                    )?;
                }
            }
            None => {
                // A multi-object revspec that `rev_parse_single` cannot resolve
                // lands here: a range (`a..b`, `a...b`), an exclude (`^rev`), or a
                // single revision that only the full grammar accepts (`Include`).
                // The full parser (`rev_parse`) classifies it; expand at this
                // position before falling through to path handling.
                // A reflog operand has already had git's own answer — and its
                // own refusal — from `get_oid_basic()`'s `repo_dwim_log()` branch
                // above. Re-asking gitoxide's full grammar would resolve names git
                // rejects (`HEAD@{0}` off a stale log under an unborn HEAD).
                //
                // A range endpoint is resolved the same way and so is subject to
                // the same rule: `try_difference()` calls
                // `repo_get_oid_committish()` on each side, never the range
                // grammar, so `HEAD@{1}..HEAD` is two ordinary resolutions and
                // gitoxide must not be asked about either of them.
                // `try_difference()` has a guard of its own for the one token
                // that holds a `..` and is still not a range:
                //
                // ```c
                // if (start == head_by_default && end == head_by_default &&
                //     !symmetric) {
                //         /*
                //          * Just ".."?  That is not a range but the
                //          * pathspec for the parent directory.
                //          */
                //         free(to_free);
                //         return 0;
                // }
                // ```
                //
                // (builtin/rev-parse.c:292-300.) Both endpoints defaulting means
                // both were empty, so the token is exactly `..`; `...` is
                // symmetric and stays `HEAD...HEAD`, and `HEAD..HEAD` names its
                // endpoints rather than defaulting to them. Unlike
                // `revision.c`'s version of the guard this one does not care
                // whether a `--` was seen.
                // A hex prefix `get_short_oid()` found ambiguous is not gitoxide's to
                // pick from (see [`crate::objname::hinted_spec`]).
                // `try_difference()` resolves each endpoint and the single
                // operand goes to `get_oid_with_context()`, both through
                // `get_oid_basic()`, whose `@{-…}` gates gitoxide's grammar
                // does not share (see [`crate::objname::nth_prior_refused`]).
                let parsed = if arg.is_empty()
                    || crate::objname::nth_prior_refused_operand(&repo, arg)
                    || reflog_operand_anywhere(arg)
                    || carries_walk_mark(arg)
                    || crate::objname::hinted_spec(&repo, arg, crate::objname::disambiguate_filter(&repo)).is_none()
                {
                    None
                } else {
                    let full = crate::objname::canonical_spec(&repo, arg);
                    repo.rev_parse(full.as_ref()).ok().and_then(|s| match s.detach() {
                        gix::revision::plumbing::Spec::Range { from, to } => {
                            Some(Parsed::Range(RangeSpec::Range { from, to }))
                        }
                        gix::revision::plumbing::Spec::Merge { theirs, ours } => {
                            Some(Parsed::Range(RangeSpec::Merge { theirs, ours }))
                        }
                        // `^rev`: git's "reversed" single revision, prints `^<id>`.
                        gix::revision::plumbing::Spec::Exclude(id) => {
                            Some(Parsed::Single { id, reversed: true })
                        }
                        // A single revision the single-object parser missed.
                        gix::revision::plumbing::Spec::Include(id) => {
                            Some(Parsed::Single { id, reversed: false })
                        }
                        // `a^@`/`a^!` expand to a variable number of parents; not
                        // implemented, so fall through to path handling as before.
                        _ => None,
                    })
                };
                // gitoxide resolves every endpoint through the object database, so
                // a revspec built out of a full-length hex naming an object that is
                // not present fails to parse at all. git reaches the same specs
                // through `get_oid()`, which takes full hex at face value.
                let parsed = if arg == ".." || declined || unreadable {
                    // The guard quoted above: a bare `..` is the parent
                    // directory's pathspec, not `HEAD..HEAD`, so neither
                    // gitoxide's grammar nor either fallback may make a range of
                    // it.
                    None
                } else {
                    parsed
                        .or_else(|| reflog_range(&repo, arg))
                        .or_else(|| full_hex_spec(&repo, arg))
                };
                match parsed {
                    Some(Parsed::Range(range)) => {
                        emit_range(&mut out, &repo, &o, range, arg)?;
                        // `try_difference()` runs before `revs_count++` is reachable
                        // (`builtin/rev-parse.c`), so a range prints its endpoints
                        // and is not counted: `--verify a..b HEAD` still has one
                        // revision.
                        continue;
                    }
                    Some(Parsed::Single { id, reversed }) => {
                        // The name for `--symbolic` echo is the text after any `^`.
                        let name = if reversed {
                            arg.strip_prefix('^').unwrap_or(arg.as_str())
                        } else {
                            arg.as_str()
                        };
                        if o.verify {
                            revs += 1;
                            held = Some((id, BString::from(name.as_bytes()), reversed));
                        } else {
                            show_rev(
                                &mut out,
                                &repo,
                                &o,
                                &id,
                                Some(name.as_bytes().as_bstr()),
                                None,
                                reversed,
                            )?;
                        }
                        continue;
                    }
                    None => {}
                }

                if o.verify {
                    out.flush()?;
                    return Ok(die_single(o.quiet));
                }
                // `if (has_dashdash) die(_("bad revision '%s'"), arg);` — ahead of
                // `show_file()`, so the operand is never echoed.
                if has_dashdash {
                    out.flush()?;
                    eprintln!("fatal: bad revision '{arg}'");
                    return Ok(ExitCode::from(128));
                }
                as_is = true;
                // `if (!show_file(arg, output_prefix)) continue;`
                // (`builtin/rev-parse.c:1185-1187`): under `--revs-only` or
                // `--no-flags`' sibling filters the operand is neither echoed nor
                // required to exist.
                if !show_file(&mut out, &repo, &o, arg, o.output_prefix)? {
                    continue;
                }
                // `verify_filename(prefix, arg, 1)` refuses a leading `-` before
                // anything else (setup.c:287-288). An operand only reaches here
                // with one when `--end-of-options` stopped it being read as an
                // option, so `git rev-parse --end-of-options --verify HEAD` echoes
                // both tokens and then dies naming `--verify`.
                if let Some(code) = die_on_option_in_path_position(&mut out, arg)? {
                    return Ok(code);
                }
                // `verify_filename()` is
                // `if (looks_like_pathspec(arg) || check_filename(prefix, arg)) return;`
                // (setup.c:289-290): a wildcard, or long-form `:(…)` magic, says
                // the user is naming pathspecs that need not be in the file
                // system, so the operand passes without a stat. Only
                // `check_filename()` was ported here, which made
                // `git rev-parse '*.c'` echo the pathspec and then die about it.
                if !crate::setup::looks_like_pathspec(arg) && !is_worktree_path(&repo, arg) {
                    out.flush()?;
                    // `verify_filename(prefix, arg, 1)` → `die_verify_filename()`:
                    // the operand gets one more resolution, with
                    // `GET_OID_ONLY_TO_DIE`, and a `<rev>:<path>` / `:<n>:<path>`
                    // failure has a message of its own there.
                    warn_reflog_reach_again(&repo, arg);
                    if unreadable && !arg.starts_with('^') {
                        if let Err(died) = table.read_again(arg) {
                            return Ok(died.exit());
                        }
                    }
                    // The pass's `get_short_oid()` reports, below a `~<n>`/`^<n>` that
                    // dropped its `GET_OID_QUIETLY` (object-name.c:1880-1889).
                    eprint!("{}", crate::objname::misspelt_short_oid_report(&repo, arg));
                    // `peel_onion()`'s `error()` for each frame that fails,
                    // and the warning of a fallback below a `~<n>`/`^<n>`.
                    eprint!("{}", crate::objname::peel_fallback_text(&repo, arg, true));
                    match crate::objpath::verify_filename_message(&repo, arg) {
                        Some(diagnosis) => eprintln!("fatal: {diagnosis}"),
                        None => eprintln!(
                            "fatal: ambiguous argument '{arg}': unknown revision or path not in the working tree.\n\
                             Use '--' to separate paths from revisions, like this:\n\
                             'git <command> [<revision>...] -- [<file>...]'"
                        ),
                    }
                    return Ok(ExitCode::from(128));
                }
            }
        }
    }

    if o.verify {
        match held {
            Some((id, name, reversed)) if revs == 1 => {
                show_rev(&mut out, &repo, &o, &id, Some(name.as_bstr()), None, reversed)?;
            }
            // `else if (revs_count == 0 && show_default()) return 0;`
            // (`builtin/rev-parse.c:1192-1195`).
            _ if revs == 0 && show_default(&mut out, &repo, &o)? => {}
            _ => {
                out.flush()?;
                return Ok(die_single(o.quiet));
            }
        }
    } else {
        // `show_default();` (`builtin/rev-parse.c:1197-1198`).
        show_default(&mut out, &repo, &o)?;
    }

    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// Port of `ref_rev_parse_rules` + `repo_dwim_ref()`: every full ref name `name`
/// resolves to, in git's rule order, with symbolic refs already followed (which
/// is what `refs_resolve_ref_unsafe()` returns). The first element is the ref git
/// treats as *the* match; the length is git's `refs_found`.
pub(crate) fn dwim_ref_matches(repo: &gix::Repository, name: &str) -> Vec<String> {
    // `expand_ref()` stops at the first match when `core.warnAmbiguousRefs` is
    // off, so `refs_found` never exceeds 1 there and nothing downstream can call
    // the name ambiguous:
    //
    // ```c
    // if (r) {
    //         if (!refs_found++)
    //                 *ref = xstrdup(r);
    //         if (!repo_settings_get_warn_ambiguous_refs(repo))
    //                 break;
    // }
    // ```
    //
    // Observable through the callers that turn the count into a `die()` rather
    // than a warning: stock `git -c core.warnAmbiguousRefs=false branch nb dup`
    // creates the branch, and `merge-base --fork-point dup main` answers instead
    // of reporting `Ambiguous refname`.
    // ```c
    // int repo_dwim_ref(struct repository *r, const char *str, int len, …)
    // {
    //         char *last_branch = substitute_branch_name(r, &str, &len, 0);
    //         int   refs_found  = expand_ref(r, str, len, oid, ref, …);
    // ```
    //
    // `substitute_branch_name()` is `repo_interpret_branch_name()`, so the rules
    // below are applied to the *rewritten* name: `git rev-parse --abbrev-ref
    // main@{u}` shortens the upstream ref, not the operand. Without it the scan
    // finds nothing and `show_rev()`'s `case 0` prints nothing at all.
    let rewritten = match crate::objname::interpret_branch_name(repo, name) {
        Some(Ok(full)) => std::borrow::Cow::Owned(full),
        _ => std::borrow::Cow::Borrowed(name),
    };
    let name: &str = rewritten.as_ref();
    let mut found = Vec::new();
    for rule in [
        name.to_owned(),
        format!("refs/{name}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
        format!("refs/remotes/{name}"),
        format!("refs/remotes/{name}/HEAD"),
    ] {
        // git resolves each rule with `refs_resolve_ref_unsafe()`: a name that
        // `check_refname_format(..., REFNAME_ALLOW_ONELEVEL)` refuses is a bare NULL
        // (refs.c:2131-2134), and any other is read by its exact name
        // (refs.c:2151-2152), so `x` is `$GIT_DIR/x` and `refs_found` counts
        // distinct existing refnames. gitoxide's `try_find` applies a DWIM of its
        // own over `refs/`, `refs/tags/`, `refs/heads/` and `refs/remotes/`, which
        // never reads a lower-case one-level name and would let several rules
        // report the same underlying ref.
        let Ok(full) = gix::refs::FullName::try_from_onelevel(rule.as_str()) else {
            continue;
        };
        let r = match repo.refs.try_find_exact(full.as_ref()) {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            // ```c
            // } else if ((flag & REF_ISBROKEN) && strchr(fullref.buf, '/')) {
            //         warning(_("ignoring broken ref %s"), fullref.buf);
            // }
            // ```
            //
            // (`refs.c:831-833`.) A loose file that `parse_loose_ref_contents()`
            // cannot read is `REF_ISBROKEN` (`refs/files-backend.c:686-689`), and
            // `refs_resolve_ref_unsafe()` hands the flag back with its NULL under
            // `RESOLVE_REF_READING`. Like the dangling-symref arm it is asked of the
            // expansion only, and nothing in `get_oid_basic()`'s flags gates it, so
            // stock `rev-parse --verify -q <broken>` prints it once.
            //
            // A file that *is* symbolic but names something
            // `check_refname_format(..., REFNAME_ALLOW_ONELEVEL)` refuses — `ref:` with
            // nothing after it — is not broken: `parse_loose_ref_contents()` set
            // `REF_ISSYMREF` (refs/files-backend.c:674-683), `refs_resolve_ref_unsafe()`
            // ORs it into the flags and only then refuses the target with a bare NULL
            // (refs.c:2175, :2190-2195), so `expand_ref()`'s first arm calls it a
            // dangling symref (refs.c:829-830), and says nothing at all for `HEAD`.
            Err(gix::refs::file::find::Error::ReferenceCreation { relative_path, source }) => {
                if gix::path::to_unix_separators_on_windows(gix::path::into_bstr(relative_path))
                    .as_ref()
                    == rule.as_bytes()
                {
                    let symbolic = matches!(
                        source,
                        gix::refs::file::loose::reference::decode::Error::RefnameValidation { .. }
                    );
                    if symbolic {
                        if rule != "HEAD" {
                            eprintln!("warning: ignoring dangling symref {rule}");
                        }
                    } else if rule.contains('/') {
                        eprintln!("warning: ignoring broken ref {rule}");
                    }
                }
                continue;
            }
            Err(_) => continue,
        };
        // `repo_dwim_ref` records what `resolve_ref_unsafe` resolved *to*, so a
        // symbolic `HEAD` contributes the branch it points at.
        //
        // ```c
        // r = refs_resolve_ref_unsafe(refs, fullref.buf, RESOLVE_REF_READING, this_result, &flag);
        // if (r) {
        //         if (!refs_found++) *ref = xstrdup(r);
        //         if (!warn_ambiguous_refs) break;
        // } else if ((flag & REF_ISSYMREF) && strcmp(fullref.buf, "HEAD")) {
        //         warning(_("ignoring dangling symref %s"), fullref.buf);
        // }
        // ```
        //
        // (`expand_ref()`, `refs.c:733-765`.) `RESOLVE_REF_READING` means the chain
        // has to *end somewhere real*: a symref whose target does not exist resolves
        // to NULL, so it is not counted — and the else-arm says so on stderr, once
        // per `expand_ref()` call, naming the expansion rather than the operand.
        // `HEAD` is exempt because an unborn branch is the ordinary state of a fresh
        // repository. Recording the symref's target name without following it
        // counted a dangling symref as a found ref and printed nothing.
        found.push(match r.target.to_ref() {
            TargetRef::Symbolic(full) => match resolve_symref_chain(repo, full.as_bstr()) {
                Some(resolved) => resolved,
                None => {
                    if rule != "HEAD" {
                        eprintln!("warning: ignoring dangling symref {rule}");
                    }
                    continue;
                }
            },
            TargetRef::Object(_) => r.name.as_bstr().to_string(),
        });
        // refs.c:828 — asked inside the `if (r)` arm, so only a rule that
        // matched reads the setting, and an unreadable value dies right here.
        if !crate::refname::warn_ambiguous_refs(repo) {
            break;
        }
    }
    found
}

/// `refs_resolve_ref_unsafe(..., RESOLVE_REF_READING, ...)` for a symbolic target:
/// the name of the last ref in the chain, or `None` when the chain runs out before
/// it reaches one that holds an object id.
///
/// The depth limit is git's `SYMREF_MAXDEPTH` (5, `refs/files-backend.c`); a longer
/// chain is `ELOOP` and also resolves to nothing.
fn resolve_symref_chain(repo: &gix::Repository, target: &BStr) -> Option<String> {
    let mut current = target.to_owned();
    for _ in 0..5 {
        // Each link must pass `check_refname_format(..., REFNAME_ALLOW_ONELEVEL)`
        // (refs.c:2190-2195) and is read by its exact name (refs.c:2151-2152), so a
        // one-level target such as `x` is `$GIT_DIR/x`, which `ref_rev_parse_rules`
        // never names.
        let name = gix::refs::FullName::try_from_onelevel(current.clone()).ok()?;
        let r = repo.refs.try_find_exact(name.as_ref()).ok()??;
        match r.target.to_ref() {
            TargetRef::Object(_) => return Some(current.to_string()),
            TargetRef::Symbolic(next) => current = next.as_bstr().to_owned(),
        }
    }
    None
}

/// Everything `get_oid_basic()`'s reflog branch has to say about one operand
/// (`object-name.c:787-820`), for the one command that holds its `flags`.
///
/// `builtin/rev-parse.c:862-863` is the only place that sets `GET_OID_QUIETLY`
/// from the command line:
///
/// ```c
/// quiet = 1;
/// flags |= GET_OID_QUIETLY;
/// ```
///
/// so this is the only caller that cannot go through
/// [`crate::objname::resolve`], which is `repo_get_oid()` with git's defaults.
///
/// Three diagnostics, three different gates:
///
/// * `read_ref_at()`'s own `warning()` has **no** gate — `refs.c:1135` and
///   `refs.c:1141` call `warning()` outright — so `--quiet` does not silence it;
/// * `warning: log for '<ref>' only goes back to …` is gated by
///   `GET_OID_QUIETLY`;
/// * the `die()` is gated by it too, but only for the *message*:
///   `if (flags & GET_OID_QUIETLY) exit(128); else die(…)` — stock
///   `git rev-parse --quiet 'HEAD@{99}'` still exits 128, in silence.
///
/// And the gate is not simply `--quiet`, because `get_parent()` and
/// `get_nth_ancestor()` hand the recursion a literal `GET_OID_COMMITTISH` and so
/// drop the flag before `get_oid_basic()` is reached — see
/// [`crate::objname::quiet_lost_in_navigation`]. Stock
/// `git rev-parse --quiet --verify 'HEAD@{99}^'` therefore dies with the message
/// and exit 128 where `… --quiet --verify 'HEAD@{99}'` exits 128 saying nothing.
///
/// The `die()` fires *inside* the resolution, so it is raised here rather than
/// from the failed-operand block below: stdout is still empty at this point,
/// which is what keeps `show_file()` from echoing the operand first.
fn warn_reflog_reach(
    out: &mut impl Write,
    repo: &gix::Repository,
    arg: &str,
    quiet: bool,
) -> std::io::Result<ControlFlow<ExitCode>> {
    // `read_ref_at()`'s own warning comes first, because it is raised from inside
    // the call (`refs.c:1135` and `refs.c:1141`) that `object-name.c:787` makes.
    if let Some(message) = crate::objname::read_ref_at_warning(repo, arg) {
        out.flush()?;
        eprintln!("warning: {message}");
    }
    let quiet = quiet && !crate::objname::quiet_lost_in_navigation(arg);
    match crate::objname::reflog_reach(repo, arg) {
        Some(crate::objname::ReflogReach::Warning(message)) if !quiet => {
            out.flush()?;
            eprintln!("warning: {message}");
        }
        Some(crate::objname::ReflogReach::Fatal(message)) => {
            out.flush()?;
            if !quiet {
                eprintln!("fatal: {message}");
            }
            return Ok(ControlFlow::Break(ExitCode::from(128)));
        }
        _ => {}
    }
    Ok(ControlFlow::Continue(()))
}

/// `peel_onion()`'s `error()` (`object-name.c:897-903`) and the second
/// `get_oid_basic()` call that follows it, for the one command that holds git's
/// `flags`.
///
/// ```c
/// ret = peel_onion(r, name, len, oid, lookup_flags);
/// if (!ret)
///         return FOUND;
///
/// ret = get_oid_basic(r, name, len, oid, lookup_flags);
/// ```
///
/// (`object-name.c:1128-1132`.) The `error()` is raised while `get_oid_1()` is
/// still running, so it comes out whether or not the operand goes on to resolve:
/// stock `git rev-parse 'HEAD@{<old date>}^{blob}'` prints it and *then* exits 0
/// with an id on stdout, because the fallback below it read the reflog again —
/// this time with the whole operand as the name, so the selector is
/// `<old date>}^{blob`, which `approxidate_careful()` accepts (`date.c:1409-1410`
/// sets `*error_ret` only when nothing in the string was `isdigit()` or
/// `isalpha()`). That is why the reach warning comes out **twice** there and once
/// for every `^{…}` spelling that peels.
///
/// `error()` itself has no `flags` gate; the second reflog diagnosis carries the
/// same gates as the first, and `peel_onion()` passes `lookup_flags` down
/// untouched apart from `GET_OID_DISAMBIGUATORS`, so `--quiet` still reaches it.
///
/// The fallback is per frame, so a reflog operand can report more than once:
/// `HEAD@{1}^{blob}^{blob}` prints the inner frame's `error()`, whose fallback
/// answers with a commit, and then the outer frame's (see
/// [`crate::objname::peel_fallback_events`]).
fn warn_peel_type(
    out: &mut impl Write,
    repo: &gix::Repository,
    name: &str,
    quiet: bool,
) -> std::io::Result<ControlFlow<ExitCode>> {
    let events = crate::objname::peel_fallback_events(repo, name, quiet);
    if events.is_empty() {
        return Ok(ControlFlow::Continue(()));
    }
    out.flush()?;
    for event in events {
        let (name, quiet) = match event {
            crate::objname::PeelEvent::Error(message) => {
                eprintln!("error: {message}");
                continue;
            }
            crate::objname::PeelEvent::Basic(name, quiet) => (name, quiet),
        };
        // `get_oid_basic()` a second time, on the frame's **whole** name — so
        // the reduction that produced the reflog diagnosis above does not apply
        // here.
        if let Some(message) = crate::objname::read_ref_at_warning_of(repo, &name) {
            eprintln!("warning: {message}");
        }
        match crate::objname::reflog_reach_of(repo, &name) {
            Some(crate::objname::ReflogReach::Warning(message)) if !quiet => {
                eprintln!("warning: {message}");
            }
            Some(crate::objname::ReflogReach::Fatal(message)) => {
                if !quiet {
                    eprintln!("fatal: {message}");
                }
                return Ok(ControlFlow::Break(ExitCode::from(128)));
            }
            _ => {}
        }
    }
    Ok(ControlFlow::Continue(()))
}

/// Whether [`crate::objname::resolves_through_reflog`] claims `arg` or, when
/// `arg` is a range, either of its endpoints.
///
/// `try_difference()` (`builtin/rev-parse.c:269-326`) never resolves the range as
/// a unit — it cuts at the `..` and calls `repo_get_oid_committish()` on each
/// side — so an endpoint the reflog reader owns makes the whole spelling
/// gitoxide's parser's business no longer.
fn reflog_operand_anywhere(arg: &str) -> bool {
    match crate::objname::split_range(arg) {
        Some(range) => {
            crate::objname::resolves_through_reflog(range.a)
                || crate::objname::resolves_through_reflog(range.b)
        }
        None => crate::objname::resolves_through_reflog(arg),
    }
}

/// `try_difference()` for a range [`reflog_operand_anywhere`] took away from
/// gitoxide: both endpoints through the shared resolver, joined by `&&`.
///
/// ```c
/// if (!repo_get_oid_committish(the_repository, this, &start_oid) &&
///     !repo_get_oid_committish(the_repository, next, &end_oid)) {
/// ```
///
/// Without this a `git branch -m` round trip made `git rev-parse 'HEAD@{1}..HEAD'`
/// print `^0000000000000000000000000000000000000000` — gitoxide's range grammar
/// resolves `<ref>@{<n>}` with its own reflog reader, which hands back the
/// selected entry's raw new id where `read_ref_at()` answers with the ref's own
/// value.
///
/// The endpoints have already been warned about above, so this is
/// `resolve_quiet`: the same resolution, not a second pair of operands.
fn reflog_range(repo: &gix::Repository, arg: &str) -> Option<Parsed> {
    let range = crate::objname::split_range(arg)?;
    if !crate::objname::resolves_through_reflog(range.a)
        && !crate::objname::resolves_through_reflog(range.b)
    {
        return None;
    }
    let from = crate::objname::resolve_quiet(repo, range.a)?;
    let to = crate::objname::resolve_quiet(repo, range.b)?;
    Some(Parsed::Range(if range.symmetric {
        RangeSpec::Merge { theirs: from, ours: to }
    } else {
        RangeSpec::Range { from, to }
    }))
}

/// [`warn_reflog_reach`] for the *second* resolution — the one
/// `die_verify_filename()` performs before it dies.
///
/// ```c
/// void maybe_die_on_misspelt_object_name(struct repository *r,
///                                        const char *name,
///                                        const char *prefix)
/// {
///         struct object_context oc;
///         struct object_id oid;
///         get_oid_with_context_1(r, name, GET_OID_ONLY_TO_DIE | GET_OID_QUIETLY,
///                                prefix, &oid, &oc);
///         object_context_release(&oc);
/// }
/// ```
///
/// (`object-name.c:1880-1889`.) So `get_oid_basic()` is reached a second time for
/// every operand that failed and is then diagnosed, and everything it is not
/// gated out of saying it says again — which is why stock 2.55.0 prints
///
/// ```text
/// warning: log for ref HEAD unexpectedly ended on Thu, 7 Apr 2005 22:13:13 +0200
/// warning: log for ref HEAD unexpectedly ended on Thu, 7 Apr 2005 22:13:13 +0200
/// fatal: ambiguous argument 'HEAD@{1}~99': ...
/// ```
///
/// `GET_OID_QUIETLY` is set here whatever the command line said, so the second
/// pass is quiet by default — and the exception is the same one as everywhere
/// else: `get_parent()`/`get_nth_ancestor()` drop the flag, so
/// `HEAD@{<old date>}^` and `HEAD@{<old date>}~99` print `only goes back to`
/// twice while `HEAD@{<old date>}:nosuch` prints it once.
///
/// The name is `arg`, not the caret-stripped `name`: `die_verify_filename()` is
/// handed `builtin/rev-parse.c`'s `arg` and passes it straight through.
///
/// No `die()` can come out of this pass — an out-of-range selector ended the
/// command during the first resolution — so there is nothing to propagate.
fn warn_reflog_reach_again(repo: &gix::Repository, arg: &str) {
    // `get_oid_basic()` says all of this in one call, and in this order: the
    // full-hex ambiguity warning, then the plain-name one, then `read_ref_at()`'s.
    // `GET_OID_QUIETLY` gates the middle one and the reflog reach warning below;
    // the full-hex one answers to `GET_OID_SKIP_AMBIGUITY_CHECK` instead and so
    // comes out on both passes regardless — stock 2.55.0 prints
    // `refname '<40-hex>' is ambiguous.` twice for `<40-hex-ref>:nosuch`.
    // `repo_dwim_ref()` runs under the flag all the same, so this is also the
    // pass's one `ignoring dangling symref` line (`refs.c:829-830`), and the
    // diagnosis the caller asks for next must not dwim the operand again.
    warn_ambiguous_refname(repo, arg, true);
    if let Some(message) = crate::objname::read_ref_at_warning(repo, arg) {
        eprintln!("warning: {message}");
    }
    if !crate::objname::quiet_lost_in_navigation(arg) {
        return;
    }
    if let Some(warning) = crate::objname::reflog_reach_warning(repo, arg) {
        eprint!("{warning}");
    }
}

/// `get_oid_basic`'s ambiguity warning (`object-name.c`): once a plain name has
/// resolved as a ref, warn when `core.warnAmbiguousRefs` (default true) is on and
/// either more than one of the rev-parse rules matched, or the name *also* reads
/// as an unambiguous abbreviated object id — the `refs_found > 1 ||
/// !get_short_oid(…)` disjunction. `--quiet` is git's `GET_OID_QUIETLY`, which
/// suppresses it.
///
/// Both halves live in [`crate::objname::warn_ambiguous_operand`], because every
/// other command that takes an object name needs the same two warnings and a
/// second copy of the rule here would be a second thing to keep in step. `quiet`
/// is the only thing rev-parse adds: it is the one builtin with a `--quiet` that
/// reaches `get_oid()` with `GET_OID_QUIETLY`.
///
/// `quiet` is `--quiet`'s `GET_OID_QUIETLY` *as `get_oid_basic()` finally sees
/// it*, so the caller has to account for the reduction dropping it — see
/// [`crate::objname::quiet_lost_in_navigation`]. Stock
/// `git rev-parse --quiet --verify 'dup~99'` prints `refname 'dup' is
/// ambiguous.` although `--quiet` was given, because `get_nth_ancestor()` handed
/// the recursion a bare `GET_OID_COMMITTISH`.
pub(crate) fn warn_ambiguous_refname(repo: &gix::Repository, arg: &str, quiet: bool) {
    crate::objname::warn_ambiguous_operand(
        repo,
        arg,
        crate::objname::OidFlags {
            quiet: quiet && !crate::objname::quiet_lost_in_navigation(arg),
            ..Default::default()
        },
    );
}

/// The revspecs [`crate::objname::full_hex`] rescues once an endpoint is a full-length hex
/// whose object is absent, which gitoxide's revspec parser rejects outright:
///
/// * `^<full-hex>` — git's `REVERSED` single revision, `^<id>`.
/// * `<a>..<b>` — `try_difference()` resolves both sides with `get_oid()`, so
///   `git rev-parse 0{40}..HEAD` prints HEAD's id then `^0{40}` and exits 0.
///
/// `<a>...<b>` is deliberately absent: git prints both endpoints and then dies
/// looking for merge bases against the object it does not have, leaving output
/// half-written. That is a failure path, not a result worth reproducing here.
fn full_hex_spec(repo: &gix::Repository, arg: &str) -> Option<Parsed> {
    if let Some(rest) = arg.strip_prefix('^') {
        return crate::objname::full_hex(repo, rest).map(|id| Parsed::Single { id, reversed: true });
    }
    let at = arg.find("..")?;
    if arg[at + 2..].starts_with('.') {
        return None;
    }
    let (left, right) = endpoint_names(arg);
    Some(Parsed::Range(RangeSpec::Range {
        from: endpoint(repo, left)?,
        to: endpoint(repo, right)?,
    }))
}

/// One side of a range, resolved the way `get_oid()` resolves it: a full-length
/// hex is its own answer, everything else goes to the ordinary parser.
fn endpoint(repo: &gix::Repository, name: &str) -> Option<ObjectId> {
    // `repo_get_oid_committish()` and nothing wider: an endpoint still carrying a
    // `^!`/`^@`/`^-<n>` mark has no case in `get_oid_1()`, so `try_difference()`
    // declines the whole token rather than resolving half of it through
    // gitoxide's `Spec::ExcludeParents`.
    crate::objname::resolve_quiet(repo, name)
}

/// `strtoul(s, NULL, 10)` stored into a C `int`: optional leading whitespace and
/// sign, then as many decimal digits as there are, with no error for an empty or
/// non-numeric string (it is 0). The `unsigned long` wraps on overflow and on a
/// `-`, and the assignment keeps the low 32 bits.
fn strtoul_as_int(s: &str) -> i32 {
    let s = s.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let value = digits
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0u64, |acc, d| acc.wrapping_mul(10).wrapping_add(u64::from(d - b'0')));
    let value = if negative { value.wrapping_neg() } else { value };
    value as u32 as i32
}

/// `die_no_single_rev` in stock git: silent exit 1 under `--quiet`, else fatal.
fn die_single(quiet: bool) -> ExitCode {
    if quiet {
        ExitCode::from(1)
    } else {
        eprintln!("fatal: Needed a single revision");
        ExitCode::from(128)
    }
}

/// What a recognized option asks the scan to do next.
enum Opt {
    /// Pure state change.
    Consumed,
    Query(Query),
    /// One of `--all`, `--branches[=<glob>]`, `--tags[=<glob>]`,
    /// `--remotes[=<glob>]`, `--glob=<glob>` — a ref walk that also consumes the
    /// pending `--exclude` list.
    Refs(crate::porcelain::log::RefSelector, Option<String>),
    /// `--exclude=<pattern>`: accumulated until the next ref walk consumes it.
    Exclude(String),
    /// `--bisect`: the `refs/bisect/<bad>*` refs, then `^refs/bisect/<good>*`.
    Bisect,
    /// `--exclude-hidden=<section>`: the hidden-refs half of `ref_excludes`.
    ExcludeHidden(String),
    /// Not an option stock git knows; git echoes these.
    Unknown,
    /// git `die()`d on the option's value: the message is already on stderr and the
    /// scan stops with git's fatal exit code.
    Fatal,
}

#[derive(Clone, Copy)]
enum Query {
    GitDir,
    /// `--absolute-git-dir`: the same directory, always symlink-resolved and absolute.
    AbsoluteGitDir,
    /// `--git-common-dir`: `$GIT_COMMON_DIR` — the git directory a linked worktree shares with
    /// the main one, which is the git directory itself when there is no `commondir` file.
    GitCommonDir,
    ShowToplevel,
    /// `--show-prefix`: the path from the top of the work tree down to the cwd, slash-terminated.
    ShowPrefix,
    /// `--show-cdup`: the `../` sequence that climbs from the cwd back to the top of the work tree.
    ShowCdup,
    IsInsideWorkTree,
    /// `--is-inside-git-dir`: whether the cwd is the git directory or below it.
    IsInsideGitDir,
    IsBareRepository,
    /// `--show-object-format[=(storage|input|output)]`: the hash algorithm's name.
    /// All three modes read the same algorithm here — this port stores, reads and
    /// writes one hash, so there is no compatibility algorithm to differ from.
    ObjectFormat,
    /// `--show-ref-format`: how refs are stored — `extensions.refStorage`, or the
    /// loose-plus-packed `files` backend when the extension is absent.
    RefFormat,
    /// `--is-shallow-repository`: whether `$GIT_DIR/shallow` exists
    /// (`is_repository_shallow()`, `shallow.c:55-88`).
    IsShallowRepository,
    /// `--show-superproject-working-tree`: the work tree of the repository that has
    /// this one registered as a submodule, printed only when there is one.
    SuperprojectWorkingTree,
}

fn option(o: &mut Opts, arg: &str) -> Result<Opt> {
    match arg {
        "--verify" => {
            o.verify = true;
            o.filter &= !(DO_FLAGS | DO_NOREV);
        }
        // `builtin/rev-parse.c:846-861`.
        "--revs-only" => o.filter &= !DO_NOREV,
        "--no-revs" => o.filter &= !DO_REVS,
        "--flags" => o.filter &= !DO_NONFLAGS,
        "--no-flags" => o.filter &= !DO_FLAGS,
        "-q" | "--quiet" => o.quiet = true,
        // `builtin/rev-parse.c:901-904`.
        "--sq" => o.sq = true,
        "--bisect" => return Ok(Opt::Bisect),
        // `show_type ^= REVERSED;` (`builtin/rev-parse.c:905-908`).
        "--not" => o.not = !o.not,
        "--short" => {
            // `--short` implies `--verify` in stock git; that is where the
            // otherwise surprising `fatal: Needed a single revision` comes from
            // for invocations like `rev-parse --short --git-dir`.
            o.verify = true;
            o.filter &= !(DO_FLAGS | DO_NOREV);
            o.abbrev = Some(0);
        }
        "--symbolic" => o.sym = Sym::AsIs,
        "--symbolic-full-name" => o.sym = Sym::Full,
        "--abbrev-ref" => o.abbrev_ref = true,
        "--git-dir" => return Ok(Opt::Query(Query::GitDir)),
        "--absolute-git-dir" => return Ok(Opt::Query(Query::AbsoluteGitDir)),
        "--git-common-dir" => return Ok(Opt::Query(Query::GitCommonDir)),
        "--show-toplevel" => return Ok(Opt::Query(Query::ShowToplevel)),
        "--show-prefix" => return Ok(Opt::Query(Query::ShowPrefix)),
        "--show-cdup" => return Ok(Opt::Query(Query::ShowCdup)),
        "--is-inside-work-tree" => return Ok(Opt::Query(Query::IsInsideWorkTree)),
        "--is-inside-git-dir" => return Ok(Opt::Query(Query::IsInsideGitDir)),
        "--is-bare-repository" => return Ok(Opt::Query(Query::IsBareRepository)),
        "--show-object-format" => return Ok(Opt::Query(Query::ObjectFormat)),
        "--show-ref-format" => return Ok(Opt::Query(Query::RefFormat)),
        "--is-shallow-repository" => return Ok(Opt::Query(Query::IsShallowRepository)),
        "--show-superproject-working-tree" => {
            return Ok(Opt::Query(Query::SuperprojectWorkingTree))
        }
        _ if crate::porcelain::log::ref_selector(arg).is_some() => {
            let (kind, pattern) = crate::porcelain::log::ref_selector(arg).expect("checked above");
            return Ok(Opt::Refs(kind, pattern.map(str::to_string)));
        }
        _ if arg.starts_with("--exclude=") => {
            return Ok(Opt::Exclude(arg["--exclude=".len()..].to_string()))
        }
        _ if arg.starts_with("--exclude-hidden=") => {
            return Ok(Opt::ExcludeHidden(arg["--exclude-hidden=".len()..].to_string()))
        }
        _ => {
            // `--show-object-format=<mode>`: git names three, and rejects anything
            // else before it looks at the repository.
            if let Some(mode) = arg.strip_prefix("--show-object-format=") {
                if !matches!(mode, "storage" | "input" | "output") {
                    eprintln!("fatal: unknown mode for --show-object-format: {mode}");
                    return Ok(Opt::Fatal);
                }
                return Ok(Opt::Query(Query::ObjectFormat));
            }
            // ```c
            // if (opt_with_value(arg, "--abbrev-ref", &arg)) {
            //         abbrev_ref = 1;
            //         abbrev_ref_strict = repo_settings_get_warn_ambiguous_refs(the_repository);
            //         if (arg) {
            //                 if (!strcmp(arg, "strict"))       abbrev_ref_strict = 1;
            //                 else if (!strcmp(arg, "loose"))   abbrev_ref_strict = 0;
            //                 else die(_("unknown mode for --abbrev-ref: %s"), arg);
            //         }
            // ```
            // (`builtin/rev-parse.c:917-930`)
            if let Some(mode) = arg.strip_prefix("--abbrev-ref=") {
                o.abbrev_ref = true;
                o.abbrev_ref_strict = match mode {
                    "strict" => Some(true),
                    "loose" => Some(false),
                    _ => {
                        eprintln!("fatal: unknown mode for --abbrev-ref: {mode}");
                        return Ok(Opt::Fatal);
                    }
                };
                return Ok(Opt::Consumed);
            }
            // ```c
            // abbrev = strtoul(arg, NULL, 10);
            // if (abbrev < MINIMUM_ABBREV)
            //         abbrev = MINIMUM_ABBREV;
            // else if ((int)the_hash_algo->hexsz <= abbrev)
            //         abbrev = the_hash_algo->hexsz;
            // ```
            //
            // (`builtin/rev-parse.c:888-899`.) `strtoul()` never fails: an empty
            // or non-numeric value is 0, and the result lands in the `static int
            // abbrev`, so a negative spelling wraps to a negative int. Both are
            // under `MINIMUM_ABBREV` and become 4 — `--short=` is `--short=4`.
            // The `hexsz` ceiling is applied where the id is rendered
            // ([`render_id`]), which knows the repository's hash.
            if let Some(n) = arg.strip_prefix("--short=") {
                let n = strtoul_as_int(n);
                o.verify = true;
                o.filter &= !(DO_FLAGS | DO_NOREV);
                o.abbrev = Some(if n < 4 { 4 } else { n as usize });
            } else {
                return Ok(Opt::Unknown);
            }
        }
    }
    Ok(Opt::Consumed)
}

/// Repository queries that print at their position in the scan. Returns an exit
/// code when the query cannot be answered the way git would answer it.
fn query(
    out: &mut impl Write,
    repo: &gix::Repository,
    paths: &PathCtx,
    o: &Opts,
    q: Query,
) -> Result<Option<ExitCode>> {
    // `--path-format=` overrides the `default_type` each of these options would
    // otherwise print with, and it is scan state — so it only reaches the queries
    // written after it on the command line. Under `FORMAT_DEFAULT` the existing
    // per-query rendering below is what git's `DEFAULT_*` arms already produce.
    if o.format != Format::Default {
        if let Some(path) = match q {
            Query::GitDir | Query::AbsoluteGitDir => Some(gitdir_string(repo, paths)),
            Query::GitCommonDir => Some(gitdir_common_string(repo, paths)),
            Query::ShowToplevel => match toplevel(repo) {
                Some(top) => Some(top),
                None => {
                    out.flush()?;
                    eprintln!("fatal: this operation must be run in a work tree");
                    return Ok(Some(ExitCode::from(128)));
                }
            },
            _ => None,
        } {
            // `--absolute-git-dir` pins `wanted = FORMAT_CANONICAL` regardless
            // (`builtin/rev-parse.c:1053`).
            let format =
                if matches!(q, Query::AbsoluteGitDir) { Format::Canonical } else { o.format };
            print_path(out, paths, &path, format, DefaultType::Unmodified)?;
            return Ok(None);
        }
    }
    match q {
        Query::GitDir => {
            // git prints `$GIT_DIR` verbatim when set. Otherwise the value is whatever
            // `setup.c` left in it:
            //
            // * `.git`, its default, which `setup_discovered_git_dir()` leaves alone when the
            //   `.git` it found is a plain directory at the top of the work tree we stand in.
            //   A `.git` *file* — a linked worktree or a submodule checkout — is resolved and
            //   set outright, so those print the absolute private git dir even at the top.
            // * `.` from `setup_bare_git_dir()` when the cwd *is* the git directory.
            // * the absolute path in every other case.
            emit(out, gitdir_string(repo, paths).as_os_str().as_encoded_bytes())?;
        }
        Query::AbsoluteGitDir => emit(out, absolute(repo.git_dir()).as_os_str().as_encoded_bytes())?,
        Query::GitCommonDir => {
            // `print_path(repo_get_common_dir(the_repository), prefix, format,
            //  DEFAULT_RELATIVE_IF_SHARED)` (`builtin/rev-parse.c:1073`): the stored
            // string, made relative to the directory the command was run in when the
            // two share a root. A `.git` one directory down is `../.git`; an absolute
            // one (a linked worktree's common directory) shares no root with the
            // relative prefix and is printed whole.
            let common = gitdir_common_string(repo, paths);
            print_path(out, paths, &common, o.format, DefaultType::RelativeIfShared)?;
        }
        Query::ShowToplevel => match toplevel(repo) {
            Some(top) => emit(out, top.as_os_str().as_encoded_bytes())?,
            None => {
                out.flush()?;
                eprintln!("fatal: this operation must be run in a work tree");
                return Ok(Some(ExitCode::from(128)));
            }
        },
        // `if (prefix) puts(prefix); else putchar('\n');` (`builtin/rev-parse.c:1011-1016`):
        // the local `prefix`, which `--prefix <dir>` replaces verbatim.
        Query::ShowPrefix => emit(out, paths.prefix.as_deref().unwrap_or("").as_bytes())?,
        Query::ShowCdup => {
            // Outside the work tree git prints the work tree itself rather than a `../` climb —
            // and where there is no work tree at all it prints *nothing*, not even the newline
            // every other query ends with. `builtin/rev-parse.c` reaches its `putchar('\n')`
            // only through the `is_inside_work_tree()` branch; the other one is
            //
            //     if (!is_inside_work_tree(the_repository)) {
            //             const char *work_tree = repo_get_work_tree(the_repository);
            //             if (work_tree)
            //                     printf("%s\n", work_tree);
            //             continue;
            //     }
            //
            // so a missing work tree writes zero bytes and still exits 0. That is what happens
            // inside a `.git` directory, inside a linked worktree's administrative directory and
            // in a bare repository.
            if !is_inside_work_tree(repo) {
                if let Some(top) = toplevel(repo) {
                    emit(out, top.as_os_str().as_encoded_bytes())?;
                }
            } else {
                // One `../` per `/` in the local `prefix` (`builtin/rev-parse.c:1026-1032`),
                // so a `--prefix` given without its trailing slash climbs one short.
                let slashes = paths.prefix.as_deref().map_or(0, |pfx| pfx.matches('/').count());
                let up = "../".repeat(slashes);
                emit(out, up.as_bytes())?;
            }
        }
        Query::IsInsideWorkTree => emit(out, yes_no(is_inside_work_tree(repo)))?,
        Query::IsInsideGitDir => emit(out, yes_no(is_inside_git_dir(repo)))?,
        Query::IsBareRepository => emit(out, yes_no(repo.is_bare()))?,
        Query::ObjectFormat => emit(out, repo.object_hash().to_string().as_bytes())?,
        Query::RefFormat => emit(out, ref_storage_format(repo).as_bytes())?,
        // ```c
        // if (!strcmp(arg, "--is-shallow-repository")) {
        //         printf("%s\n", is_repository_shallow(the_repository) ? "true" : "false");
        //         continue;
        // }
        // ```
        //
        // (`builtin/rev-parse.c:1003-1008`.) `is_repository_shallow()` is a
        // successful `fopen()` on the shallow file and nothing more
        // (`shallow.c:55-88`); the lines inside it only matter to the graft table.
        // The path is `$GIT_SHALLOW_FILE` when that names something, and otherwise
        // `git_path_shallow()` — which is `repo_git_path(r, "shallow")`, so a linked
        // worktree reads the main checkout's file through [`adjust_git_path`].
        Query::IsShallowRepository => {
            let path = match std::env::var_os("GIT_SHALLOW_FILE") {
                Some(v) if !v.is_empty() => std::path::PathBuf::from(v),
                _ => git_path(repo, paths, "shallow"),
            };
            let path = if path.is_absolute() {
                path
            } else {
                paths.root.join(path)
            };
            emit(out, yes_no(std::fs::File::open(&path).is_ok()))?;
        }
        // ```c
        // if (!strcmp(arg, "--show-superproject-working-tree")) {
        //         struct strbuf superproject = STRBUF_INIT;
        //         if (get_superproject_working_tree(&superproject))
        //                 print_path(superproject.buf, prefix, format, DEFAULT_UNMODIFIED);
        //         strbuf_release(&superproject);
        //         continue;
        // }
        // ```
        //
        // (`builtin/rev-parse.c:916-922`.) Nothing at all is printed when there is
        // no superproject — not even a blank line — and the exit code stays 0.
        Query::SuperprojectWorkingTree => {
            if let Some(top) = superproject_working_tree(repo) {
                print_path(out, paths, &top, o.format, DefaultType::Unmodified)?;
            }
        }
    }
    Ok(None)
}

// `the_repository->ref_storage_format` as `--show-ref-format` names it. One
// reader for the whole port, so what is reported here and the store the
// repository was opened with cannot disagree about which format was declared.
use crate::setup::ref_storage_format;

/// `get_superproject_working_tree()` (`submodule.c:2392-2470`).
///
/// ```c
/// if (!is_inside_work_tree())
///         return 0;
/// if (!strbuf_realpath(&one_up, "../", 0))
///         return 0;
/// subpath = relative_path(cwd, one_up.buf, &sb);
/// …
/// strvec_pushl(&cp.args, "--literal-pathspecs", "-C", "..",
///              "ls-files", "-z", "--stage", "--full-name", "--", subpath, NULL);
/// …
/// if (starts_with(sb.buf, "160000")) {
///         super_sub = strchr(sb.buf, '\t') + 1;
///         super_sub_len = strlen(super_sub);
///         …
///         super_wt = xstrdup(cwd);
///         super_wt[cwd_len - super_sub_len] = '\0';
///         strbuf_realpath(buf, super_wt, 1);
///         ret = 1;
/// }
/// ```
///
/// The child is the parent directory's own `ls-files`, so the answer is "does the
/// repository one level up have a **gitlink** at the path this directory sits at".
/// Reading that repository's index directly asks the same question: the first entry
/// the pathspec matches, in index order, and whether its mode is `160000`. git's
/// three exits — `..` is not a repository, `..` is an unrelated repository, the
/// match is an ordinary file — all land on "print nothing".
///
/// The child also runs with `prepare_submodule_repo_env()`, which clears
/// `$GIT_DIR`/`$GIT_WORK_TREE`; discovery from `..` here is likewise unaffected by
/// this repository's environment, which is what makes the answer the same under
/// `GIT_DIR=…/modules/sub`.
fn superproject_working_tree(repo: &gix::Repository) -> Option<std::path::PathBuf> {
    if !is_inside_work_tree(repo) {
        return None;
    }
    // `char *cwd = xgetcwd();` — git's cwd, which setup has already moved to the
    // top of the work tree ([`crate::setup::setup_cwd`]), so a subdirectory of a
    // submodule measures from the submodule's top like its top level does.
    let cwd = crate::setup::setup_cwd(repo)?;
    let one_up = std::fs::canonicalize(cwd.join("..")).ok()?;
    // `relative_path(cwd, one_up)`: the path of this directory below its parent.
    let subpath = crate::path::relative_path(
        cwd.as_os_str().as_encoded_bytes(),
        Some(one_up.as_os_str().as_encoded_bytes()),
    );
    let subpath = String::from_utf8(subpath).ok()?;
    let subpath = subpath.trim_end_matches('/');
    if subpath.is_empty() || subpath.starts_with('/') || subpath.starts_with("..") {
        return None;
    }

    let _clean_env = WithoutLocalRepoEnv::new();
    let super_repo = gix::discover(&one_up).ok()?;
    let super_top = super_repo.workdir()?.to_owned();
    // `--full-name` output is measured from the top of the superproject, so the
    // pathspec `..` was handed has to be rebased the same way.
    let full = match std::fs::canonicalize(&one_up)
        .ok()?
        .strip_prefix(std::fs::canonicalize(&super_top).ok()?)
    {
        Ok(rel) if rel.as_os_str().is_empty() => subpath.to_string(),
        Ok(rel) => format!("{}/{subpath}", rel.display()),
        Err(_) => return None,
    };

    let index = super_repo.index_or_empty().ok()?;
    let entry = index.entries().iter().find(|e| {
        let path = e.path(&index);
        path == full.as_bytes()
            || (path.starts_with(full.as_bytes()) && path.get(full.len()) == Some(&b'/'))
    })?;
    if entry.mode != gix::index::entry::Mode::COMMIT {
        return None;
    }

    // `super_wt = cwd; super_wt[cwd_len - super_sub_len] = '\0'` — the superproject
    // work tree is the current directory with the entry's own path cut off its tail.
    let super_sub = entry.path(&index).to_string();
    let cwd_text = cwd.to_string_lossy().into_owned();
    let cut = cwd_text.len().checked_sub(super_sub.len())?;
    if !cwd_text[cut..].eq(&super_sub) {
        return None;
    }
    let super_wt = std::path::PathBuf::from(&cwd_text[..cut]);
    Some(std::fs::canonicalize(&super_wt).unwrap_or(super_wt))
}

fn yes_no(b: bool) -> &'static [u8] {
    if b {
        b"true"
    } else {
        b"false"
    }
}

/// The worktree root as git reports it: symlink-resolved, absolute.
///
/// `repo_get_work_tree()` hands back what `set_git_work_tree()` stored, and that is
/// `real_pathdup()` — which resolves as far as the filesystem goes and keeps the
/// rest. A work tree that does not exist is still a work tree here, which is what
/// `GIT_WORK_TREE=nosuch git rev-parse --show-toplevel` prints.
fn toplevel(repo: &gix::Repository) -> Option<std::path::PathBuf> {
    Some(crate::setup::realpath_forgiving(repo.workdir()?))
}

/// `path` symlink-resolved and absolute, or unchanged when it cannot be resolved.
fn absolute(path: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

// `is_inside_git_dir()` and `is_inside_work_tree()` are shared with the other commands that ask
// setup the same questions — see [`crate::setup`].
use crate::setup::{is_inside_git_dir, is_inside_work_tree};

/// `builtin_rev_parse_usage` — the bare synopsis `show_usage_if_asked()`
/// and `usage()` both print. rev-parse has no parse-options table of its own.
const USAGE: &str = r#"usage: git rev-parse --parseopt [<options>] -- [<args>...]
   or: git rev-parse --sq-quote [<arg>...]
   or: git rev-parse [<options>] [<arg>...]

Run "git rev-parse --parseopt -h" for more information on the first usage.
"#;

/// The first check of `verify_filename()` (setup.c:280-288): a path-position
/// token that starts with `-` is an option given after the non-options, and is
/// `die()`d with that message whatever the file system holds. The caller has
/// already echoed the token, as `show_file()` does before `verify_filename()`
/// in `cmd_rev_parse()` (builtin/rev-parse.c:751-753, :1185-1188).
fn die_on_option_in_path_position(out: &mut impl Write, arg: &str) -> Result<Option<ExitCode>> {
    if !arg.starts_with('-') {
        return Ok(None);
    }
    out.flush()?;
    eprintln!("fatal: option '{arg}' must come before non-option arguments");
    Ok(Some(ExitCode::from(128)))
}

fn is_worktree_path(repo: &gix::Repository, arg: &str) -> bool {
    // `check_filename()` (`setup.c:173-198`) strips the short pathspec magic that
    // still leaves a path behind, and answers three of those spellings without a
    // stat at all:
    //
    // ```c
    // if (skip_prefix(arg, ":/", &arg)) {
    //         if (!*arg) /* ":/" is root dir, always exists */
    //                 return 1;
    //         prefix = NULL;
    // } else if (skip_prefix(arg, ":!", &arg) ||
    //            skip_prefix(arg, ":^", &arg)) {
    //         if (!*arg) /* excluding everything is silly, but allowed */
    //                 return 1;
    // }
    // ```
    //
    // Without it `git rev-parse :/`, `:!` and `:^` echoed the operand and then
    // died about it, where stock 2.55.0 echoes it and exits 0. `:/<path>` is
    // root-relative (`prefix = NULL`); every other spelling is
    //
    // ```c
    // if (prefix)
    //         to_free = prefix_filename(prefix, arg);
    // ```
    //
    // and the `lstat()` runs from the top of the work tree, where setup left git.
    let prefix = crate::setup::startup_prefix(repo);
    let (arg, prefix) = match arg.strip_prefix(":/") {
        Some("") => return true,
        Some(rest) => (rest, None),
        None => match arg.strip_prefix(":!").or_else(|| arg.strip_prefix(":^")) {
            Some("") => return true,
            Some(rest) => (rest, prefix),
            None => (arg, prefix),
        },
    };
    let path = crate::setup::prefix_filename(prefix.as_deref(), arg);
    if path.is_empty() {
        return false;
    }
    // A bare repository has no work tree: `setup_bare_git_dir()` chdir()s back to the directory
    // the command was started in (`if (chdir(cwd->buf))`, setup.c), which is where the `lstat()`
    // runs, so `git rev-parse HEAD` at the top of the git directory is the file `HEAD` and from
    // `refs/` it is not.
    let Some(workdir) = repo.workdir() else {
        return std::path::Path::new(&path).symlink_metadata().is_ok();
    };
    workdir.join(path).symlink_metadata().is_ok()
}

/// Whether `arg` still carries a revision-walk mark (`^!`, `^@`, `^-<n>`) where
/// `cmd_rev_parse()` would hand it to the object-name parser.
///
/// `get_oid_1()` has no case for any of the three: they are
/// `handle_revision_arg_1()`'s grammar, and `try_parent_shorthands()` is the only
/// thing in `rev-parse` that reads them. So an operand that reaches
/// `repo_get_oid_with_flags()` — or `try_difference()`'s
/// `repo_get_oid_committish()`, one endpoint at a time — while still carrying one
/// cannot resolve, however much wider gitoxide's own revspec grammar is.
///
/// The leading `^` is stripped first because `cmd_rev_parse()` strips it before
/// resolving (`builtin/rev-parse.c:1163-1167`), which is why `^main^!` is refused
/// while `^main` is an ordinary exclude.
fn carries_walk_mark(arg: &str) -> bool {
    let name = crate::objname::uninteresting_mark(arg).0;
    match crate::objname::split_range(name) {
        Some(range) => {
            crate::objname::has_walk_mark(range.a) || crate::objname::has_walk_mark(range.b)
        }
        None => crate::objname::has_walk_mark(name),
    }
}

/// `try_parent_shorthands()` (`builtin/rev-parse.c:328-390`):
///
/// ```c
/// if ((mark = strstr(arg, "^!"))) {
///         include_rev = 1;
///         if (mark[2])
///                 return 0;
/// } else if ((mark = strstr(arg, "^@"))) {
///         include_parents = 1;
///         if (mark[2])
///                 return 0;
/// } else if ((mark = strstr(arg, "^-"))) {
///         include_rev = 1;
///         exclude_parent = 1;
///         if (mark[2]) {
///                 char *end;
///                 exclude_parent = strtoul(mark + 2, &end, 10);
///                 if (*end != '\0' || !exclude_parent)
///                         return 0;
///         }
/// } else
///         return 0;
///
/// arg = to_free = xmemdupz(arg, mark - arg);
/// if (repo_get_oid_committish(the_repository, arg, &oid) ||
///     !(commit = lookup_commit_reference(the_repository, &oid))) { … return 0; }
/// if (exclude_parent &&
///     exclude_parent > commit_list_count(commit->parents)) { … return 0; }
/// if (include_rev)
///         show_rev(NORMAL, &oid, arg);
/// for (parents = commit->parents, parent_number = 1; parents;
///      parents = parents->next, parent_number++) {
///         char *name = NULL;
///         if (exclude_parent && parent_number != exclude_parent)
///                 continue;
///         if (symbolic)
///                 name = xstrfmt("%s^%d", arg, parent_number);
///         show_rev(include_parents ? NORMAL : REVERSED, &parents->item->object.oid, name);
///         free(name);
/// }
/// return 1;
/// ```
///
/// Four details a re-derivation gets wrong:
///
///   * The mark is found with `strstr`, i.e. anywhere in the operand, and the
///     three tests are an `else if` chain — so `main^!x` is refused outright
///     rather than falling through to the `^-` case.
///   * `show_rev(NORMAL, &oid, arg)` prints the id `repo_get_oid_committish()`
///     produced, *not* the peeled commit: `<annotated-tag>^!` leads with the tag
///     object's own id and follows it with the tagged commit's parents.
///   * The `--symbolic` name is `<base>^<n>` and is built only when `symbolic` is
///     set. `--abbrev-ref` alone leaves it `NULL`, and `show_rev()` then prints
///     the parent's hex rather than trying to name it.
///   * `verify` is not consulted at all, so `rev-parse --verify <rev>^!` prints
///     every line and *then* fails `Needed a single revision` with `revs_count`
///     still zero.
///
/// The `Err` is a `die()` inside one of its reads.
fn try_parent_shorthands(
    out: &mut impl Write,
    repo: &gix::Repository,
    o: &Opts,
    table: &mut super::revarg::Operands,
    arg: &str,
) -> Result<std::result::Result<bool, super::revarg::Died>> {
    let (at, include_rev, include_parents, exclude_parent) = if let Some(at) = arg.find("^!") {
        if !arg[at + 2..].is_empty() {
            return Ok(Ok(false));
        }
        (at, true, false, 0i32)
    } else if let Some(at) = arg.find("^@") {
        if !arg[at + 2..].is_empty() {
            return Ok(Ok(false));
        }
        (at, false, true, 0i32)
    } else if let Some(at) = arg.find("^-") {
        let tail = &arg[at + 2..];
        let n = if tail.is_empty() { 1 } else { strtoul_int(tail).unwrap_or(0) };
        // `if (*end != '\0' || !exclude_parent) return 0;`
        if n == 0 {
            return Ok(Ok(false));
        }
        (at, true, false, n)
    } else {
        return Ok(Ok(false));
    };

    let base = &arg[..at];
    // `repo_get_oid_committish()`, which is where an ambiguous base earns its
    // `warning: refname '<name>' is ambiguous.` — the operand never reaches the
    // scan's own warning because a claimed one `continue`s.
    let resolved = crate::objname::resolve(repo, base);
    let oid = match table.get_oid(base, Some("committish")) {
        Ok(oid) => oid.or(resolved),
        Err(died) => return Ok(Err(died)),
    };
    let Some(oid) = oid else {
        return Ok(Ok(false));
    };
    // `lookup_commit_reference()` peels tags and reports the object's own type
    // when nothing commit-ish is behind it, on stderr and without failing.
    out.flush()?;
    let parents: Vec<ObjectId> = match table.lookup_commit_reference(oid, true) {
        Ok(Some(commit)) => table.parents(commit).to_vec(),
        Ok(None) => return Ok(Ok(false)),
        Err(died) => return Ok(Err(died)),
    };
    // `exclude_parent > commit_list_count(commit->parents)`, where the count is
    // unsigned: a `strtoul` result that wrapped an `int` negative compares as a
    // huge number and is refused here rather than silently selecting no parent.
    if exclude_parent != 0 && exclude_parent as u32 > parents.len() as u32 {
        return Ok(Ok(false));
    }

    if include_rev {
        show_rev(out, repo, o, &oid, Some(base.as_bytes().as_bstr()), None, false)?;
    }
    for (n, parent) in parents.iter().enumerate() {
        let number = n as i32 + 1;
        if exclude_parent != 0 && number != exclude_parent {
            continue;
        }
        let name = matches!(o.sym, Sym::AsIs | Sym::Full).then(|| format!("{base}^{number}"));
        show_rev(
            out,
            repo,
            o,
            parent,
            name.as_deref().map(|n| n.as_bytes().as_bstr()),
            None,
            !include_parents,
        )?;
    }
    Ok(Ok(true))
}

/// What [`try_difference`] made of a range whose left end resolved.
enum Difference {
    /// It printed the range: `return 1`.
    Claimed,
    /// It printed both ends, and then one of them was no commit.
    Declined,
    /// The right end names nothing.
    Unresolved,
}

/// `try_difference()` from its second `repo_get_oid_committish()` on
/// (builtin/rev-parse.c:302-323). `Err` is the exit code of a `die()` inside a
/// read, or of merge bases that could not be computed.
fn try_difference(
    out: &mut impl Write,
    repo: &gix::Repository,
    o: &Opts,
    table: &mut super::revarg::Operands,
    start: ObjectId,
    range: &crate::objname::Range<'_>,
) -> Result<std::result::Result<Difference, ExitCode>> {
    let end = match table.get_oid(range.b, Some("committish")) {
        Ok(Some(end)) => end,
        Ok(None) => return Ok(Ok(Difference::Unresolved)),
        Err(died) => {
            out.flush()?;
            return Ok(Err(died.exit()));
        }
    };
    show_rev(out, repo, o, &end, Some(range.b.as_bytes().as_bstr()), None, false)?;
    show_rev(out, repo, o, &start, Some(range.a.as_bytes().as_bstr()), None, !range.symmetric)?;
    if !range.symmetric {
        return Ok(Ok(Difference::Claimed));
    }
    out.flush()?;
    let mut sides = [None, None];
    for (side, id) in sides.iter_mut().zip([start, end]) {
        match table.lookup_commit_reference(id, true) {
            Ok(commit) => *side = commit,
            Err(died) => return Ok(Err(died.exit())),
        }
    }
    let [Some(a), Some(b)] = sides else {
        return Ok(Ok(Difference::Declined));
    };
    let Some(bases) = table.merge_bases(a, b) else {
        return Ok(Err(ExitCode::from(128)));
    };
    for base in bases {
        // `show_rev(REVERSED, &commit->object.oid, NULL)`: nameless, and subject to
        // `--not` and the `DO_REVS` filter like any other revision.
        show_rev(out, repo, o, &base, None, None, true)?;
    }
    Ok(Ok(Difference::Claimed))
}

/// `strtoul(mark + 2, &end, 10)` with the whole tail consumed, reduced to the
/// `int` `try_parent_shorthands()` stores it in.
///
/// `strtoul` skips leading whitespace and takes an optional sign, negating on
/// `-`, so `^- 1` and `^-+1` are parent 1 while `^--1` becomes `ULONG_MAX` and
/// then `-1` — non-zero, so it survives the `!exclude_parent` test and is caught
/// by the unsigned bounds comparison instead. Overflow saturates the same way.
/// `None` is `*end != '\0'`: a tail with anything left over.
fn strtoul_int(tail: &str) -> Option<i32> {
    let body = tail.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let (negate, digits) = match body.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, body.strip_prefix('+').unwrap_or(body)),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let magnitude = digits.parse::<u64>().unwrap_or(u64::MAX);
    let value = if negate { 0u64.wrapping_sub(magnitude) } else { magnitude };
    Some(value as u32 as i32)
}

/// Render one resolved revision.
///
/// `name` is the text the revision came in as — the command-line argument for a
/// positional, or the ref name the listing walk produced. `known_full` is the
/// full ref name when the caller already knows it (the listing walk does), which
/// spares a lookup and is the only way a listing entry can be shortened.
fn show_rev(
    out: &mut impl Write,
    repo: &gix::Repository,
    o: &Opts,
    id: &ObjectId,
    name: Option<&BStr>,
    known_full: Option<&BStr>,
    reversed: bool,
) -> Result<()> {
    // `if (!(filter & DO_REVS)) return;` (`builtin/rev-parse.c:146-147`).
    if o.filter & DO_REVS == 0 {
        return Ok(());
    }
    // `def = NULL;` (`builtin/rev-parse.c:148`): a revision was shown, so
    // `--default` has nothing left to stand in for.
    o.def.replace(None);
    // Build the rendered text without the newline first. `None` means "print
    // nothing" — and for a `^rev` exclude the `^` is suppressed along with it,
    // which is why `rev-parse --abbrev-ref ^HEAD~1` prints an empty result
    // rather than a bare `^`.
    // ```c
    // if ((symbolic || abbrev_ref) && name) { … }
    // else if (abbrev) …
    // else show_with_type(type, oid_to_hex(oid));
    // ```
    //
    // (`builtin/rev-parse.c:150-186`.) The naming modes are gated on there being
    // a name at all: `try_parent_shorthands()` passes `NULL` for a parent unless
    // `--symbolic` asked for `<base>^<n>`, and `--abbrev-ref <rev>^!` therefore
    // prints the parents as plain hex rather than dropping them.
    let payload: Option<Vec<u8>> = if (o.abbrev_ref || o.sym == Sym::Full)
        && (name.is_some() || known_full.is_some())
    {
        let full = match known_full {
            Some(f) => Some(f.to_owned()),
            None => name.and_then(|n| dwim_full_name(repo, n)),
        };
        // ```c
        // switch (repo_dwim_ref(the_repository, name, strlen(name), &discard, &full, 0)) {
        // case 0:  /* Not found -- not a ref. */          break;
        // case 1:  /* happy */                            … show_with_type(type, full); break;
        // default: /* ambiguous */
        //         error("refname '%s' is ambiguous", name);
        //         break;
        // }
        // ```
        // (`builtin/rev-parse.c:155-180`). More than one `ref_rev_parse_rules`
        // spelling exists, so there is no single full name to report: git prints
        // an `error:` and *nothing* on stdout, at exit 0. It is not the ambiguity
        // *warning* — `-q` silences that one and leaves this.
        //
        // The call is unconditional, so `expand_ref()`'s `ignoring dangling
        // symref` line comes out here too, once, whether or not a rule matched:
        // stock `rev-parse --symbolic-full-name tdang`, with `refs/tags/tdang`
        // dangling, prints it twice — `get_oid()`'s dwim and this one.
        let refs_found = match (name, known_full) {
            (Some(n), None) => n.to_str().map_or(0, |n| dwim_ref_matches(repo, n).len()),
            _ => 0,
        };
        let full = match (&full, name, known_full) {
            (Some(_), Some(n), None) if refs_found > 1 => {
                out.flush()?;
                eprintln!("error: refname '{}' is ambiguous", n);
                None
            }
            _ => full,
        };
        // A revision that names no ref prints nothing at all in these modes.
        full.map(|full| {
            if o.abbrev_ref {
                // `refs_shorten_unambiguous_ref(…, full, abbrev_ref_strict)`
                // (`builtin/rev-parse.c:170-172`). Not a category-prefix strip:
                // `refs/remotes/origin/HEAD` shortens to `origin`, and an
                // ambiguous name keeps a component (`refs/tags/dup` → `tags/dup`).
                let strict = o
                    .abbrev_ref_strict
                    .unwrap_or_else(|| crate::refname::warn_ambiguous_refs(repo));
                crate::refname::shorten_unambiguous(repo, &full, strict).into()
            } else {
                full.into()
            }
        })
    } else if o.sym == Sym::AsIs {
        // `--symbolic` echoes the input name; with no name, fall back to the id.
        Some(match name {
            Some(n) => n.to_vec(),
            None => render_id(repo, o, id)?,
        })
    } else {
        Some(render_id(repo, o, id)?)
    };

    // `show_with_type()` (`builtin/rev-parse.c:135-140`) puts the `^` out ahead
    // of `show()`, so under `--sq` it lands outside the quotes: `^'<id>' `.
    // The test is `type != show_type`, which `--not` turns around.
    if let Some(p) = payload {
        if reversed != o.not {
            out.write_all(b"^")?;
        }
        show(out, o, &p)?;
    }
    Ok(())
}

/// The `--bisect` arm of `cmd_rev_parse()` (`builtin/rev-parse.c:936-956`):
///
/// ```c
/// read_bisect_terms(&term_bad, &term_good);
/// opts.prefix = xstrfmt("refs/bisect/%s", term_bad);
/// refs_for_each_ref_ext(…, show_reference, NULL, &opts);
/// opts.prefix = xstrfmt("refs/bisect/%s", term_good);
/// refs_for_each_ref_ext(…, anti_reference, NULL, &opts);
/// ```
///
/// Both walks are plain string-prefix matches on the full, untrimmed refname,
/// so `refs/bisect/bad` also takes `refs/bisect/badly` and an empty term takes
/// every ref under `refs/bisect/`. `show_reference()` honours the pending
/// `--exclude` patterns and `anti_reference()` does not (:198-232); neither
/// clears them. The ref's own object is shown, never peeled.
///
/// Returns the exit code when `read_bisect_terms()` died.
fn show_bisect_refs(
    out: &mut impl Write,
    repo: &gix::Repository,
    paths: &PathCtx,
    o: &Opts,
    excludes: &[String],
    hidden: Option<&[String]>,
) -> Result<Option<ExitCode>> {
    let (bad, good) = match read_bisect_terms(repo) {
        Ok(terms) => terms,
        Err(err) => {
            out.flush()?;
            eprintln!(
                "fatal: could not read file '{}': {}",
                git_path(repo, paths, "BISECT_TERMS").display(),
                crate::external::strerror(&err)
            );
            return Ok(Some(ExitCode::from(128)));
        }
    };
    let mut refs = Vec::new();
    for reference in repo.references()?.all()? {
        let reference = reference.map_err(|e| anyhow::anyhow!("{e}"))?;
        let Ok(full) = reference.name().as_bstr().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some(id) = ref_target(repo, &reference) {
            refs.push((full, id));
        }
    }
    refs.sort();
    for (full, id) in refs.iter().filter(|(full, _)| full.starts_with(&format!("refs/bisect/{bad}"))) {
        let excluded = excludes
            .iter()
            .any(|p| crate::porcelain::log::wildmatch(p.as_bytes(), full.as_bytes()))
            || ref_hidden(hidden, full);
        if !excluded {
            show_rev(out, repo, o, id, Some(full.as_bytes().as_bstr()), None, false)?;
        }
    }
    for (full, id) in refs.iter().filter(|(full, _)| full.starts_with(&format!("refs/bisect/{good}"))) {
        show_rev(out, repo, o, id, Some(full.as_bytes().as_bstr()), None, true)?;
    }
    Ok(None)
}

/// `exclude_hidden_refs()` (`revision.c:1600-1616`) for `--exclude-hidden=<section>`:
/// the section is checked, a second use is refused, and then every configured
/// value is handed to `hide_refs_config()` in callback order. `Ok(Err(code))`
/// is a `die()` whose message is already on stderr.
///
/// `parse_hide_refs_config()` (`refs.c:1688-1708`) keeps `transfer.hideRefs`
/// and `<section>.hideRefs` — no subsection — in the order the configuration
/// lists them, with trailing slashes dropped; a valueless one is
/// `config_error_nonbool()`, which `configset_iter()` turns into a `die()`
/// naming where that entry came from. The callback runs for every key, so a
/// repository's own config alone makes `hidden_refs_configured` true.
fn exclude_hidden_refs(
    out: &mut impl Write,
    repo: &gix::Repository,
    section: &str,
    configured: bool,
) -> Result<std::result::Result<Vec<String>, ExitCode>> {
    let die = |out: &mut dyn Write, message: String| -> Result<std::result::Result<Vec<String>, ExitCode>> {
        out.flush()?;
        eprintln!("fatal: {message}");
        Ok(Err(ExitCode::from(128)))
    };
    if !matches!(section, "fetch" | "receive" | "uploadpack") {
        return die(out, format!("unsupported section for hidden refs: {section}"));
    }
    if configured {
        return die(out, "--exclude-hidden= passed more than once".into());
    }
    match super::receive_pack::hide_ref_patterns_checked(crate::config::walk_config(repo), section) {
        Ok(patterns) => Ok(Ok(patterns)),
        Err(entry) => {
            out.flush()?;
            eprintln!("error: missing value for '{}'", entry.key);
            eprintln!("fatal: {}", entry.origin.die_linenr(&entry.key));
            Ok(Err(ExitCode::from(128)))
        }
    }
}

/// The `ref_is_hidden(strip_namespace(path), path, &exclusions->hidden_refs)` test
/// of `ref_excluded()` (`revision.c:1551-1565`). `strip_namespace()` is `NULL`
/// for a ref outside ``, and the name itself when none is set.
fn ref_hidden(hidden: Option<&[String]>, path: &str) -> bool {
    let Some(patterns) = hidden else {
        return false;
    };
    let stripped = match crate::namespace::from_env() {
        None => Some(path),
        Some(raw) => gix::refs::namespace::expand(raw.as_str())
            .ok()
            .and_then(|ns| path.strip_prefix(ns.as_bstr().to_str().ok()?)),
    };
    super::receive_pack::ref_is_hidden_qualified(patterns, stripped, path)
}

/// `read_bisect_terms()` (`bisect.c:1005-1031`): the first two lines of
/// `BISECT_TERMS`, each read with `strbuf_getline_lf()` — so a missing line is
/// the empty string, not the default — or `bad`/`good` when the file does not
/// exist. Any other failure to read it is the caller's `die_errno()`.
fn read_bisect_terms(repo: &gix::Repository) -> std::io::Result<(String, String)> {
    let text = match std::fs::read(repo.path().join("BISECT_TERMS")) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(("bad".into(), "good".into()));
        }
        Err(err) => return Err(err),
    };
    let mut lines = text.split(|&b| b == b'\n');
    let mut next = || String::from_utf8_lossy(lines.next().unwrap_or_default()).into_owned();
    let bad = next();
    let good = next();
    Ok((bad, good))
}

/// `show_default()` (`builtin/rev-parse.c:205-218`): print the `--default`
/// revision if one is still pending, and say whether it printed. The pending
/// name is dropped either way, and a name that does not resolve is silently not
/// shown.
fn show_default(out: &mut impl Write, repo: &gix::Repository, o: &Opts) -> Result<bool> {
    let Some(name) = o.def.take() else {
        return Ok(false);
    };
    let Some(id) = crate::objname::resolve(repo, &name) else {
        return Ok(false);
    };
    show_rev(out, repo, o, &id, Some(name.as_bytes().as_bstr()), None, false)?;
    Ok(true)
}

/// `show_file()` (`builtin/rev-parse.c:253-266`): a path, `--` or
/// `--end-of-options` is about to be echoed, so the pending `--default` goes out
/// first — even when the filter then keeps the token itself off stdout. Returns
/// whether the token was printed.
///
/// With `output_prefix`, set once `--prefix <dir>` has been seen, the token is
/// printed as `prefix_filename(startup_info->prefix, arg)`. `--` and
/// `--end-of-options` pass `0` (`builtin/rev-parse.c:790`, :1150) and stay bare.
fn show_file(
    out: &mut impl Write,
    repo: &gix::Repository,
    o: &Opts,
    arg: &str,
    output_prefix: bool,
) -> Result<bool> {
    show_default(out, repo, o)?;
    if !o.shows_files() {
        return Ok(false);
    }
    if output_prefix {
        let pfx = crate::setup::startup_prefix(repo);
        show(out, o, crate::setup::prefix_filename(pfx.as_deref(), arg).as_bytes())?;
    } else {
        show(out, o, arg.as_bytes())?;
    }
    Ok(true)
}

/// Render an object id to the hex bytes that current option state calls for:
/// full hex, `core.abbrev`/auto-length (`Some(0)`), or an `n`-char disambiguated
/// prefix. Shared by positional revisions and range endpoints.
fn render_id(repo: &gix::Repository, o: &Opts, id: &ObjectId) -> Result<Vec<u8>> {
    Ok(match o.abbrev {
        None => id.to_string().into_bytes(),
        Some(0) => match id.attach(repo).shorten() {
            Ok(prefix) => prefix.to_string().into_bytes(),
            Err(_) => truncate_hex(id, crate::abbrev::configured_abbrev(repo, id.kind().len_in_hex())),
        },
        Some(n) => {
            let n = n.clamp(4, id.kind().len_in_hex());
            let candidate = gix::odb::store::prefix::disambiguate::Candidate::new(*id, n)?;
            match repo.objects.disambiguate_prefix(candidate)? {
                Some(prefix) => prefix.to_string().into_bytes(),
                None => truncate_hex(id, n),
            }
        }
    })
}

/// Cut a full hex id to `len` without consulting the object database.
///
/// Abbreviation normally asks the odb for the shortest unambiguous prefix, which
/// needs the object to be present. A gitlink names a commit that lives in the
/// submodule's odb, not the parent's, so `HEAD:<submodule>` has nothing local to
/// disambiguate against. git does not fail there and does not widen back to the
/// full hash — `find_unique_abbrev_r()` (object-name.c:900-916) returns early with
/// `len` when `repo_find_cmp_by_hash()` misses, so the id is simply cut at the
/// requested width. Both callers above reproduce that: `--short` cuts at
/// `core.abbrev`, `--short=n` cuts at `n`.
fn truncate_hex(id: &ObjectId, len: usize) -> Vec<u8> {
    let mut hex = id.to_string().into_bytes();
    hex.truncate(len.clamp(4, hex.len()));
    hex
}

/// Expand a range revspec at its position, matching stock git's line order.
///
/// `a..b` prints `b` then `^a`; `a...b` prints `b`, `a`, then `^<merge-base>` for
/// each merge base between the two sides (none is printed when the histories are
/// unrelated).
///
/// `spec` is the argument as typed. `try_difference()` hands each endpoint to
/// `show_rev` with its *name*, so the endpoints of a range answer to
/// `--symbolic`, `--abbrev-ref` and `--symbolic-full-name` exactly as a bare
/// revision does. A merge base has no name and is always an object id.
fn emit_range(
    out: &mut impl Write,
    repo: &gix::Repository,
    o: &Opts,
    range: RangeSpec,
    spec: &str,
) -> Result<()> {
    let (left, right) = endpoint_names(spec);
    match range {
        RangeSpec::Range { from, to } => {
            show_rev(out, repo, o, &to, Some(right.as_bytes().as_bstr()), None, false)?;
            show_rev(out, repo, o, &from, Some(left.as_bytes().as_bstr()), None, true)?;
        }
        RangeSpec::Merge { theirs, ours } => {
            show_rev(out, repo, o, &ours, Some(right.as_bytes().as_bstr()), None, false)?;
            show_rev(out, repo, o, &theirs, Some(left.as_bytes().as_bstr()), None, false)?;
            let bases = repo
                .merge_bases_many(theirs, &[ours])
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            for base in bases {
                // `show_rev(REVERSED, &commit->object.oid, NULL)`
                // (`builtin/rev-parse.c:316-319`): nameless, and subject to
                // `--not` and the `DO_REVS` filter like any other revision.
                show_rev(out, repo, o, &base.detach(), None, None, true)?;
            }
        }
    }
    Ok(())
}

/// Split `a..b` / `a...b` into the two endpoint names `try_difference()` builds,
/// including its defaults: an omitted side is `HEAD`.
fn endpoint_names(spec: &str) -> (&str, &str) {
    let Some(at) = spec.find("..") else {
        return ("HEAD", "HEAD");
    };
    let left = &spec[..at];
    let rest = &spec[at + 2..];
    // `symmetric = (*next == '.')`, and the extra dot belongs to the separator.
    let right = rest.strip_prefix('.').unwrap_or(rest);
    (
        if left.is_empty() { "HEAD" } else { left },
        if right.is_empty() { "HEAD" } else { right },
    )
}

/// git's `dwim_ref`: resolve a bare name to the full ref it designates, then
/// follow symbolic refs so `HEAD` reports the branch it is on. `None` when the
/// name is not a ref at all — which is how `HEAD^` prints nothing under
/// `--symbolic-full-name`.
fn dwim_full_name(repo: &gix::Repository, name: &BStr) -> Option<BString> {
    let name = name.to_str().ok()?;
    // `repo_interpret_branch_name()`'s two prefix rewrites, through
    // `reinterpret()`: `@{-<n>}` becomes the branch that many checkouts ago, and
    // a bare leading `@` becomes `HEAD`, with everything after either of them
    // applying to the rewritten name. Only the `@{-<n>}` half was here, so
    // `git rev-parse --abbrev-ref @@{u}` and `--symbolic-full-name @@{u}` printed
    // nothing at all where stock 2.55.0 names the upstream.
    if let Some(rewritten) = crate::objname::prefix_rewrite(repo, name) {
        return dwim_full_name(repo, BStr::new(rewritten.as_bytes()));
    }
    // `@{u}`/`@{upstream}`/`@{push}`: git's `interpret_branch_name()` resolves
    // these through the branch's configured remote and records the ref it landed
    // on, which is what `--symbolic-full-name` reports. Without this the whole
    // spec looks like "not a ref" and prints nothing at all.
    if let Some((base, direction)) = split_tracking_suffix(name) {
        // `branch = at ? branch_get(name_str) : branch_get(NULL)`, and
        // `branch_get()` maps both `NULL` and `"HEAD"` to the checked-out branch
        // (`remote.c`), so `HEAD@{u}` asks about the same branch `@{u}` does.
        // Looking `HEAD` up as an ordinary ref instead left
        // `git rev-parse --symbolic-full-name HEAD@{u}` — and, through the
        // `@` rewrite above, `@@{u}` — printing nothing where stock names the
        // upstream.
        let branch = if base.is_empty() || base == "HEAD" {
            repo.head_name().ok()??
        } else {
            repo.find_reference(base).ok()?.name().to_owned()
        };
        // `branch_get_upstream()` reads `branch.<name>.merge` directly when
        // `branch.<name>.remote` is `.`: the upstream is a *local* ref and there
        // is no remote-tracking name to map to. Stock 2.55.0 answers
        // `git rev-parse --symbolic-full-name main@{u}` with `refs/heads/side`
        // there; `branch_remote_tracking_ref_name()` has nothing to return.
        if direction == gix::remote::Direction::Fetch {
            return super::branch::upstream_name(repo, branch.as_bstr());
        }
        return repo
            .branch_remote_tracking_ref_name(branch.as_ref(), direction)
            .and_then(std::result::Result::ok)
            .map(|r| r.as_bstr().to_owned());
    }
    if name == "HEAD" || name == "@" {
        return Some(match repo.head_name().ok()? {
            Some(referent) => referent.as_bstr().to_owned(),
            // Detached: HEAD designates itself.
            None => BString::from("HEAD"),
        });
    }

    // `expand_ref()`'s `*ref` (refs.c:822-826): what the first rule that
    // resolves under `RESOLVE_REF_READING` resolved *to*. A dangling symref or a
    // broken loose file is NULL there and the walk goes on, so a dangling
    // `refs/tags/x` leaves `--symbolic-full-name x` naming `refs/heads/x`; gix's
    // own DWIM stopped at the tag and printed nothing.
    for rule in [
        name.to_owned(),
        format!("refs/{name}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
        format!("refs/remotes/{name}"),
        format!("refs/remotes/{name}/HEAD"),
    ] {
        // Each rule is read by its exact name, as in `dwim_ref_matches()`.
        let Ok(full) = gix::refs::FullName::try_from_onelevel(rule.as_str()) else {
            continue;
        };
        let Ok(Some(r)) = repo.refs.try_find_exact(full.as_ref()) else {
            continue;
        };
        let resolved = match r.target.to_ref() {
            TargetRef::Object(_) => Some(rule),
            TargetRef::Symbolic(full) => resolve_symref_chain(repo, full.as_bstr()),
        };
        if let Some(resolved) = resolved {
            return Some(resolved.into());
        }
    }
    None
}

/// Split `<branch>@{upstream}` / `@{push}` into the branch part (empty for the
/// current one) and the direction the suffix asks about.
///
/// git accepts `@{u}` and `@{upstream}` case-insensitively, and `@{push}` the
/// same way; anything else after `@{` is a reflog or date spec, which names no
/// ref of its own.
fn split_tracking_suffix(name: &str) -> Option<(&str, gix::remote::Direction)> {
    let at = name.rfind("@{")?;
    if !name.ends_with('}') {
        return None;
    }
    let suffix = &name[at + 2..name.len() - 1];
    let direction = if suffix.eq_ignore_ascii_case("u") || suffix.eq_ignore_ascii_case("upstream") {
        gix::remote::Direction::Fetch
    } else if suffix.eq_ignore_ascii_case("push") {
        gix::remote::Direction::Push
    } else {
        return None;
    };
    Some((&name[..at], direction))
}

/// Walk a ref namespace the way `--all`, `--branches[=<glob>]`,
/// `--tags[=<glob>]`, `--remotes[=<glob>]` and `--glob=<glob>` do.
///
/// The selection rule — pattern construction, `wildmatch(…, 0)` against the
/// *whole* refname, trimming after the match, then `ref_excluded()` against the
/// *trimmed* name — is `refs_for_each_ref_ext()` and is shared with the revision
/// walkers through [`crate::porcelain::log::RefSelection`]. The trim is why
/// `git rev-parse --exclude=side --branches` drops `side` while
/// `--exclude=refs/heads/side --branches` drops nothing: the callback never sees
/// the `refs/heads/` half.
///
/// Entries are ordered by full ref name and are *not* peeled: `--tags` reports an
/// annotated tag's own object id, matching stock git. `--all` here is
/// `refs_for_each_ref()`, which — unlike revision.c's `--all` — does not add
/// `HEAD`.
fn collect_refs(
    repo: &gix::Repository,
    selection: &crate::porcelain::log::RefSelection,
) -> Result<Vec<(BString, BString, ObjectId)>> {
    let mut refs = Vec::new();
    for reference in repo.references()?.all()? {
        let reference = match crate::fatal::ref_walk_entry(reference)? {
            crate::fatal::RefWalkEntry::Ref(r) => r,
            // The iteration yields a ref that would not parse with a null id, and
            // `show_rev()` prints it like any other.
            crate::fatal::RefWalkEntry::Broken(name) => {
                let Some(echo) = selection.selects(&name) else { continue };
                refs.push((
                    BString::from(echo.as_bytes()),
                    BString::from(name.as_bytes()),
                    ObjectId::null(repo.object_hash()),
                ));
                continue;
            }
            crate::fatal::RefWalkEntry::Omitted => continue,
        };
        let full = reference.name().as_bstr().to_owned();
        let Some(full_str) = full.to_str().ok() else { continue };
        let Some(echo) = selection.selects(full_str) else { continue };
        let echo = BString::from(echo.as_bytes());
        let Some(id) = ref_target(repo, &reference) else {
            continue;
        };
        refs.push((echo, full, id));
    }
    refs.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(refs)
}

/// The object a ref points at, following symbolic refs but never peeling tags.
///
/// Deliberately avoids `Reference::id()`, which panics on a symbolic target.
fn ref_target(repo: &gix::Repository, reference: &gix::Reference<'_>) -> Option<ObjectId> {
    let mut current = match reference.target() {
        TargetRef::Object(id) => return Some(id.to_owned()),
        TargetRef::Symbolic(target) => target.as_bstr().to_owned(),
    };
    for _ in 0..16 {
        let next = repo.find_reference(current.as_bstr()).ok()?;
        match next.target() {
            TargetRef::Object(id) => return Some(id.to_owned()),
            TargetRef::Symbolic(target) => current = target.as_bstr().to_owned(),
        }
    }
    None
}

/// `show()` (`builtin/rev-parse.c:117-133`), the printer for revisions, echoed
/// flags and paths. Under `--sq` the value is single-quoted with each `'` spelled
/// `'\''`, followed by a space and no newline — the whole run is one shell line
/// that never gets a terminating newline. The query options (`--git-dir`,
/// `--show-toplevel`, …) `puts()` directly and go through [`emit`] instead.
fn show(out: &mut impl Write, o: &Opts, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    if !o.sq {
        return emit(out, bytes);
    }
    out.write_all(b"'")?;
    for &ch in bytes.as_ref() {
        if ch == b'\'' {
            out.write_all(b"'\\'")?;
        }
        out.write_all(&[ch])?;
    }
    out.write_all(b"' ")
}

/// Ref names and paths are bytes, not necessarily UTF-8, so output goes out raw.
fn emit(out: &mut impl Write, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    out.write_all(bytes.as_ref())?;
    out.write_all(b"\n")
}

// ---------------------------------------------------------------------------
// Options that print at their position (builtin/rev-parse.c:757-1122)
// ---------------------------------------------------------------------------

/// What [`positional_option`] made of an argument.
enum Positional {
    /// Not one of the options this function answers; the option table gets it.
    NotMine,
    /// Answered; the scan moves to the next argument.
    Consumed,
    /// Answered, and the option also ate `argv[++i]`.
    ConsumedValue,
    /// git `die()`d; the message is on stderr and the scan stops at 128.
    Fatal,
}

/// The `builtin/rev-parse.c` options that print (or die) at their position and
/// need more than the flag table to do it: the two that run before repository
/// setup, the two that consume `argv[++i]`, `--path-format=`, `--disambiguate=`,
/// the four date rewrites, and `--shared-index-path`.
fn positional_option(
    out: &mut impl Write,
    repo: &gix::Repository,
    paths: &mut PathCtx,
    o: &mut Opts,
    arg: &str,
    next: Option<&String>,
) -> Result<Positional> {
    // ```c
    // if (!strcmp(arg, "--local-env-vars")) {
    //         int i;
    //         for (i = 0; local_repo_env[i]; i++)
    //                 printf("%s\n", local_repo_env[i]);
    //         continue;
    // }
    // ```
    // (`builtin/rev-parse.c:758-763`.)
    if arg == "--local-env-vars" {
        print_local_env_vars(out)?;
        return Ok(Positional::Consumed);
    }
    // `--output-object-format[=<algo>]` names the hash the ids are *printed* in.
    // The bare spelling is a `die()` of its own — it does not reach for
    // `argv[++i]`, so `rev-parse --output-object-format sha1 HEAD` is the same
    // failure as `rev-parse --output-object-format`.
    if arg == "--output-object-format" {
        out.flush()?;
        eprintln!("fatal: no object format specified");
        return Ok(Positional::Fatal);
    }
    // `storage` is whatever the repository already stores, and is always
    // accepted. Any other spelling has to name an algorithm the repository can
    // actually render, which — with no `extensions.compatObjectFormat` to convert
    // through — means its own: measured against stock 2.55.0, a sha1 repository
    // takes `sha1` and `storage` and answers `fatal: unsupported object format:
    // sha256` for the other algorithm, while a sha256 repository is the mirror
    // image of that. The comparison is case-sensitive there too (`SHA1` is
    // rejected), which falls out of comparing against the algorithm's own name.
    //
    // Accepting it is the whole of the work: the ids this port prints are the
    // ones it stores, so an output format equal to the storage format is a no-op.
    if let Some(format) = arg.strip_prefix("--output-object-format=") {
        if format != "storage" && format != repo.object_hash().to_string() {
            out.flush()?;
            eprintln!("fatal: unsupported object format: {format}");
            return Ok(Positional::Fatal);
        }
        return Ok(Positional::Consumed);
    }
    // ```c
    // if (!strcmp(arg, "--resolve-git-dir")) {
    //         const char *gitdir = argv[++i];
    //         if (!gitdir)
    //                 die(_("--resolve-git-dir requires an argument"));
    //         gitdir = resolve_gitdir(gitdir);
    //         if (!gitdir)
    //                 die(_("not a gitdir '%s'"), argv[i]);
    //         puts(gitdir);
    //         continue;
    // }
    // ```
    // (`builtin/rev-parse.c:764-773`.)
    if arg == "--resolve-git-dir" {
        let Some(dir) = next else {
            out.flush()?;
            eprintln!("fatal: --resolve-git-dir requires an argument");
            return Ok(Positional::Fatal);
        };
        out.flush()?;
        if !print_resolved_git_dir(out, dir)? {
            return Ok(Positional::Fatal);
        }
        return Ok(Positional::ConsumedValue);
    }
    // ```c
    // if (!strcmp(arg, "--git-path")) {
    //         if (!argv[i + 1])
    //                 die(_("--git-path requires an argument"));
    //         print_path(repo_git_path_replace(the_repository, &buf, "%s", argv[i + 1]),
    //                    prefix, format, DEFAULT_RELATIVE_IF_SHARED);
    //         i++;
    //         continue;
    // }
    // ```
    // (`builtin/rev-parse.c:796-805`.) `--git-path=<name>` is *not* this option —
    // the test is a whole-string compare — so it falls through and is echoed.
    if arg == "--git-path" {
        let Some(name) = next else {
            out.flush()?;
            eprintln!("fatal: --git-path requires an argument");
            return Ok(Positional::Fatal);
        };
        let path = git_path(repo, paths, name);
        print_path(out, paths, &path, o.format, DefaultType::RelativeIfShared)?;
        return Ok(Positional::ConsumedValue);
    }
    // ```c
    // if (!strcmp(arg,"-n")) {
    //         if (++i >= argc)
    //                 die(_("-n requires an argument"));
    //         if ((filter & DO_FLAGS) && (filter & DO_REVS)) {
    //                 show(arg);
    //                 show(argv[i]);
    //         }
    //         continue;
    // }
    // if (starts_with(arg, "-n")) {
    //         if ((filter & DO_FLAGS) && (filter & DO_REVS))
    //                 show(arg);
    //         continue;
    // }
    // ```
    // (`builtin/rev-parse.c:799-811`.) The revision walk's `-n <count>`: echoed
    // as a flag pair, never resolved, so the count is not a revision.
    if arg.starts_with("-n") {
        let shown = o.filter & DO_FLAGS != 0 && o.filter & DO_REVS != 0;
        if arg != "-n" {
            if shown {
                show(out, o, arg)?;
            }
            return Ok(Positional::Consumed);
        }
        let Some(count) = next else {
            out.flush()?;
            eprintln!("fatal: -n requires an argument");
            return Ok(Positional::Fatal);
        };
        if shown {
            show(out, o, arg)?;
            show(out, o, count)?;
        }
        return Ok(Positional::ConsumedValue);
    }
    // ```c
    // if (!strcmp(arg, "--prefix")) {
    //         prefix = argv[++i];
    //         if (!prefix)
    //                 die(_("--prefix requires an argument"));
    //         startup_info->prefix = prefix;
    //         output_prefix = 1;
    //         continue;
    // }
    // ```
    // (`builtin/rev-parse.c:838-845`.) Both the local `prefix` — which
    // `print_path()`, `--show-prefix` and `--show-cdup` read — and the global
    // one — which `show_file()`, `check_filename()` and `resolve_relative_path()`
    // read — are replaced. `--prefix=<dir>` is not this option (a whole-string
    // compare) and is echoed as an unknown flag.
    if arg == "--prefix" {
        let Some(given) = next else {
            out.flush()?;
            eprintln!("fatal: --prefix requires an argument");
            return Ok(Positional::Fatal);
        };
        crate::setup::set_startup_prefix(given);
        paths.prefix = Some(given.clone());
        o.output_prefix = true;
        return Ok(Positional::ConsumedValue);
    }
    // ```c
    // if (!strcmp(arg, "--default")) {
    //         def = argv[++i];
    //         if (!def)
    //                 die(_("--default requires an argument"));
    //         continue;
    // }
    // ```
    // (`builtin/rev-parse.c:832-837`.) Only recorded here; [`show_default`]
    // prints it later, if no revision has been shown by then.
    if arg == "--default" {
        let Some(rev) = next else {
            out.flush()?;
            eprintln!("fatal: --default requires an argument");
            return Ok(Positional::Fatal);
        };
        o.def.replace(Some(rev.clone()));
        return Ok(Positional::ConsumedValue);
    }
    // ```c
    // if (opt_with_value(arg, "--path-format", &arg)) {
    //         if (!arg)
    //                 die(_("--path-format requires an argument"));
    //         if (!strcmp(arg, "absolute")) {
    //                 format = FORMAT_CANONICAL;
    //         } else if (!strcmp(arg, "relative")) {
    //                 format = FORMAT_RELATIVE;
    //         } else {
    //                 die(_("unknown argument to --path-format: %s"), arg);
    //         }
    //         continue;
    // }
    // ```
    // (`builtin/rev-parse.c:820-831`.) `opt_with_value()` accepts the bare spelling
    // with a NULL value, which is the `requires an argument` arm; `--path-format=`
    // with an empty value is the `unknown argument` one.
    if arg == "--path-format" {
        out.flush()?;
        eprintln!("fatal: --path-format requires an argument");
        return Ok(Positional::Fatal);
    }
    if let Some(mode) = arg.strip_prefix("--path-format=") {
        o.format = match mode {
            "absolute" => Format::Canonical,
            "relative" => Format::Relative,
            _ => {
                out.flush()?;
                eprintln!("fatal: unknown argument to --path-format: {mode}");
                return Ok(Positional::Fatal);
            }
        };
        return Ok(Positional::Consumed);
    }
    // ```c
    // if (skip_prefix(arg, "--disambiguate=", &arg)) {
    //         repo_for_each_abbrev(the_repository, arg, the_hash_algo, show_abbrev, NULL);
    //         continue;
    // }
    // ```
    // (`builtin/rev-parse.c:938-942`.) `show_abbrev()` is `show_rev(NORMAL, oid, NULL)`,
    // so the listing obeys whatever display options are in effect at this position —
    // and `--verify` counts every match as a revision, which is what makes
    // `git rev-parse --short --disambiguate=<prefix>` print one and then die.
    if let Some(prefix) = arg.strip_prefix("--disambiguate=") {
        for id in for_each_abbrev(repo, prefix) {
            show_rev(out, repo, o, &id, None, None, false)?;
        }
        return Ok(Positional::Consumed);
    }
    // ```c
    // if (!strcmp(arg, "--shared-index-path")) {
    //         if (repo_read_index(the_repository) < 0)
    //                 die(_("Could not read the index"));
    //         if (the_repository->index->split_index) {
    //                 const struct object_id *oid = &the_repository->index->split_index->base_oid;
    //                 const char *path = repo_git_path_replace(the_repository, &buf,
    //                                                          "sharedindex.%s", oid_to_hex(oid));
    //                 print_path(path, prefix, format, DEFAULT_RELATIVE);
    //         }
    //         continue;
    // }
    // ```
    // (`builtin/rev-parse.c:1097-1106`.) An index that is not a split index prints
    // *nothing at all* — not an empty line — and still exits 0.
    if arg == "--shared-index-path" {
        if let Some(base) = shared_index_base(repo) {
            let path = git_path(repo, paths, &format!("sharedindex.{base}"));
            print_path(out, paths, &path, o.format, DefaultType::Relative)?;
        }
        return Ok(Positional::Consumed);
    }
    // ```c
    // if (skip_prefix(arg, "--since=", &arg)) { show_datestring("--max-age=", arg); continue; }
    // if (skip_prefix(arg, "--after=", &arg)) { show_datestring("--max-age=", arg); continue; }
    // if (skip_prefix(arg, "--before=", &arg)) { show_datestring("--min-age=", arg); continue; }
    // if (skip_prefix(arg, "--until=", &arg)) { show_datestring("--min-age=", arg); continue; }
    // ```
    // (`builtin/rev-parse.c:1107-1122`.)
    for (opt, flag) in [
        ("--since=", "--max-age="),
        ("--after=", "--max-age="),
        ("--before=", "--min-age="),
        ("--until=", "--min-age="),
    ] {
        if let Some(value) = arg.strip_prefix(opt) {
            show_datestring(out, o, flag, value)?;
            return Ok(Positional::Consumed);
        }
    }
    Ok(Positional::NotMine)
}

/// ```c
/// static void show_datestring(const char *flag, const char *datestr)
/// {
///         char *buffer;
///
///         /* date handling requires both flags and revs */
///         if ((filter & (DO_FLAGS | DO_REVS)) != (DO_FLAGS | DO_REVS))
///                 return;
///         buffer = xstrfmt("%s%"PRItime, flag, approxidate(datestr));
///         show(buffer);
///         free(buffer);
/// }
/// ```
///
/// (`builtin/rev-parse.c:241-251`.) `approxidate()` — not `approxidate_careful()` —
/// so a string it cannot read is silently "now" rather than an error:
/// `--since=bogusdate` prints the current epoch second. `--verify`/`--short`
/// clear `DO_FLAGS` and `--no-revs` clears `DO_REVS`; either makes the rewrite
/// disappear.
fn show_datestring(out: &mut impl Write, o: &Opts, flag: &str, datestr: &str) -> Result<()> {
    if o.filter & (DO_FLAGS | DO_REVS) != DO_FLAGS | DO_REVS {
        return Ok(());
    }
    // `PRItime` is `PRIuMAX`: `timestamp_t` is unsigned, so a date before the
    // epoch (`100.years.ago`) prints as its two's-complement wrap.
    let when = crate::date::approxidate(datestr) as u64;
    show(out, o, format!("{flag}{when}").as_bytes())?;
    Ok(())
}

/// `local_repo_env[]` (`environment.c:101-118`): the repository-local environment
/// variables. `--local-env-vars` prints them, and `prepare_submodule_repo_env()`
/// clears exactly this set before running a command against a *different*
/// repository — see [`WithoutLocalRepoEnv`].
const LOCAL_REPO_ENV: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// `prepare_submodule_repo_env()` (`submodule.c:189-206`) for an in-process reader.
///
/// git asks its questions about another repository by *spawning* a child, and the
/// child's environment has every `local_repo_env[]` entry cleared — otherwise this
/// repository's `$GIT_DIR` and `$GIT_WORK_TREE` would follow the command into a
/// repository they do not describe. Reading that other repository in-process needs
/// the same isolation: `gix`'s open path resolves `core.worktree` through a config
/// layer that `$GIT_WORK_TREE` overrides, so without this the superproject one
/// directory up came back wearing *this* repository's work tree.
///
/// The variables are restored on drop, including on an early return.
struct WithoutLocalRepoEnv(Vec<(&'static str, std::ffi::OsString)>);

impl WithoutLocalRepoEnv {
    fn new() -> Self {
        let saved: Vec<_> = LOCAL_REPO_ENV
            .iter()
            .filter_map(|name| std::env::var_os(name).map(|value| (*name, value)))
            .collect();
        for (name, _) in &saved {
            std::env::remove_var(name);
        }
        WithoutLocalRepoEnv(saved)
    }
}

impl Drop for WithoutLocalRepoEnv {
    fn drop(&mut self) {
        for (name, value) in &self.0 {
            std::env::set_var(name, value);
        }
    }
}

/// `--local-env-vars`: [`LOCAL_REPO_ENV`] one per line, in the array's order rather
/// than alphabetically.
fn print_local_env_vars(out: &mut impl Write) -> Result<()> {
    for name in LOCAL_REPO_ENV {
        writeln!(out, "{name}")?;
    }
    Ok(())
}

/// ```c
/// const char *resolve_gitdir_gently(const char *suspect, int *return_error_code)
/// {
///         if (is_git_directory(suspect))
///                 return suspect;
///         return read_gitfile_gently(suspect, return_error_code);
/// }
/// ```
///
/// (`setup.c:2169-2174`.) A real git directory answers with the string it was
/// *given*, unchanged — no realpath, no absolutization. A `.git` file answers with
/// the `gitdir: <path>` it points at. Anything else is
/// `fatal: not a gitdir '<path>'`; the `bool` is `false` there.
fn print_resolved_git_dir(out: &mut impl Write, suspect: &str) -> Result<bool> {
    let path = std::path::Path::new(suspect);
    if is_git_directory(path) {
        writeln!(out, "{suspect}")?;
        return Ok(true);
    }
    // `resolve_gitdir()` is `resolve_gitdir_gently(path, NULL)`, and the `NULL`
    // makes `read_gitfile_gently()` *die* on six of its eight outcomes rather than
    // report "no gitfile" (`setup.c:920-940`). So a regular file that is not a
    // gitfile ends at `invalid gitfile format:` here, and only the two outcomes
    // that mean "there is nothing gitfile-shaped at this path" — it does not exist,
    // or it is not a regular file — reach rev-parse's own `not a gitdir '%s'`.
    match read_gitfile_gently(path) {
        Ok(Some(target)) => {
            out.write_all(target.as_os_str().as_encoded_bytes())?;
            out.write_all(b"\n")?;
            Ok(true)
        }
        Ok(None) => {
            out.flush()?;
            eprintln!("fatal: not a gitdir '{suspect}'");
            Ok(false)
        }
        Err(err) => {
            out.flush()?;
            eprintln!("fatal: {}", gitfile_error_message(path, err));
            Ok(false)
        }
    }
}

/// `is_git_directory()` and `read_gitfile_gently()` (setup.c:415-453, 956-1035) live
/// in [`gix::discover::setup`], where the submodule probe of a gitlink reaches them too.
pub(crate) use gix::discover::setup::{gitfile_error_message, is_git_directory, read_gitfile_gently, GitfileError};

/// ```c
/// if (!starts_with(buf, "gitdir: "))
///         error_code = READ_GITFILE_ERR_INVALID_FORMAT;
/// …
/// if (!is_absolute_path(dir) && (slash = strrchr(path, '/')))
///         dir = xstrfmt("%.*s%.*s", …);   /* relative to the gitfile's directory */
/// if (!is_git_directory(dir))
///         error_code = READ_GITFILE_ERR_NOT_A_REPO;
/// strbuf_realpath(&realpath, dir, 1);
/// ```
///
/// (`setup.c:956-1035`.) The prefix is `gitdir: ` *with* the space, the target is
/// resolved against the gitfile's own directory when it is relative, and the answer
/// is the symlink-resolved absolute path rather than the stored text.
fn read_gitfile(file: &std::path::Path) -> Option<std::path::PathBuf> {
    read_gitfile_gently(file).ok().flatten()
}

// ---------------------------------------------------------------------------
// `repo_git_path()` (path.c:418-465) and `print_path()` (builtin/rev-parse.c:656)
// ---------------------------------------------------------------------------

/// git's `enum format_type` (`builtin/rev-parse.c:636-643`), set by `--path-format`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    /// `FORMAT_DEFAULT`: whatever the individual option's `default_type` asks for.
    Default,
    /// `FORMAT_RELATIVE`: relative to the directory the command was run in.
    Relative,
    /// `FORMAT_CANONICAL`: symlink-resolved and absolute.
    Canonical,
}

/// git's `enum default_type` (`builtin/rev-parse.c:645-654`): what an option asks
/// for when `--path-format` has not overridden it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DefaultType {
    /// `DEFAULT_RELATIVE`.
    Relative,
    /// `DEFAULT_RELATIVE_IF_SHARED`: relative only when the two paths share a root,
    /// which for a *relative* stored path means "print it as it stands".
    RelativeIfShared,
    /// `DEFAULT_CANONICAL`. Reached in git only from `--git-dir`'s "build
    /// `<cwd>/.git` and canonicalize it" fallback, which [`git_dir_display`]
    /// answers directly — so no caller here selects it.
    #[allow(dead_code)]
    Canonical,
    /// `DEFAULT_UNMODIFIED`: `puts(path)`.
    Unmodified,
}

/// git's `prefix` and the directory it is measured from: everything `print_path()`
/// reads out of the setup that this port does not perform.
///
/// git has chdir'd to [`PathCtx::root`] by the time any of these options print, and
/// `prefix` is the slash-terminated path from there back down to the directory the
/// user typed the command in — `NULL` when those are the same directory. A relative
/// path (`.git`, `.git/HEAD`) is therefore resolved against `root`, never against
/// the process's own working directory.
struct PathCtx {
    /// git's working directory after `setup_git_directory()`: the top of the work
    /// tree, or the git directory itself when there is no work tree to stand in.
    root: std::path::PathBuf,
    /// git's `prefix`, slash-terminated, or `None` when the command was already run
    /// at `root`.
    prefix: Option<String>,
    /// `repo->different_commondir`, which is what `print_path()`'s
    /// `DEFAULT_RELATIVE_IF_SHARED` reads — see [`different_commondir`].
    different_commondir: bool,
}

impl PathCtx {
    fn new(repo: &gix::Repository) -> PathCtx {
        // `setup_git_directory()` only climbs to the top of the work tree when the
        // cwd is *inside* it; standing in the git directory of a non-bare repository
        // leaves it there, which is why `--git-dir` answers `.` from inside `.git`.
        // Below the git directory it does not stay there either: the GIT_DIR_BARE
        // discovery chdir()s back to the cwd it started from and stores the git
        // directory as an absolute path (`setup.c:1303-1308`, "cannot come back to
        // cwd"), so `xgetcwd()` in `format_path()` (`path.c:1603-1604`) is the
        // directory the command was typed in, and `--path-format=relative
        // --git-dir` from `.git/refs` is `../`. At the git directory itself the two
        // are the same directory.
        let root = match repo.workdir() {
            Some(wd) if !is_inside_git_dir(repo) => absolute(wd),
            _ => setup_cwd(),
        };
        // git's `prefix` is the path down from the top of the WORK TREE, and
        // nothing else: `setup_git_directory_gently_1()` sets the work tree to
        // NULL when the cwd is inside the git directory and returns no prefix at
        // all, which is why `--show-prefix` is empty from inside `.git`. Measuring
        // the cwd against `root` here instead would hand `print_path` a prefix
        // like `refs/heads/` in exactly that case, and `--git-common-dir` — the
        // one query rendered with `DEFAULT_RELATIVE_IF_SHARED` — would answer
        // `../../.` where git answers the absolute common directory.
        let in_work_tree = repo.workdir().is_some() && !is_inside_git_dir(repo);
        let prefix = in_work_tree
            .then(|| std::env::current_dir().ok())
            .flatten()
            .and_then(|c| std::fs::canonicalize(c).ok())
            .and_then(|cwd| cwd.strip_prefix(&root).ok().map(std::path::Path::to_path_buf))
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(|rel| format!("{}/", rel.display()));
        PathCtx { root, prefix, different_commondir: different_commondir(repo) }
    }
}

/// ```c
/// static void print_path(const char *path, const char *prefix,
///                        enum format_type format, enum default_type def)
/// {
///         if (format == FORMAT_DEFAULT) {
///                 switch (def) {
///                 case DEFAULT_RELATIVE:           fmt = PATH_FORMAT_RELATIVE; break;
///                 case DEFAULT_RELATIVE_IF_SHARED: fmt = PATH_FORMAT_RELATIVE_IF_SHARED; break;
///                 case DEFAULT_CANONICAL:          fmt = PATH_FORMAT_CANONICAL; break;
///                 case DEFAULT_UNMODIFIED:
///                 default:                         fmt = PATH_FORMAT_UNMODIFIED; break;
///                 }
///         } else {
///                 switch (format) {
///                 case FORMAT_RELATIVE:  fmt = PATH_FORMAT_RELATIVE; break;
///                 case FORMAT_CANONICAL: fmt = PATH_FORMAT_CANONICAL; break;
///                 default:               fmt = PATH_FORMAT_UNMODIFIED; break;
///                 }
///         }
///         format_path(&sb, path, prefix, fmt);
///         puts(sb.buf);
/// }
/// ```
///
/// (`builtin/rev-parse.c:656-696`, v2.56.0.) 2.56 moved the rendering into
/// `format_path()` (`path.c:1582`) so `git repo info` shares it; it is
/// [`crate::path::format_path`] here, measured from [`PathCtx::root`].
///
/// `PATH_FORMAT_RELATIVE_IF_SHARED` is the only format that can see a NULL
/// `prefix`, and there a NULL prefix makes `relative_path()` return its input
/// unchanged — which is how a stored `.git` prints as `.git`.
fn print_path(
    out: &mut impl Write,
    ctx: &PathCtx,
    path: &std::path::Path,
    format: Format,
    def: DefaultType,
) -> Result<()> {
    use crate::path::PathFormat;
    let fmt = match (format, def) {
        (Format::Default, DefaultType::Relative) => PathFormat::Relative,
        (Format::Default, DefaultType::RelativeIfShared) => PathFormat::RelativeIfShared,
        (Format::Default, DefaultType::Canonical) => PathFormat::Canonical,
        (Format::Default, DefaultType::Unmodified) => PathFormat::Unmodified,
        (Format::Relative, _) => PathFormat::Relative,
        (Format::Canonical, _) => PathFormat::Canonical,
    };
    // `DEFAULT_RELATIVE_IF_SHARED` relativizes only when the common directory
    // *is* the git directory — a linked worktree's, or one named by
    // `$GIT_COMMON_DIR`, is printed as it stands. Measured against stock git:
    // from a subdirectory of a plain checkout `--git-common-dir` is `../.git` and
    // `--git-path HEAD` is `../.git/HEAD`, while the same two in a linked
    // worktree's subdirectory are the absolute paths. git gets there because the
    // stored common directory is absolute in that case and shares no root with
    // the relative prefix; withholding the prefix gives `relative_path()` the
    // same nothing-to-measure-against answer.
    //
    // Both operands otherwise go to `relative_path()` exactly as git holds them:
    // the *stored* git-directory string on one side (see [`repo_gitdir_string`])
    // and git's own `prefix` on the other. That is what `have_same_root()`
    // (`path.c:926-934`) is deciding on, and it is why the answer flips with how
    // the repository was addressed: a discovered `.git` is the relative string
    // `.git`, shares a root with the relative prefix `sub/`, and comes out
    // `../.git`, while a `$GIT_DIR` that `set_git_dir(gitdirenv, 1)` realpath'd
    // is absolute, shares no root with a relative prefix, and is handed back whole.
    let prefix = match fmt == PathFormat::RelativeIfShared && ctx.different_commondir {
        true => None,
        false => ctx.prefix.as_deref(),
    };
    out.write_all(&crate::path::format_path(path, prefix, fmt, &ctx.root))?;
    out.write_all(b"\n")?;
    Ok(())
}

/// ```c
/// static void repo_git_pathv(struct repository *repo, const struct worktree *wt,
///                            struct strbuf *buf, const char *fmt, va_list args)
/// {
///         int gitdir_len;
///         strbuf_worktree_gitdir(buf, repo, wt);
///         if (buf->len && !is_dir_sep(buf->buf[buf->len - 1]))
///                 strbuf_addch(buf, '/');
///         gitdir_len = buf->len;
///         strbuf_vaddf(buf, fmt, args);
///         if (!wt)
///                 adjust_git_path(repo, buf, gitdir_len);
///         strbuf_cleanup_path(buf);
/// }
/// ```
///
/// (`path.c:418-431`.) The base is `repo->gitdir` — the *string* setup left there,
/// not a canonical path, which is why `--git-path HEAD` answers `.git/HEAD` in a
/// plain checkout, `HEAD` in a bare repository (where the gitdir is `.` and
/// `cleanup_path()` strips the `./`), and an absolute path in a linked worktree.
fn git_path(repo: &gix::Repository, ctx: &PathCtx, name: &str) -> std::path::PathBuf {
    let gitdir = repo_gitdir_string(repo, ctx);
    let mut buf = format!("{}", gitdir.display());
    if !buf.is_empty() && !buf.ends_with('/') {
        buf.push('/');
    }
    let gitdir_len = buf.len();
    buf.push_str(name);
    adjust_git_path(repo, ctx, &mut buf, gitdir_len);
    // `cleanup_path()` (path.c:42-50): a leading `./` and the slashes right behind
    // it are dropped, which is what turns the bare repository's `./HEAD` into `HEAD`.
    if let Some(rest) = buf.strip_prefix("./") {
        buf = rest.trim_start_matches('/').to_string();
    }
    std::path::PathBuf::from(buf)
}

/// The string `setup_git_directory()` leaves in `repo->gitdir`.
///
/// git does not store a canonical path there; it stores whatever the setup arm it
/// took was handed, and `--git-dir`/`--git-common-dir`/`--git-path` all print that
/// string. The three arms (`setup.c:1170-1330`):
///
/// | arm | string |
/// |---|---|
/// | `setup_explicit_git_dir()` — `$GIT_DIR` set, which is where `git.c` also puts `--git-dir` | `$GIT_DIR` verbatim, or the gitfile's target; realpath'd only when the cwd is *inside* the work tree |
/// | `setup_discovered_git_dir()` — a `.git` found by walking up | `.git` when the cwd is the directory it was found in, else the realpath |
/// | `setup_bare_git_dir()` — the cwd, or an ancestor, *is* a git directory | `.` when the cwd is that directory, else its absolute path |
///
/// The distinction is observable everywhere: `git --git-dir=../.git rev-parse
/// --git-common-dir` from a subdirectory answers `../.git`, and with
/// `GIT_WORK_TREE` pointing elsewhere `git rev-parse --git-dir` answers `.git`
/// rather than the absolute path, because the cwd is then *outside* the work tree
/// and `set_git_dir()` is called with `make_realpath = 0`.
fn gitdir_string(repo: &gix::Repository, ctx: &PathCtx) -> std::path::PathBuf {
    match std::env::var_os("GIT_DIR") {
        // With `$GIT_DIR` set the field and the variable agree (see below).
        Some(_) => repo_get_git_dir(repo),
        None => discovered_gitdir_string(repo, &setup_cwd(), Some(ctx.prefix.is_some())),
    }
}

/// The string that is actually in `repo->gitdir`, which `--git-common-dir` and
/// `--git-path` print and `--git-dir` does **not**.
///
/// `--git-dir` never reads the field: it prints `$GIT_DIR`, else `.git` when there
/// is no prefix, else `<cwd>/.git` (`builtin/rev-parse.c:1037-1070`) — and that
/// last fallback is why a plain checkout answers an absolute path from a
/// subdirectory. The field itself is set only where `set_git_dir()` is called, and
/// `setup_discovered_git_dir()` skips the call for the ordinary case:
///
/// ```c
/// set_git_work_tree(repo, ".");
/// if (strcmp(gitdir, DEFAULT_GIT_DIR_ENVIRONMENT))
///         set_git_dir(repo, gitdir, 0);
/// ```
///
/// (`setup.c:1238-1241`) — `gitdir` *is* `.git` there, so the field keeps its
/// default `.git` however far the walk had to climb. That relative string is what
/// makes `--git-common-dir` answer `../.git` from a subdirectory while `--git-dir`
/// answers the absolute path in the very same invocation.
///
/// Everywhere else `set_git_dir()` does run, and it re-exports its result through
/// `setenv(GIT_DIR_ENVIRONMENT, repo->gitdir, 1)`, so the field and `$GIT_DIR`
/// agree and [`gitdir_string`]'s rules describe both.
fn repo_gitdir_string(repo: &gix::Repository, _ctx: &PathCtx) -> std::path::PathBuf {
    repo_get_git_dir(repo)
}

/// `repo_get_git_dir(the_repository)`: the `repo->gitdir` string described
/// above, shared with the commands outside rev-parse — `.` when the cwd is a
/// bare repository's own directory.
pub(crate) fn repo_get_git_dir(repo: &gix::Repository) -> std::path::PathBuf {
    let cwd = setup_cwd();
    match std::env::var_os("GIT_DIR") {
        Some(env) => {
            let env = std::path::PathBuf::from(env);
            // `read_gitfile()` replaces a `gitdir: <path>` file with the
            // symlink-resolved directory it names (`setup.c:1176-1180`).
            let stored = read_gitfile(&env).unwrap_or(env);
            explicit_gitdir_string(repo, stored, &cwd)
        }
        None => discovered_gitdir_string(repo, &cwd, None),
    }
}

/// git's `cwd` for setup: `strbuf_getcwd()`, symlink-resolved by the kernel.
fn setup_cwd() -> std::path::PathBuf {
    std::env::current_dir().map(|c| absolute(&c)).unwrap_or_default()
}

/// The tail of `setup_explicit_git_dir()` (`setup.c:1197-1220`):
///
/// ```c
/// worktree = get_git_work_tree();
/// if (!strcmp(cwd->buf, worktree)) { set_git_dir(gitdirenv, 0); return NULL; }
/// offset = dir_inside_of(cwd->buf, worktree);
/// if (offset >= 0) { set_git_dir(gitdirenv, 1); … }
/// set_git_dir(gitdirenv, 0);
/// ```
///
/// The `1` is `make_realpath`. So the stored string is absolutized in exactly one
/// situation — the cwd is strictly below the work tree — and kept as written when
/// the cwd *is* the work tree, is outside it, or there is no work tree at all.
fn explicit_gitdir_string(
    repo: &gix::Repository,
    stored: std::path::PathBuf,
    cwd: &std::path::Path,
) -> std::path::PathBuf {
    match explicit_work_tree(repo, &stored, cwd) {
        Some(worktree) if cwd != worktree && cwd.starts_with(&worktree) => absolute(&stored),
        _ => stored,
    }
}

/// `is_bare_repository_cfg > 0` — `format.is_bare` in 2.56's discovery: `core.bare`,
/// or `git --bare` (git.c:258) when the config does not say.
fn discovered_bare_cfg(repo: &gix::Repository) -> bool {
    repo.config_snapshot()
        .boolean("core.bare")
        .or(gix::open::bare_repository_cfg().then_some(true))
        == Some(true)
}

/// The work tree `setup_explicit_git_dir()` installs before it decides how to
/// store the git directory (`setup.c:1160-1196`), in its own order:
/// `$GIT_WORK_TREE`, then `core.bare`, then `core.worktree`, then
/// `GIT_IMPLICIT_WORK_TREE`, then the cwd.
///
/// `core.worktree` is resolved the way git resolves it — `chdir(gitdir)`,
/// `chdir(core.worktree)`, `getcwd()` — so a relative value is relative to the
/// *git directory*, not to the cwd. That is what makes a submodule's
/// `core.worktree = ../../../sub` name the checkout rather than a path beside it.
fn explicit_work_tree(
    repo: &gix::Repository,
    gitdir: &std::path::Path,
    cwd: &std::path::Path,
) -> Option<std::path::PathBuf> {
    if let Some(wt) = std::env::var_os("GIT_WORK_TREE") {
        let p = std::path::PathBuf::from(wt);
        let joined = if p.is_absolute() { p } else { cwd.join(p) };
        // `set_git_work_tree()` normalises but does not require the directory to
        // exist: `git rev-parse --show-toplevel` prints a work tree that is not
        // there.
        return Some(std::fs::canonicalize(&joined).unwrap_or(joined));
    }
    if discovered_bare_cfg(repo) {
        return None;
    }
    let config = repo.config_snapshot();
    if let Some(value) = config.string("core.worktree") {
        let value = std::path::PathBuf::from(std::ffi::OsString::from(value.to_string()));
        let base = if gitdir.is_absolute() { gitdir.to_path_buf() } else { cwd.join(gitdir) };
        let joined = if value.is_absolute() { value } else { base.join(value) };
        return std::fs::canonicalize(&joined).ok();
    }
    // `GIT_IMPLICIT_WORK_TREE=0` is what `setup_bare_git_dir()` sets before it
    // hands over, so a bare repository does not acquire the cwd as a work tree.
    if std::env::var("GIT_IMPLICIT_WORK_TREE").as_deref() == Ok("0") {
        return None;
    }
    Some(cwd.to_path_buf())
}

/// `setup_discovered_git_dir()` and `setup_bare_git_dir()` — the two arms the
/// upward walk ends in, told apart by where the git directory sits relative to the
/// cwd.
///
/// Both call `set_git_dir(gitdir, offset != cwd->len)`, i.e. they realpath the
/// string exactly when the walk had to climb. The bare arm's un-climbed spelling
/// is `.` rather than `.git`, which is why `git rev-parse --git-dir` inside a
/// `.git` directory answers a single dot.
///
/// The work-tree arm comes first in the C: with `$GIT_WORK_TREE` or
/// `core.worktree` set, discovery hands the string it found to
/// `setup_explicit_git_dir()` and that function's rules apply instead.
///
/// `git_dir_query` is `None` for the `repo->gitdir` field and `Some(has_prefix)`
/// for `--git-dir`, whose un-exported arm is
/// `if (!prefix) print_path(".git", …)` else `<cwd>/.git`
/// (`builtin/rev-parse.c:1043-1069`) — decided by the local `prefix`, which
/// `--prefix <dir>` can set at the top of the work tree.
fn discovered_gitdir_string(
    repo: &gix::Repository,
    cwd: &std::path::Path,
    git_dir_query: Option<bool>,
) -> std::path::PathBuf {
    let repo_field = git_dir_query.is_none();
    let git_dir = absolute(repo.git_dir());
    let dot_git = git_dir.file_name() == Some(std::ffi::OsStr::new(".git"));
    let root = git_dir.parent().map(std::path::Path::to_path_buf);
    // `is_git_directory(dir)` is tested *before* `<dir>/.git` in the walk
    // (`setup.c:1621-1640`), so standing in the git directory itself takes the
    // bare arm even in a repository that has a work tree.
    let inside_git_dir = cwd.starts_with(&git_dir);
    match root {
        Some(root) if dot_git && !inside_git_dir && cwd.starts_with(&root) => {
            let climbed = cwd != root;
            let has_work_tree_override = work_tree_override(repo);
            // A `.git` whose own config says `core.bare = true` takes the bare arm
            // of `repo_discover_implicit_gitdir()` instead (`setup.c:1260-1265`):
            //
            // ```c
            // if (discovery->format.is_bare > 0) {
            //         repo_discovery_set_gitdir(discovery, gitdir, (offset != cwd->len));
            //         if (chdir(cwd->buf)) die_errno(…);
            //         return;
            // }
            // ```
            //
            // No work tree and no prefix, and the git directory *is* set — and
            // exported as `$GIT_DIR` — so the field and `--git-dir` both read
            // `.git` at the top and the realpath once the walk climbed.
            if !has_work_tree_override && discovered_bare_cfg(repo) {
                return if climbed { absolute(&root.join(".git")) } else { ".git".into() };
            }
            // With a work-tree override the C realpaths the discovered name before
            // handing over — `if (offset != cwd->len && !is_absolute_path(gitdir))
            // gitdir = real_pathdup(gitdir, 1);` (`setup.c:1221-1222`) — and
            // `setup_explicit_git_dir()` decides from there, so the field and
            // `--git-dir` agree on that path.
            //
            // Without one, `set_git_dir()` is skipped entirely (the discovered name
            // *is* `.git`), so `repo->gitdir` keeps that relative spelling however
            // far the walk climbed. `--git-dir` reports the climb instead, through
            // its own `<cwd>/.git` fallback — see [`repo_gitdir_string`].
            let absolute = match git_dir_query {
                Some(has_prefix) if !has_work_tree_override => has_prefix,
                _ => climbed && !(repo_field && !has_work_tree_override),
            };
            let stored: std::path::PathBuf = if absolute {
                root.join(".git")
            } else {
                ".git".into()
            };
            if has_work_tree_override {
                return explicit_gitdir_string(repo, stored, cwd);
            }
            stored
        }
        // `setup_bare_git_dir()`, which hands a work-tree override straight on:
        //
        // ```c
        // if (getenv(GIT_WORK_TREE_ENVIRONMENT) || git_work_tree_cfg) {
        //         gitdir = offset == cwd->len ? "." : xmemdupz(cwd->buf, offset);
        //         if (chdir(cwd->buf)) die_errno(_("cannot come back to cwd"));
        //         return setup_explicit_git_dir(repo, gitdir, cwd, repo_fmt, nongit_ok);
        // }
        // ```
        //
        // (`setup.c:1266-1274`), so standing in a `.git` whose work tree was named
        // by `$GIT_WORK_TREE` stores the absolute path, not the `.` the un-handed
        // arm would leave.
        _ if cwd == git_dir => match work_tree_override(repo) {
            true => explicit_gitdir_string(repo, ".".into(), cwd),
            false => ".".into(),
        },
        _ => match work_tree_override(repo) {
            true => explicit_gitdir_string(repo, git_dir.clone(), cwd),
            false => git_dir,
        },
    }
}

/// Whether a work tree was named independently of the git directory, which is the
/// condition `setup_discovered_git_dir()` and `setup_bare_git_dir()` both open with
/// before handing over to `setup_explicit_git_dir()`.
fn work_tree_override(repo: &gix::Repository) -> bool {
    std::env::var_os("GIT_WORK_TREE").is_some()
        || repo.config_snapshot().string("core.worktree").is_some()
}

/// ```c
/// static void adjust_git_path(struct repository *repo, struct strbuf *buf, int git_dir_len)
/// {
///         const char *base = buf->buf + git_dir_len;
///
///         if (is_dir_file(base, "info", "grafts"))
///                 strbuf_splice(buf, 0, buf->len, repo->graft_file, strlen(repo->graft_file));
///         else if (!strcmp(base, "index"))
///                 strbuf_splice(buf, 0, buf->len, repo->index_file, strlen(repo->index_file));
///         else if (dir_prefix(base, "objects"))
///                 replace_dir(buf, git_dir_len + 7, repo->objects->sources->path);
///         else if (repo_settings_get_hooks_path(repo) && dir_prefix(base, "hooks"))
///                 replace_dir(buf, git_dir_len + 5, repo_settings_get_hooks_path(repo));
///         else if (repo->different_commondir)
///                 update_common_dir(buf, git_dir_len, repo->commondir);
/// }
/// ```
///
/// (`path.c:387-404`.) The four relocations are `$GIT_GRAFT_FILE`, `$GIT_INDEX_FILE`,
/// `$GIT_OBJECT_DIRECTORY` and `core.hooksPath`; the fifth arm sends the paths a
/// linked worktree *shares* with the main checkout back to the common directory.
fn adjust_git_path(repo: &gix::Repository, ctx: &PathCtx, buf: &mut String, git_dir_len: usize) {
    let base = buf[git_dir_len..].to_string();
    let replace_whole = |buf: &mut String, with: std::ffi::OsString| {
        *buf = std::path::PathBuf::from(with).display().to_string();
    };
    // `repo->graft_file`, `repo->objects->odb->path` and `repo->index_file` are all
    // `expand_base_dir(&out, <env>, base_dir, def_in)` (`repository.c:33-41` and
    // `:75-90`): the environment variable when it is set, and otherwise
    // `<base_dir>/<def_in>` — where the base directory is the **common** directory
    // for the graft file and the object directory, and the git directory only for
    // the index. So these three arms relocate a linked worktree's paths back to the
    // main checkout even with no environment variable in play, which is why
    // `--git-path objects/info/alternates` in a worktree answers
    // `<main>/.git/objects/info/alternates` and not the worktree's private
    // directory.
    if base == "info/grafts" {
        match std::env::var_os("GIT_GRAFT_FILE") {
            Some(v) => replace_whole(buf, v),
            None => *buf = join_str(&gitdir_common_string(repo, ctx), "info/grafts"),
        }
        return;
    }
    if base == "index" {
        if let Some(v) = std::env::var_os("GIT_INDEX_FILE") {
            replace_whole(buf, v);
        }
        return;
    }
    // `dir_prefix(base, "objects")`: the name itself or anything under it.
    if base == "objects" || base.starts_with("objects/") {
        let rest = &base["objects".len()..];
        match std::env::var_os("GIT_OBJECT_DIRECTORY") {
            Some(v) => *buf = format!("{}{}", std::path::PathBuf::from(v).display(), rest),
            None => {
                *buf = format!(
                    "{}{}",
                    join_str(&gitdir_common_string(repo, ctx), "objects"),
                    rest
                );
            }
        }
        return;
    }
    if base == "hooks" || base.starts_with("hooks/") {
        if let Ok(Some(hooks)) = repo.config_snapshot().trusted_path("core.hooksPath") {
            let rest = &base["hooks".len()..];
            *buf = format!("{}{}", hooks.display(), rest);
            return;
        }
    }
    // `repo->different_commondir`: only a linked worktree has one.
    let common = absolute(repo.common_dir());
    if common != absolute(repo.git_dir()) && is_common_path(&base) {
        let common = gitdir_common_string(repo, ctx);
        let mut replaced = format!("{}", common.display());
        if !replaced.is_empty() && !replaced.ends_with('/') {
            replaced.push('/');
        }
        replaced.push_str(&base);
        *buf = replaced;
    }
}

/// `xstrfmt("%s/%s", base_dir, def_in)` (`expand_base_dir()`, `repository.c:33-41`):
/// a plain textual join, so a relative base directory stays relative.
fn join_str(base: &std::path::Path, name: &str) -> String {
    let base = base.display().to_string();
    if base.is_empty() {
        return name.to_string();
    }
    format!("{}/{name}", base.trim_end_matches('/'))
}

/// The string git holds in `repo->commondir` (`repo_setup_env()`, `repository.c`).
///
/// ```c
/// static int find_common_dir(struct strbuf *sb, const char *gitdir, int fromenv)
/// {
///         if (fromenv) {
///                 const char *value = getenv(GIT_COMMON_DIR_ENVIRONMENT);
///                 if (value) { strbuf_addstr(sb, value); return 1; }
///         }
///         return get_common_dir_noenv(sb, gitdir);
/// }
/// ```
///
/// and `get_common_dir_noenv()` (`setup.c:312-350`) reads a `commondir` file into
/// the *real* path it names, or — when there is no such file — copies the git
/// directory string across unchanged. So for an ordinary repository the common
/// directory is not merely equal to the git directory, it is the same **string**:
/// `git --git-dir=../.git rev-parse --git-common-dir` answers `../.git`, and
/// `GIT_WORK_TREE=… git rev-parse --git-common-dir` answers `.git`.
///
/// The return value of `find_common_dir()` is `repo->different_commondir`, which
/// is what `print_path()`'s `DEFAULT_RELATIVE_IF_SHARED` branches on — see
/// [`different_commondir`].
fn gitdir_common_string(repo: &gix::Repository, _ctx: &PathCtx) -> std::path::PathBuf {
    repo_get_common_dir(repo)
}

/// `repo_get_common_dir(the_repository)`: the `repo->commondir` string described
/// above, shared with `git repo info`'s `path.commondir.*` keys.
pub(crate) fn repo_get_common_dir(repo: &gix::Repository) -> std::path::PathBuf {
    if let Some(value) = std::env::var_os("GIT_COMMON_DIR") {
        return value.into();
    }
    match commondir_file_target(&absolute(repo.git_dir())) {
        Some(target) => target,
        None => repo_get_git_dir(repo),
    }
}

/// `repo->different_commondir`: whether the common directory was named by
/// `$GIT_COMMON_DIR` or by a `commondir` file, rather than simply being the git
/// directory itself.
fn different_commondir(repo: &gix::Repository) -> bool {
    std::env::var_os("GIT_COMMON_DIR").is_some()
        || commondir_file_target(&absolute(repo.git_dir())).is_some()
}

/// The `commondir` file's target, resolved the way `get_common_dir_noenv()`
/// resolves it: relative to the git directory, then `strbuf_add_real_path()`.
fn commondir_file_target(gitdir: &std::path::Path) -> Option<std::path::PathBuf> {
    let text = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let target = text.trim_end_matches(['\n', '\r']);
    if target.is_empty() {
        return None;
    }
    let path = std::path::Path::new(target);
    let joined = if path.is_absolute() { path.to_path_buf() } else { gitdir.join(path) };
    Some(std::fs::canonicalize(&joined).unwrap_or(joined))
}

/// `common_list[]` (`path.c:98-124`) through `check_common()`: whether a path below
/// the git directory belongs to the *common* directory a linked worktree shares with
/// the main checkout, rather than to the worktree's own private directory.
///
/// ```c
/// static struct common_dir common_list[] = {
///         { 0, 1, 1, "branches" },
///         { 0, 1, 1, "common" },
///         { 0, 1, 1, "hooks" },
///         { 0, 1, 1, "info" },
///         { 0, 0, 0, "info/sparse-checkout" },
///         { 1, 1, 1, "logs" },
///         { 1, 0, 0, "logs/HEAD" },
///         { 0, 1, 0, "logs/refs/bisect" },
///         { 0, 1, 0, "logs/refs/rewritten" },
///         { 0, 1, 0, "logs/refs/worktree" },
///         { 0, 1, 1, "lost-found" },
///         { 0, 1, 1, "objects" },
///         { 0, 1, 1, "refs" },
///         { 0, 1, 0, "refs/bisect" },
///         { 0, 1, 0, "refs/rewritten" },
///         { 0, 1, 0, "refs/worktree" },
///         { 0, 1, 1, "remotes" },
///         { 0, 1, 1, "worktrees" },
///         { 0, 1, 1, "rr-cache" },
///         { 0, 1, 1, "svn" },
///         { 0, 0, 1, "config" },
///         { 1, 0, 1, "gc.pid" },
///         { 0, 0, 1, "packed-refs" },
///         { 0, 0, 1, "shallow" },
///         { 0, 0, 0, NULL }
/// };
/// ```
///
/// The trie matches the *longest* entry that is a path prefix of the query, and the
/// third column (`is_common`) then decides. A directory entry matches the name
/// itself or anything under it; a file entry only the exact name. The `.lock`
/// suffix is stripped before the lookup and put back afterwards
/// (`update_common_dir()`, `path.c:351-363`).
fn is_common_path(path: &str) -> bool {
    // (path, is_dir, is_common)
    const COMMON_LIST: &[(&str, bool, bool)] = &[
        ("branches", true, true),
        ("common", true, true),
        ("hooks", true, true),
        ("info", true, true),
        ("info/sparse-checkout", false, false),
        ("logs", true, true),
        ("logs/HEAD", false, false),
        ("logs/refs/bisect", true, false),
        ("logs/refs/rewritten", true, false),
        ("logs/refs/worktree", true, false),
        ("lost-found", true, true),
        ("objects", true, true),
        ("refs", true, true),
        ("refs/bisect", true, false),
        ("refs/rewritten", true, false),
        ("refs/worktree", true, false),
        ("remotes", true, true),
        ("worktrees", true, true),
        ("rr-cache", true, true),
        ("svn", true, true),
        ("config", false, true),
        ("gc.pid", false, true),
        ("packed-refs", false, true),
        ("shallow", false, true),
    ];
    let path = path.strip_suffix(".lock").unwrap_or(path);
    let mut best: Option<(usize, bool)> = None;
    for (name, is_dir, is_common) in COMMON_LIST {
        let matches = if *is_dir {
            path == *name || path.strip_prefix(name).is_some_and(|r| r.starts_with('/'))
        } else {
            path == *name
        };
        if matches && best.is_none_or(|(len, _)| name.len() > len) {
            best = Some((name.len(), *is_common));
        }
    }
    best.is_some_and(|(_, is_common)| is_common)
}

/// `repo_for_each_abbrev()` (`object-name.c:547-568`): every object whose name
/// starts with `prefix`, in ascending object-id order and without repeats.
///
/// ```c
/// if (parse_oid_prefix(prefix, opts.prefix_hex_len, algo, NULL, &prefix_oid) < 0)
///         return -1;
/// if (odb_for_each_object_ext(r->objects, NULL, repo_collect_ambiguous, &collect, &opts) < 0)
///         return -1;
/// ret = oid_array_for_each_unique(&collect, fn, cb_data);
/// ```
///
/// There is no minimum length: a prefix carrying a non-hex character is
/// `parse_oid_prefix()`'s `-1` and selects nothing, any other is handed to
/// every source with `prefix_oid` zero-padded. The two halves of a source read
/// it differently:
///
///   * packs (`odb/source-packed.c:212-336`) `bsearch` the index for the
///     zero-padded prefix and walk while `match_hash(len, …)` holds
///     (`odb/source-packed.c:181-193`). That is the plain prefix test from two
///     characters up, but its `do`/`while` compares the first byte whole before
///     `len -= 2` wraps the unsigned length, so below two characters it goes on
///     comparing the zero padding byte by byte and no real object matches: a
///     short prefix lists no packed object at all.
///   * the loose half (`odb/source-loose.c:480-483`) walks
///     `odb_source_loose_cache(loose, opts->prefix)`, which loads the one
///     fan-out directory named by `prefix->hash[0]`, and `oidtree_each()`
///     (`oidtree.c:115-131`) filters it by the prefix. So for a prefix shorter
///     than two characters only the directory the padding names is read: `a`
///     reads `objects/a0/`, the empty prefix `objects/00/`, and a loose object
///     elsewhere under `a` is not listed.
fn for_each_abbrev(repo: &gix::Repository, prefix: &str) -> Vec<ObjectId> {
    if !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Vec::new();
    }
    let prefix = prefix.to_ascii_lowercase();
    let hex_len = prefix.len().min(repo.object_hash().len_in_hex());
    let wanted = &prefix[..hex_len];
    let matches = |id: &ObjectId| id.to_hex().to_string().starts_with(wanted);
    // `prefix_oid.hash[0]`: the first two hex digits, zero-padded.
    let bucket = format!("{:0<2}", &prefix[..prefix.len().min(2)]);
    let mut found: Vec<ObjectId> = Vec::new();
    // `repo->objects->sources`: the object directory, then each alternate in
    // `prepare_alt_odb()`'s order.
    let store = repo.objects.store_ref();
    let sources = std::iter::once(store.path().to_owned())
        .chain(store.alternate_db_paths().unwrap_or_default());
    for source in sources {
        if let Ok(entries) = std::fs::read_dir(source.join(&bucket)) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(rest) = name.to_str() else { continue };
                if let Ok(id) = ObjectId::from_hex(format!("{bucket}{rest}").as_bytes()) {
                    if matches(&id) {
                        found.push(id);
                    }
                }
            }
        }
        if hex_len < 2 {
            continue;
        }
        let Ok(packs) = std::fs::read_dir(source.join("pack")) else { continue };
        for entry in packs.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|x| x != "idx") {
                continue;
            }
            if let Ok(index) = gix::odb::pack::index::File::at(&path, repo.object_hash()) {
                found.extend(index.iter().map(|e| e.oid).filter(|id| matches(id)));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// `the_repository->index->split_index->base_oid`: the shared index a split index
/// points at, read out of the `link` extension of `$GIT_DIR/index`. `None` when the
/// index is an ordinary one, which is what makes `--shared-index-path` print nothing.
fn shared_index_base(repo: &gix::Repository) -> Option<ObjectId> {
    let path = match std::env::var_os("GIT_INDEX_FILE") {
        Some(v) => std::path::PathBuf::from(v),
        None => repo.git_dir().join("index"),
    };
    let data = std::fs::read(path).ok()?;
    let (state, _) = gix::index::State::from_bytes(
        &data,
        std::time::SystemTime::UNIX_EPOCH.into(),
        repo.object_hash(),
        gix::index::decode::Options::default(),
    )
    .ok()?;
    state.shared_index_checksum()
}

// ---------------------------------------------------------------------------
// `--sq-quote` (builtin/rev-parse.c:569-579) and `sq_quote_buf` (quote.c:28-48)
// ---------------------------------------------------------------------------

/// ```c
/// void sq_quote_buf(struct strbuf *dst, const char *src)
/// {
///         strbuf_addch(dst, '\'');
///         while (*src) {
///                 size_t len = strcspn(src, "'!");
///                 strbuf_add(dst, src, len);
///                 src += len;
///                 while (need_bs_quote(*src)) {
///                         strbuf_addstr(dst, "'\\");
///                         strbuf_addch(dst, *src++);
///                         strbuf_addch(dst, '\'');
///                 }
///         }
///         strbuf_addch(dst, '\'');
/// }
/// ```
///
/// (`quote.c:28-48`.) The whole string is wrapped in single quotes and the two
/// characters `need_bs_quote()` names — `'` and `!` — leave the quotes, are
/// backslash-escaped, and the quotes reopen: `a'b` becomes `'a'\''b'`.
pub(crate) fn sq_quote_buf(dst: &mut Vec<u8>, src: &[u8]) {
    dst.push(b'\'');
    for &byte in src {
        if byte == b'\'' || byte == b'!' {
            dst.extend_from_slice(b"'\\");
            dst.push(byte);
            dst.push(b'\'');
        } else {
            dst.push(byte);
        }
    }
    dst.push(b'\'');
}

/// ```c
/// void sq_quote_argv(struct strbuf *dst, const char **argv)
/// {
///         for (i = 0; argv[i]; ++i) {
///                 strbuf_addch(dst, ' ');
///                 sq_quote_buf(dst, argv[i]);
///         }
/// }
/// ```
///
/// (`quote.c:85-95`.) Every element is preceded by a space, including the first —
/// which is why `git rev-parse --sq-quote a b` prints a leading blank, and an empty
/// argument list prints nothing but the newline `cmd_sq_quote()` adds.
pub(crate) fn sq_quote_argv(dst: &mut Vec<u8>, argv: &[String]) {
    for arg in argv {
        dst.push(b' ');
        sq_quote_buf(dst, arg.as_bytes());
    }
}

// ---------------------------------------------------------------------------
// `--parseopt` (builtin/rev-parse.c:395-567) over a port of parse-options.c
// ---------------------------------------------------------------------------

/// `PARSE_OPT_NOARG`.
const PO_NOARG: u32 = 1 << 0;
/// `PARSE_OPT_OPTARG`.
const PO_OPTARG: u32 = 1 << 1;
/// `PARSE_OPT_NONEG`.
const PO_NONEG: u32 = 1 << 2;
/// `PARSE_OPT_HIDDEN`.
const PO_HIDDEN: u32 = 1 << 3;

/// `PARSE_OPT_KEEP_DASHDASH`.
const CTX_KEEP_DASHDASH: u32 = 1 << 0;
/// `PARSE_OPT_STOP_AT_NON_OPTION`.
const CTX_STOP_AT_NON_OPTION: u32 = 1 << 1;
/// `PARSE_OPT_SHELL_EVAL`: wrap `-h` output in a `cat <<\EOF` heredoc so the caller
/// can `eval` it.
const CTX_SHELL_EVAL: u32 = 1 << 2;

/// One entry of the `struct option options[]` `cmd_parseopt()` builds out of the
/// spec on stdin, plus the `OPTION_GROUP` headers it also puts in that array.
#[derive(Clone)]
struct PoOption {
    /// `OPTION_GROUP` rather than `OPTION_CALLBACK`: a heading, never matched.
    group: bool,
    short_name: Option<char>,
    long_name: Option<String>,
    /// The `<arghint>` after the flag characters, if the spec line gave one.
    argh: Option<String>,
    help: String,
    flags: u32,
}

impl PoOption {
    fn allow_unset(&self) -> bool {
        self.flags & PO_NONEG == 0
    }
}

/// `struct parse_opt_ctx_t`, reduced to the fields `cmd_parseopt()`'s two
/// `parse_options()` calls actually read.
struct PoCtx {
    argv: Vec<String>,
    /// Index of the argument being looked at; `argc` in the C is `argv.len() - at`.
    at: usize,
    /// `p->opt`: the not-yet-consumed tail of a short-option cluster, or the text
    /// after a long option's `=`.
    opt: Option<String>,
    /// `ctx->out`: the non-option arguments, in order.
    out: Vec<String>,
    /// `ctx->total`: how many arguments the parse started with.
    total: usize,
    flags: u32,
}

/// `enum parse_opt_result`, minus the values `cmd_parseopt()` cannot see.
enum PoResult {
    Done,
    NonOption,
    Unknown,
    Error,
    Help,
    /// `PARSE_OPT_HELP_ERROR` (2.56): the block on stderr, exit 129.
    HelpError,
}

/// `git rev-parse --parseopt` — read an option spec on stdin, parse the arguments
/// after `--` against it, and print the `set --` line a shell function evaluates.
///
/// ```c
/// static int cmd_parseopt(int argc, const char **argv, const char *prefix)
/// {
///         int keep_dashdash = 0, stop_at_non_option = 0;
///         …
///         strbuf_addstr(&parsed, "set --");
///         argc = parse_options(argc, argv, prefix, parseopt_opts, parseopt_usage,
///                              PARSE_OPT_KEEP_DASHDASH);
///         if (argc < 1 || strcmp(argv[0], "--"))
///                 usage_with_options(parseopt_usage, parseopt_opts);
/// ```
///
/// (`builtin/rev-parse.c:429-456`.) `args` is everything after the `--parseopt`
/// token itself, matching the C's `argv + 1`.
fn parseopt(args: &[String]) -> Result<ExitCode> {
    let usage = vec!["git rev-parse --parseopt [<options>] -- [<args>...]".to_string()];
    let mut own = vec![
        po_bool("keep-dashdash", "keep the `--` passed as an arg"),
        po_bool("stop-at-non-option", "stop parsing after the first non-option argument"),
        po_bool("stuck-long", "output in stuck long form"),
    ];
    let mut selected = [false; 3];

    let mut ctx = PoCtx {
        argv: args.to_vec(),
        at: 0,
        opt: None,
        out: Vec::new(),
        total: args.len(),
        flags: CTX_KEEP_DASHDASH,
    };
    let mut dump = Vec::new();
    match parse_options_step(&mut ctx, &own, &mut |idx, _arg, unset| {
        selected[idx] = !unset;
        Ok(())
    }) {
        // The first `parse_options()` runs with no `PARSE_OPT_SHELL_EVAL`, so its
        // `-h` block is the bare usage on stdout — no `cat <<\EOF` wrapper.
        // `parse_options()` exits 0 for `PARSE_OPT_HELP` and 129 for
        // `PARSE_OPT_HELP_ERROR` (parse-options.c:1206-1211).
        PoResult::Help => {
            render_usage(&mut std::io::stdout(), &usage, &own, 0)?;
            return Ok(ExitCode::SUCCESS);
        }
        PoResult::HelpError => {
            render_usage(&mut std::io::stderr(), &usage, &own, 0)?;
            return Ok(ExitCode::from(129));
        }
        PoResult::Error => return Ok(ExitCode::from(129)),
        PoResult::Unknown => {
            eprintln!("error: {}", unknown_name(&ctx));
            render_usage(&mut std::io::stderr(), &usage, &own, 0)?;
            return Ok(ExitCode::from(129));
        }
        PoResult::Done | PoResult::NonOption => {}
    }
    let rest = parse_options_end(ctx);
    let (keep_dashdash, stop_at_non_option, stuck_long) = (selected[0], selected[1], selected[2]);

    if rest.first().map(String::as_str) != Some("--") {
        render_usage(&mut std::io::stderr(), &usage, &own, 0)?;
        return Ok(ExitCode::from(129));
    }
    own.clear();

    // ```c
    // /* get the usage up to the first line with a -- on it */
    // for (;;) {
    //         if (strbuf_getline(&sb, stdin) == EOF)
    //                 die(_("premature end of input"));
    //         if (!strcmp("--", sb.buf)) {
    //                 if (!usage.nr)
    //                         die(_("no usage string given before the `--' separator"));
    //                 break;
    //         }
    //         strvec_push(&usage, sb.buf);
    // }
    // ```
    // (`builtin/rev-parse.c:458-470`.)
    let spec = std::io::read_to_string(std::io::stdin())?;
    let mut lines = spec.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let mut spec_usage: Vec<String> = Vec::new();
    loop {
        let Some(line) = lines.next() else {
            eprintln!("fatal: premature end of input");
            return Ok(ExitCode::from(128));
        };
        if line == "--" {
            if spec_usage.is_empty() {
                eprintln!("fatal: no usage string given before the `--' separator");
                return Ok(ExitCode::from(128));
            }
            break;
        }
        spec_usage.push(line.to_string());
    }

    let opts = match parse_spec_lines(lines) {
        Ok(opts) => opts,
        Err(message) => {
            eprintln!("fatal: {message}");
            return Ok(ExitCode::from(128));
        }
    };

    // ```c
    // argc = parse_options(argc, argv, prefix, opts, usage.v,
    //                 (keep_dashdash ? PARSE_OPT_KEEP_DASHDASH : 0) |
    //                 (stop_at_non_option ? PARSE_OPT_STOP_AT_NON_OPTION : 0) |
    //                 PARSE_OPT_SHELL_EVAL);
    // ```
    // (`builtin/rev-parse.c:548-551`.) `argv[0]` is still the `--`, and the flag
    // decides whether it survives into the output.
    let mut flags = CTX_SHELL_EVAL;
    if keep_dashdash {
        flags |= CTX_KEEP_DASHDASH;
    }
    if stop_at_non_option {
        flags |= CTX_STOP_AT_NON_OPTION;
    }
    // `parse_options_start_1()` (`parse-options.c:746-757`) drops `argv[0]` before it
    // parses anything — the slot a normal command's program name sits in. Here that
    // slot holds the `--` separator the check above just verified, so the scan starts
    // at index 1 and `total` counts what is left. `total` is what decides whether a
    // `-h` is *lone*, so it has to be that reduced count.
    let mut ctx = PoCtx { argv: rest, at: 1, opt: None, out: Vec::new(), total: 0, flags };
    ctx.total = ctx.argv.len().saturating_sub(1);
    let step = parse_options_step(&mut ctx, &opts, &mut |idx, arg, unset| {
        parseopt_dump(&mut dump, &opts[idx], arg, unset, stuck_long);
        Ok(())
    });
    match step {
        PoResult::Help => {
            render_usage(&mut std::io::stdout(), &spec_usage, &opts, CTX_SHELL_EVAL)?;
            return Ok(ExitCode::SUCCESS);
        }
        // `usage_with_options_internal()` wraps only the `err == 0` block in the
        // heredoc, so the stderr one is bare.
        PoResult::HelpError => {
            render_usage(&mut std::io::stderr(), &spec_usage, &opts, 0)?;
            return Ok(ExitCode::from(129));
        }
        PoResult::Error => return Ok(ExitCode::from(129)),
        PoResult::Unknown => {
            eprintln!("error: {}", unknown_name(&ctx));
            render_usage(&mut std::io::stderr(), &spec_usage, &opts, 0)?;
            return Ok(ExitCode::from(129));
        }
        PoResult::Done | PoResult::NonOption => {}
    }
    let rest = parse_options_end(ctx);

    // `strbuf_addstr(&parsed, " --"); sq_quote_argv(&parsed, argv); puts(parsed.buf);`
    let mut line = b"set --".to_vec();
    line.extend_from_slice(&dump);
    line.extend_from_slice(b" --");
    sq_quote_argv(&mut line, &rest);
    line.push(b'\n');
    std::io::stdout().write_all(&line)?;
    Ok(ExitCode::SUCCESS)
}

/// `OPT_BOOL(0, name, …)`, the shape all three of `--parseopt`'s own options have.
fn po_bool(name: &str, help: &str) -> PoOption {
    PoOption {
        group: false,
        short_name: None,
        long_name: Some(name.to_string()),
        argh: None,
        help: help.to_string(),
        flags: PO_NOARG,
    }
}

/// ```c
/// static int parseopt_dump(const struct option *o, const char *arg, int unset)
/// {
///         struct strbuf *parsed = o->value;
///         if (unset)
///                 strbuf_addf(parsed, " --no-%s", o->long_name);
///         else if (o->short_name && (o->long_name == NULL || !stuck_long))
///                 strbuf_addf(parsed, " -%c", o->short_name);
///         else
///                 strbuf_addf(parsed, " --%s", o->long_name);
///         if (arg) {
///                 if (!stuck_long)
///                         strbuf_addch(parsed, ' ');
///                 else if (o->long_name)
///                         strbuf_addch(parsed, '=');
///                 sq_quote_buf(parsed, arg);
///         }
///         return 0;
/// }
/// ```
///
/// (`builtin/rev-parse.c:395-412`.)
fn parseopt_dump(dst: &mut Vec<u8>, o: &PoOption, arg: Option<&str>, unset: bool, stuck_long: bool) {
    if unset {
        dst.extend_from_slice(format!(" --no-{}", o.long_name.as_deref().unwrap_or("")).as_bytes());
    } else if o.short_name.is_some() && (o.long_name.is_none() || !stuck_long) {
        dst.extend_from_slice(format!(" -{}", o.short_name.expect("checked")).as_bytes());
    } else {
        dst.extend_from_slice(format!(" --{}", o.long_name.as_deref().unwrap_or("")).as_bytes());
    }
    if let Some(arg) = arg {
        if !stuck_long {
            dst.push(b' ');
        } else if o.long_name.is_some() {
            dst.push(b'=');
        }
        sq_quote_buf(dst, arg.as_bytes());
    }
}

/// ```c
/// /* parse: (<short>|<short>,<long>|<long>)[*=?!]*<arghint>? SP+ <help> */
/// ```
///
/// (`builtin/rev-parse.c:472-542`.) An empty line is skipped. A line with no
/// whitespace in it, or whose first character is whitespace, is an `OPTION_GROUP`
/// heading. Otherwise the text up to the first whitespace run is the name plus its
/// flag characters plus an optional argument hint, and the rest — leading whitespace
/// stripped — is the help.
fn parse_spec_lines<'a>(
    lines: impl Iterator<Item = &'a str>,
) -> std::result::Result<Vec<PoOption>, String> {
    let mut opts: Vec<PoOption> = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some(space) = line.find(char::is_whitespace) else {
            opts.push(PoOption {
                group: true,
                short_name: None,
                long_name: None,
                argh: None,
                help: line.trim_start().to_string(),
                flags: 0,
            });
            continue;
        };
        if space == 0 {
            opts.push(PoOption {
                group: true,
                short_name: None,
                long_name: None,
                argh: None,
                help: line.trim_start().to_string(),
                flags: 0,
            });
            continue;
        }
        let (spec, help) = line.split_at(space);
        let help = help[1..].trim_start().to_string();
        let mut o = PoOption {
            group: false,
            short_name: None,
            long_name: None,
            argh: None,
            help,
            flags: PO_NOARG,
        };

        // `s = strpbrk(sb.buf, "*=?!")` — the first flag character, or the end of
        // the name when there is none.
        let bytes = spec.as_bytes();
        let flag_at = bytes.iter().position(|b| b"*=?!".contains(b)).unwrap_or(bytes.len());
        if flag_at == 0 {
            return Err("missing opt-spec before option flags".to_string());
        }
        let names = &spec[..flag_at];
        if flag_at == 1 {
            o.short_name = names.chars().next();
        } else if bytes[1] != b',' {
            o.long_name = Some(names.to_string());
        } else {
            o.short_name = names.chars().next();
            o.long_name = Some(names[2..].to_string());
        }

        let mut i = flag_at;
        while i < bytes.len() {
            match bytes[i] {
                b'=' => o.flags &= !PO_NOARG,
                b'?' => {
                    o.flags &= !PO_NOARG;
                    o.flags |= PO_OPTARG;
                }
                b'!' => o.flags |= PO_NONEG,
                b'*' => o.flags |= PO_HIDDEN,
                _ => break,
            }
            i += 1;
        }
        if i < bytes.len() {
            o.argh = Some(spec[i..].to_string());
        }
        opts.push(o);
    }
    Ok(opts)
}

/// `error(_("unknown option `%s'"))` / `error(_("unknown switch `%c'"))`
/// (`parse-options.c:1214-1222`), rendered from whatever the scan stopped on.
fn unknown_name(ctx: &PoCtx) -> String {
    let arg = ctx.argv.get(ctx.at).cloned().unwrap_or_default();
    if arg.starts_with("--") {
        format!("unknown option `{}'", &arg[2..])
    } else {
        match ctx.opt.as_deref().and_then(|s| s.chars().next()) {
            Some(c) if c.is_ascii() => format!("unknown switch `{c}'"),
            _ => format!("unknown non-ascii option in string: `{arg}'"),
        }
    }
}

/// `parse_options_end()` (`parse-options.c:1040-1048`): the collected non-options
/// followed by everything the scan stopped before.
fn parse_options_end(ctx: PoCtx) -> Vec<String> {
    let mut out = ctx.out;
    out.extend_from_slice(&ctx.argv[ctx.at.min(ctx.argv.len())..]);
    out
}

/// `parse_options_step()` (`parse-options.c:995-1080`), for the option shapes
/// `cmd_parseopt()` can build: `OPTION_GROUP` headings and `OPTION_CALLBACK`
/// entries. `hit` is the callback, called with the option's index in `options`.
fn parse_options_step(
    ctx: &mut PoCtx,
    options: &[PoOption],
    hit: &mut dyn FnMut(usize, Option<&str>, bool) -> Result<()>,
) -> PoResult {
    ctx.opt = None;
    while ctx.at < ctx.argv.len() {
        let arg = ctx.argv[ctx.at].clone();

        // `if (*arg != '-' || !arg[1])`: a bare `-` and anything not starting with
        // one are non-options.
        if !arg.starts_with('-') || arg.len() == 1 {
            if ctx.flags & CTX_STOP_AT_NON_OPTION != 0 {
                return PoResult::NonOption;
            }
            ctx.out.push(arg);
            ctx.at += 1;
            continue;
        }

        // `if (internal_help && ctx->total == 1 && !strcmp(arg + 1, "h"))`: a *lone*
        // `-h` is help even when the spec declares an `h` of its own.
        if ctx.total == 1 && arg == "-h" {
            return PoResult::Help;
        }

        if !arg.starts_with("--") {
            ctx.opt = Some(arg[1..].to_string());
            loop {
                match parse_short_opt(ctx, options, hit) {
                    ShortResult::Error => return PoResult::Error,
                    ShortResult::Unknown => {
                        if ctx.opt.as_deref().is_some_and(|s| s.starts_with('h')) {
                            return PoResult::Help;
                        }
                        return PoResult::Unknown;
                    }
                    ShortResult::Done => {}
                }
                if ctx.opt.is_none() {
                    break;
                }
            }
            ctx.at += 1;
            continue;
        }

        if arg == "--" {
            if ctx.flags & CTX_KEEP_DASHDASH == 0 {
                ctx.at += 1;
            }
            break;
        }
        // `else if (!strcmp(arg + 2, "end-of-options"))` (parse-options.c:1119-1124):
        // dropped unless `PARSE_OPT_KEEP_UNKNOWN_OPT`, which `cmd_parseopt()` never
        // passes, and the rest is left unparsed — `--keep-dashdash` or not.
        if arg == "--end-of-options" {
            ctx.at += 1;
            break;
        }
        if arg == "--help-all" || arg == "--help" {
            return PoResult::Help;
        }

        match parse_long_opt(ctx, &arg[2..], options, hit) {
            LongResult::Error => return PoResult::Error,
            LongResult::HelpError => return PoResult::HelpError,
            LongResult::Unknown => return PoResult::Unknown,
            LongResult::Done => {}
        }
        ctx.at += 1;
    }
    PoResult::Done
}

enum ShortResult {
    Done,
    Unknown,
    Error,
}

enum LongResult {
    Done,
    Unknown,
    Error,
    /// An ambiguous abbreviation: `PARSE_OPT_HELP_ERROR`.
    HelpError,
}

/// `parse_short_opt()` (`parse-options.c:426-461`): the first character of
/// `ctx->opt` names the option, and whatever follows it stays for the next round —
/// which is how `-abc` and `-Cvalue` are both read.
fn parse_short_opt(
    ctx: &mut PoCtx,
    options: &[PoOption],
    hit: &mut dyn FnMut(usize, Option<&str>, bool) -> Result<()>,
) -> ShortResult {
    let Some(rest) = ctx.opt.clone() else { return ShortResult::Unknown };
    let Some(c) = rest.chars().next() else { return ShortResult::Unknown };
    for (idx, o) in options.iter().enumerate() {
        if o.group || o.short_name != Some(c) {
            continue;
        }
        let tail = &rest[c.len_utf8()..];
        ctx.opt = (!tail.is_empty()).then(|| tail.to_string());
        return get_value(ctx, options, idx, false, true, hit);
    }
    ShortResult::Unknown
}

/// `parse_long_opt()` (`parse-options.c:519-594`): exact match first, then the
/// unique abbreviation, with `no-` handled on both the typed name and the table's.
fn parse_long_opt(
    ctx: &mut PoCtx,
    arg: &str,
    options: &[PoOption],
    hit: &mut dyn FnMut(usize, Option<&str>, bool) -> Result<()>,
) -> LongResult {
    // `arg_end = strchrnul(arg, '=')` and `arg_start = arg`: the *whole* token, value
    // included, is what the exact match is tried against — which is how `--bar=b`
    // leaves `=b` in `rest` and lands the value in `p->opt`. Only the abbreviation
    // compare is cut at the `=`.
    let eq = arg.find('=').unwrap_or(arg.len());
    let mut off = 0usize;
    let mut unset = false;
    let mut no_no = false;
    if arg[off..].starts_with("no-") {
        off += 3;
        if arg[off..].starts_with("no-") {
            off += 3;
            no_no = true;
        } else {
            unset = true;
        }
    }
    let start = &arg[off..];
    // `arg_end - arg_start`, which can be zero once the `no-` prefixes are off.
    let cmp_len = eq.saturating_sub(off);

    let mut abbrev: Option<(usize, bool)> = None;
    let mut ambiguous: Option<(usize, bool)> = None;
    for (idx, o) in options.iter().enumerate() {
        if o.group {
            continue;
        }
        let Some(full) = o.long_name.as_deref() else { continue };
        let (long_name, opt_unset) = match full.strip_prefix("no-") {
            Some(stem) => (stem, true),
            None if no_no => continue,
            None => (full, false),
        };
        let sense = unset != opt_unset;
        if sense && !o.allow_unset() {
            continue;
        }

        if let Some(rest) = start.strip_prefix(long_name) {
            if let Some(value) = rest.strip_prefix('=') {
                ctx.opt = Some(value.to_string());
            } else if !rest.is_empty() {
                continue;
            }
            return get_value_long(ctx, options, idx, sense, hit);
        }

        // `register_abbrev()` (`parse-options.c:497-517`): any earlier candidate
        // makes this one ambiguous unless `is_alias()` pairs them, and
        // `cmd_parseopt()` has no `alias_groups`, so `is_alias()` is 0
        // (:477-478) even for the *same* option registered twice — `--no-`
        // matches every negatable option both ways and names the last one twice.
        let register = |cand: (usize, bool), abbrev: &mut Option<(usize, bool)>, ambiguous: &mut Option<(usize, bool)>| {
            if let Some(prev) = *abbrev {
                *ambiguous = Some(prev);
            }
            *abbrev = Some(cand);
        };
        // `!strncmp(long_name, arg_start, arg_end - arg_start)`.
        if long_name.len() >= cmp_len && long_name.as_bytes()[..cmp_len] == start.as_bytes()[..cmp_len]
        {
            register((idx, sense), &mut abbrev, &mut ambiguous);
        }
        // `starts_with("no-", arg)`: whether the typed text is a prefix of `no-`,
        // which is what makes `--n` name every negatable option at once.
        if o.allow_unset() && "no-".starts_with(arg) {
            register((idx, !opt_unset), &mut abbrev, &mut ambiguous);
        }
    }

    if let (Some((ai, aunset)), Some((bi, bunset))) = (ambiguous, abbrev) {
        eprintln!(
            "error: ambiguous option: {arg} (could be --{}{} or --{}{})",
            if aunset { "no-" } else { "" },
            options[ai].long_name.as_deref().unwrap_or(""),
            if bunset { "no-" } else { "" },
            options[bi].long_name.as_deref().unwrap_or(""),
        );
        return LongResult::HelpError;
    }
    if let Some((idx, sense)) = abbrev {
        // `if (*arg_end) p->opt = arg_end + 1;`
        if eq < arg.len() {
            ctx.opt = Some(arg[eq + 1..].to_string());
        }
        return get_value_long(ctx, options, idx, sense, hit);
    }
    LongResult::Unknown
}

fn get_value_long(
    ctx: &mut PoCtx,
    options: &[PoOption],
    idx: usize,
    unset: bool,
    hit: &mut dyn FnMut(usize, Option<&str>, bool) -> Result<()>,
) -> LongResult {
    match get_value(ctx, options, idx, unset, false, hit) {
        ShortResult::Done => LongResult::Done,
        ShortResult::Error => LongResult::Error,
        ShortResult::Unknown => LongResult::Unknown,
    }
}

/// `get_value()`'s `OPTION_CALLBACK` arm (`parse-options.c:236-259`) — the only one
/// `cmd_parseopt()` builds:
///
/// ```c
/// if (unset)                                        p_unset = 1;
/// else if (opt->flags & PARSE_OPT_NOARG)            p_unset = 0;
/// else if (opt->flags & PARSE_OPT_OPTARG && !p->opt) p_unset = 0;
/// else if (get_arg(p, opt, flags, &arg))            return -1;
/// else { p_unset = 0; p_arg = arg; }
/// ```
///
/// `do_get_value()` (`parse-options.c:130-143`) refuses before any of that: a
/// value attached to a negated long option, a negated `!` option, and a value
/// attached (`--opt=v`, abbreviation included) to a long option that takes none.
/// `short` is `flags & OPT_SHORT`, under which the rest of `-abc` in `p->opt`
/// is the next switch and not a value.
fn get_value(
    ctx: &mut PoCtx,
    options: &[PoOption],
    idx: usize,
    unset: bool,
    short: bool,
    hit: &mut dyn FnMut(usize, Option<&str>, bool) -> Result<()>,
) -> ShortResult {
    let o = &options[idx];
    if unset && ctx.opt.is_some() {
        eprintln!("error: {} takes no value", optname(o, short, unset));
        return ShortResult::Error;
    }
    if unset && !o.allow_unset() {
        eprintln!("error: {} isn't available", optname(o, short, unset));
        return ShortResult::Error;
    }
    if !short && ctx.opt.is_some() && o.flags & PO_NOARG != 0 {
        eprintln!("error: {} takes no value", optname(o, short, unset));
        return ShortResult::Error;
    }
    let (arg, p_unset) = if unset {
        (None, true)
    } else if o.flags & PO_NOARG != 0 {
        (None, false)
    } else if o.flags & PO_OPTARG != 0 && ctx.opt.is_none() {
        (None, false)
    } else {
        // `get_arg()` (`parse-options.c:47-62`): the attached value, else the next
        // argument, else `%s requires a value`.
        match ctx.opt.take() {
            Some(v) => (Some(v), false),
            None => {
                if ctx.at + 1 < ctx.argv.len() {
                    ctx.at += 1;
                    (Some(ctx.argv[ctx.at].clone()), false)
                } else {
                    eprintln!("error: {} requires a value", optname(o, short, unset));
                    return ShortResult::Error;
                }
            }
        }
    };
    if hit(idx, arg.as_deref(), p_unset).is_err() {
        return ShortResult::Error;
    }
    ShortResult::Done
}

/// `optname()` (`parse-options.c:30-45`): named the way the option was *typed*,
/// `OPT_SHORT` as the switch and `OPT_LONG` as the long option.
fn optname(o: &PoOption, short: bool, unset: bool) -> String {
    let long = o.long_name.as_deref().unwrap_or("");
    match (short, unset) {
        (true, _) => format!("switch `{}'", o.short_name.unwrap_or_default()),
        (false, true) => format!("option `no-{long}'"),
        (false, false) => format!("option `{long}'"),
    }
}

/// `usage_with_options_internal()` (`parse-options.c:1312-1479`): the usage lines,
/// then one padded row per option, then a trailing blank line. `ctx_flags` carries
/// `PARSE_OPT_SHELL_EVAL`, which wraps the whole block in a `cat <<\EOF` heredoc —
/// and only ever on the stdout (`-h`) path, never on the stderr (error) one.
fn render_usage(
    out: &mut impl Write,
    usage: &[String],
    opts: &[PoOption],
    ctx_flags: u32,
) -> Result<()> {
    const USAGE_OPTS_WIDTH: usize = 26;
    let shell_eval = ctx_flags & CTX_SHELL_EVAL != 0;
    if shell_eval {
        write!(out, "cat <<\\EOF\n")?;
    }

    let mut prefix = "usage: ";
    let mut saw_empty_line = false;
    for entry in usage {
        if !saw_empty_line && entry.is_empty() {
            saw_empty_line = true;
        }
        for (j, line) in entry.split('\n').enumerate() {
            if saw_empty_line && !line.is_empty() {
                writeln!(out, "    {line}")?;
            } else if saw_empty_line {
                writeln!(out)?;
            } else if j == 0 {
                writeln!(out, "{prefix}{line}")?;
            } else {
                writeln!(out, "{:width$}{line}", "", width = "usage: ".len())?;
            }
        }
        prefix = "   or: ";
    }

    let mut need_newline = true;
    for o in opts {
        if o.group {
            writeln!(out)?;
            need_newline = false;
            if !o.help.is_empty() {
                writeln!(out, "{}", o.help)?;
            }
            continue;
        }
        if o.flags & PO_HIDDEN != 0 {
            continue;
        }
        if need_newline {
            writeln!(out)?;
            need_newline = false;
        }

        let mut row = String::from("    ");
        if let Some(c) = o.short_name {
            row.push('-');
            row.push(c);
        }
        if o.long_name.is_some() && o.short_name.is_some() {
            row.push_str(", ");
        }
        let mut positive_name: Option<&str> = None;
        if let Some(name) = o.long_name.as_deref() {
            if o.flags & PO_NONEG != 0 {
                row.push_str(&format!("--{name}"));
            } else if let Some(stem) = name.strip_prefix("no-") {
                positive_name = Some(stem);
                row.push_str(&format!("--{name}"));
            } else {
                row.push_str(&format!("--[no-]{name}"));
            }
        }
        if o.flags & PO_NOARG == 0 {
            row.push_str(&usage_argh(o));
        }
        write!(out, "{row}")?;

        let mut pos = display_width(&row);
        let help = if o.help.is_empty() { "" } else { o.help.as_str() };
        let mut rest = help;
        loop {
            let (chunk, tail) = match rest.find('\n') {
                Some(at) => (&rest[..=at], &rest[at + 1..]),
                None => (rest, ""),
            };
            if chunk.is_empty() {
                break;
            }
            usage_padding(out, pos)?;
            out.write_all(chunk.as_bytes())?;
            pos = 0;
            if tail.is_empty() {
                break;
            }
            rest = tail;
        }
        writeln!(out)?;

        // `if (positive_name) { if (find_option_by_long_name(...)) continue; … }`
        if let Some(stem) = positive_name {
            if opts.iter().any(|c| c.long_name.as_deref() == Some(stem)) {
                continue;
            }
            let row = format!("    --{stem}");
            write!(out, "{row}")?;
            usage_padding(out, display_width(&row))?;
            writeln!(out, "opposite of --no-{stem}")?;
        }
    }
    writeln!(out)?;
    // 2.56 appends `exit 0` so the `eval`ing script stops with success
    // (parse-options.c:1486-1487).
    if shell_eval {
        write!(out, "EOF\nexit 0\n")?;
    }
    let _ = USAGE_OPTS_WIDTH;
    Ok(())
}

/// `usage_padding()` (`parse-options.c:1296-1302`): pad to column 26, or wrap onto
/// a fresh line indented to it when the option row is already at least that wide.
fn usage_padding(out: &mut impl Write, pos: usize) -> Result<()> {
    const USAGE_OPTS_WIDTH: usize = 26;
    if pos < USAGE_OPTS_WIDTH {
        write!(out, "{:width$}", "", width = USAGE_OPTS_WIDTH - pos)?;
    } else {
        write!(out, "\n{:width$}", "", width = USAGE_OPTS_WIDTH)?;
    }
    Ok(())
}

/// `usage_argh()` (`parse-options.c:1237-1286`). The `<>` decoration is dropped
/// when the hint is already punctuated — or missing, in which case the hint itself
/// is the literal `...`.
fn usage_argh(o: &PoOption) -> String {
    let literal = o.argh.as_deref().is_none_or(|a| a.contains(['(', ')', '<', '>', '[', ']', '|']));
    let argh = o.argh.as_deref().unwrap_or("...");
    if o.flags & PO_OPTARG != 0 {
        if o.long_name.is_some() {
            if literal {
                format!("[={argh}]")
            } else {
                format!("[=<{argh}>]")
            }
        } else if literal {
            format!("[{argh}]")
        } else {
            format!("[<{argh}>]")
        }
    } else if literal {
        format!(" {argh}")
    } else {
        format!(" <{argh}>")
    }
}

/// `utf8_fprintf()`'s return value: the *column* count of what was printed, which
/// is what the padding is measured against.
fn display_width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}
