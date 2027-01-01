//! `git check-attr` — report the gitattributes in effect for a set of paths.
//!
//! Every flag stock git accepts is implemented here: `-a`/`--all`, `--cached`,
//! `--stdin`, `-z`, `--source[=]<tree-ish>` and `-h`. Both output encodings
//! (`<path>: <attr>: <info>` and the `-z` NUL form), git's C-style path quoting,
//! its argument-partitioning rules around `--`, and its `129` / `128` / `255`
//! failure exits are reproduced byte-for-byte.
//!
//! Not covered: `--help` (git execs the man page — this bails instead), and, in
//! a *bare* repository without `--cached`/`--source`, git reads no in-tree
//! `.gitattributes` at all while gitoxide's stack still probes `$GIT_DIR` for
//! them; only the repository-wide `info/attributes` and `core.attributesFile`
//! agree there. Attribute ordering under `--all` follows the order in which
//! names are first declared while parsing attribute files, which is how git
//! orders them too, but the two are derived independently.

use anyhow::{bail, Result};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::index::entry::Mode;
use gix::worktree::stack::state::attributes::Source;

use super::{Arg, LongOpt};

/// `cmd_check_attr()`'s `struct option check_attr_options[]`
/// (builtin/check-attr.c), in table order, as [`super::resolve_long`] reads it.
/// `-z` is short-only and so has no entry; no entry carries `PARSE_OPT_NONEG`.
const LONG_OPTS: &[LongOpt] = &[
    LongOpt { name: "all", neg: true, arg: Arg::None },
    LongOpt { name: "cached", neg: true, arg: Arg::None },
    LongOpt { name: "stdin", neg: true, arg: Arg::None },
    LongOpt { name: "source", neg: true, arg: Arg::Required },
];

/// git's `check_attr_usage` plus its option block, verbatim.
const USAGE: &str = "\
usage: git check-attr [--source <tree-ish>] [-a | --all | <attr>...] [--] <pathname>...
   or: git check-attr --stdin [-z] [--source <tree-ish>] [-a | --all | <attr>...]

    -a, --[no-]all        report all attributes set on file
    --[no-]cached         use .gitattributes only from the index
    --[no-]stdin          read file names from stdin
    -z                    terminate input and output records by a NUL character
    --[no-]source <tree-ish>
                          which tree-ish to check attributes at

";

/// The index the attribute stack derives its in-tree `.gitattributes` mapping
/// from: the worktree index, or one materialised from `--source`'s tree.
#[allow(clippy::large_enum_variant)] // Boxing would churn every construct/match site.
enum AttrIndex {
    Worktree(gix::worktree::Index),
    FromTree(gix::index::File),
    /// An attribute source git holds on to but cannot read `.gitattributes`
    /// out of: `get_tree_entry()` fails for every path, so no in-tree
    /// attributes exist — and, crucially, the worktree is *not* consulted
    /// instead.
    Unreadable(gix::index::State),
}

impl AttrIndex {
    fn state(&self) -> &gix::index::State {
        match self {
            AttrIndex::Worktree(i) => i,
            AttrIndex::FromTree(f) => f,
            AttrIndex::Unreadable(s) => s,
        }
    }
}

/// What an attribute source resolved to, once it was given at all.
///
/// `set_git_attr_source()` (attr.c) stores whatever `repo_get_oid_tree()`
/// produced without checking that it is a tree, and `read_attr_from_blob()`
/// then reads `.gitattributes` out of it with `get_tree_entry()`. That call
/// fails quietly for an object the repository does not have and for a blob
/// alike, so both are an attribute source that simply never matches — not an
/// error, and not a fallback to the working tree.
enum AttrTree {
    Tree(gix::ObjectId),
    Unreadable,
}

