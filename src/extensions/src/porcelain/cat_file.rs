use anyhow::Result;
use std::io::{BufRead, Write};
use std::process::ExitCode;

use gix::bstr::{BStr, ByteSlice};
use gix::objs::tree::EntryKind;
use gix::objs::{Kind, TreeRefIter};

/// The usage block up to and including the `--use-mailmap` line.
pub(super) const USAGE_HEAD: &str = "\
usage: git cat-file <type> <object>
   or: git cat-file (-e | -p | -t | -s) <object>
   or: git cat-file (--textconv | --filters)
                    [<rev>:<path|tree-ish> | --path=<path|tree-ish> <rev>]
   or: git cat-file (--batch | --batch-check | --batch-command) [--batch-all-objects]
                    [--buffer] [--follow-symlinks] [--unordered]
                    [--textconv | --filters] [-Z]

Check object existence or emit object contents
    -e                    check if <object> exists
    -p                    pretty-print <object> content

Emit [broken] object attributes
    -t                    show object type (one of 'blob', 'tree', 'commit', 'tag', ...)
    -s                    show object size
    --[no-]use-mailmap    use mail map file
";

/// [`USAGE_HEAD`] as `usage_with_options_internal()` renders it for
/// `USAGE_FULL`: the hidden `--allow-unknown-type` is left in. Captured
/// byte-for-byte from stock git 2.55.0's `git cat-file --help-all`, cut at the
/// same `--mailmap` line [`USAGE_HEAD`] is cut at.
pub(super) const USAGE_HEAD_ALL: &str = r#"usage: git cat-file <type> <object>
   or: git cat-file (-e | -p | -t | -s) <object>
   or: git cat-file (--textconv | --filters)
                    [<rev>:<path|tree-ish> | --path=<path|tree-ish> <rev>]
   or: git cat-file (--batch | --batch-check | --batch-command) [--batch-all-objects]
                    [--buffer] [--follow-symlinks] [--unordered]
                    [--textconv | --filters] [-Z]

Check object existence or emit object contents
    -e                    check if <object> exists
    -p                    pretty-print <object> content

Emit [broken] object attributes
    -t                    show object type (one of 'blob', 'tree', 'commit', 'tag', ...)
    -s                    show object size
    --[no-]allow-unknown-type
                          historical option -- no-op
    --[no-]use-mailmap    use mail map file
"#;

/// `--mailmap` renders differently depending on **which option table** the block
/// was rendered from, not on which stream it went to.
///
/// `preprocess_options()` (parse-options.c:903-963) replaces each `OPTION_ALIAS`
/// slot with a copy of its source option — here `--use-mailmap`, an `OPT_BOOL`,
/// which carries `PARSE_OPT_NOARG`. Every block rendered from *inside*
/// `parse_options()` therefore sees the copy and prints no argument marker.
/// The builtin's own `usage_with_options()` calls run after `parse_options()`
/// has returned and are handed the **original** array, whose alias slot has no
/// `PARSE_OPT_NOARG`, so `usage_argh()` fires and prints `_("...")` for its null
/// `argh` (parse-options.c:1443-1445, 1286).
///
/// Verified against stock 2.55.0: `git cat-file -h`, `--help-all`, `--zzbogus`
/// and `-Q` all print `--[no-]mailmap`; bare `git cat-file` and
/// `git cat-file --batch --path=x` print `--[no-]mailmap ...`. The two blocks
/// are otherwise byte-identical.
const ALIAS_HELP: &str = "    --[no-]mailmap        alias of --use-mailmap\n";
const ALIAS_ERROR: &str = "    --[no-]mailmap ...    alias of --use-mailmap\n";

/// Everything after the `--mailmap` line.
pub(super) const USAGE_TAIL: &str = "
Batch objects requested on stdin (or --batch-all-objects)
    --batch[=<format>]    show full <object> or <rev> contents
    --batch-check[=<format>]
                          like --batch, but don't emit <contents>
    -Z                    stdin and stdout is NUL-terminated
    --batch-command[=<format>]
                          read commands from stdin
    --batch-all-objects   with --batch[-check]: ignores stdin, batches all known objects

Change or optimize batch output
    --[no-]buffer         buffer --batch output
    --[no-]follow-symlinks
                          follow in-tree symlinks
    --[no-]unordered      do not order objects before emitting them

Emit object (blob or tree) with conversion or filter (stand-alone, or with batch)
    --textconv            run textconv on object's content
    --filters             run filters on object's content
    --[no-]path blob|tree use a <path> for (--textconv | --filters); Not with 'batch'
    --[no-]filter <args>  object filtering

";

/// [`USAGE_TAIL`] for `USAGE_FULL`: the hidden `-z` is left in. Same capture,
/// same cut.
pub(super) const USAGE_TAIL_ALL: &str = r#"
Batch objects requested on stdin (or --batch-all-objects)
    --batch[=<format>]    show full <object> or <rev> contents
    --batch-check[=<format>]
                          like --batch, but don't emit <contents>
    -z                    stdin is NUL-terminated
    -Z                    stdin and stdout is NUL-terminated
    --batch-command[=<format>]
                          read commands from stdin
    --batch-all-objects   with --batch[-check]: ignores stdin, batches all known objects

Change or optimize batch output
    --[no-]buffer         buffer --batch output
    --[no-]follow-symlinks
                          follow in-tree symlinks
    --[no-]unordered      do not order objects before emitting them

Emit object (blob or tree) with conversion or filter (stand-alone, or with batch)
    --textconv            run textconv on object's content
    --filters             run filters on object's content
    --[no-]path blob|tree use a <path> for (--textconv | --filters); Not with 'batch'
    --[no-]filter <args>  object filtering

"#;

fn usage(alias: &str) -> String {
    format!("{USAGE_HEAD}{alias}{USAGE_TAIL}")
}

/// [`usage`] over the `USAGE_FULL` halves, for `--help-all`. The alias line is
/// still chosen by the caller: which spelling it gets depends on the option
/// table the block was rendered from, not on which block it is.
fn usage_all(alias: &str) -> String {
    format!("{USAGE_HEAD_ALL}{alias}{USAGE_TAIL_ALL}")
}

/// `cmd_cat_file()`'s `struct option options[]` (builtin/cat-file.c:1095-1130),
/// in table order, as [`super::resolve_long`] reads it. The four `--batch*`
/// entries, `--textconv` and `--filters` carry `PARSE_OPT_NONEG`.
const LONG_OPTS: &[super::LongOpt] = &[
    super::LongOpt { name: "allow-unknown-type", neg: true, arg: super::Arg::None },
    super::LongOpt { name: "use-mailmap", neg: true, arg: super::Arg::None },
    super::LongOpt { name: "mailmap", neg: true, arg: super::Arg::None },
    super::LongOpt { name: "batch", neg: false, arg: super::Arg::Optional },
    super::LongOpt { name: "batch-check", neg: false, arg: super::Arg::Optional },
    super::LongOpt { name: "batch-command", neg: false, arg: super::Arg::Optional },
    super::LongOpt { name: "batch-all-objects", neg: false, arg: super::Arg::None },
    super::LongOpt { name: "buffer", neg: true, arg: super::Arg::None },
    super::LongOpt { name: "follow-symlinks", neg: true, arg: super::Arg::None },
    super::LongOpt { name: "unordered", neg: true, arg: super::Arg::None },
    super::LongOpt { name: "textconv", neg: false, arg: super::Arg::None },
    super::LongOpt { name: "filters", neg: false, arg: super::Arg::None },
    super::LongOpt { name: "path", neg: true, arg: super::Arg::Required },
    super::LongOpt { name: "filter", neg: true, arg: super::Arg::Required },
];

/// `OPT_ALIAS(0, "mailmap", "use-mailmap")` (builtin/cat-file.c:1111).
/// `preprocess_options()` turns each alias into a copy of its source and records
/// the pair in `ctx->alias_groups`, which is the only thing that stops the two
/// from making each other ambiguous.
const ALIAS_GROUPS: &[&[&str]] = &[&["mailmap", "use-mailmap"]];

/// Print the usage block the way git's `usage_with_options()` does — on stderr,
/// with the `...` alias rendering.
fn usage_err() {
    eprint!("{}", usage(ALIAS_ERROR));
}

/// The block as `parse_options()` renders it — from the preprocessed table, so
/// the alias prints bare. This is the one an unknown option or switch gets.
fn parse_usage_err() {
    eprint!("{}", usage(ALIAS_HELP));
}

/// git prefixes a `fatal:` line, then a blank line, then the usage block.
fn die_usage(msg: &str) -> Result<ExitCode> {
    eprintln!("fatal: {msg}");
    eprintln!();
    usage_err();
    Ok(ExitCode::from(129))
}

/// git's single `OPT_CMDMODE` group for this builtin. `-t`/`-s`/`-p`/`-e` are the
/// query modes, `--textconv`/`--filters` the two content transforms, and
/// `--batch-all-objects` shares the same slot (value `'b'`) — which is why git
/// rejects it next to `-p` but accepts it next to `--batch`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Type,
    Size,
    Print,
    Exists,
    Textconv,
    Filters,
    AllObjects,
}

impl Mode {
    /// The spelling git uses when naming the option in diagnostics.
    fn flag(self) -> &'static str {
        match self {
            Mode::Type => "-t",
            Mode::Size => "-s",
            Mode::Print => "-p",
            Mode::Exists => "-e",
            Mode::Textconv => "--textconv",
            Mode::Filters => "--filters",
            Mode::AllObjects => "--batch-all-objects",
        }
    }

    /// git's `opt_cw`: the two transform modes are the only ones a batch stream
    /// tolerates, because they configure it rather than replace it.
    fn is_transform(self) -> bool {
        matches!(self, Mode::Textconv | Mode::Filters)
    }
}

/// The three batch dispatch modes (`--batch`, `--batch-check`, `--batch-command`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum BatchKind {
    /// `--batch`: emit the info line, then the object contents.
    Contents,
    /// `--batch-check`: emit the info line only.
    Check,
    /// `--batch-command`: read `info`/`contents`/`flush` commands from stdin.
    Command,
}

/// Everything `parse_options()` reads out of the command line.
struct Parsed<'a> {
    mode: Option<Mode>,
    batch: Option<BatchKind>,
    batch_format: Option<String>,
    buffer: Option<bool>,
    unordered: bool,
    nul_in: bool,
    nul_out: bool,
    nul_flag: Option<&'static str>,
    path: Option<String>,
    filter: Option<String>,
    use_mailmap: bool,
    follow_symlinks: bool,
    positional: Vec<&'a str>,
}

/// `parse_options()` alone: what it refuses is the exit code in `Err`, the diagnostic already
/// printed.
fn parse(args: &[String]) -> std::result::Result<Parsed<'_>, ExitCode> {
    let mut mode: Option<Mode> = None;
    let mut batch: Option<BatchKind> = None;
    let mut batch_dup = false;
    let mut batch_format: Option<String> = None;
    // git's `batch.buffer_output`, a tristate: -1 until `--buffer`/`--no-buffer`
    // is seen (archive of the option table in `cmd_cat_file()`), and *any* of the
    // two — the negation included — makes the flag a batch-mode-only option.
    let mut buffer: Option<bool> = None;
    let mut unordered = false;
    let mut nul_in = false;
    let mut nul_out = false;
    let mut nul_flag: Option<&'static str> = None;
    let mut path: Option<String> = None;
    let mut filter: Option<String> = None;
    let mut use_mailmap = false;
    let mut follow_symlinks = false;
    let mut positional: Vec<&str> = Vec::new();
    let mut end_of_options = false;

    // Record a batch mode, flagging a second one so the "only one batch option"
    // diagnostic fires exactly as git's does.
    macro_rules! set_batch {
        ($kind:expr, $fmt:expr) => {{
            if batch.is_some() {
                batch_dup = true;
            } else {
                batch = Some($kind);
                batch_format = $fmt;
            }
        }};
    }

    // git's cmdmode slot. `parse_options` rejects the first conflicting pair it
    // meets and names the newcomer before the option already in effect; repeating
    // the same mode is not a conflict.
    macro_rules! set_mode {
        ($next:expr) => {{
            let next = $next;
            if let Some(prev) = mode {
                if prev != next {
                    eprintln!(
                        "error: options '{}' and '{}' cannot be used together",
                        next.flag(),
                        prev.flag()
                    );
                    return Err(ExitCode::from(129));
                }
            }
            mode = Some(next);
        }};
    }

    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        let arg = arg.as_str();

        if end_of_options {
            positional.push(arg);
            continue;
        }
        if arg == "--" {
            end_of_options = true;
            continue;
        }

        // `if (internal_help && !strcmp(arg + 2, "help-all"))`
        // (parse-options.c:1122): tested on the token as typed, after the `--`
        // break above and ahead of the abbreviation resolver, because it is a
        // `strcmp` — `--help-a` and `--help-all=x` stay unknown options. It
        // renders `USAGE_FULL`, which keeps the hidden `--allow-unknown-type`
        // and `-z`; the `--mailmap` line is still the in-`parse_options()`
        // spelling, because this block is rendered from inside it.
        if arg == "--help-all" {
            return Err(super::show_usage(&usage_all(ALIAS_HELP)));
        }

        let raw = arg;
        if let Some(code) = super::long_takes_no_value_aliased(arg, LONG_OPTS, ALIAS_GROUPS) {
            return Err(code);
        }
        let resolved = match super::canonical_long_aliased(arg, LONG_OPTS, ALIAS_GROUPS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Err(super::ambiguous_option(
                    arg,
                    &first,
                    &second,
                    &usage(ALIAS_HELP),
                ))
            }
        };
        let arg = resolved.as_ref();

        if let Some(long) = arg.strip_prefix("--") {
            // Split `--opt=value` so the value never reaches the name match.
            let (name, attached) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            match name {
                "batch" => set_batch!(BatchKind::Contents, attached),
                "batch-check" => set_batch!(BatchKind::Check, attached),
                "batch-command" => set_batch!(BatchKind::Command, attached),
                "batch-all-objects" => set_mode!(Mode::AllObjects),
                // Hidden compat boolean. git accepts it (and its `--no-` form)
                // as a no-op for every object gix can represent; it only alters
                // reading of loose objects whose type header is not one of the
                // known types, which gix cannot decode at all — so there is no
                // additional behavior to port for the representable domain.
                "allow-unknown-type" | "no-allow-unknown-type" => {}
                "buffer" => buffer = Some(true),
                "no-buffer" => buffer = Some(false),
                "unordered" => unordered = true,
                "no-unordered" => unordered = false,
                "follow-symlinks" => follow_symlinks = true,
                "no-follow-symlinks" => follow_symlinks = false,
                "textconv" => set_mode!(Mode::Textconv),
                "filters" => set_mode!(Mode::Filters),
                "use-mailmap" | "mailmap" => use_mailmap = true,
                "no-use-mailmap" | "no-mailmap" => use_mailmap = false,
                "no-path" => path = None,
                "no-filter" => filter = None,
                // `--path` / `--filter` are `OPT_STRING`: value may be attached
                // with `=` or supplied as the following argument.
                "path" | "filter" => {
                    let value = match attached {
                        Some(v) => v,
                        None => match iter.peek() {
                            Some(next) => {
                                let value = next.to_string();
                                iter.next();
                                value
                            }
                            // `get_arg()` returns `PARSE_OPT_ERROR`, which
                            // `parse_options()` answers with a bare `exit(129)`
                            // — no usage block, unlike the unknown-option arm.
                            None => {
                                eprintln!("error: option `{name}' requires a value");
                                return Err(ExitCode::from(129));
                            }
                        },
                    };
                    if name == "path" {
                        path = Some(value);
                    } else {
                        filter = Some(value);
                    }
                }
                _ => {
                    eprintln!("error: unknown option `{long}'");
                    parse_usage_err();
                    return Err(ExitCode::from(129));
                }
            }
            continue;
        }

        // A lone `-` is a positional; anything else starting with `-` is a
        // (possibly bundled) run of short options, exactly as parse-options
        // treats it.
        if arg.len() > 1 {
            if let Some(shorts) = arg.strip_prefix('-') {
                for c in shorts.chars() {
                    let next = match c {
                        't' => Some(Mode::Type),
                        's' => Some(Mode::Size),
                        'p' => Some(Mode::Print),
                        'e' => Some(Mode::Exists),
                        'Z' => {
                            // `-Z`: NUL-terminate both stdin records and stdout.
                            nul_in = true;
                            nul_out = true;
                            nul_flag = Some("-Z");
                            None
                        }
                        'z' => {
                            // `-z`: deprecated form — NUL-terminate stdin only;
                            // stdout records stay newline-delimited.
                            nul_in = true;
                            nul_flag = Some("-z");
                            None
                        }
                        'h' => {
                            return Err(super::show_usage(&usage(ALIAS_HELP)));
                        }
                        _ => {
                            eprintln!("error: unknown switch `{c}'");
                            parse_usage_err();
                            return Err(ExitCode::from(129));
                        }
                    };
                    if let Some(next) = next {
                        set_mode!(next);
                    }
                }
                continue;
            }
        }

        // A non-option argument is handed back unchanged by the resolver, so
        // this keeps `positional` borrowed from `args`.
        positional.push(raw);
    }

    if batch_dup {
        eprintln!("error: only one batch option may be specified");
        return Err(ExitCode::from(129));
    }
    Ok(Parsed {
        mode,
        batch,
        batch_format,
        buffer,
        unordered,
        nul_in,
        nul_out,
        nul_flag,
        path,
        filter,
        use_mailmap,
        follow_symlinks,
        positional,
    })
}