pub fn check_attr(args: &[String]) -> Result<ExitCode> {
    // `if (!is_bare_repository()) setup_work_tree();` is the first statement of
    // `cmd_check_attr()` (builtin/check-attr.c:110-111), ahead of
    // `parse_options()` and every argument check. `is_bare_repository()` is
    // `is_bare_repository_cfg && !get_git_work_tree()` (environment.c:196-200),
    // and `is_bare_repository_cfg` starts at -1 (environment.c:32), so only a
    // repository without a work tree whose `core.bare` is explicitly false —
    // what standing inside its `.git` directory leaves — dies here.
    if let Ok(repo) = crate::setup::discover() {
        let bare_cfg = repo
            .config_snapshot()
            .boolean("core.bare")
            .unwrap_or(true);
        // `setup_work_tree()` also dies when the work tree it was given cannot be entered
        // (setup.c:503-505), which is how `--work-tree=src` typed inside `.git` ends: the
        // directory is `.git/hooks/src`, and it is not there.
        if (!bare_cfg && repo.workdir().is_none()) || repo.workdir().is_some_and(|wt| !wt.is_dir()) {
            return Err(crate::fatal::need_work_tree());
        }
    }

    let mut all = false;
    let mut cached = false;
    let mut stdin_paths = false;
    let mut nul = false;
    let mut source: Option<String> = None;

    // What git's `parse_options` leaves in `argv`: the non-option arguments in
    // order, with `--` retained (PARSE_OPT_KEEP_DASHDASH). Options are only
    // recognised before `--`, but may be interleaved with non-options.
    let mut rest: Vec<&str> = Vec::new();
    let mut after_dashdash = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if after_dashdash {
            rest.push(a);
            i += 1;
            continue;
        }
        // `parse_options_step()` tests `--help-all` with a `strcmp()` of its own,
        // ahead of `parse_long_opt()`: the name never abbreviates and never takes
        // an `=<value>`. This table has no `PARSE_OPT_HIDDEN` entry, so
        // `USAGE_FULL` renders the same block `-h` prints.
        if a == "--help-all" {
            return Ok(super::show_usage(USAGE));
        }
        if let Some(code) = super::long_takes_no_value(a, LONG_OPTS) {
            return Ok(code);
        }
        let resolved = match super::canonical_long(a, LONG_OPTS) {
            super::Long::Name(name) => name,
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(a, &first, &second, USAGE))
            }
        };
        match resolved.as_ref() {
            "--" => {
                after_dashdash = true;
                rest.push(a);
            }
            "--all" => all = true,
            "--no-all" => all = false,
            "--cached" => cached = true,
            "--no-cached" => cached = false,
            "--stdin" => stdin_paths = true,
            "--no-stdin" => stdin_paths = false,
            "--no-source" => source = None,
            "--source" => {
                i += 1;
                // `get_arg()` returns `PARSE_OPT_ERROR` (parse-options.c:59-60):
                // the `error:` line alone, no usage block.
                let Some(v) = args.get(i) else {
                    return Ok(crate::parseopt::requires_value(
                        crate::parseopt::OptName::Long("source"),
                    ));
                };
                source = Some(v.clone());
            }
            s if s.starts_with("--source=") => {
                source = Some(s["--source=".len()..].to_owned());
            }
            "--help" => bail!("--help (man page display) is not supported; use -h for usage"),
            s if s.starts_with("--") => {
                eprint!("error: unknown option `{}'\n{USAGE}", &s[2..]);
                return Ok(ExitCode::from(129));
            }
            "-h" => {
                return Ok(super::show_usage(USAGE));
            }
            // Grouped short flags, e.g. `-az`.
            s if s.len() > 1 && s.starts_with('-') => {
                for c in s[1..].chars() {
                    match c {
                        'a' => all = true,
                        'z' => nul = true,
                        'h' => {
                            return Ok(super::show_usage(USAGE));
                        }
                        _ => {
                            eprint!("error: unknown switch `{c}'\n{USAGE}");
                            return Ok(ExitCode::from(129));
                        }
                    }
                }
            }
            // A non-option argument is never rewritten by the resolver, so this
            // pushes the original slice and keeps `rest` borrowed from `args`.
            _ => rest.push(a),
        }
        i += 1;
    }

    // git's split of `argv` into `<attr>...` and `<pathname>...`, verbatim from
    // `cmd_check_attr`: `cnt` attribute names live at `argv[..cnt]`, paths start
    // at `filei`. A lone `-` before `--` never reaches here as it is a path.
    let argc = rest.len() as isize;
    let doubledash = rest
        .iter()
        .position(|a| *a == "--")
        .map_or(-1, |p| p as isize);

    let (cnt, filei);
    if all {
        if doubledash >= 1 {
            return Ok(usage_error("Attributes and --all both specified"));
        }
        cnt = 0;
        filei = doubledash + 1;
    } else if doubledash == 0 {
        return Ok(usage_error("No attribute specified"));
    } else if doubledash < 0 {
        if argc == 0 {
            return Ok(usage_error("No attribute specified"));
        }
        if stdin_paths {
            // Without `--`, `--stdin` makes every argument an attribute name.
            cnt = argc;
            filei = argc;
        } else {
            cnt = 1;
            filei = 1;
        }
    } else {
        cnt = doubledash;
        filei = doubledash + 1;
    }

    if stdin_paths {
        if filei < argc {
            return Ok(usage_error("Can't specify files with --stdin"));
        }
    } else if filei >= argc {
        return Ok(usage_error("No file specified"));
    }

    // Attribute names are validated only after the argument-count checks, as git does.
    let names: Vec<&str> = if all {
        Vec::new()
    } else {
        rest[..cnt as usize].to_vec()
    };
    for n in &names {
        if !attr_name_valid(n) {
            eprintln!("error: {n}: not a valid attribute name");
            return Ok(ExitCode::from(255));
        }
    }

    // Paths, exactly as the user wrote them — the output echoes these, not the
    // worktree-relative form they are looked up by. `--stdin` records are read
    // one at a time inside the lookup loop below, as `check_attr_stdin_paths()`
    // does (builtin/check-attr.c:82-102).
    let mut cli_paths = rest[filei as usize..].iter().map(|s| BString::from(s.as_bytes()));

    let repo = crate::setup::discover()?;

    // git compares user-supplied absolute paths against the resolved worktree
    // root, and names it in the "outside repository" message.
    let workdir = repo.workdir().map(gix::path::realpath).transpose()?;
    let prefix: BString = match repo.prefix()? {
        Some(p) if !p.as_os_str().is_empty() => {
            let mut b = gix::path::into_bstr(p).into_owned();
            b.push(b'/');
            b
        }
        _ => BString::default(),
    };

    // git resolves `--source` whenever it is given — *before* reading any
    // attribute and regardless of `--cached`, which merely overrides the read
    // direction — so validate here unconditionally, then let `--cached` win when
    // both are set.
    //
    // What it resolves with is `repo_get_oid_tree()`, and the only thing that
    // dies is a name that does not resolve *at all*: the `GET_OID_TREE` flag
    // steers short-name disambiguation, it does not require the result to be a
    // tree, and a full-length hex string is decoded without the odb being
    // consulted (see [`crate::objname::full_hex`]). So `--source=<absent id>`
    // and `--source=<blob>` are both accepted, and stock git goes on to exit 0
    // reporting every attribute as unspecified.
    let as_attr_tree = |id| {
        repo.find_object(id)
            .ok()
            .and_then(|obj| obj.peel_to_tree().ok())
            .map_or(AttrTree::Unreadable, |tree| AttrTree::Tree(tree.id))
    };
    let source_tree = if let Some(spec) = &source {
        let Some(id) = crate::objname::resolve(&repo, spec.as_str()) else {
            eprintln!("fatal: {spec}: not a valid tree-ish source");
            return Ok(ExitCode::from(128));
        };
        Some(as_attr_tree(id))
    } else {
        // `compute_default_attr_source` (attr.c): with no `--source`, the
        // attribute source falls back to `GIT_ATTR_SOURCE` and then to the
        // `attr.tree` config, either of which names a tree to read
        // `.gitattributes` from instead of the working tree.
        //
        // The two differ in how a name that does not resolve is treated:
        // `attr.tree` sets `ignore_bad_attr_tree`, so it is dropped silently,
        // while `GIT_ATTR_SOURCE` is fatal. Either way a name that *does*
        // resolve becomes the source even when nothing readable is behind it,
        // exactly as for `--source`.
        let from_env = std::env::var("GIT_ATTR_SOURCE").ok();
        let spec = from_env.clone().or_else(|| {
            repo.config_snapshot()
                .string("attr.tree")
                .map(|v| v.to_string())
        });
        match spec.as_deref().map(|s| crate::objname::resolve(&repo, s)) {
            None => None,
            Some(Some(id)) => Some(as_attr_tree(id)),
            Some(None) if from_env.is_some() => {
                eprintln!("fatal: bad --attr-source or GIT_ATTR_SOURCE");
                return Ok(ExitCode::from(128));
            }
            Some(None) => None,
        }
    };

    // Where `.gitattributes` blobs come from. git's default direction is
    // `GIT_ATTR_CHECKIN` (worktree first, index as fallback); `--cached` reads
    // the index only — and takes precedence over `--source`; `--source` alone
    // reads the named tree only.
    let (index, attr_source) = if cached {
        (
            AttrIndex::Worktree(repo.index_or_empty()?),
            Source::IdMapping,
        )
    } else if let Some(AttrTree::Tree(tree)) = &source_tree {
        (
            AttrIndex::FromTree(repo.index_from_tree(tree)?),
            Source::IdMapping,
        )
    } else if source_tree.is_some() {
        (
            AttrIndex::Unreadable(gix::index::State::new(repo.object_hash())),
            Source::IdMapping,
        )
    } else {
        (
            AttrIndex::Worktree(repo.index_or_empty()?),
            Source::WorktreeThenIdMapping,
        )
    };

    let mut stack = repo.attributes_only(index.state(), attr_source)?;
    let mut outcome = gix::attrs::search::Outcome::default();
    let mut out: Vec<u8> = Vec::new();

    // `check_attr_stdin_paths()` (builtin/check-attr.c:82-102) reads one
    // record, answers it and flushes before reading the next, so a process
    // driving `--stdin` through a pipe gets each answer as it asks, and a badly
    // quoted line dies after the answers to every line before it.
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let sep = if nul { b'\0' } else { b'\n' };
    loop {
        let path: BString = if stdin_paths {
            // `strbuf_getline_lf()` / `strbuf_getline_nul()`: EOF ends the loop,
            // and the terminator, when present, is not part of the record.
            let mut record = Vec::new();
            if std::io::BufRead::read_until(&mut reader, sep, &mut record)? == 0 {
                break;
            }
            if record.last() == Some(&sep) {
                record.pop();
            }
            // git only unquotes in the line-oriented mode; `-z` records are
            // literal. `check_attr()` takes the strbuf as a `const char *`, so a
            // NUL inside a line ends the name there: a NUL-separated stream fed
            // to a `--stdin` without `-z` is one line, and only the first name
            // in it is looked up and echoed.
            let truncate = |b: &[u8]| -> BString {
                let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                BString::from(&b[..end])
            };
            if !nul && record.first() == Some(&b'"') {
                let Some(unquoted) = unquote_c_style(&record) else {
                    eprintln!("fatal: line is badly quoted");
                    return Ok(ExitCode::from(128));
                };
                truncate(&unquoted)
            } else {
                truncate(&record)
            }
        } else {
            match cli_paths.next() {
                Some(path) => path,
                None => break,
            }
        };
        let path = &path;
        let rel = match worktree_relative(workdir.as_deref(), prefix.as_bstr(), path.as_bstr()) {
            Ok(Some(rel)) => rel,
            Ok(None) => {
                // git dies mid-stream, so whatever was already produced is kept.
                std::io::stdout().write_all(&out)?;
                eprintln!(
                    "fatal: '{path}' is outside repository at '{}'",
                    workdir.as_deref().unwrap_or(Path::new("")).display()
                );
                return Ok(ExitCode::from(128));
            }
            // `strbuf_realpath()`'s own die, raised below `prefix_path()` and so
            // naming the unresolvable directory rather than the argument.
            Err(msg) => {
                std::io::stdout().write_all(&out)?;
                eprintln!("fatal: {msg}");
                return Ok(ExitCode::from(128));
            }
        };

        // A trailing slash is git's marker for "this is a directory", which is
        // what `<dir>/` patterns match against.
        let mode = if rel.ends_with(b"/") {
            Some(Mode::DIR)
        } else {
            Some(Mode::FILE)
        };

        // Descending loads the `.gitattributes` files along the way, and only
        // then does the metadata collection know every attribute name — so the
        // outcome has to be sized against it afterwards. The second descent is
        // a cache hit on the same stack.
        //
        // The empty path (`''`, `.`, `sub/..`) is the work-tree root, which
        // `prepare_attr_stack()` answers from the root frames alone (attr.c).
        // The stack cannot point at it once it has descended, so it is moved to
        // a top-level leaf instead — a leaf loads no `.gitattributes`, leaving
        // exactly the root frames — and the empty path is matched against those.
        let at = if rel.is_empty() { b".git".as_bstr() } else { rel.as_bstr() };
        let _ = stack.at_entry(at, mode)?;
        if all {
            outcome.initialize(stack.attributes_collection());
        } else {
            outcome.initialize_with_selection(stack.attributes_collection(), names.iter().copied());
        }
        if rel.is_empty() {
            stack.matching_attributes_at_current(rel.as_bstr(), Some(false), &mut outcome);
        } else {
            let platform = stack.at_entry(rel.as_bstr(), mode)?;
            platform.matching_attributes(&mut outcome);
        }

        if all {
            // `--all` reports only attributes that actually have a state.
            for m in outcome.iter() {
                if matches!(m.assignment.state, gix::attrs::StateRef::Unspecified) {
                    continue;
                }
                emit(&mut out, path.as_bstr(), m.assignment, nul);
            }
        } else {
            // Selected attributes are reported in the order they were requested.
            for m in outcome.iter_selected() {
                // `git_check_attr()` (attr.c:1334-1340) computes the attribute no file mentions,
                // which an explicit `!builtin_objectmode` is not.
                let unknown = m.location.source.is_none() && m.pattern.text.is_empty();
                let mode = if unknown && m.assignment.name.as_str() == "builtin_objectmode" {
                    match object_mode(&repo, rel.as_bstr(), cached)? {
                        Ok(mode) => mode,
                        Err(message) => {
                            std::io::stdout().write_all(&out)?;
                            eprintln!("fatal: {message}");
                            return Ok(ExitCode::from(128));
                        }
                    }
                } else {
                    None
                };
                let mode = mode.map(|mode| format!("{mode:06o}"));
                let mut assignment = m.assignment;
                if let Some(mode) = &mode {
                    assignment.state = gix::attrs::StateRef::from_bytes(mode.as_bytes());
                }
                emit(&mut out, path.as_bstr(), assignment, nul);
            }
        }
        if stdin_paths {
            // `maybe_flush_or_die(stdout, "attribute to stdout")`.
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&out)?;
            stdout.flush()?;
            out.clear();
        }
    }

    std::io::stdout().write_all(&out)?;
    Ok(ExitCode::SUCCESS)
}

/// git's `error_with_usage()`: the message on stderr, then the full usage block.
fn usage_error(msg: &str) -> ExitCode {
    eprint!("error: {msg}\n{USAGE}");
    ExitCode::from(129)
}

/// `builtin_object_mode_attr()` (attr.c:1270-1309): the mode `path` would be added with, or with
/// `--cached` the one the index has, if any. `Err` is the `die_errno()` of a path `lstat()` refuses.
fn object_mode(repo: &gix::Repository, path: &BStr, cached: bool) -> Result<std::result::Result<Option<u32>, String>> {
    let index = repo.index_or_empty()?;
    let indexed = index.entry_by_path(path).map(|entry| entry.mode);
    if cached {
        return Ok(Ok(indexed.map(|mode| mode.bits())));
    }
    let root = repo.workdir().unwrap_or(Path::new(""));
    let full = if path.is_empty() { Path::new("").to_owned() } else { root.join(gix::path::from_bstr(path)) };
    let meta = match std::fs::symlink_metadata(full) {
        Ok(meta) => meta,
        Err(e) => return Ok(Err(format!("unable to stat '{path}': {}", crate::external::strerror(&e)))),
    };
    // `canon_mode()` (object.h:145-154).
    let kind = meta.file_type();
    let mode = if kind.is_file() {
        let executable = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100 != 0;
        if executable { Mode::FILE_EXECUTABLE } else { Mode::FILE }
    } else if kind.is_symlink() {
        Mode::SYMLINK
    } else if kind.is_dir() {
        Mode::DIR
    } else {
        Mode::COMMIT
    }
    .bits();
    let gitlink = Mode::COMMIT.bits();
    Ok(Ok(Some(if mode != Mode::DIR.bits() {
        mode
    } else if let Some(indexed) = indexed {
        if indexed == Mode::COMMIT { gitlink } else { mode }
    } else if super::worktree_filespec::gitlink_head(root, path).is_some() {
        gitlink
    } else {
        mode
    })))
}