/// `git cat-file` — inspect objects in the database.
///
/// Implemented modes:
///   * `git cat-file -t <object>` → object type
///   * `git cat-file -s <object>` → object size in bytes
///   * `git cat-file -p <object>` → pretty-printed content
///   * `git cat-file -e <object>` → exit 0 if the object exists, 1 if it does not
///   * `git cat-file <type> <object>` → raw content, after peeling to `<type>`
///   * `git cat-file (--batch | --batch-check | --batch-command)` → batch stream
///   * `git cat-file --filters <rev>:<path>` → object with worktree filters applied
///   * `git cat-file --batch --filters` → batch stream, each blob smudged by path
///   * `git cat-file --textconv <rev>:<path>` → object rendered by the
///     `diff.<driver>.textconv` program the path's `diff` gitattribute names,
///     falling back to `-p` output when no driver applies
///   * `git cat-file --batch --textconv` → batch stream, each blob run through the
///     textconv program for the path given after the object name
///
/// `--use-mailmap`/`--mailmap` rewrites author/committer/tagger identities in
/// commit and tag output. `--batch-all-objects`, `--buffer`, `--unordered`, `-Z`
/// (NUL stdin+stdout), `-z` (NUL stdin only) and `--filter` shape the batch
/// stream. `--allow-unknown-type` is accepted as a hidden no-op (git only uses
/// it to read loose objects of an unknown type, which gix cannot decode).
///
/// `--follow-symlinks` (batch modes only) resolves each `<rev>:<path>` request by
/// walking the tree and following in-tree symlink blobs — a port of git's
/// `get_tree_entry_follow_symlinks` (tree-walk.c) driving `batch_one_object`
/// (builtin/cat-file.c): a symlink that escapes the tree (absolute target or `..`
/// past the root) prints `symlink <len>\n<path>`, a broken one `dangling
/// <len>\n<name>`, a cycle `loop <len>\n<name>`, and a non-directory prefix
/// `notdir <len>\n<name>`.
///
/// `--textconv` runs the external program named by `diff.<driver>.textconv` for
/// the driver the path's `diff` gitattribute selects, over a temporary copy of
/// the blob in its checked-out form — a port of `userdiff_find_by_path()` plus
/// `prep_temp_blob()`/`run_textconv()`. `diff.<driver>.cachetextconv` is not read:
/// it only decides whether the result is memoised in a notes tree, and no output
/// depends on it.
///
/// Not ported: the `%(objectsize:disk)` / `%(deltabase)` format atoms (require
/// pack-entry internals gix's header lookup does not expose), and `--filter` specs
/// beyond `blob:none` / `blob:limit=<n>` / `object:type=<t>`.
pub fn cat_file(args: &[String]) -> Result<ExitCode> {
    let Parsed {
        mode,
        batch,
        batch_format,
        buffer,
        unordered,
        nul_in,
        nul_out,
        nul_flag,
        path,
        filter,
        use_mailmap,
        follow_symlinks,
        positional,
    } = match parse(args) {
        Ok(parsed) => parsed,
        Err(code) => return Ok(code),
    };

    // `cmd_cat_file()` runs `git_default_config` first (the dispatcher's gate) and reaches
    // `prepare_repo_settings()` only after `parse_options()`, so a refused option is the 129 a
    // bad settings value cannot pre-empt. The dispatcher leaves `cat-file` to this order
    // (`parse_before_settings`).
    if let Ok(repo) = crate::setup::discover() {
        crate::repo_settings::RepoSettings::load(&repo).map_err(crate::fatal::die)?;
    }

    // ---- cross-option validation, in git's order ---------------------------

    // Split the cmdmode slot into the three roles it plays. `--textconv` and
    // `--filters` become the batch stream's transform (git's `transform_mode`)
    // rather than a mode of their own; `--batch-all-objects` is a batch modifier;
    // everything else is a standalone query.
    let textconv = mode == Some(Mode::Textconv);
    let filters = mode == Some(Mode::Filters);
    let all_objects = mode == Some(Mode::AllObjects);
    let transform = mode.filter(|m| m.is_transform());
    let mode = mode.filter(|m| !m.is_transform() && *m != Mode::AllObjects);

    if let (Some(m), Some(_)) = (mode, batch) {
        return die_usage(&format!("'{}' is incompatible with batch mode", m.flag()));
    }

    if path.is_some() && transform.is_none() {
        return die_usage("'--path=<path|tree-ish>' needs '--filters' or '--textconv'");
    }

    // ```c
    // if (batch.enabled)
    //         ;
    // else if (batch.follow_symlinks)
    //         usage_msg_optf(_("'%s' requires a batch mode"), ..., "--follow-symlinks");
    // else if (batch.buffer_output >= 0)
    //         usage_msg_optf(_("'%s' requires a batch mode"), ..., "--buffer");
    // else if (batch.all_objects)
    //         usage_msg_optf(_("'%s' requires a batch mode"), ..., "--batch-all-objects");
    // else if (input_nul_terminated)
    //         usage_msg_optf(_("'%s' requires a batch mode"), ..., "-z");
    // else if (nul_terminated)
    //         usage_msg_optf(_("'%s' requires a batch mode"), ..., "-Z");
    // ```
    //
    // (`cmd_cat_file()`, builtin/cat-file.c:1185-1201.) One chain, in this order,
    // and it runs *before* the `<object> required with '-e'` arity checks — so
    // `git cat-file -e --buffer` is diagnosed as the misplaced `--buffer`, not as
    // a missing operand.
    if batch.is_none() {
        if follow_symlinks {
            return die_usage("'--follow-symlinks' requires a batch mode");
        }
        if buffer.is_some() {
            return die_usage("'--buffer' requires a batch mode");
        }
        if all_objects {
            return die_usage("'--batch-all-objects' requires a batch mode");
        }
    }

    if filter.is_some() && batch.is_none() {
        // git prints this bare line (no `fatal:`) and the usage exit code.
        eprintln!("usage: objects filter only supported in batch mode");
        return Ok(ExitCode::from(129));
    }

    // The `-z`/`-Z` tail of the chain above, kept after the objects-filter
    // diagnostic because git runs that one earlier still (builtin/cat-file.c:1160-1167).
    if let Some(flag) = nul_flag {
        if batch.is_none() {
            return die_usage(&format!("'{flag}' requires a batch mode"));
        }
    }

    // The arity check hangs off the no-`opt` arm: `--textconv`/`--filters` fill `opt` (they
    // are `cmdmode` options), so a batch run under either never reaches it and its
    // positionals are ignored.
    if batch.is_some() && !all_objects && transform.is_none() && !positional.is_empty() {
        return die_usage("batch modes take no arguments");
    }

    // Both transforms are ported inside a batch too (git's `transform_mode`):
    // `--filters` smudges each blob through the worktree pipeline, `--textconv`
    // runs its `diff.*.textconv` program, both keyed by the per-record path.

    // ---- dispatch ----------------------------------------------------------

    if let Some(kind) = batch {
        return run_batch(
            kind,
            batch_format.as_deref(),
            all_objects,
            // `if (batch.buffer_output < 0) batch.buffer_output = batch.all_objects;`
            // (builtin/cat-file.c:1210-1211): `--batch-all-objects` buffers by
            // default, every other batch does not.
            buffer.unwrap_or(all_objects),
            unordered,
            nul_in,
            nul_out,
            filter.as_deref(),
            use_mailmap,
            transform,
            follow_symlinks,
        );
    }

    if filters {
        return run_filters(&positional, path.as_deref());
    }
    if textconv {
        return run_textconv(&positional, path.as_deref(), use_mailmap);
    }

    let repo = crate::setup::discover()?;

    // Mode-less `<type> <object>` form and the arity rules for the cmdmode form.
    let Some(mode) = mode else {
        return match positional.len() {
            0 => {
                usage_err();
                Ok(ExitCode::from(129))
            }
            2 => type_mode(&repo, positional[0], positional[1], use_mailmap),
            n => die_usage(&format!(
                "only two arguments allowed in <type> <object> mode, not {n}"
            )),
        };
    };

    if positional.is_empty() {
        return die_usage(&format!("<object> required with '{}'", mode.flag()));
    }
    if positional.len() > 1 {
        return die_usage("too many arguments");
    }
    let spec = positional[0];

    let Some(oid) = crate::objname::resolve(&repo, spec) else {
        // `cat_one_file()` resolves with `GET_OID_RECORD_PATH | GET_OID_ONLY_TO_DIE`
        // (builtin/cat-file.c:101), and `only_to_die` makes
        // `get_oid_with_context_1()` die *inside* the lookup with the specific
        // diagnosis before the blanket message below can run:
        // `diagnose_invalid_index_path()` for the `:<stage>:<path>` form
        // (object-name.c:1985) and `diagnose_invalid_oid_path()` for `<rev>:<path>`
        // (object-name.c:2022). Only a name neither branch can explain reaches
        // `die("Not a valid object name %s")` (builtin/cat-file.c:112).
        if let Some(msg) = crate::objpath::misspelt_object_name(&repo, spec) {
            eprintln!("fatal: {msg}");
        } else if let crate::objpath::Split::Tree { rev, .. } = crate::objpath::split(spec) {
            // The `<rev>:<path>` arm whose *revision* half is what failed:
            // `die(_("invalid object name '%.*s'."), len, name)` (object-name.c:2035),
            // naming only the part before the colon.
            eprintln!("fatal: invalid object name '{rev}'.");
        } else {
            eprintln!("fatal: Not a valid object name {spec}");
        }
        return Ok(ExitCode::from(128));
    };

    match mode {
        // `-e` is silent on both paths: 0 when present, 1 when absent.
        // `odb_has_object()` with `ODB_HAS_OBJECT_RECHECK_PACKED | ODB_HAS_OBJECT_FETCH_PROMISOR`
        // (builtin/cat-file.c:189-192): a miss gets the second read.
        Mode::Exists => {
            let empty_tree = oid == gix::hash::ObjectId::empty_tree(oid.kind());
            if empty_tree || repo.objects.contains_recheck(&oid) {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::from(1))
            }
        }
        // `case 's'` without `--use-mailmap` asks for `sizep` alone (builtin/cat-file.c:170-187),
        // which `packed_object_info()` answers from the entry's header without ever checking its type
        // (packfile.c:1330-1350).
        Mode::Size if !use_mailmap => {
            // The empty tree is the in-memory source's, asked ahead of every other one
            // (odb/source-inmemory.c:15-34, odb.c:557-558).
            let size = match oid == gix::hash::ObjectId::empty_tree(oid.kind()) {
                true => Ok(Some(0)),
                false => repo.objects.try_size(&oid),
            };
            let Ok(Some(size)) = size else {
                eprintln!("fatal: git cat-file: could not get object info");
                return Ok(ExitCode::from(128));
            };
            println!("{size}");
            Ok(ExitCode::SUCCESS)
        }
        Mode::Type | Mode::Size => {
            let Ok(header) = repo.find_header(oid) else {
                eprintln!("fatal: git cat-file: could not get object info");
                return Ok(ExitCode::from(128));
            };
            match mode {
                Mode::Type => println!("{}", header.kind()),
                // `case 's'` (builtin/cat-file.c:154-169): under `--use-mailmap` a
                // commit or tag reports its length after the identities are rewritten.
                _ if use_mailmap && matches!(header.kind(), Kind::Commit | Kind::Tag) => {
                    let mm = crate::mailmap::Mailmap::read(Some(&repo));
                    println!("{}", apply_mailmap(&repo.find_object(oid)?.data, &mm).len());
                }
                _ => println!("{}", header.size()),
            }
            Ok(ExitCode::SUCCESS)
        }
        Mode::Print => {
            // `case 'p'` asks `odb_read_object_info()` for the type first, and only then reads the
            // object, through `odb_read_object()`, which dies on a corrupt one (builtin/cat-file.c:214-236).
            if repo.find_header(oid).is_err() {
                eprintln!("fatal: Not a valid object name {spec}");
                return Ok(ExitCode::from(128));
            }
            let Ok(object) = repo.find_object(oid) else {
                eprintln!("fatal: Not a valid object name {spec}");
                return Ok(ExitCode::from(128));
            };
            print_object(&repo, oid, &object.data, object.kind, use_mailmap)
        }
        // Handled before the repository is opened.
        Mode::Textconv | Mode::Filters | Mode::AllObjects => unreachable!(
            "the transform and batch-modifier cmdmodes are dispatched earlier"
        ),
    }
}