/// git's `attr_name_valid()`: non-empty, not starting with `-`, and built only
/// from `[-A-Za-z0-9_.]`.
fn attr_name_valid(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| matches!(b, b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'))
}

/// Render one `<path> <attr> <info>` record, in either output encoding.
fn emit(out: &mut Vec<u8>, path: &BStr, assignment: gix::attrs::AssignmentRef<'_>, nul: bool) {
    use gix::attrs::StateRef;
    let info: &[u8] = match assignment.state {
        StateRef::Set => b"set",
        StateRef::Unset => b"unset",
        StateRef::Unspecified => b"unspecified",
        StateRef::Value(v) => v.as_bstr().as_bytes(),
    };
    let name = assignment.name.as_str().as_bytes();

    if nul {
        out.extend_from_slice(path.as_bytes());
        out.push(0);
        out.extend_from_slice(name);
        out.push(0);
        out.extend_from_slice(info);
        out.push(0);
    } else {
        // Only the path is quoted; git prints the attribute value verbatim.
        out.extend_from_slice(quote_c_style(path.as_bytes()).as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(name);
        out.extend_from_slice(b": ");
        out.extend_from_slice(info);
        out.push(b'\n');
    }
}

/// git's `prefix_path()`: turn a user-supplied path into the worktree-relative
/// slash path it is looked up by. Relative paths resolve against `prefix` (the
/// worktree-relative position of the current directory, `""` or `<dir>/`);
/// absolute ones go through `abspath_part_inside_repo()` (`setup.c:50-106`),
/// which dereferences symlinks that lie outside the work tree so that a path
/// reached through a symlink *to* the work tree still resolves.
///
/// `Ok(None)` is the C's `NULL`, reported as "is outside repository"; `Err`
/// carries `strbuf_realpath()`'s own die for a path whose leading directories do
/// not exist.
fn worktree_relative(
    workdir: Option<&Path>,
    prefix: &BStr,
    file: &BStr,
) -> std::result::Result<Option<BString>, String> {
    let file = file.as_bytes();
    let trailing_slash = file.len() > 1 && file.ends_with(b"/");
    let mut comps: Vec<&[u8]> = Vec::new();
    let owned;

    if file.starts_with(b"/") {
        let Some(workdir) = workdir else {
            return Ok(None);
        };
        let Some(normalized) = normalize_absolute(file) else {
            return Ok(None);
        };
        let Some(inside) = crate::setup::abspath_part_inside_repo(workdir, &normalized)? else {
            return Ok(None);
        };
        owned = inside;
        if push_components(&mut comps, &owned).is_none() {
            return Ok(None);
        }
    } else {
        if push_components(&mut comps, prefix.as_bytes()).is_none()
            || push_components(&mut comps, file).is_none()
        {
            return Ok(None);
        }
    }

    let mut rel = BString::from(comps.join(&b'/'));
    if trailing_slash && !rel.is_empty() {
        rel.push(b'/');
    }
    Ok(Some(rel))
}

/// `normalize_path_copy_len()` on an absolute path: the leading `/` is kept, `.`
/// and duplicate separators are dropped, and each `..` pops a component — with
/// `None` for a `..` that walks off the root, which is the C's non-zero return
/// and so `prefix_path_gently()` yielding `NULL`.
fn normalize_absolute(path: &[u8]) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = vec![b'/'];
    for comp in path.split(|&b| b == b'/') {
        match comp {
            b"" | b"." => {}
            b".." => {
                if out.len() == 1 {
                    return None;
                }
                let cut = out.iter().rposition(|&b| b == b'/')?;
                out.truncate(cut.max(1));
            }
            c => {
                if out.len() > 1 {
                    out.push(b'/');
                }
                out.extend_from_slice(c);
            }
        }
    }
    Some(out)
}

/// Append the `/`-separated components of `path` to `comps`, dropping empty and
/// `.` components and popping on `..`. `None` when `..` pops past the root.
fn push_components<'a>(comps: &mut Vec<&'a [u8]>, path: &'a [u8]) -> Option<()> {
    for c in path.split(|b| *b == b'/') {
        match c {
            b"" | b"." => {}
            b".." => {
                comps.pop()?;
            }
            c => comps.push(c),
        }
    }
    Some(())
}

/// `quote_c_style()`: the name verbatim unless some byte needs escaping, in which
/// case the whole name double-quoted with C escapes. The table and the
/// `core.quotePath` flag it reads live in [`crate::quote`], shared with every
/// other verb that prints a path.
fn quote_c_style(bytes: &[u8]) -> String {
    crate::quote::quoted_name_string(bytes)
}

/// git's `unquote_c_style()`: decode a `"`-delimited, backslash-escaped record
/// read from stdin. `None` when the input is not a well-formed quoted string,
/// which git reports as `fatal: line is badly quoted`.
fn unquote_c_style(input: &[u8]) -> Option<BString> {
    if input.first() != Some(&b'"') {
        return None;
    }
    let mut out: Vec<u8> = Vec::with_capacity(input.len());
    let mut i = 1;
    loop {
        let b = *input.get(i)?;
        i += 1;
        match b {
            b'"' => return Some(BString::from(out)),
            b'\\' => {
                let e = *input.get(i)?;
                i += 1;
                match e {
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b't' => out.push(b'\t'),
                    b'n' => out.push(b'\n'),
                    b'v' => out.push(0x0b),
                    b'f' => out.push(0x0c),
                    b'r' => out.push(b'\r'),
                    b'"' | b'\\' => out.push(e),
                    b'0'..=b'7' => {
                        // One to three octal digits, truncated to a byte — git
                        // always emits three, but accepts fewer.
                        let mut v = u32::from(e - b'0');
                        for _ in 0..2 {
                            match input.get(i) {
                                Some(&d @ b'0'..=b'7') => {
                                    v = (v << 3) + u32::from(d - b'0');
                                    i += 1;
                                }
                                _ => break,
                            }
                        }
                        out.push(v as u8);
                    }
                    _ => return None,
                }
            }
            b => out.push(b),
        }
    }
}