/// git's `case 'p'` of `cat_one_file()`: a tree is rendered the way `git ls-tree`
/// renders it, and every other object is emitted raw — with mailmap rewriting of
/// commit/tag identities when `--use-mailmap` was given. `--textconv` falls
/// through to exactly this when no textconv driver applies to the path.
fn print_object(
    repo: &gix::Repository,
    oid: gix::hash::ObjectId,
    data: &[u8],
    kind: Kind,
    use_mailmap: bool,
) -> Result<ExitCode> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if kind == Kind::Tree {
        write_tree_listing(&mut out, data, oid.kind())?;
    } else if use_mailmap && matches!(kind, Kind::Commit | Kind::Tag) {
        let mm = crate::mailmap::Mailmap::read(Some(repo));
        out.write_all(&apply_mailmap(data, &mm))?;
    } else {
        // blob / commit / tag: raw content, no added newline.
        out.write_all(data)?;
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// The `git cat-file <type> <object>` form: resolve the object, peel it to the
/// requested type, and emit its raw bytes. Unlike `-p` this never pretty-prints;
/// a tree comes out in its on-disk binary encoding.
fn type_mode(
    repo: &gix::Repository,
    type_name: &str,
    spec: &str,
    use_mailmap: bool,
) -> Result<ExitCode> {
    // git resolves the object before it validates the type name.
    let Some(oid) = crate::objname::resolve(repo, spec) else {
        eprintln!("fatal: Not a valid object name {spec}");
        return Ok(ExitCode::from(128));
    };

    let Ok(want) = Kind::from_bytes(type_name.as_bytes()) else {
        eprintln!("fatal: invalid object type \"{type_name}\"");
        return Ok(ExitCode::from(128));
    };

    // `read_object_with_reference()` returning NULL — which covers an id that
    // resolved but is not in the odb — is git's "bad file", the same message the
    // failed peel below reports.
    let Ok(object) = repo.find_object(oid) else {
        eprintln!("fatal: git cat-file {spec}: bad file");
        return Ok(ExitCode::from(128));
    };

    // Mirrors git's `read_object_with_reference`: follow tags to their target
    // and commits to their tree until `want` is reached, else "bad file".
    let Ok(peeled) = object.peel_to_kind(want) else {
        eprintln!("fatal: git cat-file {spec}: bad file");
        return Ok(ExitCode::from(128));
    };

    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if use_mailmap && matches!(want, Kind::Commit | Kind::Tag) {
        let mm = crate::mailmap::Mailmap::read(Some(repo));
        out.write_all(&apply_mailmap(&peeled.data, &mm))?;
    } else {
        out.write_all(&peeled.data)?;
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// `git cat-file --filters (<rev>:<path> | --path=<path> <rev>)`: emit the blob
/// after applying the worktree smudge pipeline (eol, working-tree-encoding,
/// ident, and configured `filter.*.smudge` drivers) for `<path>`.
fn run_filters(positional: &[&str], path: Option<&str>) -> Result<ExitCode> {
    if positional.is_empty() {
        return die_usage("<rev> required with '--filters'");
    }
    if positional.len() > 1 {
        return die_usage("too many arguments");
    }
    let spec = positional[0];

    // git resolves the object first, then insists on a path for it.
    let repo = crate::setup::discover()?;
    let id = match resolve_transform_spec(&repo, spec) {
        Ok(id) => id,
        Err(code) => return Ok(code),
    };
    let rela = match required_path(spec, path) {
        Ok(p) => p,
        Err(code) => return Ok(code),
    };

    let Ok(object) = repo.find_object(id) else {
        eprintln!("fatal: Not a valid object name {spec}");
        return Ok(ExitCode::from(128));
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    // git's `filter_object()` only runs the pipeline over a blob; anything else
    // (a tree from `<rev>:`, a commit reached through `--path`) is written raw.
    if object.kind == Kind::Blob {
        let blob = object.data.clone();
        let (mut pipeline, _index) = repo.filter_pipeline(None)?;
        let mut converted = pipeline.convert_to_worktree(
            &blob,
            rela.as_bytes().as_bstr(),
            gix::filter::plumbing::driver::apply::Delay::Forbid,
        )
        // `convert_to_working_tree()` dies on a required filter that fails
        // (convert.c:1518), naming the path and the driver.
        .map_err(|e| crate::fatal::die(e.to_string()))?;
        std::io::copy(&mut converted, &mut out)?;
        drop(converted);
    } else {
        out.write_all(&object.data)?;
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// The `<path>` both transforms need, from `--path=<p>` or from the `<rev>:<path>`
/// spec. git asks `get_oid_with_context()` for it with `GET_OID_REQUIRE_PATH`, so
/// a spec with no `:` at all dies with exit 128 and no usage block. A `<rev>:` with
/// an empty tail does carry a path — the root tree's — and is accepted.
fn required_path(spec: &str, path: Option<&str>) -> std::result::Result<String, ExitCode> {
    match path {
        Some(p) => Ok(p.to_string()),
        None => match spec.split_once(':') {
            Some((_, p)) => Ok(p.to_string()),
            None => {
                eprintln!("fatal: <object>:<path> required, only <object> '{spec}' given");
                Err(ExitCode::from(128))
            }
        },
    }
}

/// Resolve a transform mode's `<rev>[:<path>]` argument, reproducing the
/// diagnostics `get_oid_with_context_1()` and `diagnose_invalid_oid_path()`
/// (object-name.c) print. The blanket "Not a valid object name" only covers a
/// bare `<rev>` that does not resolve; once a `:` is present git reports either
/// the bad revision or the missing path, and says whether the path is at least
/// present in the working tree.
fn resolve_transform_spec(
    repo: &gix::Repository,
    spec: &str,
) -> std::result::Result<gix::hash::ObjectId, ExitCode> {
    if let Some(id) = crate::objname::resolve(repo, spec) {
        return Ok(id);
    }
    let Some((rev, file)) = spec.split_once(':') else {
        eprintln!("fatal: Not a valid object name {spec}");
        return Err(ExitCode::from(128));
    };
    // `:<path>` is the index form, whose miss `diagnose_invalid_index_path()`
    // words differently because two sources were consulted.
    if rev.is_empty() {
        eprintln!("fatal: path '{file}' does not exist (neither on disk nor in the index)");
        return Err(ExitCode::from(128));
    }
    if crate::objname::resolve(repo, rev).is_none() {
        eprintln!("fatal: invalid object name '{rev}'.");
        return Err(ExitCode::from(128));
    }
    if std::path::Path::new(file).exists() {
        eprintln!("fatal: path '{file}' exists on disk, but not in '{rev}'");
    } else {
        eprintln!("fatal: path '{file}' does not exist in '{rev}'");
    }
    Err(ExitCode::from(128))
}

// ---- textconv --------------------------------------------------------------

/// git's textconv machinery — `userdiff_find_by_path()` (userdiff.c) plus
/// `fill_textconv()`/`run_textconv()` (diff.c): map a path to the driver named by
/// its `diff` gitattribute, look up that driver's `diff.<name>.textconv` program,
/// and run it over the blob's checked-out content.
///
/// The two halves are also useful on their own, and `diff-pairs` drives them
/// separately for `--ext-diff`: [`Textconv::driver_name`] answers the attribute
/// lookup and [`Textconv::prep_temp_blob`] materialises a side for the external
/// diff program.
pub(crate) struct Textconv<'repo> {
    repo: &'repo gix::Repository,
    /// The gitattributes stack in git's default check-in direction (worktree
    /// `.gitattributes` first, index as the fallback), which is what
    /// `userdiff_find_by_path()` queries.
    stack: gix::AttributeStack<'repo>,
    outcome: gix::attrs::search::Outcome,
    /// `prep_temp_blob()` writes the *worktree* form of the blob, so the program
    /// sees what a checkout would have produced.
    pipeline: gix::filter::Pipeline<'repo>,
    _index: gix::worktree::IndexPersistedOrInMemory,
    /// `settings.big_file_threshold` (repo-settings.c:167-173), read by the first
    /// `diff_filespec_is_binary()` that asks it; see [`super::filespec`].
    pub(super) big_file_threshold: std::cell::OnceCell<Result<u64, String>>,
}

/// Whether the blob was converted, and how it failed if it was not.
pub(crate) enum Converted {
    /// The driver's stdout.
    Text(Vec<u8>),
    /// No `diff` attribute, no such driver, or the driver has no `textconv`:
    /// `textconv_object()` returns 0 and git falls through to plain output.
    NoDriver,
    /// `run_textconv()` returned NULL, which `fill_textconv()` turns into
    /// `die(_("unable to read files to diff"))`.
    Failed,
}

impl<'repo> Textconv<'repo> {
    pub(crate) fn new(repo: &'repo gix::Repository) -> Result<Self> {
        // Quiet: both checks report through the stacks the process shares
        // ([`crate::unpack_sparse::check_attrs`]).
        gix::attrs::search::without_parse_reports(|| Self::new_quiet(repo))
    }

    fn new_quiet(repo: &'repo gix::Repository) -> Result<Self> {
        let (pipeline, index) = repo.filter_pipeline(None)?;
        // The stack copies out the id-mappings it needs, so the index it was
        // built from does not have to outlive it.
        let worktree_index = repo.index_or_empty()?;
        let stack = repo.attributes_only(
            &worktree_index,
            gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
        )?;
        Ok(Self {
            repo,
            stack,
            outcome: gix::attrs::search::Outcome::default(),
            pipeline,
            _index: index,
            big_file_threshold: std::cell::OnceCell::new(),
        })
    }

    /// `userdiff_find_by_path()`: the name of the driver the path's `diff`
    /// gitattribute selects. The boolean forms (`diff` / `-diff`) pick git's
    /// built-in true/false drivers, which carry no user configuration at all, so
    /// they answer `None` here just as an unset attribute does.
    pub(crate) fn driver_name(&mut self, path: &BStr) -> Result<Option<String>> {
        // `<rev>:` names the root tree with an empty path; no pattern matches it,
        // so no driver applies.
        if path.is_empty() {
            return Ok(None);
        }
        // The stack only knows an attribute's name once a file declaring it has
        // been parsed, so descend first, then size the outcome, then match.
        crate::unpack_sparse::check_attrs(self.repo, crate::unpack_sparse::Check::Diff, path);
        let path = attr_lookup_path(path);
        let path = path.as_ref();
        let mode = Some(gix::index::entry::Mode::FILE);
        let _ = self.stack.at_entry(path, mode)?;
        self.outcome
            .initialize_with_selection(self.stack.attributes_collection(), ["diff"]);
        let platform = self.stack.at_entry(path, mode)?;
        platform.matching_attributes(&mut self.outcome);

        let Some(m) = self.outcome.iter_selected().next() else {
            return Ok(None);
        };
        let gix::attrs::StateRef::Value(value) = m.assignment.state else {
            return Ok(None);
        };
        Ok(Some(value.as_bstr().to_str_lossy().into_owned()))
    }

    /// `userdiff_find_by_path()` + `userdiff_get_textconv()`: the `diff` attribute
    /// must carry a driver *name*, and that driver must configure
    /// `diff.<name>.textconv`.
    fn program(&mut self, path: &BStr) -> Result<Option<String>> {
        let Some(name) = self.driver_name(path)? else {
            return Ok(None);
        };
        Ok(diff_driver_config(self.repo, &name, "textconv"))
    }

    /// `get_textconv()` (diff.c:7745) for a valid filespec at `path`: whether its driver names a
    /// converter.
    pub(crate) fn has_textconv(&mut self, path: &BStr) -> Result<bool> {
        Ok(self.program(path)?.is_some())
    }

    /// `textconv_object()`: run the path's textconv program over `blob`, or report
    /// that no driver applies.
    pub(crate) fn convert(&mut self, path: &BStr, blob: &[u8]) -> Result<Converted> {
        let Some(program) = self.program(path)? else {
            return Ok(Converted::NoDriver);
        };
        Ok(match self.run(&program, path, blob)? {
            Some(text) => Converted::Text(text),
            None => Converted::Failed,
        })
    }

    /// `prep_temp_blob()` + `run_textconv()`: materialise the blob in a private
    /// temporary directory under its own basename — the name the program is handed
    /// — and capture the program's stdout. `None` when the program could not be
    /// started or exited non-zero, which is git's NULL return.
    ///
    /// `run_textconv()` (diff.c:7758-7772) builds its `child_process` with `child.out
    /// = -1` alone: only stdout is a pipe, so the program's *stderr* is the one git
    /// itself is writing to and its complaints reach the terminal. Measured against
    /// git 2.55.0, `git -c diff.markdown.textconv='tr a-z A-Z' diff HEAD~2 HEAD~1 --
    /// docs/manual.md` prints `tr`'s own four-line usage ahead of `fatal: unable to
    /// read files to diff`; capturing stderr here swallowed it.
    pub(crate) fn run(&mut self, program: &str, path: &BStr, blob: &[u8]) -> Result<Option<Vec<u8>>> {
        let dir = temp_blob_dir()?;
        let file = self.prep_temp_blob(&dir, path, blob)?;

        let mut cmd = crate::external::prepare_shell_cmd_str(program, [&file]);
        let output = cmd.stderr(std::process::Stdio::inherit()).output();
        let _ = std::fs::remove_dir_all(&dir);
        // `start_command()` reports a program it could not start with
        // `error_errno("cannot run %s", cmd->args.v[0])` (run-command.c:759-761)
        // before `run_textconv()` hands back NULL.
        if let Err(e) = &output {
            eprintln!("error: cannot run {}: {}", cmd.get_program().to_string_lossy(), crate::external::strerror(e));
        }

        match output {
            Ok(o) if o.status.success() => Ok(Some(o.stdout)),
            _ => Ok(None),
        }
    }

    /// `prep_temp_blob()` (diff.c): write `blob`'s *worktree* form into `dir` under
    /// `path`'s basename — the name the program is handed — so a path with
    /// smudge/eol/ident filters reaches the program checked out.
    pub(crate) fn prep_temp_blob(
        &mut self,
        dir: &std::path::Path,
        path: &BStr,
        blob: &[u8],
    ) -> Result<std::path::PathBuf> {
        let base = path
            .rsplit(|&b| b == b'/')
            .find(|c| !c.is_empty())
            .unwrap_or(b"blob");
        let file = dir.join(std::ffi::OsString::from(
            String::from_utf8_lossy(base).into_owned(),
        ));
        // `convert_to_working_tree()`'s `convert_attrs()` (convert.c:1467-1479).
        crate::unpack_sparse::convert_attrs(
            self.repo,
            path,
            crate::unpack_sparse::Istate::Current,
            crate::unpack_sparse::Direction::Checkin,
        );
        let mut converted = self.pipeline.convert_to_worktree(
            blob,
            attr_lookup_path(path).as_ref(),
            gix::filter::plumbing::driver::apply::Delay::Forbid,
        )
        // `convert_to_working_tree()` dies on a required filter that fails
        // (convert.c:1518), naming the path and the driver.
        .map_err(|e| crate::fatal::die(e.to_string()))?;
        let mut handle = std::fs::File::create(&file)?;
        std::io::copy(&mut converted, &mut handle)?;
        drop(converted);
        drop(handle);
        Ok(file)
    }
}

impl<'repo> Textconv<'repo> {
    /// The repository the lookup was built for.
    pub(super) fn repo(&self) -> &'repo gix::Repository {
        self.repo
    }

    /// [`diff_attr_binary`] over this lookup's attribute stack.
    pub(crate) fn binary_attr(&mut self, path: &BStr) -> Result<Option<bool>> {
        crate::unpack_sparse::check_attrs(self.repo, crate::unpack_sparse::Check::Diff, path);
        diff_attr_binary(self.repo, &mut self.stack, &mut self.outcome, path)
    }
}

/// The name to ask an attribute stack for `path`, which for an operand of `diff --no-index` may be
/// absolute or climb out of the work tree. attr.c matches such a name as text, by its basename and
/// by each pattern's whole path, where gix refuses it: a component gix does not take is replaced
/// by one that no pattern names.
pub(crate) fn attr_lookup_path(path: &BStr) -> std::borrow::Cow<'_, BStr> {
    let odd = |c: &[u8]| matches!(c, b"" | b"." | b"..");
    if path.is_empty() || !path.split_str("/").any(odd) {
        return path.into();
    }
    let parts: Vec<&[u8]> = path.split_str("/").map(|c| if odd(c) { b"\x01" } else { c }).collect();
    gix::bstr::BString::from(parts.join(&b'/')).into()
}

/// Whether the path's diff driver settles the binary question, following
/// `userdiff_find_by_path()` (`userdiff.c`) as `diff_filespec_is_binary()` and
/// `grep_source_is_binary()` consult it: a set `diff` attribute selects
/// `driver_true` (`binary = 0`), an unset one (`-diff`) selects `driver_false`
/// (`binary = 1`), and a value names a driver whose `diff.<name>.binary` setting
/// decides. `None` is git's `binary = -1`, the "no opinion" that falls through to
/// `buffer_is_binary()` on the contents.
pub(crate) fn diff_attr_binary(
    repo: &gix::Repository,
    stack: &mut gix::AttributeStack<'_>,
    outcome: &mut gix::attrs::search::Outcome,
    path: &BStr,
) -> Result<Option<bool>> {
    let path = attr_lookup_path(path);
    let path = path.as_ref();
    let mode = Some(gix::index::entry::Mode::FILE);
    let _ = stack.at_entry(path, mode)?;
    outcome.initialize_with_selection(stack.attributes_collection(), ["diff"]);
    let platform = stack.at_entry(path, mode)?;
    platform.matching_attributes(outcome);
    let mut named: Option<String> = None;
    for m in outcome.iter_selected() {
        match m.assignment.state {
            gix::attrs::StateRef::Set => return Ok(Some(false)),
            gix::attrs::StateRef::Unset => return Ok(Some(true)),
            gix::attrs::StateRef::Value(v) => {
                named = Some(String::from_utf8_lossy(v.as_bstr().as_bytes()).into_owned());
                break;
            }
            gix::attrs::StateRef::Unspecified => {}
        }
    }
    let Some(drv) = named else {
        return Ok(None);
    };
    Ok(repo.config_snapshot().boolean(format!("diff.{drv}.binary").as_str()))
}

/// `diff.<name>.<key>` from the merged configuration, last definition winning.
/// Subsection names are compared byte for byte, as git compares them.
pub(crate) fn diff_driver_config(
    repo: &gix::Repository,
    name: &str,
    key: &str,
) -> Option<String> {
    let snapshot = repo.config_snapshot();
    let mut winner: Option<String> = None;
    for section in snapshot.sections() {
        let header = section.header();
        if !header.name().to_string().eq_ignore_ascii_case("diff") {
            continue;
        }
        if header.subsection_name() != Some(BStr::new(name.as_bytes())) {
            continue;
        }
        if let Some(v) = section.body().value(key) {
            winner = Some(v.to_str_lossy().into_owned());
        }
    }
    winner
}

/// `mks_tempfile_dt("git-blob-XXXXXX", base)`'s directory (tempfile.c:205-230),
/// which `prep_temp_blob()` (diff.c:4680) creates so the blob can keep its own
/// basename inside it. The parent is `$TMPDIR` exactly as the environment spells
/// it — joined with a literal `/`, so a `TMPDIR` ending in a slash yields the
/// `…//git-blob-…` a driver sees from stock git — and `/tmp` when it is unset.
/// A failure is `die_errno("unable to create temp-file")`.
pub(crate) fn temp_blob_dir() -> Result<std::path::PathBuf> {
    let mut template = std::env::var_os("TMPDIR").unwrap_or_else(|| "/tmp".into());
    template.push("/git-blob-XXXXXX");
    crate::tmp_objdir::git_mkdtemp(&template).map_err(|e| {
        crate::fatal::die(format!("unable to create temp-file: {}", super::diff_pairs::io_reason(&e)))
    })
}

/// `git cat-file --textconv (<rev>:<path> | --path=<path> <rev>)`: emit the object
/// as its path's `diff.<driver>.textconv` program renders it. git's `case 'c'`
/// falls through to `case 'p'` whenever no driver applies, so an unconfigured path
/// prints the object exactly as `-p` would.
fn run_textconv(positional: &[&str], path: Option<&str>, use_mailmap: bool) -> Result<ExitCode> {
    if positional.is_empty() {
        return die_usage("<rev> required with '--textconv'");
    }
    if positional.len() > 1 {
        return die_usage("too many arguments");
    }
    let spec = positional[0];

    let repo = crate::setup::discover()?;
    let oid = match resolve_transform_spec(&repo, spec) {
        Ok(id) => id,
        Err(code) => return Ok(code),
    };
    let rela = match required_path(spec, path) {
        Ok(p) => p,
        Err(code) => return Ok(code),
    };
    let Ok(object) = repo.find_object(oid) else {
        eprintln!("fatal: Not a valid object name {spec}");
        return Ok(ExitCode::from(128));
    };

    let mut textconv = Textconv::new(&repo)?;
    match textconv.convert(rela.as_bytes().as_bstr(), &object.data)? {
        Converted::Text(text) => {
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            out.write_all(&text)?;
            out.flush()?;
            Ok(ExitCode::SUCCESS)
        }
        Converted::Failed => {
            eprintln!("fatal: unable to read files to diff");
            Ok(ExitCode::from(128))
        }
        Converted::NoDriver => print_object(&repo, oid, &object.data, object.kind, use_mailmap),
    }
}

// ---- batch stream ----------------------------------------------------------

/// git's `batch_options.transform_mode`: with `'w'` (`--filters`) every blob is
/// smudged through the worktree pipeline, with `'c'` (`--textconv`) it is run
/// through its path's `diff.<driver>.textconv` program. Both consume the record's
/// trailing path, which is why either one turns on whitespace splitting.
enum Transform<'repo> {
    Filters(gix::filter::Pipeline<'repo>),
    Textconv(Textconv<'repo>),
}

/// One piece of a compiled `--batch`/`--batch-check` format string.
enum Token {
    Literal(Vec<u8>),
    ObjectName,
    ObjectType,
    ObjectSize,
    ObjectSizeDisk,
    DeltaBase,
    ObjectMode,
    Rest,
}

/// A compiled format plus whether it references `%(rest)` (which turns on
/// whitespace splitting of each input line).
struct Format {
    tokens: Vec<Token>,
    has_rest: bool,
    /// Whether `%(objectsize:disk)` appears, so the on-disk lookup — which costs
    /// a pack-entry decode per object — is only paid for when it is asked for.
    has_disk_size: bool,
    /// Whether `%(deltabase)` appears; same reasoning, a different lookup.
    has_delta_base: bool,
    /// The format is [`DEFAULT_FORMAT`] spelled out, which `batch_objects()`
    /// turns back into `opt->format = NULL` — so `print_default_format()` writes
    /// the record rather than `expand_format()`.
    is_default: bool,
}

const DEFAULT_FORMAT: &str = "%(objectname) %(objecttype) %(objectsize)";

/// `batch_object_write()`'s info read (builtin/cat-file.c:536-551). It asks `sizep` when the
/// format shows `%(objectsize)`, as the default format does, or a `blob:limit` filter needs it
/// (builtin/cat-file.c:379-386, 540-545), and a packed delta whose size cannot be read is then
/// `missing` (packfile.c:1330-1350) where a read of the type alone still finds it.
fn batch_info(
    repo: &gix::Repository,
    oid: gix::hash::ObjectId,
    fmt: &Format,
    filter: Option<&ObjFilter>,
) -> std::result::Result<gix::odb::find::Header, gix::object::find::existing::Error> {
    let asks_size = fmt.is_default
        || fmt.tokens.iter().any(|t| matches!(t, Token::ObjectSize))
        || matches!(filter, Some(ObjFilter::BlobLimit(_)));
    match asks_size {
        true => gix::odb::store::find::read_info_with_size(|| repo.find_header(oid)),
        false => repo.find_header(oid),
    }
}

/// Compile a cat-file format string, matching git's `expand_format` validation
/// and its `strbuf_expand_bad_format` diagnostics. `Err` carries the exact
/// `fatal:` line git would print.
fn compile_format(fmt: &str) -> std::result::Result<Format, String> {
    let bytes = fmt.as_bytes();
    let mut tokens: Vec<Token> = Vec::new();
    let mut lit: Vec<u8> = Vec::new();
    let mut has_rest = false;
    let mut has_disk_size = false;
    let mut has_delta_base = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'%' {
            lit.push(b);
            i += 1;
            continue;
        }
        // `%%` collapses to a literal `%`; `%` before anything but `(` stays literal.
        if i + 1 >= bytes.len() || bytes[i + 1] != b'(' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'%' {
                lit.push(b'%');
                i += 2;
            } else {
                lit.push(b'%');
                i += 1;
            }
            continue;
        }
        // `%(atom)`: find the closing paren.
        let rest = &bytes[i + 1..];
        let Some(close_rel) = rest.iter().position(|&c| c == b')') else {
            // element that never ends: git echoes it starting at the `(`.
            let elem = String::from_utf8_lossy(&bytes[i + 1..]);
            return Err(format!(
                "bad cat-file format: element '{elem}' does not end in ')'"
            ));
        };
        let atom = &rest[1..close_rel];
        let token = match atom {
            b"objectname" => Token::ObjectName,
            b"objecttype" => Token::ObjectType,
            b"objectsize" => Token::ObjectSize,
            b"rest" => {
                has_rest = true;
                Token::Rest
            }
            b"objectsize:disk" => {
                has_disk_size = true;
                Token::ObjectSizeDisk
            }
            b"deltabase" => {
                has_delta_base = true;
                Token::DeltaBase
            }
            b"objectmode" => Token::ObjectMode,
            _ => {
                // git dies `bad cat-file format: %(<atom>)`.
                let a = String::from_utf8_lossy(atom);
                return Err(format!("bad cat-file format: %({a})"));
            }
        };
        if !lit.is_empty() {
            tokens.push(Token::Literal(std::mem::take(&mut lit)));
        }
        tokens.push(token);
        i += 1 + close_rel + 1;
    }
    if !lit.is_empty() {
        tokens.push(Token::Literal(lit));
    }
    Ok(Format { tokens, has_rest, has_disk_size, has_delta_base, is_default: fmt == DEFAULT_FORMAT })
}

/// Render one info line into `out` (no trailing delimiter).
///
/// `disk` is only consulted when the format carries `%(objectsize:disk)`; the
/// caller passes 0 otherwise rather than paying for the lookup.
#[allow(clippy::too_many_arguments)]
fn render_info(
    fmt: &Format,
    oid: &gix::hash::ObjectId,
    kind: Kind,
    size: u64,
    disk: u64,
    delta_base: &gix::hash::ObjectId,
    mode: Option<u32>,
    rest: &[u8],
    out: &mut Vec<u8>,
) {
    for tok in &fmt.tokens {
        match tok {
            Token::Literal(l) => out.extend_from_slice(l),
            Token::ObjectName => out.extend_from_slice(oid.to_hex().to_string().as_bytes()),
            Token::ObjectType => out.extend_from_slice(kind.to_string().as_bytes()),
            Token::ObjectSize => out.extend_from_slice(size.to_string().as_bytes()),
            Token::ObjectSizeDisk => out.extend_from_slice(disk.to_string().as_bytes()),
            Token::DeltaBase => out.extend_from_slice(delta_base.to_hex().to_string().as_bytes()),
            // ```c
            // } else if (is_atom("objectmode", atom, len)) {
            //         if (!data->mark_query && !(S_IFINVALID == data->mode))
            //                 strbuf_addf(sb, "%06o", data->mode);
            // ```
            //
            // (builtin/cat-file.c:360-363.) `expand_data` starts at
            // `S_IFINVALID` and only a `<rev>:<path>` / `:<path>` operand
            // replaces it (`data->mode = ctx.mode`, builtin/cat-file.c:629), so
            // a plain object id — and every `--batch-all-objects` record —
            // expands the atom to nothing at all, not to `000000`.
            Token::ObjectMode => {
                if let Some(mode) = mode {
                    out.extend_from_slice(format!("{mode:06o}").as_bytes());
                }
            }
            Token::Rest => out.extend_from_slice(rest),
        }
    }
}

/// `--unordered`'s enumeration: every object in the order the object database
/// itself yields them, de-duplicated by first sighting.
///
/// This is `batch_each_object(opt, batch_unordered_object,
/// ODB_FOR_EACH_OBJECT_PACK_ORDER, &cb)` with the `oidset seen` that
/// `batch_unordered_object()` consults, so a loose copy of a packed object is
/// reported once, from whichever source came first. `odb_for_each_object()`
/// walks **loose objects first, then packs**, and `PACK_ORDER` asks for each
/// pack in ascending pack-offset order rather than index (oid) order.
///
/// Verified against stock git 2.55.0 on a repository with both loose and packed
/// objects: its output is the loose set followed by the packed set in exactly
/// `verify-pack -v`'s offset order.
///
/// Within one loose fanout directory git uses raw `readdir` order (it sorts
/// nothing; only the `00`..`ff` directory names are visited in order), which is
/// a property of the filesystem rather than of git. `std::fs::read_dir` is the
/// same `readdir`, so the two agree on the same directory, but neither order is
/// reproducible across differently-created copies of a repository.
fn all_objects_in_odb_order(repo: &gix::Repository) -> Result<Vec<gix::hash::ObjectId>> {
    use gix::odb::store::iter::Ordering;
    let hex_len = repo.object_hash().len_in_hex();
    let mut seen: std::collections::HashSet<gix::hash::ObjectId> = std::collections::HashSet::new();
    let mut ids: Vec<gix::hash::ObjectId> = Vec::new();

    // `for_each_loose_object`: fanout `00`..`ff`, in that order, per odb.
    let mut name = String::new();
    for dir in loose_object_dirs(repo) {
        for fanout in 0u16..=0xff {
            let sub = dir.join(format!("{fanout:02x}"));
            let Ok(entries) = std::fs::read_dir(&sub) else {
                continue;
            };
            for entry in entries.flatten() {
                let Some(rest) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if rest.len() != hex_len - 2 {
                    continue;
                }
                name.clear();
                name.push_str(&format!("{fanout:02x}"));
                name.push_str(&rest);
                let Ok(oid) = gix::hash::ObjectId::from_hex(name.as_bytes()) else {
                    continue;
                };
                if seen.insert(oid) {
                    ids.push(oid);
                }
            }
        }
    }

    // `for_each_packed_object(..., FOR_EACH_OBJECT_PACK_ORDER)`. gitoxide's
    // iterator yields packs before loose, so the loose tail it appends is
    // already `seen` and drops out here.
    for id in repo
        .objects
        .iter()?
        .with_ordering(Ordering::PackAscendingOffsetThenLooseLexicographical)
    {
        let oid = id?;
        if seen.insert(oid) {
            ids.push(oid);
        }
    }
    Ok(ids)
}

/// git's `oi.disk_sizep`: how many bytes the object occupies on disk.
///
/// `packed_object_info()` reports `revidx[1].offset - obj_offset`, the entry's
/// span in the pack, which for a delta is the delta's compressed size rather
/// than the reconstructed object's; `location_by_oid` returns exactly that span
/// as `entry_size`. `loose_object_info()` reports the loose file's own length.
///
/// The order matters. `do_oid_object_info_extended()` calls `find_pack_entry()`
/// first and only falls back to `loose_object_info()` when no pack has the
/// object, so an object that exists **both** loose and packed is reported at its
/// packed size. Verified against stock git 2.55.0: a blob left loose by
/// `repack` without `-d` has a 72-byte loose file and a 63-byte pack entry, and
/// `cat-file --batch-check='%(objectsize:disk)'` prints 63.
pub(crate) fn disk_size(repo: &gix::Repository, id: gix::hash::ObjectId) -> Result<u64> {
    let mut buf = Vec::new();
    use gix::odb::pack::Find as _;
    // `location_by_oid` asserts the handle keeps packs mapped for the lifetime of
    // the returned location, so the handle has to opt out of pack unloading.
    let mut odb = repo.objects.clone();
    odb.prevent_pack_unload();
    if let Some(loc) = odb.location_by_oid(id.as_ref(), &mut buf) {
        return Ok(loc.entry_size as u64);
    }
    let hex = id.to_string();
    for dir in loose_object_dirs(repo) {
        if let Ok(meta) = std::fs::metadata(dir.join(&hex[..2]).join(&hex[2..])) {
            return Ok(meta.len());
        }
    }
    crate::git_fatal!("cannot determine on-disk size of {hex}")
}

/// git's `oi.delta_base_oid`: the object this one is stored as a delta against, or the null
/// id when it is stored whole.
///
/// ```c
/// } else if (is_atom("deltabase", atom, len)) {
///         if (data)
///                 data->info.delta_base_oid = &data->delta_base_oid;
/// ```
///
/// (`expand_atom()`, builtin/cat-file.c.) `packed_object_info()` fills it from the pack
/// entry's header: a `REF_DELTA` names its base outright, an `OFS_DELTA` names it by
/// distance backwards in the pack, and everything else — every loose object included —
/// reports the null id.
pub(crate) fn delta_base(
    repo: &gix::Repository,
    id: gix::hash::ObjectId,
) -> Result<gix::hash::ObjectId> {
    use gix::odb::pack::Find as _;
    let null = gix::ObjectId::null(repo.object_hash());
    let mut buf = Vec::new();
    let mut odb = repo.objects.clone();
    odb.prevent_pack_unload();
    let Some(location) = odb.location_by_oid(id.as_ref(), &mut buf) else {
        return Ok(null);
    };
    let Some(entry) = odb.entry_by_location(&location) else {
        return Ok(null);
    };
    let Ok(parsed) = gix::odb::pack::data::Entry::from_bytes(
        &entry.data,
        location.pack_offset,
        repo.object_hash(),
    ) else {
        return Ok(null);
    };
    use gix::odb::pack::data::entry::Header;
    match parsed.header {
        Header::RefDelta { base_id } => Ok(base_id),
        Header::OfsDelta { base_distance } => {
            let base_offset = location.pack_offset.saturating_sub(base_distance);
            let Some(pairs) = odb.pack_offsets_and_oid(location.pack_id) else {
                return Ok(null);
            };
            Ok(pairs
                .into_iter()
                .find(|(offset, _)| *offset == base_offset)
                .map(|(_, oid)| oid)
                .unwrap_or(null))
        }
        _ => Ok(null),
    }
}

/// Every `objects/` directory backing this repository — the primary one first,
/// then each alternate, in the order the odb consults them.
fn loose_object_dirs(repo: &gix::Repository) -> Vec<std::path::PathBuf> {
    use gix::odb::store::structure::Record;
    repo.objects
        .store_ref()
        .structure()
        .map(|records| {
            records
                .into_iter()
                .filter_map(|r| match r {
                    Record::LooseObjectDatabase {
                        objects_directory, ..
                    } => Some(objects_directory),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_else(|_| vec![repo.common_dir().join("objects")])
}

/// One filter-spec predicate. Only the small, unambiguous subset git shares
/// with `rev-list` is ported; anything else is rejected up front.
enum ObjFilter {
    BlobNone,
    BlobLimit(u64),
    ObjectType(Kind),
}

impl ObjFilter {
    /// `true` when the object is kept, `false` when it is filtered out.
    fn keeps(&self, kind: Kind, size: u64) -> bool {
        match self {
            ObjFilter::BlobNone => kind != Kind::Blob,
            ObjFilter::BlobLimit(limit) => !(kind == Kind::Blob && size > *limit),
            ObjFilter::ObjectType(want) => kind == *want,
        }
    }
}

/// Parse the supported `--filter` specs. `Err` carries the exact `fatal:` line.
fn parse_filter(spec: &str) -> std::result::Result<ObjFilter, String> {
    if spec == "blob:none" {
        return Ok(ObjFilter::BlobNone);
    }
    if let Some(limit) = spec.strip_prefix("blob:limit=") {
        return parse_size(limit)
            .map(ObjFilter::BlobLimit)
            .ok_or_else(|| format!("invalid filter-spec '{spec}'"));
    }
    if let Some(t) = spec.strip_prefix("object:type=") {
        return match Kind::from_bytes(t.as_bytes()) {
            Ok(k) => Ok(ObjFilter::ObjectType(k)),
            Err(_) => Err(format!("invalid filter-spec '{spec}'")),
        };
    }
    // Recognized filter families we have not ported vs. genuinely malformed:
    // both are surfaced honestly rather than silently accepted.
    if spec.starts_with("tree:")
        || spec.starts_with("sparse:")
        || spec.starts_with("combine:")
        || spec.starts_with("object:")
    {
        Err(format!("git cat-file: filter-spec '{spec}' is not yet ported"))
    } else {
        Err(format!("invalid filter-spec '{spec}'"))
    }
}

/// git's `git_parse_ulong`: decimal digits with an optional k/m/g (1024-based)
/// suffix. Returns `None` on anything else.
fn parse_size(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let (digits, mult) = match bytes[bytes.len() - 1] {
        b'k' | b'K' => (&s[..s.len() - 1], 1024u64),
        b'm' | b'M' => (&s[..s.len() - 1], 1024 * 1024),
        b'g' | b'G' => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    let n: u64 = digits.parse().ok()?;
    n.checked_mul(mult)
}

/// The batch driver for `--batch`, `--batch-check` and `--batch-command`.
#[allow(clippy::too_many_arguments)]
fn run_batch(
    kind: BatchKind,
    format: Option<&str>,
    all_objects: bool,
    buffer: bool,
    unordered: bool,
    input_nul: bool,
    output_nul: bool,
    filter: Option<&str>,
    use_mailmap: bool,
    transform_mode: Option<Mode>,
    follow_symlinks: bool,
) -> Result<ExitCode> {
    // `-Z` sets both; `-z` sets only the input delimiter (stdout stays newline).
    let input_delim: u8 = if input_nul { 0 } else { b'\n' };
    let output_delim: u8 = if output_nul { 0 } else { b'\n' };

    // Format compilation and validation happen before any object is touched,
    // exactly like git — a bad format fails without reading stdin.
    let fmt = match compile_format(format.unwrap_or(DEFAULT_FORMAT)) {
        Ok(f) => f,
        Err(msg) => {
            eprintln!("fatal: {msg}");
            return Ok(ExitCode::from(128));
        }
    };

    let objfilter = match filter {
        Some(spec) => match parse_filter(spec) {
            Ok(f) => Some(f),
            Err(msg) => {
                eprintln!("fatal: {msg}");
                return Ok(ExitCode::from(128));
            }
        },
        None => None,
    };

    let repo = crate::setup::discover()?;
    let mailmap = if use_mailmap {
        Some(crate::mailmap::Mailmap::read(Some(&repo)))
    } else {
        None
    };

    // A transform combined with a batch mode is git's `transform_mode`: every
    // blob is rewritten before it is emitted, keyed by the record's trailing
    // path. Build the state once and reuse it across every record.
    let mut xform = match transform_mode {
        Some(Mode::Filters) => Some(Transform::Filters(repo.filter_pipeline(None)?.0)),
        Some(Mode::Textconv) => Some(Transform::Textconv(Textconv::new(&repo)?)),
        _ => None,
    };

    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    if all_objects {
        // Ignore stdin; enumerate the whole odb. `batch_objects()` collects into
        // an `oid_array` and walks it with `oid_array_for_each_unique()` — sorted
        // and de-duplicated — unless `--unordered`, which walks the odb directly.
        let mut ids: Vec<gix::hash::ObjectId> = if unordered {
            all_objects_in_odb_order(&repo)?
        } else {
            let mut v: Vec<gix::hash::ObjectId> = Vec::new();
            for id in repo.objects.iter()? {
                v.push(id?);
            }
            v
        };
        if !unordered {
            ids.sort();
            ids.dedup();
        }
        let want_contents = kind == BatchKind::Contents;
        for oid in ids {
            // ```c
            // ret = oid_object_info_extended(the_repository, &data->oid, &data->info, ...);
            // if (ret < 0) {
            //         strbuf_addf(scratch, "%s missing\n", ...);
            //         batch_write(opt, scratch->buf, scratch->len);
            //         return 0;
            // }
            // ```
            //
            // (`batch_object_write()`, builtin/cat-file.c.) An object the enumeration found
            // but the odb cannot read — a corrupt loose file, whose name is still a name —
            // is reported as `missing` rather than dropped from the listing.
            let Ok(header) = batch_info(&repo, oid, &fmt, objfilter.as_ref()) else {
                out.write_all(oid.to_hex().to_string().as_bytes())?;
                out.write_all(b" missing")?;
                out.write_all(&[output_delim])?;
                if !buffer {
                    out.flush()?;
                }
                continue;
            };
            if let Some(f) = &objfilter {
                if !f.keeps(header.kind(), header.size()) {
                    continue;
                }
            }
            match emit_object(
                &mut out,
                &repo,
                &fmt,
                oid,
                header.kind(),
                header.size(),
                // `batch_object_cb()` only sets `data->oid`, so `data->mode`
                // stays at `EXPAND_DATA_INIT`'s `S_IFINVALID`
                // (builtin/cat-file.c:643-650).
                None,
                b"",
                want_contents,
                output_delim,
                mailmap.as_ref(),
                xform.as_mut(),
            )? {
                EmitOutcome::Ok => {}
                EmitOutcome::Die(code) => {
                    out.flush()?;
                    return Ok(ExitCode::from(code));
                }
            }
            if !buffer {
                out.flush()?;
            }
        }
        out.flush()?;
        return Ok(ExitCode::SUCCESS);
    }

    // stdin-driven batch. `batch_objects()` clears
    // `warn_on_object_refname_ambiguity` from exactly here — after the
    // `--batch-all-objects` return above — for the reason its comment gives: the
    // names are overwhelmingly object ids already, and asking the ref store about
    // each one "just so we can warn" costs more than the object lookups do.
    let _quiet_ambiguity = crate::objname::AmbiguityWarnings::off();
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut line: Vec<u8> = Vec::new();

    loop {
        line.clear();
        let n = input.read_until(input_delim, &mut line)?;
        if n == 0 {
            break;
        }
        // `strbuf_getdelim_strip_crlf()` (strbuf.c:735-745), which both batch
        // loops read with (builtin/cat-file.c:764, :1009): the terminator goes,
        // and when it was a `\n` so does one `\r` in front of it. A line that
        // ends at EOF without its `\n`, and every `-z`/`-Z` NUL-terminated one,
        // keeps its `\r`.
        if line.last() == Some(&input_delim) {
            line.pop();
            if input_delim == b'\n' && line.last() == Some(&b'\r') {
                line.pop();
            }
        }

        match kind {
            BatchKind::Command => {
                match handle_command(
                    &mut out,
                    &repo,
                    &fmt,
                    &line,
                    buffer,
                    output_delim,
                    objfilter.as_ref(),
                    mailmap.as_ref(),
                    xform.as_mut(),
                    follow_symlinks,
                )? {
                    CommandResult::Ok => {}
                    CommandResult::Die(code) => {
                        out.flush()?;
                        return Ok(ExitCode::from(code));
                    }
                    CommandResult::Exit(code) => {
                        out.flush()?;
                        return Ok(code);
                    }
                }
            }
            _ => {
                let want_contents = kind == BatchKind::Contents;
                match process_request(
                    &mut out,
                    &repo,
                    &fmt,
                    &line,
                    want_contents,
                    output_delim,
                    objfilter.as_ref(),
                    mailmap.as_ref(),
                    true,
                    xform.as_mut(),
                    follow_symlinks,
                )? {
                    EmitOutcome::Ok => {
                        if !buffer {
                            out.flush()?;
                        }
                    }
                    EmitOutcome::Die(code) => {
                        out.flush()?;
                        return Ok(ExitCode::from(code));
                    }
                }
            }
        }
    }

    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

enum CommandResult {
    Ok,
    /// git `die`d: flush and exit with this code.
    Die(u8),
    /// A `die()` whose status a shared transport helper already settled.
    Exit(ExitCode),
}

/// Outcome of emitting one batch record. `Die` carries the process exit code for
/// a fatal condition that aborts the whole batch (git's `die()`), e.g. a
/// `--filters` blob request with no path.
enum EmitOutcome {
    Ok,
    Die(u8),
}

/// `--batch-command` grammar: `info <obj>`, `contents <obj>`, `flush`.
#[allow(clippy::too_many_arguments)]
fn handle_command(
    out: &mut impl Write,
    repo: &gix::Repository,
    fmt: &Format,
    line: &[u8],
    buffer: bool,
    delim: u8,
    filter: Option<&ObjFilter>,
    mailmap: Option<&crate::mailmap::Mailmap>,
    transform: Option<&mut Transform<'_>>,
    follow_symlinks: bool,
) -> Result<CommandResult> {
    // ```c
    // if (!input.len)
    //         die(_("empty command in input"));
    // if (isspace(*input.buf))
    //         die(_("whitespace before command: '%s'"), input.buf);
    //
    // for (i = 0; i < ARRAY_SIZE(commands); i++) {
    //         if (!skip_prefix(input.buf, commands[i].name, &cmd_end))
    //                 continue;
    //         cmd = &commands[i];
    //         if (cmd->takes_args) {
    //                 if (*cmd_end != ' ')
    //                         die(_("%s requires arguments"), commands[i].name);
    //                 p = cmd_end + 1;
    //         } else if (*cmd_end) {
    //                 die(_("%s takes no arguments"), commands[i].name);
    //         }
    //         break;
    // }
    // if (!cmd)
    //         die(_("unknown command: '%s'"), input.buf);
    // ```
    //
    // (`batch_objects_command()`, builtin/cat-file.c:770-795.) The match is a *prefix*
    // match against the table in its own order, so the argument requirement is what tells
    // `info` from a word that merely starts with it — splitting on the first space instead
    // read a bare `info` as a request for the empty object name and answered ` missing`.
    if line.is_empty() {
        eprintln!("fatal: empty command in input");
        return Ok(CommandResult::Die(128));
    }
    if line[0].is_ascii_whitespace() {
        eprintln!(
            "fatal: whitespace before command: '{}'",
            String::from_utf8_lossy(line)
        );
        return Ok(CommandResult::Die(128));
    }
    let mut word: &[u8] = b"";
    let mut arg: &[u8] = b"";
    // `commands[]` in 2.56's order (builtin/cat-file.c:912-922), which added
    // `remote-object-info`.
    for (name, takes_args) in [
        (&b"contents"[..], true),
        (&b"flush"[..], false),
        (&b"info"[..], true),
        (&b"mailmap"[..], true),
        (&b"remote-object-info"[..], true),
    ] {
        let Some(rest) = line.strip_prefix(name) else {
            continue;
        };
        word = name;
        if takes_args {
            if rest.first() != Some(&b' ') {
                eprintln!("fatal: {} requires arguments", String::from_utf8_lossy(name));
                return Ok(CommandResult::Die(128));
            }
            arg = &rest[1..];
        } else if !rest.is_empty() {
            eprintln!("fatal: {} takes no arguments", String::from_utf8_lossy(name));
            return Ok(CommandResult::Die(128));
        }
        break;
    }

    match word {
        b"flush" => {
            if !buffer {
                eprintln!("fatal: flush is only for --buffer mode");
                return Ok(CommandResult::Die(128));
            }
            out.flush()?;
            Ok(CommandResult::Ok)
        }
        b"contents" => {
            match process_request(out, repo, fmt, arg, true, delim, filter, mailmap, false, transform, follow_symlinks)? {
                EmitOutcome::Ok => {
                    if !buffer {
                        out.flush()?;
                    }
                    Ok(CommandResult::Ok)
                }
                EmitOutcome::Die(code) => Ok(CommandResult::Die(code)),
            }
        }
        b"info" => {
            match process_request(out, repo, fmt, arg, false, delim, filter, mailmap, false, transform, follow_symlinks)? {
                EmitOutcome::Ok => {
                    if !buffer {
                        out.flush()?;
                    }
                    Ok(CommandResult::Ok)
                }
                EmitOutcome::Die(code) => Ok(CommandResult::Die(code)),
            }
        }
        b"remote-object-info" => {
            let result = remote_object_info(out, repo, fmt, arg, delim)?;
            if !buffer {
                out.flush()?;
            }
            Ok(result)
        }
        _ => {
            eprintln!(
                "fatal: unknown command: '{}'",
                String::from_utf8_lossy(line)
            );
            Ok(CommandResult::Die(128))
        }
    }
}

/// `MAX_REMOTE_URL_LEN`, `MAX_ALLOWED_OBJ_LIMIT` and `MAX_REMOTE_OBJ_INFO_LINE`
/// (builtin/cat-file.c:36-47, git 2.56); `GIT_MAX_HEXSZ` is SHA-256's 64.
const MAX_REMOTE_URL_LEN: usize = 8 * 1024;
const MAX_ALLOWED_OBJ_LIMIT: usize = 10000;
const MAX_REMOTE_OBJ_INFO_LINE: usize = MAX_REMOTE_URL_LEN + MAX_ALLOWED_OBJ_LIMIT * (64 + 1);

/// What `fetch_object_info()` (fetch-object-info.c:53-185) brought back: one entry
/// per requested id, `None` for an id the server does not recognise, and the
/// two attribute columns only when the server sent them.
struct RemoteObjectInfo {
    sizes: Option<Vec<u64>>,
    types: Option<Vec<Option<Kind>>>,
    unrecognized: Vec<bool>,
}

/// `parse_cmd_remote_object_info()` (builtin/cat-file.c:818-886, git 2.56):
/// `remote-object-info <remote> <oid>...` asks the remote's protocol-v2
/// `object-info` command for each object's size and type without fetching it.
///
/// The line is split like a shell command line, the remote is the first word,
/// and every other word has to be a full object id. Each answer is written with
/// the batch format, where only the atoms the server could fill — always
/// `%(objectname)`, `%(objectsize)` and `%(objecttype)` when it sent them —
/// expand to anything; every other atom expands to nothing. An id the server does
/// not know is `<oid> missing`.
fn remote_object_info(
    out: &mut impl Write,
    repo: &gix::Repository,
    fmt: &Format,
    arg: &[u8],
    delim: u8,
) -> Result<CommandResult> {
    let die = |message: &str| {
        eprintln!("fatal: {message}");
        Ok(CommandResult::Die(128))
    };
    if arg.len() >= MAX_REMOTE_OBJ_INFO_LINE {
        return die("remote-object-info command too long");
    }
    let argv = match crate::alias::split_cmdline(&String::from_utf8_lossy(arg)) {
        Ok(argv) => argv,
        Err(e) => return die(&format!("remote-object-info: failed to parse command line: {e}")),
    };
    if argv.len() - 1 > MAX_ALLOWED_OBJ_LIMIT {
        return die(&format!("remote-object-info supports at most {MAX_ALLOWED_OBJ_LIMIT} objects"));
    }

    // `get_remote_info()` (builtin/cat-file.c:683-732). `remote_get()` takes any
    // other word as a URL, so only the empty name comes back NULL.
    let remote_name = argv[0].as_str();
    if remote_name.is_empty() {
        return die("must supply valid remote when using remote-object-info");
    }
    let hexsz = repo.object_hash().len_in_hex();
    let mut oids = Vec::with_capacity(argv.len() - 1);
    for word in &argv[1..] {
        // `get_oid_hex()` reads exactly `hexsz` digits and ignores what follows.
        match word.get(..hexsz).and_then(|hex| gix::hash::ObjectId::from_hex(hex.as_bytes()).ok()) {
            Some(oid) => oids.push(oid),
            None => {
                if word.len() < hexsz && word.len() >= 4 && word.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return die(&format!(
                        "remote-object-info does not support short oids, {hexsz} characters required"
                    ));
                }
                return die(&format!("not a valid object name '{word}'"));
            }
        }
    }
    if oids.is_empty() {
        return die("remote-object-info requires objects");
    }

    // The atoms `batch_objects()` marked in its `mark_query` pass decide what is
    // asked for; the default format names both.
    let wants_size = fmt.tokens.iter().any(|t| matches!(t, Token::ObjectSize));
    let wants_type = fmt.tokens.iter().any(|t| matches!(t, Token::ObjectType));
    let info = match fetch_object_info(repo, remote_name, &oids, wants_size, wants_type)? {
        Ok(info) => info,
        Err(code) => return Ok(CommandResult::Exit(code)),
    };

    for (i, oid) in oids.iter().enumerate() {
        if info.unrecognized[i] {
            // `report_object_status(opt, oid_to_hex(&data->oid), …, "missing")`
            write!(out, "{oid} missing")?;
            out.write_all(&[delim])?;
            out.flush()?;
            continue;
        }
        let size = info.sizes.as_ref().map(|s| s[i]);
        let kind = info.types.as_ref().and_then(|t| t[i]);
        let mut line = Vec::new();
        if fmt.is_default {
            // `print_default_format()` takes no notice of which atoms the server
            // could answer.
            line.extend_from_slice(format!("{oid} ").as_bytes());
            if let Some(kind) = kind {
                line.extend_from_slice(kind.to_string().as_bytes());
            }
            line.extend_from_slice(format!(" {}", size.unwrap_or(0)).as_bytes());
        } else {
            // `expand_atom()` with `data->is_remote`: an atom outside
            // `remote_allowed_atoms` expands to nothing.
            for token in &fmt.tokens {
                match token {
                    Token::Literal(l) => line.extend_from_slice(l),
                    Token::ObjectName => line.extend_from_slice(oid.to_string().as_bytes()),
                    Token::ObjectSize => {
                        if let Some(size) = size {
                            line.extend_from_slice(size.to_string().as_bytes());
                        }
                    }
                    Token::ObjectType => {
                        if info.types.is_some() {
                            if let Some(kind) = kind {
                                line.extend_from_slice(kind.to_string().as_bytes());
                            }
                        }
                    }
                    Token::ObjectSizeDisk | Token::DeltaBase | Token::ObjectMode | Token::Rest => {}
                }
            }
        }
        line.push(delim);
        out.write_all(&line)?;
    }
    Ok(CommandResult::Ok)
}

/// `transport_get()` plus `fetch_object_info_via_pack()` (transport.c:436-468) and
/// `fetch_object_info()` (fetch-object-info.c:53-185): connect to `remote_name`,
/// require protocol v2 and an `object-info` capability, ask for the attributes the
/// server advertises among those wanted, and read one answer per id.
///
/// `Ok(Err(code))` is a `die()` already reported on stderr.
fn fetch_object_info(
    repo: &gix::Repository,
    remote_name: &str,
    oids: &[gix::hash::ObjectId],
    wants_size: bool,
    wants_type: bool,
) -> Result<std::result::Result<RemoteObjectInfo, ExitCode>> {
    use gix::protocol::transport::client::blocking_io::TransportV2Ext;

    let die = |message: &str| {
        eprintln!("fatal: {message}");
        Ok(Err(ExitCode::from(128)))
    };
    let remote = match repo.find_fetch_remote(Some(remote_name.as_bytes().as_bstr())) {
        Ok(remote) => remote,
        Err(e) => return die(&e.to_string()),
    };
    let url = remote.url(gix::remote::Direction::Fetch).cloned();
    if let Some(code) = url.as_ref().and_then(crate::setup::check_url_allowed) {
        return Ok(Err(code));
    }
    let configured_name = remote.name().map(|n| n.as_bstr().to_string());
    let connect_options = gix::remote::connect::Options {
        upload_pack: super::fetch::local_service_program(
            url.as_ref(),
            super::fetch::upload_pack_program(repo, configured_name.as_deref(), None),
            "upload-pack",
        ),
        current_dir: crate::setup::setup_cwd(repo),
        ..Default::default()
    };
    let mut connection = match remote.connect_with_options(gix::remote::Direction::Fetch, connect_options) {
        Ok(connection) => connection,
        Err(e) => {
            if let Some(code) = crate::transport_err::file_url_fatal(&e) {
                return Ok(Err(code));
            }
            return die(&e.to_string());
        }
    };
    let url_text = url.as_ref().map(|u| u.to_bstring().to_string()).unwrap_or_default();
    let mut authenticate = match url.clone().map(|u| connection.configured_credentials(u)) {
        Some(Ok(f)) => f,
        _ => Box::new(gix::credentials::builtin) as gix::remote::AuthenticateFn<'static>,
    };
    if let Ok(Some(options)) =
        repo.transport_options(url_text.as_str(), configured_name.as_deref().map(|n| n.as_bytes().as_bstr()))
    {
        if let Err(e) = connection.transport_mut().configure(&*options) {
            return die(&e.to_string());
        }
    }
    let handshake = match gix::protocol::handshake(
        connection.transport_mut(),
        gix::protocol::transport::Service::UploadPack,
        &mut authenticate,
        Vec::new(),
        &mut gix::progress::Discard,
    ) {
        Ok(handshake) => handshake,
        Err(e) => {
            let err = anyhow::Error::from(e);
            if let Some(code) = crate::transport_err::ssh_fatal(&url_text, &err)
                .or_else(|| crate::transport_err::hang_up_fatal(&err))
            {
                return Ok(Err(code));
            }
            return die(&err.to_string());
        }
    };
    if handshake.server_protocol_version != gix::protocol::transport::Protocol::V2 {
        // The server is still waiting for an answer to its advertisement, so it
        // hangs up as the connection closes.
        eprintln!("fatal: object-info requires protocol v2");
        eprintln!("fatal: the remote end hung up unexpectedly");
        return Ok(Err(ExitCode::from(128)));
    }
    let Some(capability) = handshake.capabilities.capability("object-info") else {
        return die("object-info capability is not enabled on the server");
    };
    let ask_size = wants_size && capability.supports("size").unwrap_or(false);
    let ask_type = wants_type && capability.supports("type").unwrap_or(false);

    // `write_command_and_capabilities()` (connect.c:712-745).
    let mut features: Vec<(&str, Option<String>)> = Vec::new();
    if handshake.capabilities.contains("agent") {
        features.push(("agent", Some(super::version::user_agent_sanitized())));
    }
    if let Some(format) = handshake.capabilities.capability("object-format").and_then(|c| c.value().map(|v| v.to_string())) {
        let ours = repo.object_hash().to_string();
        if format != ours {
            return die(&format!("mismatched algorithms: client {ours}; server {format}"));
        }
        features.push(("object-format", Some(ours)));
    } else if repo.object_hash() != gix::hash::Kind::Sha1 {
        return die(&format!("the server does not support algorithm '{}'", repo.object_hash()));
    }
    let mut arguments: Vec<gix::bstr::BString> = Vec::new();
    if ask_size {
        arguments.push("size".into());
    }
    if ask_type {
        arguments.push("type".into());
    }
    arguments.extend(oids.iter().map(|oid| format!("oid {oid}").into()));

    let wanted = usize::from(ask_size) + usize::from(ask_type);
    let mut info = RemoteObjectInfo {
        sizes: None,
        types: None,
        unrecognized: vec![false; oids.len()],
    };
    let (mut size_index, mut type_index) = (None, None);
    {
        let transport = connection.transport_mut();
        let mut reply = match transport.invoke("object-info", features.into_iter(), Some(arguments.into_iter()), false) {
            Ok(reply) => reply,
            Err(e) => return die(&e.to_string()),
        };
        // `packet_reader_read()` with `PACKET_READ_DIE_ON_ERR_PACKET`: the next data
        // line, or `None` at a flush, at the end of the stream, or on a bad packet.
        let mut next_line = |reply: &mut Box<dyn gix::protocol::transport::client::blocking_io::ExtendedBufRead<'_> + Unpin + '_>|
         -> std::result::Result<Option<String>, String> {
            match reply.readline() {
                Some(Ok(Ok(line))) => {
                    if let Some(err) = line.check_error() {
                        return Err(format!("remote error: {}", err.0.as_bstr()));
                    }
                    Ok(line.as_bstr().map(|l| l.to_str_lossy().trim_end_matches('\n').to_owned()))
                }
                _ => Ok(None),
            }
        };
        for i in 0..wanted {
            let line = match next_line(&mut reply) {
                Ok(Some(line)) => line,
                Ok(None) => return die(&format!("object-info: expected {wanted} attributes, got {i}")),
                Err(message) => return die(&message),
            };
            match line.as_str() {
                "size" => {
                    if !ask_size {
                        return die("object-info: unrequested 'size' attribute");
                    }
                    if info.sizes.is_some() {
                        return die("object-info: duplicate 'size' attribute");
                    }
                    size_index = Some(i);
                    info.sizes = Some(vec![0; oids.len()]);
                }
                "type" => {
                    if !ask_type {
                        return die("object-info: unrequested 'type' attribute");
                    }
                    if info.types.is_some() {
                        return die("object-info: duplicate 'type' attribute");
                    }
                    type_index = Some(i);
                    info.types = Some(vec![None; oids.len()]);
                }
                other => return die(&format!("object-info: unknown attribute '{other}'")),
            }
        }
        for (i, oid) in oids.iter().enumerate() {
            let line = match next_line(&mut reply) {
                Ok(Some(line)) => line,
                Ok(None) => return die(&format!("object-info: expected {} objects, got {i}", oids.len())),
                Err(message) => return die(&message),
            };
            // `string_list_split(…, " ", -1)`: every space separates, so a trailing
            // one leaves an empty last field.
            let values: Vec<&str> = line.split(' ').collect();
            let hex = oid.to_string();
            if values[0] != hex {
                return die(&format!("object-info: expected OID: {hex}, got {}", values[0]));
            }
            if values.len() >= 2 && values[1].is_empty() {
                info.unrecognized[i] = true;
                continue;
            }
            if wanted + 1 != values.len() {
                return die(&format!("object-info: unexpected number of attributes: {line}"));
            }
            if let (Some(sizes), Some(at)) = (info.sizes.as_mut(), size_index) {
                let text = values[at + 1];
                match (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| text.parse::<u64>().ok())
                    .flatten()
                {
                    Some(size) => sizes[i] = size,
                    None => return die(&format!("object-info: object {hex} has invalid size {text}")),
                }
            }
            if let (Some(types), Some(at)) = (info.types.as_mut(), type_index) {
                let text = values[at + 1];
                match Kind::from_bytes(text.as_bytes()) {
                    Ok(kind) => types[i] = Some(kind),
                    Err(_) => return die(&format!("object-info: object {hex} has invalid type '{text}'")),
                }
            }
        }
        let trailing = next_line(&mut reply);
        if !matches!(trailing, Ok(None))
            || !matches!(reply.stopped_at(), Some(gix::protocol::transport::client::MessageKind::Flush))
        {
            return die(&format!("object-info: expected flush after {} objects", oids.len()));
        }
    }
    Ok(Ok(info))
}

/// Process one object request line: resolve the name, honor `%(rest)` splitting
/// and any object filter, then emit the info line (and contents when asked).
#[allow(clippy::too_many_arguments)]
fn process_request(
    out: &mut impl Write,
    repo: &gix::Repository,
    fmt: &Format,
    line: &[u8],
    want_contents: bool,
    delim: u8,
    filter: Option<&ObjFilter>,
    mailmap: Option<&crate::mailmap::Mailmap>,
    split_rest: bool,
    transform: Option<&mut Transform<'_>>,
    follow_symlinks: bool,
) -> Result<EmitOutcome> {
    // `%(rest)` in the format splits the line at the first whitespace run: the
    // head is the object name, the tail becomes `%(rest)`. A transform mode forces
    // the same split, because the tail is then consumed as the blob's path. git
    // performs it in `batch_objects()`'s stdin loop only, so `--batch-command`
    // never splits — its whole argument is the object name (`split_rest`).
    let (name, rest): (&[u8], &[u8]) = if split_rest && (fmt.has_rest || transform.is_some()) {
        match line.iter().position(|&b| b == b' ' || b == b'\t') {
            Some(ws) => {
                let mut end = ws;
                while end < line.len() && (line[end] == b' ' || line[end] == b'\t') {
                    end += 1;
                }
                (&line[..ws], &line[end..])
            }
            None => (line, &b""[..]),
        }
    } else {
        (line, &b""[..])
    };

    // `--follow-symlinks`: git's `batch_one_object` resolves the name through
    // `get_oid_with_context(GET_OID_FOLLOW_SYMLINKS)`, following in-tree symlinks
    // during the tree walk. The resolved object (or symlink/dangling/loop/notdir
    // status line) is emitted here instead of the plain `rev_parse_single` path.
    if follow_symlinks {
        return emit_follow(
            out,
            repo,
            fmt,
            name,
            rest,
            want_contents,
            delim,
            filter,
            mailmap,
            transform,
        );
    }

    // Resolve. A non-UTF-8 or unresolvable name is reported "missing", echoing
    // the name exactly as given.
    //
    // `batch_one_object()` reaches `get_oid_with_context()` per line, so both of
    // `get_oid_basic()`'s ambiguity warnings are due. `batch_objects()`'s
    // `warn_on_object_refname_ambiguity` bracket — held around this whole loop —
    // takes the full-hex one out; the plain-name one has no such gate, and stock
    // `printf dup | git cat-file --batch-check` prints it.
    //
    // And it reaches `get_oid_with_context()`, not gitoxide's revspec parser, so
    // the rest of that call comes with it: `read_ref_at()`'s warnings, the reach
    // warning, the `die()` for a selector past the end of the log — stock
    // `printf 'HEAD@{99}\n' | git cat-file --batch-check` ends the whole batch at
    // `fatal: log for 'HEAD' only has 3 entries` rather than reporting one
    // `missing` line — and `get_oid_1()`'s narrower grammar, which has no case for
    // `HEAD^!` and reports it `missing` where gitoxide resolved it.
    // `get_oid_with_context_1()` resolves a path operand through the index or the
    // tree, neither of which reads the named object — so this lookup answers for
    // a gitlink whose commit lives in another repository, where the revspec
    // parser (which insists the object be readable) does not.
    let name_str = std::str::from_utf8(name).ok();
    let path_entry = name_str.and_then(|s| operand_path_entry(repo, s));
    let oid = name_str
        .and_then(|s| crate::objname::resolve(repo, s))
        .or_else(|| path_entry.map(|(id, _)| id));

    let Some(oid) = oid else {
        // `get_oid_with_context()`'s `SHORT_NAME_AMBIGUOUS` is reported apart from
        // `MISSING_OBJECT` (`builtin/cat-file.c:589-595`).
        let ambiguous = std::str::from_utf8(name)
            .is_ok_and(|s| crate::objname::get_oid_ambiguous(repo, s));
        out.write_all(name)?;
        out.write_all(if ambiguous { b" ambiguous" } else { b" missing" })?;
        out.write_all(&[delim])?;
        return Ok(EmitOutcome::Ok);
    };

    // `data->mode = ctx.mode` (builtin/cat-file.c:629): the entry mode the
    // operand's path arm resolved through, which `%(objectmode)` renders.
    let mode = path_entry.map(|(_, m)| m);

    let Ok(header) = batch_info(repo, oid, fmt, filter) else {
        // ```c
        // if (ret < 0) {
        //         if (data->mode == S_IFGITLINK)
        //                 report_object_status(opt, NULL, &data->oid, "submodule");
        //         else
        //                 report_object_status(opt, obj_name, &data->oid, "missing");
        //         return;
        // }
        // ```
        //
        // (`batch_object_write()`, builtin/cat-file.c:505-511.) The submodule line
        // is keyed by the *gitlink's own object id* — `obj_name` is passed NULL,
        // so `report_object_status()` spells the oid rather than echoing the
        // operand (builtin/cat-file.c:471).
        if mode == Some(S_IFGITLINK) {
            out.write_all(oid.to_hex().to_string().as_bytes())?;
            out.write_all(b" submodule")?;
        } else {
            out.write_all(name)?;
            out.write_all(b" missing")?;
        }
        out.write_all(&[delim])?;
        return Ok(EmitOutcome::Ok);
    };

    // On stdin, a filtered-out object reports "excluded" (keyed by its oid),
    // rather than being silently dropped as in `--batch-all-objects`.
    if let Some(f) = filter {
        if !f.keeps(header.kind(), header.size()) {
            out.write_all(oid.to_hex().to_string().as_bytes())?;
            out.write_all(b" excluded")?;
            out.write_all(&[delim])?;
            return Ok(EmitOutcome::Ok);
        }
    }

    emit_object(
        out,
        repo,
        fmt,
        oid,
        header.kind(),
        header.size(),
        mode,
        rest,
        want_contents,
        delim,
        mailmap,
        transform,
    )
}

/// git's `oc->mode` after `get_oid_with_context_1()` resolved `spec`
/// (object-name.c:1743,1811,1852): the entry mode a path operand was found at,
/// and `None` — git's `S_IFINVALID` — for an operand with no path arm.
///
/// `:<stage>:<path>` reads the mode off the index entry (`oc->mode =
/// ce->ce_mode`, object-name.c:1811); `<rev>:<path>` reads it off the tree entry
/// `get_tree_entry()` filled in (object-name.c:1852). `:/<text>` is the oneline
/// search, not a path, and leaves the mode alone.
fn operand_mode(repo: &gix::Repository, spec: &str) -> Option<u32> {
    operand_path_entry(repo, spec).map(|(_, mode)| mode)
}

/// The `(oid, mode)` pair `get_oid_with_context_1()` fills in for a path
/// operand, looked up the way git does: through the index for `:<stage>:<path>`
/// and through the tree for `<rev>:<path>`.
///
/// Neither lookup reads the named object — `get_tree_entry()` only walks tree
/// bytes — so a gitlink resolves here even though its commit is in another
/// repository. That is what lets `batch_object_write()` tell a submodule apart
/// from a missing object: the odb read fails for both, and only the mode says
/// which (`if (data->mode == S_IFGITLINK)`, builtin/cat-file.c:506-509).
fn operand_path_entry(repo: &gix::Repository, spec: &str) -> Option<(gix::hash::ObjectId, u32)> {
    // git rewrites `./`/`../` path arms before the lookup, so the same rewrite
    // has to happen here or a relative operand finds no entry.
    let spec = crate::objpath::canonical_paths(repo, spec).ok()?;
    match crate::objpath::split(&spec) {
        crate::objpath::Split::Rev | crate::objpath::Split::Oneline => None,
        crate::objpath::Split::Index { stage, path } => {
            let index = repo.index_or_empty().ok()?;
            index
                .entries()
                .iter()
                .find(|e| e.stage_raw() == u32::from(stage) && e.path(&index) == path.as_bytes())
                .map(|e| (e.id, e.mode.bits()))
        }
        crate::objpath::Split::Tree { rev, path } => {
            let tree = repo
                .rev_parse_single(rev)
                .ok()?
                .object()
                .ok()?
                .peel_to_kind(Kind::Tree)
                .ok()?
                .into_tree();
            let entry = tree.lookup_entry_by_path(path).ok()??;
            Some((entry.object_id(), u32::from(entry.mode().value())))
        }
    }
}

/// `S_IFGITLINK` (object.h:112): the mode a gitlink tree entry carries, and the
/// only thing that distinguishes a submodule from a missing object once the odb
/// read has failed.
const S_IFGITLINK: u32 = 0o160000;

// ---- `--follow-symlinks` ---------------------------------------------------

/// The outcome of resolving one `<rev>:<path>` request with symlink following,
/// mirroring git's `get_oid_result` plus the `ctx.mode == 0` symlink-escape case
/// that `batch_one_object` splits out.
enum FollowResult {
    /// An in-tree object was reached (`FOUND`, `mode != 0`). The second field is
    /// `oc->mode` as `get_tree_entry_follow_symlinks()` left it: `None` where the
    /// walk never called `find_tree_entry()` and the caller's `S_IFINVALID` stands
    /// (tree-walk.c:696-700,745-748).
    Found(gix::hash::ObjectId, Option<u32>),
    /// A symlink pointed outside the tree — an absolute target or `..` past the
    /// root (`FOUND`, `mode == 0`); the payload is the escaped path.
    Symlink(Vec<u8>),
    /// The path (or `<rev>`) does not resolve (`MISSING_OBJECT`).
    Missing,
    /// A followed symlink has no target object (`DANGLING_SYMLINK`).
    Dangling,
    /// Symlink following exceeded the 40-hop limit (`SYMLINK_LOOP`).
    Loop,
    /// A path component past a non-directory entry (`NOT_DIR`).
    NotDir,
}

/// Emit one `--follow-symlinks` batch record: resolve `name`, then either write
/// the object (info line + optional contents) or the matching status line, byte
/// for byte as git's `batch_one_object` does. The status lines use a hard `\n`
/// because git prints them with `printf(..., "\n")`, not the batch delimiter.
#[allow(clippy::too_many_arguments)]
fn emit_follow(
    out: &mut impl Write,
    repo: &gix::Repository,
    fmt: &Format,
    name: &[u8],
    rest: &[u8],
    want_contents: bool,
    delim: u8,
    filter: Option<&ObjFilter>,
    mailmap: Option<&crate::mailmap::Mailmap>,
    transform: Option<&mut Transform<'_>>,
) -> Result<EmitOutcome> {
    match resolve_follow_symlinks(repo, name) {
        FollowResult::Missing => {
            out.write_all(name)?;
            out.write_all(b" missing\n")?;
            Ok(EmitOutcome::Ok)
        }
        FollowResult::Dangling => {
            writeln!(out, "dangling {}", name.len())?;
            out.write_all(name)?;
            out.write_all(b"\n")?;
            Ok(EmitOutcome::Ok)
        }
        FollowResult::Loop => {
            writeln!(out, "loop {}", name.len())?;
            out.write_all(name)?;
            out.write_all(b"\n")?;
            Ok(EmitOutcome::Ok)
        }
        FollowResult::NotDir => {
            writeln!(out, "notdir {}", name.len())?;
            out.write_all(name)?;
            out.write_all(b"\n")?;
            Ok(EmitOutcome::Ok)
        }
        FollowResult::Symlink(path) => {
            writeln!(out, "symlink {}", path.len())?;
            out.write_all(&path)?;
            out.write_all(b"\n")?;
            Ok(EmitOutcome::Ok)
        }
        FollowResult::Found(oid, mode) => {
            let Ok(header) = batch_info(repo, oid, fmt, filter) else {
                out.write_all(name)?;
                out.write_all(b" missing\n")?;
                return Ok(EmitOutcome::Ok);
            };
            // A filtered-out object reports "excluded" (keyed by its oid), exactly
            // as the plain-name batch path does.
            if let Some(f) = filter {
                if !f.keeps(header.kind(), header.size()) {
                    out.write_all(oid.to_hex().to_string().as_bytes())?;
                    out.write_all(b" excluded")?;
                    out.write_all(&[delim])?;
                    return Ok(EmitOutcome::Ok);
                }
            }
            emit_object(
                out,
                repo,
                fmt,
                oid,
                header.kind(),
                header.size(),
                mode,
                rest,
                want_contents,
                delim,
                mailmap,
                transform,
            )
        }
    }
}

/// Port of git's `get_oid_with_context_1` symlink-following branch: split `name`
/// at the first top-level `:` into `<rev>:<path>`, resolve `<rev>` to a tree, and
/// walk `<path>` following in-tree symlinks. A name without a `:` resolves as an
/// ordinary object (following makes no difference), matching git.
fn resolve_follow_symlinks(repo: &gix::Repository, name: &[u8]) -> FollowResult {
    // Find the `:` that separates `<rev>` from `<path>`, ignoring any inside a
    // `@{...}` reflog/upstream bracket (git's `bracket_depth` scan).
    let mut colon = None;
    let mut depth = 0i32;
    for (i, &b) in name.iter().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' if depth > 0 => depth -= 1,
            b':' if depth == 0 => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }

    let Some(colon) = colon else {
        // No `:` — a plain object name. Symlink following is a no-op; resolve as
        // git's non-`:` path would (any failure is reported "missing").
        return match std::str::from_utf8(name)
            .ok()
            .and_then(|s| repo.rev_parse_single(s).ok())
        {
            // No path arm, so `get_oid_with_context_1()` never reaches the
            // tree walk and `oc->mode` keeps its `S_IFINVALID`.
            Some(id) => FollowResult::Found(id.detach(), None),
            None => FollowResult::Missing,
        };
    };

    // Resolve `<rev>` to a tree (git's `GET_OID_TREEISH` sub-lookup).
    let tree_id = match std::str::from_utf8(&name[..colon])
        .ok()
        .and_then(|s| repo.rev_parse_single(s).ok())
        .and_then(|id| id.object().ok())
        .and_then(|o| o.peel_to_kind(Kind::Tree).ok())
    {
        Some(tree) => tree.id,
        None => return FollowResult::Missing,
    };

    follow_tree(repo, tree_id, name[colon + 1..].to_vec())
}

/// Port of `get_tree_entry_follow_symlinks` (tree-walk.c): resolve `path` within
/// the tree `tree_id`, following in-tree symlink blobs up to 40 hops. The `parents`
/// stack lets a symlink target's `..` ascend toward the root, exactly as git's
/// `dir_state` array does.
///
/// The C carries one running verdict for the whole walk: `retval` starts at
/// `MISSING_OBJECT` (tree-walk.c:661) and the symlink branch raises it to
/// `DANGLING_SYMLINK` *before* reading the link's contents — "At this point, we
/// have followed at a least one symlink, so on error we need to report this"
/// (tree-walk.c:786-788). Every later `goto done` — the unreadable tree
/// (tree-walk.c:685), the empty tree (tree-walk.c:701) and the missing entry
/// (tree-walk.c:753) — then reports `dangling` rather than `missing`. `followed`
/// is that latch; without it `HEAD:link` for a symlink pointing at a path the
/// tree does not carry answers `missing` where stock answers `dangling`.
fn follow_tree(repo: &gix::Repository, tree_id: gix::hash::ObjectId, path: Vec<u8>) -> FollowResult {
    const MAX_LINKS: i32 = 40;
    let hash_kind = repo.object_hash();

    // git's `retval`, which only ever moves from `MISSING_OBJECT` to
    // `DANGLING_SYMLINK` and stays there for the rest of the walk.
    let mut followed = false;
    // git's `*mode`, which the caller initialised to `S_IFINVALID` and only
    // `find_tree_entry()` ever writes.
    let mut mode: Option<u32> = None;
    let miss = |followed: bool| {
        if followed {
            FollowResult::Dangling
        } else {
            FollowResult::Missing
        }
    };

    // Each parent holds (root oid, tree bytes); the last is the tree currently
    // being scanned. `t_loaded == false` forces a read at the loop top.
    let mut parents: Vec<(gix::hash::ObjectId, Vec<u8>)> = Vec::new();
    let mut namebuf = path;
    let mut current_tree_oid = tree_id;
    let mut t_loaded = false;
    let mut follows_remaining = MAX_LINKS;

    loop {
        if !t_loaded {
            let obj = match repo.find_object(current_tree_oid) {
                Ok(o) => o,
                Err(_) => return miss(followed),
            };
            let tree = match obj.peel_to_kind(Kind::Tree) {
                Ok(t) => t,
                Err(_) => return miss(followed),
            };
            let root = tree.id;
            let bytes = tree.data.clone();
            let empty = bytes.is_empty();
            parents.push((root, bytes));
            if namebuf.is_empty() {
                // `oidcpy(result, &root); retval = FOUND;` with `*mode` untouched
                // (tree-walk.c:696-700).
                return FollowResult::Found(root, mode);
            }
            if empty {
                return miss(followed);
            }
            t_loaded = true;
        }

        // Strip leading slashes (a symlink may point at `//a/b`).
        while namebuf.first() == Some(&b'/') {
            namebuf.remove(0);
        }

        // Split off the first path component; `remainder` is present when a `/`
        // follows it.
        let first_slash = namebuf.iter().position(|&b| b == b'/');
        let comp_end = first_slash.unwrap_or(namebuf.len());
        let component = &namebuf[..comp_end];

        if component == b".." {
            if parents.len() == 1 {
                // At the root: the `..` escapes the tree. git restores the split
                // slash and reports the whole remaining path as the symlink target.
                return FollowResult::Symlink(namebuf.clone());
            }
            parents.pop();
            // `strbuf_remove(&namebuf, 0, remainder ? 3 : 2)` — drop `../` or `..`.
            let remove = if first_slash.is_some() { 3 } else { 2 };
            namebuf.drain(..remove.min(namebuf.len()));
            // t stays loaded: scan resumes against the now-top parent tree.
            continue;
        }

        if namebuf.is_empty() {
            // Reached via a symlink to `dir/..`: the current tree is the answer.
            // `*mode` keeps whatever the last `find_tree_entry()` wrote
            // (tree-walk.c:745-748).
            return FollowResult::Found(parents.last().unwrap().0, mode);
        }

        let Some((entry_oid, kind, entry_mode)) =
            find_entry(&parents.last().unwrap().1, component, hash_kind)
        else {
            return miss(followed);
        };
        current_tree_oid = entry_oid;
        mode = Some(entry_mode);

        match kind {
            EntryKind::Tree => {
                if first_slash.is_none() {
                    return FollowResult::Found(current_tree_oid, mode);
                }
                // Descend: drop `component/` and read the sub-tree next iteration.
                namebuf.drain(..first_slash.unwrap() + 1);
                t_loaded = false;
            }
            EntryKind::Link => {
                if follows_remaining == 0 {
                    return FollowResult::Loop;
                }
                follows_remaining -= 1;
                // `retval = DANGLING_SYMLINK` (tree-walk.c:789), raised before the
                // read so an unreadable link *and* everything that fails after it
                // report the followed symlink rather than a plain miss.
                followed = true;
                let contents = match repo.find_object(current_tree_oid) {
                    Ok(o) => o.data.clone(),
                    Err(_) => return FollowResult::Dangling,
                };
                if contents.first() == Some(&b'/') {
                    // Absolute target: escapes the tree.
                    return FollowResult::Symlink(contents);
                }
                // Replace the symlink component with its target, keeping any
                // remainder (git's `strbuf_splice`, then re-inserting the `/`).
                let len = first_slash.unwrap_or(namebuf.len());
                let link_len = contents.len();
                let mut newbuf = contents;
                newbuf.extend_from_slice(&namebuf[len..]);
                if first_slash.is_some() && link_len < newbuf.len() {
                    newbuf[link_len] = b'/';
                }
                namebuf = newbuf;
                // t stays loaded: the target is resolved against the same parent.
            }
            // Regular file (or, defensively, a gitlink): a terminal entry.
            EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Commit => {
                if first_slash.is_none() {
                    return FollowResult::Found(current_tree_oid, mode);
                }
                return FollowResult::NotDir;
            }
        }
    }
}

/// Look up a single, slash-free path component in a tree's raw bytes, returning
/// the entry's object id and kind — git's `find_tree_entry` reduced to the
/// single-component case the symlink walk always uses.
fn find_entry(
    tree_bytes: &[u8],
    component: &[u8],
    hash_kind: gix::hash::Kind,
) -> Option<(gix::hash::ObjectId, EntryKind, u32)> {
    for entry in TreeRefIter::from_bytes(tree_bytes, hash_kind) {
        let entry = entry.ok()?;
        let filename: &[u8] = entry.filename.as_ref();
        if filename == component {
            return Some((entry.oid.to_owned(), entry.mode.kind(), u32::from(entry.mode.value())));
        }
    }
    None
}

/// Emit a resolved object: the info line, then (for `--batch`/`contents`) the
/// object contents, each terminated by `delim`.
#[allow(clippy::too_many_arguments)]
fn emit_object(
    out: &mut impl Write,
    repo: &gix::Repository,
    fmt: &Format,
    oid: gix::hash::ObjectId,
    kind: Kind,
    size: u64,
    // git's `data->mode`: the tree (or index) entry mode when the operand named
    // a path, `None` for the `S_IFINVALID` every other operand leaves behind.
    mode: Option<u32>,
    rest: &[u8],
    want_contents: bool,
    delim: u8,
    mailmap: Option<&crate::mailmap::Mailmap>,
    transform: Option<&mut Transform<'_>>,
) -> Result<EmitOutcome> {
    // `batch_object_write()` (builtin/cat-file.c:545-553): under `--use-mailmap` a
    // commit or tag is rewritten before its info line is formatted, so
    // `%(objectsize)` and the default format report the rewritten length.
    let mapped = match (mailmap, kind) {
        (Some(mm), Kind::Commit | Kind::Tag) => Some(apply_mailmap(&repo.find_object(oid)?.data, mm)),
        _ => None,
    };
    let size = mapped.as_ref().map_or(size, |data| data.len() as u64);
    let mut info = Vec::new();
    let disk = if fmt.has_disk_size {
        disk_size(repo, oid)?
    } else {
        0
    };
    let delta_base = if fmt.has_delta_base {
        delta_base(repo, oid)?
    } else {
        gix::ObjectId::null(repo.object_hash())
    };
    render_info(fmt, &oid, kind, size, disk, &delta_base, mode, rest, &mut info);
    out.write_all(&info)?;
    out.write_all(&[delim])?;

    if want_contents {
        // git's `print_object_or_die`: a transform rewrites blobs only, using
        // `rest` as the path; every other object is emitted raw either way.
        if matches!((&transform, kind), (Some(_), Kind::Blob)) {
            if rest.is_empty() {
                // git: die("missing path for '%s'", oid). The info line above was
                // already written, matching git's ordering.
                eprintln!("fatal: missing path for '{}'", oid.to_hex());
                return Ok(EmitOutcome::Die(128));
            }
            let object = repo.find_object(oid)?;
            match transform.expect("Some checked above") {
                Transform::Filters(pipeline) => {
                    let mut converted = pipeline.convert_to_worktree(
                        &object.data,
                        rest.as_bstr(),
                        gix::filter::plumbing::driver::apply::Delay::Forbid,
                    )
                    // `convert_to_working_tree()` dies on a required filter that
                    // fails (convert.c:1518), naming the path and the driver.
                    .map_err(|e| crate::fatal::die(e.to_string()))?;
                    std::io::copy(&mut converted, out)?;
                    drop(converted);
                }
                // `textconv_object()` returning 0 leaves git with the raw blob,
                // which it then emits unchanged; only a driver that ran and failed
                // is fatal.
                Transform::Textconv(tc) => match tc.convert(rest.as_bstr(), &object.data)? {
                    Converted::Text(text) => out.write_all(&text)?,
                    Converted::NoDriver => out.write_all(&object.data)?,
                    Converted::Failed => {
                        eprintln!("fatal: unable to read files to diff");
                        return Ok(EmitOutcome::Die(128));
                    }
                },
            }
        } else {
            match &mapped {
                Some(data) => out.write_all(data)?,
                None => out.write_all(&repo.find_object(oid)?.data)?,
            }
        }
        out.write_all(&[delim])?;
    }
    Ok(EmitOutcome::Ok)
}

// ---- mailmap ---------------------------------------------------------------

/// `replace_idents_using_mailmap()` (builtin/cat-file.c:74-83): the object with
/// its author/committer/tagger identities run through the mailmap. The result's
/// length is the size every `--use-mailmap` report prints.
fn apply_mailmap(buf: &[u8], mm: &crate::mailmap::Mailmap) -> Vec<u8> {
    let mut out = buf.to_vec();
    crate::mailmap::apply_mailmap_to_header(&mut out, &[b"author ", b"committer ", b"tagger "], mm);
    out
}

/// `ls-tree`-style listing: `<mode6> <type> <hash>\t<name>` per entry.
fn write_tree_listing(
    out: &mut impl Write,
    data: &[u8],
    hash_kind: gix::hash::Kind,
) -> Result<()> {
    for entry in TreeRefIter::from_bytes(data, hash_kind) {
        let entry = entry.map_err(|e| anyhow::anyhow!("failed to decode tree: {e}"))?;
        let typ = match entry.mode.kind() {
            EntryKind::Tree => "tree",
            EntryKind::Commit => "commit",
            _ => "blob",
        };
        write!(out, "{:06o} {} {}\t", entry.mode.value(), typ, entry.oid)?;
        let name: &[u8] = entry.filename.as_ref();
        out.write_all(name)?;
        out.write_all(b"\n")?;
    }
    Ok(())
}
