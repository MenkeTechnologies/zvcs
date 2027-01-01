use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};

use crate::lock::RepoLock;

/// `git init` — create an empty repository (worktree or `--bare`).
///
/// Ported onto gitoxide's `gix::init` / `gix::init_bare`, which lay down the
/// same on-disk layout git does (`.git/{HEAD,config,objects,refs,hooks,info}`)
/// with an unborn `HEAD` pointing at the initial branch. The initial branch is
/// resolved with git's exact precedence: `-b`/`--initial-branch` on the command
/// line, else the `init.defaultBranch` config value, else the compiled-in
/// default `master`. (gix's own fallback is `main`; this port overrides it to
/// git's `master` so the no-config case matches stock git byte-for-byte.)
/// Output mirrors stock git:
/// ```text
///   * fresh repo:    `Initialized empty Git repository in <gitdir>/`
///   * existing repo: `Reinitialized existing Git repository in <gitdir>/`
///   * with `--shared`: the word `shared ` is inserted before `Git repository`.
/// ```
///
/// Supported invocation forms:
/// ```text
///   * `git init [<directory>]`
///   * `git init --bare [<directory>]`                    (also into a non-empty dir)
///   * `git init -b <name>` / `--initial-branch=<name>`   (sets `HEAD` symref)
///   * `git init -q` / `--quiet`                          (suppresses the line)
///   * `git init --template=<dir>` / `--template <dir>`   (seed from a template)
///     with git's `copy_templates()` precedence: `--template` > the
///     `GIT_TEMPLATE_DIR` env var > the `init.templateDir` config (a pathname,
///     so a leading `~` expands) > git's own compiled-in default template,
///     vendored as [`DEFAULT_TEMPLATE`] because a port has no
///     `share/git-core/templates` directory to copy out of. `--template=`
///     (explicitly empty) names no template and leaves the repository with no
///     `description`, no `info/exclude` and no `hooks/` at all, like git.
///   * `git init --separate-git-dir=<gitdir>`             (real git dir elsewhere + `.git` link file)
///   * `git init --shared[=<permissions>]`                (group/world/octal sharing)
///   * `git init --object-format=<hash>` / `--object-format <hash>`
///                                                        (both `sha1` and `sha256`)
///     with git's precedence: the option > the `GIT_DEFAULT_HASH` env var >
///     the `init.defaultObjectFormat` config > the compiled-in `sha1`. `sha256`
///     writes the same `extensions.objectformat` + `core.repositoryformatversion
///     = 1` pair stock writes; the config level is resolved *before* the
///     repository is laid down, since the hash it names decides what is written.
///   * `git init --ref-format=<format>` / `--ref-format <format>`
///                                                        (`files` and `reftable`)
///     with git's precedence: the option > the `GIT_DEFAULT_REF_FORMAT` env var >
///     the `init.defaultRefFormat` config (or `feature.experimental=true`, which
///     selects `reftable` unless a recognised `init.defaultRefFormat` precedes it) > the
///     compiled-in `files`. `reftable` writes `extensions.refstorage = reftable`
///     with the version-1 bump, the `reftable/` stack and its `HEAD` /
///     `refs/heads` stubs, and a first table holding the `HEAD` symref — the
///     layout stock lays down, through `gix-reftable`.
///     Reinitializing applies the same chain to the existing repository as 2.56.0
///     does: the environment only stands in for a format the repository does not
///     record, but the configured or compiled-in default replaces the recorded one,
///     so a plain `git init` turns a reftable repository's config back to `files`
///     and rewrites `extensions.*` and `core.repositoryformatversion` accordingly.
///   * `init.defaultSubmodulePathConfig=true` seeds
///     `extensions.submodulePathConfig=true` (and the `core.repositoryformatversion=1`
///     bump it requires) into the new repository, exactly like stock git.
///   * `--no-bare` / `--no-quiet` / `--no-template` / `--no-separate-git-dir` /
///     `--no-initial-branch` / `--no-object-format` / `--no-ref-format`
///                                                        (git's auto-generated negations; reset to default, last-wins)
///   * `--` to terminate option parsing
/// ```
///
/// The environment `cmd_init_db()` reads for itself is honored too: `GIT_DIR`
/// names the directory to create (and `guess_repository_type()` then decides
/// whether it is a bare layout), `GIT_WORK_TREE` without it — or with `--bare` —
/// is the refusal git catches early, and `GIT_OBJECT_DIRECTORY` moves the object
/// store out of the git dir entirely, with no `<git-dir>/objects` written
/// alongside it.
///
/// A `<directory>` that does not exist is created, leading directories and all
/// (git `chdir()`s into it and falls back to
/// `safe_create_leading_directories_const()` + `mkdir()`), for bare and
/// non-bare alike.
///
/// Refusals follow `cmd_init_db`'s order, which mixes two exit codes and two
/// different usage renderings — callers branch on both, so neither the order
/// nor the rendering is interchangeable:
/// ```text
///   * an unknown option              parse_options -> usage_with_options():
///                                    `error: unknown option `x'`, the reflowed
///                                    usage, the option list. Exit 129.
///   * `--separate-git-dir` + `--bare`  die() -> exit 128.
///   * a second `<directory>`         usage(init_db_usage[0]): the usage string
///                                    alone, unreflowed, no option list. Exit 129.
///   * an unknown `--object-format` / `--ref-format`   die() -> exit 128.
///   * an initial branch name `check_refname_format()` rejects
///                                    die() -> exit 128, after the repository
///                                    skeleton exists but before `HEAD` is written.
/// ```
///
/// Ported from git's `builtin/init-db.c` + `setup.c` (`create_default_files`,
/// `copy_templates_1`, `separate_git_dir`) and `path.c`
/// (`calc_shared_perm`/`adjust_shared_perm`). The `--shared` permission math,
/// the `core.sharedrepository`/`receive.denyNonFastforwards` config values, the
/// template merge semantics, and the `gitdir:` link file all match stock git.
///
/// Reinitialization is `init_db()`'s second half, not a no-op that prints a
/// line: the templates are re-copied (never overwriting what is already there),
/// `core.bare` is rewritten when the flags disagree with the file, `--shared`
/// records its config and re-widens the permissions, `--separate-git-dir` moves
/// the existing git dir and leaves a `gitdir:` link behind, `--object-format`
/// disagreeing with the repository's own hash is fatal, and `--initial-branch`
/// is warned about and ignored. Which git dir is reinitialized follows git's own
/// resolution — `GIT_DIR`, else `.git`, with a `gitdir:` link file followed — so
/// `git init` inside a linked worktree reinitializes that worktree's git dir and
/// `git init` standing inside a `.git` directory creates a repository under it
/// rather than reinitializing the one it is standing in.
///
/// # Deviations (surfaced honestly, never faked)
/// ```text
///   * a valueless `init.defaultObjectFormat` / `init.defaultRefFormat` is
///     skipped; git's `git_config_string()` refuses it and the configuration
///     walk dies.
/// ```

/// `cmd_init_db()`'s `struct option init_db_options[]` (builtin/init-db.c), in
/// table order, as [`super::resolve_long`] reads it. `git init-db` is the same
/// builtin ([`super::init_db`] forwards here), so it is the same table.
///
/// `--shared` is an `OPT_CALLBACK_F(... PARSE_OPT_OPTARG | PARSE_OPT_NONEG)`, so
/// `--no-shared` is not a spelling parse-options resolves.
const LONG_OPTS: &[super::LongOpt] = &[
    super::LongOpt { name: "template",                    neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "bare",                        neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "shared",                      neg: false, arg: super::Arg::Optional },
    super::LongOpt { name: "quiet",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "separate-git-dir",            neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "initial-branch",              neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "object-format",               neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "ref-format",                  neg: true,  arg: super::Arg::Required },
];
/// `git init`'s usage block, byte-for-byte from stock git 2.55.0. `-h` prints it on
/// stdout; a usage error prints the complaint and then this on stderr. Both exit 129.
const USAGE: &str = "usage: git init [-q | --quiet] [--bare] [--template=<template-directory>]\n                [--separate-git-dir <git-dir>] [--object-format=<format>]\n                [--ref-format=<format>]\n                [-b <branch-name> | --initial-branch=<branch-name>]\n                [--shared[=<permissions>]] [<directory>]\n\n    --[no-]template <template-directory>\n                          directory from which templates will be used\n    --[no-]bare           create a bare repository\n    --shared[=<permissions>]\n                          specify that the git repository is to be shared amongst several users\n    -q, --[no-]quiet      be quiet\n    --[no-]separate-git-dir <gitdir>\n                          separate git dir from working tree\n    -b, --[no-]initial-branch <name>\n                          override the name of the initial branch\n    --[no-]object-format <hash>\n                          specify the hash algorithm to use\n    --[no-]ref-format <format>\n                          specify the reference format to use\n\n";

/// `init_db_usage[0]` verbatim from git 2.55.0's `builtin/init-db.c`, with the
/// `"usage: "` prefix `usage_builtin()` prepends (`usage.c`).
///
/// This is NOT [`USAGE`]. git has two ways out of `builtin/init-db.c`:
/// `parse_options` failures go through `usage_with_options()`, which *reflows*
/// the usage string (continuation lines re-indented under `usage: git init `)
/// and appends the option list — that is [`USAGE`], what `-h` and an unknown
/// option print. Too many positional arguments instead calls plain
/// `usage(init_db_usage[0])`, which prints the C string literal as written: the
/// continuation lines keep the 9 spaces they have in the source, and no option
/// list follows. Both exit 129, but the bytes differ, so the two paths need two
/// constants.
const PLAIN_USAGE: &str = "usage: git init [-q | --quiet] [--bare] [--template=<template-directory>]\n         [--separate-git-dir <git-dir>] [--object-format=<format>]\n         [--ref-format=<format>]\n         [-b <branch-name> | --initial-branch=<branch-name>]\n         [--shared[=<permissions>]] [<directory>]\n";

/// `die()`: `fatal: <msg>` and exit 128.
fn fatal(msg: &str) -> ExitCode {
    eprintln!("fatal: {msg}");
    ExitCode::from(128)
}

/// A `parse-options` complaint followed by the usage block, exit 129.
fn usage_error(msg: &str) -> ExitCode {
    eprintln!("{msg}");
    eprint!("{USAGE}");
    ExitCode::from(129)
}

/// git's bare `usage(init_db_usage[0])`: the unreflowed usage string alone on
/// stderr, exit 129. Reached only by `0 < argc` after `parse_options` — i.e.
/// more than one `<directory>` operand.
fn usage_only() -> ExitCode {
    eprint!("{PLAIN_USAGE}");
    ExitCode::from(129)
}

pub fn init(args: &[String]) -> Result<ExitCode> {
    // `is_bare_repository_cfg` (environment.c), which starts at -1 for "not
    // said": `None` here. It is process-global, so `git --bare` sets it to 1
    // before the subcommand ever runs (git.c:256-258, v2.55.0) and init's own
    // flag is `OPT_SET_INT(0, "bare", &is_bare_repository_cfg, …, 1)`
    // (builtin/init-db.c:93) writing that same variable — last one wins,
    // `--no-bare` writing 0.
    let mut bare: Option<bool> = None;
    let mut quiet = false;
    let mut initial_branch: Option<String> = None;
    // Every non-option operand, in order. git's `parse_options` collects these
    // by compacting `argv` and reports how many survived; the count is only
    // judged *after* parsing, so a second directory is not an error until the
    // whole command line has been read (`git init a b --frobnicate` reports the
    // unknown option, not the extra operand).
    let mut positionals: Vec<String> = Vec::new();
    let mut template: Option<String> = None;
    let mut separate_git_dir: Option<String> = None;
    // The requested `--object-format`/`--ref-format` values (validated after the
    // parse loop, exactly like git validates `object_format` after parse-options).
    let mut object_format: Option<String> = None;
    let mut ref_format: Option<String> = None;
    // The `git_config_perm` value: `None` = `--shared` not given; `Some(0)` =
    // umask/false (no sharing); `Some(0o660)` = group; `Some(0o664)` = everybody;
    // `Some(neg)` = an explicit `0xxx` file mode (stored negated, as git does).
    let mut shared: Option<i32> = None;
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        // `i` steps past this argument up front so that it is already
        // `parse_opt_ctx_t`'s "next unread argument"; `take_value` — the shared
        // port of `get_arg()` — then advances it over a value, and the
        // missing-value refusal is parse-options' rather than each arm's own.
        let arg = &args[i];
        i += 1;
        if positional_only || !arg.starts_with('-') || arg == "-" {
            positionals.push(arg.clone());
            continue;
        }
        // parse_options_step() tests `--help-all` with a `strcmp()` of its own,
        // ahead of parse_long_opt(): the name never abbreviates and never takes
        // an `=<value>`, which is why the test sits before the abbreviation
        // resolution below rather than in `LONG_OPTS`. This table has no
        // `PARSE_OPT_HIDDEN` entry, so `USAGE_FULL` renders the same block `-h`
        // prints.
        if arg == "--help-all" {
            return Ok(super::show_usage(USAGE));
        }
        // Respell a unique abbreviation as the name it resolves to, so `--init-b`
        // reaches the same arm as `--initial-branch`.
        let canonical;
        if let Some(code) = super::long_takes_no_value(arg, LONG_OPTS) {
            return Ok(code);
        }
        let arg = match super::canonical_long(arg, LONG_OPTS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(arg, &first, &second, USAGE))
            }
        };
        match arg {
            "--" => positional_only = true,
            "--bare" => bare = Some(true),
            // git's parse-options auto-generates a `--no-` form for every OPT_BOOL
            // and OPT_STRING; the negation resets the option to its default (false
            // for booleans, unset for strings), and parsing is last-wins. `--shared`
            // uses a custom callback with no negation, so `--no-shared` is NOT
            // accepted (git reports it as an unknown option) and is left unhandled.
            "--no-bare" => bare = Some(false),
            // `parse-options` answers `-h` before anything else, on stdout.
            "-h" | "--help" => {
                return Ok(super::show_usage(USAGE));
            }
            "-q" | "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            "-b" | "--initial-branch" => {
                initial_branch = Some(super::take_value(args, &mut i, arg)?.to_string())
            }
            "--no-initial-branch" => initial_branch = None,
            "--template" => template = Some(super::take_value(args, &mut i, arg)?.to_string()),
            "--no-template" => template = None,
            "--separate-git-dir" => {
                separate_git_dir = Some(super::take_value(args, &mut i, arg)?.to_string())
            }
            "--no-separate-git-dir" => separate_git_dir = None,
            // `--object-format <hash>` / `--ref-format <format>` take a required
            // value (space or `=`), validated after the loop. Their `--no-` forms
            // unset the request, matching git's OPT_STRING negation.
            "--object-format" => {
                object_format = Some(super::take_value(args, &mut i, arg)?.to_string())
            }
            "--no-object-format" => object_format = None,
            "--ref-format" => ref_format = Some(super::take_value(args, &mut i, arg)?.to_string()),
            "--no-ref-format" => ref_format = None,
            // `--shared` takes an OPTIONAL argument, attached with `=` only (git's
            // PARSE_OPT_OPTARG). `--shared group` treats `group` as a positional.
            "--shared" => shared = Some(0o660),
            _ if arg.starts_with("--initial-branch=") => {
                initial_branch = Some(arg["--initial-branch=".len()..].to_string());
            }
            _ if arg.starts_with("--template=") => {
                template = Some(arg["--template=".len()..].to_string());
            }
            _ if arg.starts_with("--separate-git-dir=") => {
                separate_git_dir = Some(arg["--separate-git-dir=".len()..].to_string());
            }
            _ if arg.starts_with("--shared=") => {
                shared = Some(parse_shared_value(&arg["--shared=".len()..])?);
            }
            _ if arg.starts_with("--object-format=") => {
                object_format = Some(arg["--object-format=".len()..].to_string());
            }
            _ if arg.starts_with("--ref-format=") => {
                ref_format = Some(arg["--ref-format=".len()..].to_string());
            }
            // A long name no entry claims is `PARSE_OPT_UNKNOWN`: the `error:`
            // line and the block, both on stderr, exit 129.
            _ if arg.starts_with("--") => return Ok(super::unknown_option(arg, USAGE)),
            // Every remaining `-<chars>` token, walked the way
            // `parse_options_step()` walks a short cluster
            // (parse-options.c:1061-1107). `init`'s three short options are `-q`,
            // `-b` and the implicit `-h`, and `-b` takes its value from the rest
            // of the cluster or the next argv element — so `git init -qb main`
            // is `-q -b main` and `git init -qb` is ``switch `b' requires a
            // value``. Reporting the whole token as one long option is what made
            // `git init -a` say ``unknown option `a'`` where stock says
            // ``unknown switch `a'``.
            _ => {
                for (off, c) in arg.char_indices().skip(1) {
                    match c {
                        'q' => quiet = true,
                        'b' => {
                            let rest = &arg[off + c.len_utf8()..];
                            initial_branch = Some(match rest.is_empty() {
                                true => super::take_value(args, &mut i, "-b")?.to_string(),
                                false => rest.to_string(),
                            });
                            break;
                        }
                        'h' => {
                            return Ok(super::show_usage(USAGE));
                        }
                        _ => {
                            return Ok(super::unknown_option(&format!("-{}", &arg[off..]), USAGE))
                        }
                    }
                }
            }
        }
    }

    // Post-parse checks, in git's order — `cmd_init_db` decides these one after
    // another and each `die()`s/`usage()`s on the spot, so a command line that
    // trips several is judged by the FIRST one git reaches, not by ours:
    //   1. `--separate-git-dir` with `--bare`   → die, exit 128
    //   2. a relative `--separate-git-dir` that cannot be resolved → die, exit 128
    //   3. more than one `<directory>` operand  → usage(), exit 129
    //   4. an unknown `--object-format`         → die, exit 128
    //   5. an unknown `--ref-format`            → die, exit 128
    // Verified against stock 2.55.0: `git init --object-format=bogus a b` prints
    // the usage block and exits 129 (the operand count is judged first), while
    // `git init --separate-git-dir=x --bare a b` dies with the option-conflict
    // message and exits 128 (that check precedes the operand count).

    // What the command line left in `is_bare_repository_cfg`, `git --bare`'s 1
    // included — so `git --bare init <dir>` is `git init --bare <dir>` and,
    // like it, rewrites `GIT_DIR` to the operand directory below instead of
    // initializing into the directory `git --bare` had already exported.
    let bare_cfg = bare.or_else(|| gix::open::bare_repository_cfg().then_some(true));
    let bare = bare_cfg == Some(true);

    // git refuses to combine these (builtin/init-db.c: "cannot be used together").
    if separate_git_dir.is_some() && bare {
        crate::git_fatal!(
            "options '--separate-git-dir' and '--bare' cannot be used together"
        );
    }

    // `real_pathdup(real_git_dir, 1)` runs right after the conflict check and ahead of
    // the operand count, so an unresolvable `--separate-git-dir` dies (128) even when
    // the command line also holds a stray operand; the `--template` resolution further
    // down is the later of the two.
    let separate_git_dir = match separate_git_dir {
        Some(p) if !Path::new(&p).is_absolute() => Some(real_pathdup(&p)?),
        other => other,
    };

    // `} else if (0 < argc) { usage(init_db_usage[0]); }` — anything past the
    // single optional `<directory>` is a usage error, not a `die()`.
    if positionals.len() > 1 {
        return Ok(usage_only());
    }
    let directory = positionals.into_iter().next();

    // `real_pathdup(real_git_dir, 1)` / `real_pathdup(template_dir, 1)`
    // (`builtin/init-db.c`, immediately after `parse_options`): a *relative*
    // `--separate-git-dir` / `--template` is resolved against the directory git
    // was invoked from — before the `<directory>` operand moves it — and a path
    // whose leading components do not exist is fatal on the spot. An absolute
    // value is left untouched, exactly as `is_absolute_path()` decides.
    let template = match template {
        Some(p) if !p.is_empty() && !Path::new(&p).is_absolute() => Some(real_pathdup(&p)?),
        other => other,
    };

    let target = PathBuf::from(directory.as_deref().unwrap_or("."));

    // git `chdir()`s into the `<directory>` operand and, when that fails, creates
    // it — leading directories via `safe_create_leading_directories_const()` then
    // the leaf via `mkdir()` — before retrying (`builtin/init-db.c`). So
    // `git init nested/dir` works with no `nested/` present. This port never
    // chdirs (it passes the path down instead), so the creation has to be done
    // here: `gix::init` happens to create leading directories itself, but
    // `gix::init_bare` does not, which is why `git init --bare nested/dir` failed
    // where the non-bare form succeeded.
    //
    // It runs here, *ahead* of the format validation below, because that is
    // git's order: `cmd_init_db` enters (and creates) the operand directory and
    // only then looks at `--object-format` / `--ref-format`. So
    // `git init --object-format=bogus sub` leaves `sub/` behind on its way out.
    if let Some(dir) = directory.as_deref() {
        // `chdir("")` and then `mkdir("")` both fail with `ENOENT` (builtin/init-db.c:132-155).
        if dir.is_empty() {
            return Ok(fatal("cannot mkdir : No such file or directory"));
        }
        if !target.is_dir() {
            if let Err(e) = std::fs::create_dir_all(&target) {
                // git's `die_errno(_("cannot mkdir %s"), argv[0])`, whose reason
                // is `strerror(errno)` with none of Rust's ` (os error N)` tail.
                return Ok(fatal(&format!(
                    "cannot mkdir {dir}: {}",
                    crate::external::strerror(&e)
                )));
            }
        }
    }

    // The directory git stands in once the operand has been entered. Every
    // relative path read out of the environment below resolves against it,
    // which is what `chdir(argv[0])` buys stock git.
    let cwd = match std::fs::canonicalize(&target) {
        Ok(p) => p,
        Err(_) => std::env::current_dir()?.join(&target),
    };

    // Resolve the repository formats with git's precedence (`builtin/init-db.c`
    // + `setup.c`): the command-line option wins, then the `GIT_DEFAULT_HASH` /
    // `GIT_DEFAULT_REF_FORMAT` environment variable, then the
    // `init.defaultObjectFormat` / `init.defaultRefFormat` config, then the
    // compiled-in `sha1` / `files`. The first two levels are fatal on an
    // unrecognized value; the config level only warns and falls back to the
    // compiled-in default (verified against stock git 2.55.0: `GIT_DEFAULT_REF_FORMAT=bogus
    // git init` dies with `fatal: unknown ref storage format 'bogus'`, while
    // `init.defaultObjectFormat=bogus` prints `warning: unknown hash algorithm
    // 'bogus'` and still creates a sha1 repository).
    //
    // The command-line level is judged here, where `cmd_init_db` judges it; the
    // environment level is `init_db`'s `validate_hash_algorithm()` /
    // `validate_ref_storage_format()`, which run later — after the git directory
    // has been resolved — and are therefore checked further down.
    if let Some(fmt) = object_format.as_deref() {
        if check_object_format(fmt)? == FormatCheck::Unrecognized {
            return Ok(fatal(&format!("unknown hash algorithm '{fmt}'")));
        }
    }
    if let Some(fmt) = ref_format.as_deref() {
        if check_ref_format(fmt)? == FormatCheck::Unrecognized {
            return Ok(fatal(&format!("unknown ref storage format '{fmt}'")));
        }
    }

    // umask/false/0 leaves the repository unshared, exactly like `--shared` never
    // being passed (git's init_shared_repository == 0 is falsy).
    let shared = shared.filter(|&s| s != 0);

    // `--bare` makes the directory git is standing in the git directory itself:
    // `setenv(GIT_DIR_ENVIRONMENT, cwd, argc > 0)`. The overwrite flag is
    // `argc > 0`, so an inherited `GIT_DIR` survives `git init --bare` with no
    // operand and loses to the operand directory when one is given.
    let mut git_dir_env = std::env::var("GIT_DIR").ok();
    if bare && (directory.is_some() || git_dir_env.is_none()) {
        git_dir_env = Some(cwd.to_string_lossy().into_owned());
    }

    // "GIT_WORK_TREE makes sense only in conjunction with GIT_DIR without
    // --bare.  Catch the error early." — `cmd_init_db`'s own comment, and its
    // own message.
    let work_tree_env = std::env::var("GIT_WORK_TREE").ok();
    if (git_dir_env.is_none() || bare) && work_tree_env.is_some() {
        crate::git_fatal!(
            "GIT_WORK_TREE (or --work-tree=<directory>) not allowed without \
             specifying GIT_DIR (or --git-dir=<directory>)"
        );
    }

    // `if (!git_dir) git_dir = DEFAULT_GIT_DIR_ENVIRONMENT;`
    let git_dir_spec = git_dir_env.unwrap_or_else(|| ".git".to_string());
    // `guess_repository_type()`: with no `--bare`, a git dir that is not `.`,
    // not the cwd, not `.git` and not `*/.git` is taken to be a bare repository
    // ("Otherwise it is often bare. At this point we are just guessing.").
    let bare_layout = bare || guess_repository_type(&git_dir_spec, &cwd);

    // The *second* refusal, once the layout is known:
    //
    // ```c
    // else {
    //         if (real_git_dir)
    //                 die(_("--separate-git-dir incompatible with bare repository"));
    // ```
    // (builtin/init-db.c:247-250, v2.55.0). The one at :118-119 sees only an
    // explicit `is_bare_repository_cfg == 1`; a git directory that is bare
    // because `guess_repository_type()` said so — `GIT_DIR=. git init
    // --separate-git-dir goop.git` in a directory of its own — reaches this one.
    // Without it the port went on to move a git directory into a subdirectory of
    // itself and reported the rename's errno.
    if bare_layout && separate_git_dir.is_some() {
        crate::git_fatal!("--separate-git-dir incompatible with bare repository");
    }

    // `init_db`'s `original_git_dir`: `real_pathdup(git_dir, 1)`, the git
    // directory named on its own terms, before any `gitdir:` link is followed.
    let git_dir_arg = PathBuf::from(&git_dir_spec);
    let original_git_dir = real_path(if git_dir_arg.is_absolute() {
        git_dir_arg
    } else {
        cwd.join(git_dir_arg)
    })?;

    // `separate_git_dir()` (`setup.c`): when the named git dir already exists,
    // move it to the requested location and leave a `gitdir:` link file behind.
    // On a fresh init there is nothing to move, and the relocation happens after
    // the skeleton has been laid down (below), which is where this port already
    // did it.
    //
    // `init_db()` first hands the separate git directory to
    // `apply_and_export_relative_gitdir()`, whose `repo_set_gitdir()` reads it with
    // the dying `read_gitfile()` (repository.c:174-182, setup.c:927-950): a gitfile
    // there names the real git directory, and any other regular file ends at
    // `invalid gitfile format: <path>`.
    let separate_git_dir = match separate_git_dir {
        Some(real) => match crate::porcelain::rev_parse::read_gitfile_gently(Path::new(&real)) {
            Ok(Some(target)) => Some(target.to_string_lossy().into_owned()),
            Ok(None) => Some(real),
            Err(err) => crate::git_fatal!(
                "{}",
                crate::porcelain::rev_parse::gitfile_error_message(Path::new(&real), err)
            ),
        },
        None => None,
    };
    // A separate git directory that already exists is where `create_default_files()`
    // fills in the repository, just as when `separate_git_dir()` moved one there:
    // `safe_create_dir()` takes a directory it finds (path.c:791-801), so
    // `--separate-git-dir=<non-empty dir>` initializes inside it, and over a git
    // directory it reinitializes that repository.
    let migrated = separate_git_dir.as_deref().is_some_and(|real| {
        std::fs::symlink_metadata(&original_git_dir).is_ok() || Path::new(real).is_dir()
    });
    let mut git_dir: PathBuf = match separate_git_dir.as_deref() {
        Some(real) if migrated => {
            let real_abs = PathBuf::from(real);
            migrate_git_dir(&real_abs, &original_git_dir)?;
            real_abs
        }
        Some(_) => original_git_dir.clone(),
        // `repo_set_gitdir()` reads a `gitdir:` link file and takes its target as
        // the git directory, which is how `git init` inside a linked worktree
        // reinitializes `<common>/worktrees/<name>` rather than the link file.
        None => read_gitfile(&original_git_dir).unwrap_or_else(|| original_git_dir.clone()),
    };

    // What the git directory already holds: `--shared` leaves it alone below.
    #[cfg(unix)]
    let preexisting = existing_paths(&git_dir);

    // `is_reinit()` (`setup.c`) is exactly this: a readable (or symlinked)
    // `HEAD` inside the git directory, nothing else.
    let reinit = std::fs::symlink_metadata(git_dir.join("HEAD")).is_ok();

    // `repository_format_configure()` walks the configuration first, warning
    // as it goes, and only then compares the formats it was handed.
    let defaults = read_default_format_config()?;

    // `validate_hash_algorithm()` (`setup.c`), in its order: the command-line
    // hash may not disagree with the hash an existing repository already uses,
    // and only then is `GIT_DEFAULT_HASH` looked at.
    if reinit {
        if let Some(fmt) = object_format.as_deref() {
            if fmt != repository_object_format(&git_dir) {
                crate::git_fatal!("attempt to reinitialize repository with different hash");
            }
        }
        // `validate_ref_storage_format()` is `validate_hash_algorithm()`'s twin
        // and runs on the same terms: an existing repository (`repo_fmt->version
        // >= 0`) may not be reinitialized under a ref storage format other than
        // the one `extensions.refStorage` already records. It is the
        // *command-line* format alone that is compared — the environment
        // variable is the `else if` branch below it — which is why
        // `GIT_DEFAULT_REF_FORMAT=reftable git init` over a `files` repository
        // reinitializes quietly (git 2.55.0, exit 0) while
        // `git init --ref-format=reftable` over the same repository dies.
        //
        // This runs *before* the port's own refusal below, so a repository that
        // already exists gets git's diagnostic rather than a "not supported"
        // that git never prints.
        if let Some(fmt) = ref_format.as_deref() {
            if fmt != repository_ref_format(&git_dir) {
                crate::git_fatal!(
                    "attempt to reinitialize repository with different reference storage format"
                );
            }
        }
    }
    let env_object_format = std::env::var("GIT_DEFAULT_HASH").ok();
    if let Some(fmt) = env_object_format.as_deref() {
        if check_object_format(fmt)? == FormatCheck::Unrecognized {
            return Ok(fatal(&format!("unknown hash algorithm '{fmt}'")));
        }
    }
    let env_ref_format = std::env::var("GIT_DEFAULT_REF_FORMAT").ok();
    if let Some(fmt) = env_ref_format.as_deref() {
        if check_ref_format(fmt)? == FormatCheck::Unrecognized {
            return Ok(fatal(&format!("unknown ref storage format '{fmt}'")));
        }
    }
    // `read_and_verify_repository_format()` and `init_db()`'s
    // `repo_config(git_default_core_config)`: the git directory being initialised is read
    // here, after the operand directory exists and the formats were validated — never the
    // configuration of the repository the cwd was in. The dispatcher leaves `init` to this
    // order (`parse_before_config`).
    if let Some(code) =
        crate::dispatch::init_config_gate("init", &git_dir, crate::dispatch::InitConfigPass::Core)?
    {
        return Ok(code);
    }
    // `repository_format_configure()` (setup.c:2765-2838) for a repository that already exists.
    // The command line wins (and was checked against the repository above); the environment
    // only fills a format the repository does not record (`repo_fmt->version < 0`); after that
    // the configured default and finally the compiled-in default replace whatever the
    // repository records. So a plain `git init` over a reftable repository reinitializes it as
    // `files`, exactly as stock 2.56.0 does.
    let reinit_formats = reinit.then(|| {
        let version_set = local_config(&git_dir)
            .is_some_and(|f| f.string_by("core", None, "repositoryformatversion").is_some());
        let hash = match (&object_format, &env_object_format) {
            (Some(cli), _) => cli.clone(),
            (None, Some(env)) if !version_set => env.clone(),
            (None, Some(_)) => repository_object_format(&git_dir),
            (None, None) => defaults.hash.clone().unwrap_or_else(|| repository_object_format(&git_dir)),
        };
        let refs = match (&ref_format, &env_ref_format) {
            (Some(cli), _) => cli.clone(),
            (None, Some(env)) if !version_set => env.clone(),
            (None, Some(_)) => repository_ref_format(&git_dir),
            (None, None) => defaults.ref_format.clone().unwrap_or_else(|| "files".to_string()),
        };
        (hash, refs)
    });
    let object_format = object_format.or(env_object_format);
    let ref_format = ref_format.or(env_ref_format);

    // `repo_fmt->ref_storage_format`: the option, else `GIT_DEFAULT_REF_FORMAT`,
    // else the configured default (setup.c:2805-2822). Only a repository that
    // does not exist yet is laid down in it.
    let reftable = !reinit
        && ref_format.as_deref().or(defaults.ref_format.as_deref()) == Some("reftable");

    // Create the repository. gix lays down the full template + config and returns
    // an opened handle with an unborn HEAD on the default branch. gix refuses
    // `--bare` into a non-empty directory where stock git permits it, so fall
    // back to a scratch-dir build in that one case.
    //
    // The object format decides what is laid down, so the config level of its
    // precedence chain has to be resolved *before* the repository exists rather
    // than out of the finished repository's snapshot below. That is also where
    // git reads it: [`read_default_format_config`] above, with no repository
    // open. An unrecognized value selected nothing there and was warned about,
    // which is git's fall back to the compiled-in default.
    let create_opts = gix::create::Options {
        object_hash: object_hash_of(object_format.as_deref().or(defaults.hash.as_deref())),
        ref_storage_reftable: reftable,
        ..Default::default()
    };
    // Where the skeleton goes is decided by the git directory, not by the
    // operand: gix's bare kind lays it down *in* the directory it is given, its
    // worktree kind lays it down in that directory's `.git`. A `bare_layout` git
    // dir is therefore built directly, and a `<worktree>/.git` one is built from
    // its parent.
    let repo = if reinit {
        None
    } else if bare_layout {
        Some(
            match create_repository(&git_dir, gix::create::Kind::Bare, create_opts) {
                Ok(r) => r,
                Err(gix::init::Error::Init(gix::create::Error::DirectoryNotEmpty { .. })) => {
                    init_into_existing(&git_dir, gix::create::Kind::Bare, create_opts)?
                }
                Err(e) => return Err(anyhow::anyhow!("{e}")),
            },
        )
    } else if migrated {
        // `separate_git_dir()` moved an existing `.git` that holds no repository to the
        // requested place; `create_default_files()` fills it in there.
        Some(init_into_existing(&git_dir, gix::create::Kind::WithWorktree, create_opts)?)
    } else {
        let worktree = git_dir.parent().unwrap_or(&cwd).to_path_buf();
        Some(
            match create_repository(&worktree, gix::create::Kind::WithWorktree, create_opts) {
                Ok(r) => r,
                Err(gix::init::Error::Init(gix::create::Error::DirectoryExists { .. })) => {
                    init_into_existing(&git_dir, gix::create::Kind::WithWorktree, create_opts)?
                }
                Err(e) => return Err(anyhow::anyhow!("{e}")),
            },
        )
    };

    // `create_default_files()` runs `copy_templates()` before
    // `create_reference_database()` resolves the initial branch, so a missing
    // template's warning precedes the `defaultBranchName` hint and the reinit
    // `--initial-branch` warning. A fresh `--separate-git-dir` is still built in
    // `<target>/.git` here and moved below, which lands the payload in the same place.
    //
    // Resolve the template directory with git's `get_template_dir()`; `None` is the
    // compiled-in default, which for this port is [`DEFAULT_TEMPLATE`] rather than
    // a directory under `$(prefix)/share/git-core`.
    let template = get_template_dir(template);

    // Seed the git dir from the resolved template. git runs `copy_templates()`
    // on every init, reinitialization included, and it fills in only what is
    // missing — but on a *fresh* init git has nothing to fill in around, because
    // `create_default_files()` writes no template-provided file itself. gix does:
    // it lays down its own built-in payload (its `description` wording, its hook
    // samples, its `info/exclude`) before this port ever gets the handle back. So
    // that payload is stripped first on a fresh init, and the resolved template —
    // git's own, or the one the flag names — then fully defines which
    // template-provided files exist and what is in them. Structural files
    // (`HEAD`, `config`, `objects/`, `refs/`) are never touched.
    //
    // The destination is the *common* directory, not the git directory:
    // `copy_templates()` ends in `strbuf_addstr(&path, repo_get_common_dir(repo))`
    // before it descends. So `git init` standing inside a linked worktree — whose
    // git directory is `<main>/.git/worktrees/<name>` — fills in the payload of
    // the repository they share, where it already exists and nothing is copied,
    // rather than giving that worktree a `description` and a `hooks/` of its own
    // that stock git never writes.
    let template_dir = common_dir(&git_dir);
    if !reinit {
        strip_default_template(&template_dir)?;
    }
    match template.as_deref() {
        // `if (!template_dir || !*template_dir) return;` — `--template=` names no
        // template at all, and is not the same thing as omitting the flag: git
        // copies nothing and does not warn, leaving a repository with no
        // `description`, no `info/exclude` and no `hooks/`.
        Some("") => {}
        Some(tpl) => {
            copy_templates(tpl, &template_dir)?;
            if !reinit {
                adopt_template_config(tpl, &git_dir)?;
            }
        }
        None => copy_default_template(&template_dir)?,
    }
    if !reinit {
        drop_defaults_set_elsewhere(&git_dir, template.as_deref())?;
    }

    // `create_default_files()`: the templates are in place, so `repo_config(git_default_config)`
    // now also sees a `config` they brought, and every key `git_default_config()` checks is
    // refused here — after the templates were copied, unlike the `core.*` keys above, and
    // before `config`, `HEAD`, `objects/` and `refs/` exist. gix laid those down together
    // with the skeleton, so a refusal takes them back out of a repository that did not exist
    // before (`remove_dir` leaves anything non-empty alone).
    if let Err(refusal) =
        crate::dispatch::init_config_gate("init", &git_dir, crate::dispatch::InitConfigPass::Full)
    {
        if !reinit {
            let _ = std::fs::remove_file(git_dir.join("config"));
            if !reftable {
                let _ = std::fs::remove_file(git_dir.join("HEAD"));
            }
            for dir in ["objects/pack", "objects/info", "objects", "refs/heads", "refs/tags", "refs"] {
                let _ = std::fs::remove_dir(git_dir.join(dir));
            }
        }
        return Err(refusal);
    }

    if let Some(repo) = repo.as_ref() {
        // Resolve the initial branch name, matching git's precedence exactly:
        //   1. `-b <name>` / `--initial-branch=<name>` on the command line, else
        //   2. the `init.defaultBranch` config value (any scope), else
        //   3. the compiled-in default `master`.
        // gix::init already points the unborn HEAD at `init.defaultBranch` (or its
        // own `main` fallback when that is unset), so recomputing here is what lets
        // the no-config case land on git's `master` rather than gix's `main`. When
        // the name gix already chose matches, the HEAD repoint below is a no-op.
        let src_git_dir = repo.git_dir().to_path_buf();
        // What a death in `create_reference_database()` leaves (see the invalid
        // name below): no `HEAD` and no object store, which gix laid down with the
        // skeleton.
        let undo_unwritten_head = || {
            if !reftable {
                let _ = std::fs::remove_file(src_git_dir.join("HEAD"));
            }
            for dir in ["objects/pack", "objects/info", "objects"] {
                let _ = std::fs::remove_dir(src_git_dir.join(dir));
            }
        };
        let branch_name = match initial_branch.clone() {
            Some(name) => name,
            // `repo_default_branch_name()` (refs.c:696-700): the
            // `GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME` override first, then
            // `repo_config_get_string()`, which dies through `git_die_config()` on a
            // valueless key. An empty value is a value, not the unset fallback:
            // `refs/heads/` then fails the format check below.
            // Only the compiled-in fallback carries the hint; `quiet` is
            // `git init -q`, which is what `create_reference_database()` passes
            // through (setup.c:2521).
            // That death comes before `HEAD` is written as well, so it leaves the
            // wreckage an invalid name leaves (below).
            None => {
                let valueless = crate::config::config_entries_in_order(Some(repo))
                    .into_iter()
                    .filter(|(key, _)| key == "init.defaultbranch")
                    .last()
                    .is_some_and(|(_, value)| value.is_none());
                if valueless && crate::refname::default_branch_name_override().is_none() {
                    undo_unwritten_head();
                }
                crate::refname::repo_default_branch_name(repo, quiet)
            }
        };

        // Repoint the unborn HEAD symref to the resolved branch. This is a ref
        // mutation, so serialize it through the repo coordinator like every other
        // write command. gix writes no reflog for a symbolic update to an unborn
        // branch, matching stock git init (which creates no `logs/HEAD`). For a
        // separate git dir this happens before the git dir is moved, so the lock and
        // ref edit still target the freshly-created `<target>/.git`.
        //
        // git checks the composed ref here, not at parse time:
        // `create_reference_database()` (`setup.c`) builds `refs/heads/<name>` and
        // `die(_("invalid initial branch name: '%s'"), initial_branch)` when
        // `check_refname_format(ref, 0)` rejects it — so the diagnostic is git's
        // `die()` (exit 128), and it lands only after the repository skeleton
        // already exists, exactly like here.
        let branch: FullName = match format!("refs/heads/{branch_name}").try_into() {
            Ok(b) => b,
            Err(_) => {
                // git dies *before* `HEAD` is written: `create_default_files()` lays
                // down `config`, `description`, `hooks/`, `info/` and the refs
                // directories, and only then does `create_reference_database()`
                // validate the name and, if it passes, symref `HEAD` at it. gix's
                // `init`/`init_bare` bundle the skeleton and `HEAD` into one call, so
                // the file exists here by the time the name can be checked; removing
                // it leaves the same on-disk wreckage stock git leaves behind (which
                // the parity probe compares, since a bare init drops these files in
                // the caller's directory for it to see).
                // Same reasoning for the object store: stock git creates
                // `objects/{info,pack}` only after the reference database is set up,
                // so a failed init leaves none. `remove_dir` refuses a non-empty
                // directory, so a pre-existing object store is never touched.
                // A reftable store's `HEAD` is the `.invalid` stub `ref_store_create_on_disk()`
                // wrote before the name was checked, and git leaves it there.
                undo_unwritten_head();
                // A `-b` name fails `create_reference_database()`'s own check
                // (setup.c); one `repo_default_branch_name()` supplied — the
                // test override or `init.defaultBranch` — dies inside that
                // function first, under the key's display name (refs.c:714-716).
                return Ok(fatal(&match initial_branch {
                    Some(_) => format!("invalid initial branch name: '{branch_name}'"),
                    None => format!("invalid branch name: init.defaultBranch = {branch_name}"),
                }));
            }
        };
        if reftable {
            // `refs_update_symref(…, "HEAD", ref, NULL)` through the reftable
            // backend: the stack's first table, holding `HEAD` alone.
            let _lock = RepoLock::acquire(&src_git_dir);
            super::refs_migrate::init_symref_head(repo, branch.as_bstr())?;
        } else {
            let _lock = RepoLock::acquire(&src_git_dir);
            repo.edit_reference(RefEdit {
                change: Change::Update {
                    log: LogChange {
                        mode: RefLog::AndReference,
                        force_create_reflog: false,
                        message: "init: set initial branch".into(),
                    },
                    expected: PreviousValue::Any,
                    new: Target::Symbolic(branch),
                },
                name: "HEAD"
                    .try_into()
                    .map_err(|e| anyhow::anyhow!("invalid ref name HEAD: {e}"))?,
                deref: false,
            })
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        // `--separate-git-dir` on a *fresh* init: relocate the git dir just built
        // to the requested path and drop a `gitdir: <abs>` link file in its
        // place, exactly like git's `separate_git_dir()` (`setup.c`). The message
        // then names the real git dir.
        if let Some(real) = separate_git_dir.as_deref().filter(|_| !migrated) {
            git_dir = relocate_git_dir(&src_git_dir, &target, real)?;
        }
    } else if let Some(name) = initial_branch.as_deref() {
        // `if (reinit && initial_branch) warning(_("re-init: ignored --initial-branch=%s"))`.
        eprintln!("warning: re-init: ignored --initial-branch={name}");
    }

    // `create_default_files()` → `initialize_repository_version()` (setup.c:2612), which on a
    // fresh repository gix's skeleton already carries.
    if let Some((hash, refs)) = &reinit_formats {
        reinitialize_repository_version(&git_dir, hash, refs)?;
    }

    // `init.defaultSubmodulePathConfig=true` asks every new repository to opt into
    // the submodule-path extension, which git records as
    // `extensions.submodulePathConfig=true` plus the `core.repositoryformatversion=1`
    // bump every extension requires.
    if let Some(repo) = repo.as_ref() {
        if config_bool(repo, "init.defaultSubmodulePathConfig") == Some(true) {
            enable_submodule_path_config(&git_dir)?;
        }
    }

    // `create_default_files()` rewrites `core.bare` (and, when the repository has
    // a work tree, seeds `core.logallrefupdates`) on every run, reinit included —
    // which is only observable when the flags disagree with what is on disk, as
    // `git init --bare` inside an existing non-bare git dir does. gix has already
    // written both for a fresh repository, so this only has work to do on reinit,
    // and it writes nothing whose value is already correct.
    let has_work_tree = !bare_layout || work_tree_env.is_some();
    if reinit {
        set_config_value(&git_dir, "core", "bare", if has_work_tree { "false" } else { "true" })?;
        if has_work_tree {
            set_config_default(&git_dir, "core", "logallrefupdates", "true")?;
        }
    } else if bare_layout && work_tree_env.is_some() {
        // `is_bare_repository()` is `is_bare_repository_cfg && !get_git_work_tree()`,
        // so a guessed-bare git dir with `GIT_WORK_TREE` set is *not* bare: git
        // writes `core.bare = false` and points `core.worktree` back at the tree.
        let work_tree = work_tree_env.as_deref().unwrap_or(".");
        let work_tree_abs = real_path(cwd.join(work_tree))?;
        set_config_value(&git_dir, "core", "bare", "false")?;
        set_config_default(&git_dir, "core", "logallrefupdates", "true")?;
        set_config_value(
            &git_dir,
            "core",
            "worktree",
            &work_tree_abs.to_string_lossy(),
        )?;
        // Those writes come before the filesystem probes in `create_default_files()`
        // (`core.ignorecase`, `core.symlinks`, `core.precomposeunicode`), which gix
        // laid down with the skeleton; they move behind them.
        probe_keys_last(&git_dir)?;
    }

    // `create_object_directory()`: `GIT_OBJECT_DIRECTORY` moves the object store
    // out of the git dir entirely, and git creates only the store the variable
    // names — never `<git-dir>/objects` as well.
    create_object_directory(&git_dir, &cwd)?;

    // `--shared[=...]`: record the sharing config and widen the permissions of
    // what this run created, porting git's `create_default_files` config write and
    // `adjust_shared_perm` (which git applies per path as it creates it; see
    // [`adjust_shared_perm_created`]). Absent the flag, `get_shared_repository()`
    // still answers with whatever `core.sharedRepository` the configuration
    // carries, which is what decides the wording of the message below.
    let shared = shared.or_else(|| configured_shared(&git_dir));
    if let Some(shared) = shared {
        write_shared_config(&git_dir, shared)?;
    }
    // `create_reference_database()` (setup.c:2525-2563): on reinit only the ref store's
    // `create_on_disk()`, for whatever format the repository was just given.
    if let Some((_, refs)) = &reinit_formats {
        if let Some(code) = create_ref_store_on_disk(&git_dir, refs == "reftable")? {
            return Ok(code);
        }
    }
    #[cfg(unix)]
    if let Some(shared) = shared {
        let reftable = match &reinit_formats {
            Some((_, refs)) => refs == "reftable",
            None => reftable,
        };
        adjust_shared_perm_created(&git_dir, shared, reftable, &preexisting)?;
    }

    if !quiet {
        let shared_word = if shared.is_some() { "shared " } else { "" };
        let verb = if reinit {
            "Reinitialized existing"
        } else {
            "Initialized empty"
        };
        println!(
            "{verb} {shared_word}Git repository in {}",
            display_git_dir(&git_dir)
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// The outcome of checking a requested object/ref storage format name against
/// the formats git knows and this port implements.
#[derive(PartialEq, Eq)]
enum FormatCheck {
    /// A name git recognizes and this port lays down.
    Implemented,
    /// A name git does not recognize at all. The caller decides whether that is
    /// fatal (command line / environment) or a warning (config).
    Unrecognized,
}

/// git's `hash_algo_by_name` recognizes exactly `sha1` and `sha256`, and this
/// port lays down both. `sha1` is the compiled-in default, so it is a no-op that
/// matches stock git byte-for-byte; `sha256` routes [`object_hash_of`]'s
/// `gix_hash::Kind::Sha256` into `gix::create::Options`, which writes
/// `extensions.objectformat = sha256` together with the
/// `core.repositoryformatversion = 1` bump every extension requires
/// (`src/ported/gix/src/create.rs:287-299`).
fn check_object_format(fmt: &str) -> Result<FormatCheck> {
    match fmt {
        "sha1" | "sha256" => Ok(FormatCheck::Implemented),
        _ => Ok(FormatCheck::Unrecognized),
    }
}

/// The `gix_hash::Kind` a resolved `--object-format` name selects, as
/// `gix::create::Options::object_hash` wants it: `None` is git's legacy sha1
/// repository, which carries no `extensions.objectformat` key at all, and
/// `Some(Sha256)` is the one that does.
fn object_hash_of(fmt: Option<&str>) -> Option<gix::hash::Kind> {
    match fmt {
        Some("sha256") => Some(gix::hash::Kind::Sha256),
        _ => None,
    }
}

/// git's ref storage formats are exactly `files` and `reftable`
/// (`ref_storage_format_by_name()`, refs.c:51-57, a case-sensitive compare).
/// `files` is the backend gix writes; `reftable` is laid down through
/// `gix-reftable` (see [`create_repository`]).
fn check_ref_format(fmt: &str) -> Result<FormatCheck> {
    match fmt {
        "files" | "reftable" => Ok(FormatCheck::Implemented),
        _ => Ok(FormatCheck::Unrecognized),
    }
}

/// The formats the configuration asks a new repository for, as
/// `read_default_format_config()` (setup.c:2718-2761, v2.56.0) leaves them.
#[derive(Default)]
pub(super) struct DefaultFormats {
    /// `init.defaultObjectFormat`, when its last value names a known hash.
    pub(super) hash: Option<String>,
    /// `init.defaultRefFormat`, or `reftable` from `feature.experimental`.
    pub(super) ref_format: Option<String>,
}

/// `repository_format_configure()`'s `config_with_options(read_default_format_config,
/// …, .ignore_repo = 1)`: every system, global and command-line value in callback
/// order. Each `init.default*Format` occurrence replaces the previous answer —
/// an unknown name resets it to "unknown" with a warning — and
/// `feature.experimental=true` selects `reftable` only while the ref format is
/// still unknown at that point of the walk, which is how an explicit
/// `init.defaultRefFormat` takes precedence wherever it sits.
pub(super) fn read_default_format_config() -> Result<DefaultFormats> {
    let mut cfg = DefaultFormats::default();
    for (key, value) in crate::config::config_entries_in_order(None) {
        match (key.as_str(), value) {
            ("init.defaultobjectformat", Some(v)) => {
                let known = matches!(check_object_format(&v), Ok(FormatCheck::Implemented));
                if !known {
                    eprintln!("warning: unknown hash algorithm '{v}'");
                }
                cfg.hash = known.then_some(v);
            }
            ("init.defaultrefformat", Some(v)) => {
                let known = matches!(check_ref_format(&v), Ok(FormatCheck::Implemented));
                if !known {
                    eprintln!("warning: unknown ref storage format '{v}'");
                }
                cfg.ref_format = known.then_some(v);
            }
            ("feature.experimental", value) if cfg.ref_format.is_none() => {
                // `git_config_bool()`: a valueless key is true, and a value it
                // cannot read dies.
                let on = match value.as_deref() {
                    None => true,
                    Some(v) => match crate::optint::maybe_bool(v) {
                        Some(b) => b,
                        None => crate::git_fatal!(
                            "bad boolean config value '{v}' for 'feature.experimental'"
                        ),
                    },
                };
                if on {
                    cfg.ref_format = Some("reftable".to_string());
                }
            }
            _ => {}
        }
    }
    Ok(cfg)
}

/// `initialize_repository_version()` (setup.c:2444-2512) with `reinit` set: record `hash` and
/// `refs` (`files` / `reftable`) in the repository's config, removing the extension of a
/// default one, and set `core.repositoryformatversion` to 1 when either is not the default or
/// another version-1-only extension (`handle_extension()`, setup.c:653-715) remains, 0
/// otherwise. `init.defaultSubmodulePathConfig` adds its extension and forces version 1.
fn reinitialize_repository_version(git_dir: &Path, hash: &str, refs: &str) -> Result<()> {
    use crate::config_store::ValuePattern;
    let path = config_path(git_dir);
    // `repo_config_set[_gently]()`: `git_config_set_multivar_in_file_gently(…, NULL, NULL, 0)`.
    // The gentle unset of a key that is not there changes nothing. Every other failure is
    // reported by `repo_config_set_multivar_in_file_gently()` itself (config.c:3070 for the
    // lock, :3264 for the write) before the caller decides whether it dies, so the gentle
    // unsets of a read-only git directory each leave their own `error:` line ahead of the
    // fatal one.
    let set = |key: &str, value: Option<&str>| -> Result<()> {
        let result = crate::config_store::set_multivar_in_file(
            &path,
            key,
            key,
            key.rfind('.').expect("the key has a section"),
            value.map(str::as_bytes),
            ValuePattern::Any,
            None,
            false,
        );
        match &result {
            Err(crate::config_store::StoreError::Io(err)) => {
                eprintln!("error: could not lock config file {}: {}", path.display(), super::config::errno_text(err));
            }
            Err(crate::config_store::StoreError::InvalidFile) => {
                eprintln!("error: invalid config file {}", path.display());
            }
            _ => {}
        }
        match result {
            Ok(()) => Ok(()),
            Err(_) if value.is_none() => Ok(()),
            // `repo_config_set()` (config.c) dies on any failure.
            Err(_) => Err(crate::fatal::die(format!("could not set '{key}' to '{}'", value.unwrap_or_default()))),
        }
    };
    let mut target_version = if hash != "sha1" || refs != "files" { 1 } else { 0 };
    set("extensions.objectformat", (hash != "sha1").then_some(hash))?;
    set("extensions.refstorage", (refs != "files").then_some(refs))?;

    // `read_repository_format()` of the config as it now is.
    const V1_ONLY: &[&str] = &[
        "noop-v1",
        "objectformat",
        "compatobjectformat",
        "refstorage",
        "relativeworktrees",
        "submodulepathconfig",
    ];
    if let Some(file) = local_config(git_dir) {
        let v1_only = file.sections_by_name("extensions").into_iter().flatten().any(|section| {
            section.header().subsection_name().is_none()
                && section
                    .value_names()
                    .any(|name| V1_ONLY.contains(&name.to_string().to_ascii_lowercase().as_str()))
        });
        if v1_only {
            target_version = 1;
        }
    }

    // `repo_config_get_bool(repo, "init.defaultSubmodulePathConfig", …)`, the repository's own
    // value over every other scope.
    let submodule_path_config = local_config(git_dir)
        .and_then(|f| f.boolean_by("init", None, "defaultSubmodulePathConfig").ok().flatten())
        .or_else(|| {
            crate::config::config_entries_in_order(None)
                .into_iter()
                .filter(|(key, _)| key == "init.defaultsubmodulepathconfig")
                .last()
                .map(|(_, value)| value.map_or(true, |v| gix::config::Boolean::try_from(gix::bstr::BStr::new(v.as_bytes())).is_ok_and(|b| b.0)))
        })
        .unwrap_or(false);
    if submodule_path_config {
        if target_version == 0 {
            target_version = 1;
        }
        set("extensions.submodulepathconfig", Some("true"))?;
    }
    set("core.repositoryformatversion", Some(&target_version.to_string()))
}

/// `ref_store_create_on_disk(get_main_ref_store(repo), 0, …)` (refs.c:2226-2244) as a
/// reinitialization reaches it, for the format the repository now records. Directories that
/// exist are left alone (`safe_create_dir()`, path.c:791-801, whose other failures are
/// `perror()` and exit 1); the stubs are rewritten (`write_file()`, which dies).
///
/// - files (refs/files-backend.c:3658-3700): `refs/` in the git directory, `refs/heads` and
///   `refs/tags` in the common one.
/// - reftable (refs/reftable-backend.c:497-510): `reftable/`, then `refs_create_refdir_stubs()`
///   (refs.c:2202-2223): `HEAD` naming `refs/heads/.invalid`, `refs/`, and a `refs/heads`
///   file. Over a files repository whose `refs/heads` is a directory that last write dies.
fn create_ref_store_on_disk(git_dir: &Path, reftable: bool) -> Result<Option<ExitCode>> {
    let safe_create_dir = |dir: &Path| -> Option<ExitCode> {
        match std::fs::create_dir(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                eprintln!("{}: {}", dir.display(), crate::external::strerror(&e));
                Some(ExitCode::from(1))
            }
            _ => None,
        }
    };
    let write_file = |path: &Path, contents: &str| -> Result<()> {
        if let Err(e) = std::fs::write(path, contents) {
            crate::git_fatal!("could not open '{}' for writing: {}", path.display(), crate::external::strerror(&e));
        }
        Ok(())
    };
    if reftable {
        if let Some(code) = safe_create_dir(&git_dir.join("reftable")) {
            return Ok(Some(code));
        }
        write_file(&git_dir.join("HEAD"), "ref: refs/heads/.invalid\n")?;
        if let Some(code) = safe_create_dir(&git_dir.join("refs")) {
            return Ok(Some(code));
        }
        write_file(&git_dir.join("refs/heads"), "this repository uses the reftable format\n")?;
        return Ok(None);
    }
    let common = common_dir(git_dir);
    for dir in [git_dir.join("refs"), common.join("refs/heads"), common.join("refs/tags")] {
        if let Some(code) = safe_create_dir(&dir) {
            return Ok(Some(code));
        }
    }
    Ok(None)
}

/// `extensions.refStorage` as an existing repository records it, defaulting to
/// git's compiled-in `files` — the value `validate_ref_storage_format()`
/// compares a command-line `--ref-format` against.
fn repository_ref_format(git_dir: &Path) -> String {
    local_config(git_dir)
        .and_then(|f| {
            f.string_by("extensions", None, "refStorage")
                .map(|v| v.to_string())
        })
        .unwrap_or_else(|| "files".to_string())
}

/// Read a boolean config value from `repo`'s resolved configuration (any scope).
fn config_bool(repo: &gix::Repository, key: &str) -> Option<bool> {
    repo.config_snapshot().boolean(key)
}

/// Record the submodule-path extension in `git_dir`'s config the way stock git
/// does: `extensions.submodulePathConfig=true` together with the
/// `core.repositoryformatversion=1` bump that any `extensions.*` entry requires.
/// Shared with `git clone`, which honors `init.defaultSubmodulePathConfig` too.
pub(super) fn enable_submodule_path_config(git_dir: &Path) -> Result<()> {
    let path = git_dir.join("config");
    let mut file =
        gix::config::File::from_path_no_includes(path.clone(), gix::config::Source::Local)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    file.set_raw_value_by("extensions", None, "submodulePathConfig", "true")?;
    file.set_raw_value_by("core", None, "repositoryformatversion", "1")?;
    std::fs::write(&path, file.to_bstring())?;
    Ok(())
}

/// Lay down a repository skeleton and open it, without `gix`'s own
/// `init.defaultBranch` step.
///
/// `gix::ThreadSafeRepository::init` is `create::into()` + open + a HEAD
/// repoint to `init.defaultBranch`, and it refuses a value its own branch-name
/// validator rejects before the caller can say anything. git reads that key
/// in `repo_default_branch_name()` (refs.c:691-720) from
/// `create_reference_database()`, once the skeleton exists, and judges it by
/// `check_refname_format("refs/heads/<name>", 0)` alone — so `HEAD` is a
/// valid default branch there, and a broken one is git's
/// `invalid branch name: init.defaultBranch = <name>` rather than gix's
/// error. The caller resolves and repoints HEAD itself, so this stops after
/// the open, exactly where `init_opts` would have started on the branch.
fn create_repository(
    directory: &Path,
    kind: gix::create::Kind,
    create_opts: gix::create::Options,
) -> std::result::Result<gix::Repository, gix::init::Error> {
    use gix::sec::trust::DefaultForLevel as _;

    let path = gix::create::into(directory, kind, create_opts)?;
    let (git_dir, _) = path.into_repository_and_work_tree_directories();
    // `create_reference_database()` → `ref_store_create_on_disk()`: for reftable,
    // the `reftable/` directory and the `HEAD`/`refs/heads` stubs. gix left the
    // reference database out, and a git directory is only recognised by its `HEAD`.
    if create_opts.ref_storage_reftable {
        super::refs_migrate::create_on_disk_stubs(&git_dir)
            .map_err(|source| gix::init::Error::Init(gix::create::Error::IoWrite { source, path: git_dir.clone() }))?;
    }
    let open = gix::open::Options::default_for_level(gix::sec::Trust::Full).open_path_as_is(true);
    Ok(gix::open_opts(git_dir, open)?)
}

/// Build a repository whose git directory `target` already exists. gix refuses
/// both shapes — a non-empty directory for a bare repository
/// (`DirectoryNotEmpty`), any existing `<worktree>/.git` directory for a
/// non-bare one (`DirectoryExists`) — while git's `safe_create_dir()` takes the
/// directory as it finds it and `create_default_files()` fills it in, so
/// `mkdir -p e/.git && git init e` initializes `e/.git`. Lay the layout down in
/// an empty scratch subdirectory, then move each entry up into `target`,
/// yielding the same on-disk result git produces.
fn init_into_existing(
    target: &Path,
    kind: gix::create::Kind,
    create_opts: gix::create::Options,
) -> Result<gix::Repository> {
    std::fs::create_dir_all(target)?;
    let scratch = target.join(format!(".git-init-scratch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    create_repository(&scratch, kind, create_opts).map_err(|e| anyhow::anyhow!("{e}"))?;
    let layout = match kind {
        gix::create::Kind::Bare => scratch.clone(),
        gix::create::Kind::WithWorktree => scratch.join(".git"),
    };
    for entry in std::fs::read_dir(&layout)? {
        let entry = entry?;
        std::fs::rename(entry.path(), target.join(entry.file_name()))?;
    }
    if layout != scratch {
        std::fs::remove_dir(&layout)?;
    }
    std::fs::remove_dir(&scratch)?;
    // `gix::open` would discover the *worktree* repository a `.git` directory beside
    // the new layout still names; the repository just laid down is `target` itself.
    gix::open_opts(
        target,
        gix::open::Options::isolated().open_path_as_is(true),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Move the freshly-created git dir (`src`, i.e. `<target>/.git`) to the
/// requested `real` location and write a `gitdir: <abs>` link file at
/// `<target>/.git`. Returns the absolute real git dir. Ports `separate_git_dir()`
/// from git's `setup.c` for the fresh-init case. Shared with `git clone`, whose
/// `--separate-git-dir` lands on the same on-disk result.
pub(super) fn relocate_git_dir(src: &Path, target: &Path, real: &str) -> Result<PathBuf> {
    relocate_git_dir_to_link(src, &target.join(".git"), real)
}

/// [`relocate_git_dir`] with the `gitdir: <abs>` link file written at `link` itself. `git clone`
/// under `$GIT_WORK_TREE` hands `init_db()` the destination as the git dir (builtin/clone.c:1099-1100),
/// so `separate_git_dir()` leaves the link file where the destination directory stood.
pub(super) fn relocate_git_dir_to_link(src: &Path, link: &Path, real: &str) -> Result<PathBuf> {
    let real_pb = {
        let p = PathBuf::from(real);
        if p.is_absolute() {
            p
        } else {
            std::env::current_dir()?.join(p)
        }
    };
    if let Some(parent) = real_pb.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    // Resolve symlinks in the (now-existing) parent, keeping the leaf, so the link
    // file records the same absolute path git would (git real-paths the git dir).
    let real_abs = match (real_pb.parent(), real_pb.file_name()) {
        (Some(par), Some(leaf)) => std::fs::canonicalize(par)
            .map(|c| c.join(leaf))
            .unwrap_or_else(|_| real_pb.clone()),
        _ => real_pb.clone(),
    };

    std::fs::rename(src, &real_abs).map_err(|e| {
        anyhow::anyhow!(
            "unable to move {} to {}: {e}",
            src.display(),
            real_abs.display()
        )
    })?;
    std::fs::write(link, format!("gitdir: {}\n", real_abs.display()))?;
    Ok(real_abs)
}

/// Seed `git_dir` from the template at `template`. Ports git's `copy_templates`
/// and `copy_templates_1`: entries whose name starts with `.` are skipped,
/// directories are merged, existing files are left untouched, symlinks are
/// recreated, and regular files are copied with `copy_file()`'s modes.
///
/// gix already populated its built-in default template (sample hooks,
/// `info/exclude`, `description`) inside `git_dir`; git, given `--template`, uses
/// that dir *instead of* the default. So the default-template artifacts are
/// stripped first, letting the requested template fully define the
/// template-provided files while structural files (`HEAD`, `config`, `objects/`,
/// `refs/`) remain.
///
/// This pairing is `git clone --template=<dir>`'s, which git routes through the
/// very same `copy_templates()` call during its own init step. [`init`] spells
/// the two halves out itself, because it has a third case this one cannot
/// express — no `--template` at all, where the template that replaces gix's is
/// git's own [`DEFAULT_TEMPLATE`].
pub(super) fn apply_template(template: &str, git_dir: &Path) -> Result<()> {
    // The strip happens before the template dir is even opened, because stock
    // git has no default template to fall back on: `copy_templates()` warns and
    // returns, leaving a repository with no `description`, no `info/exclude` and
    // no `hooks/` at all. Stripping only on success would leave gix's default in
    // place and answer `--template=no-such-dir` with a payload stock never wrote.
    strip_default_template(git_dir)?;
    copy_templates(template, git_dir)
}

/// The half of [`apply_template`] git's `copy_templates()` actually is: seed
/// `git_dir` from `template` without touching what is already there. This is the
/// whole of what a reinitialization does — the repository's existing hooks,
/// `description` and `info/exclude` stay exactly as they are, and only paths the
/// template names and the repository lacks are filled in.
pub(super) fn copy_templates(template: &str, git_dir: &Path) -> Result<()> {
    if let Some(src) = template_source(template, true)? {
        copy_template_dir(&src, git_dir)?;
    }
    Ok(())
}

/// The template directory `copy_templates()` (setup.c:2376-2428) would copy out
/// of, or `None` where it returns early: an explicitly empty `--template=` (no
/// warning), a directory it cannot open (`templates not found in %s`), or one
/// whose `config` names a repository format this build does not read (`not
/// copying templates from '%s': %s`). `warn` prints those two warnings.
fn template_source(template: &str, warn: bool) -> Result<Option<PathBuf>> {
    if template.is_empty() {
        return Ok(None);
    }
    let src = {
        let p = PathBuf::from(template);
        if p.is_absolute() {
            p
        } else {
            std::env::current_dir()?.join(p)
        }
    };
    if std::fs::read_dir(&src).is_err() {
        if warn {
            eprintln!("warning: templates not found in {template}");
        }
        return Ok(None);
    }
    if let Some(err) = crate::config::template_format_refusal(&src.join("config")) {
        if warn {
            eprintln!("warning: not copying templates from '{template}': {err}");
        }
        return Ok(None);
    }
    Ok(Some(src))
}

/// A fresh repository built from a template that carries a `config` starts from
/// that file: git's git directory is empty when `copy_templates_1()` copies it,
/// and every key `create_default_files()` then sets goes into it through
/// `repo_config_set()` — replacing a key the template already spells in place,
/// appending the rest to their sections. gix wrote its own `config` before the
/// template was copied, so its entries are replayed, in order, onto the
/// template's file. Nothing happens on a reinitialization, where
/// `copy_templates_1()` leaves the existing `config` alone.
pub(super) fn adopt_template_config(template: &str, git_dir: &Path) -> Result<()> {
    use crate::config_store::ValuePattern;
    let Some(src) = template_source(template, false)? else {
        return Ok(());
    };
    let template_config = src.join("config");
    if !template_config.is_file() {
        return Ok(());
    }
    let path = config_path(git_dir);
    let written = gix::config::File::from_path_no_includes(path.clone(), gix::config::Source::Local)?;
    let mut entries: Vec<(String, gix::bstr::BString)> = Vec::new();
    for section in written.sections() {
        let header = section.header();
        let base = match header.subsection_name() {
            Some(sub) => format!("{}.{sub}", header.name().to_string().to_ascii_lowercase()),
            None => header.name().to_string().to_ascii_lowercase(),
        };
        for name in section.value_names() {
            let name = name.to_string();
            if let Some(value) = section.value(name.as_str()) {
                entries.push((format!("{base}.{}", name.to_ascii_lowercase()), value));
            }
        }
    }
    std::fs::remove_file(&path)?;
    copy_file(&path, &template_config, st_mode(&std::fs::metadata(&template_config)?))?;
    let spelled = template_keys(&template_config);
    for (key, value) in entries {
        if CONDITIONAL_DEFAULTS.contains(&key.as_str()) && spelled.contains(&key) {
            continue;
        }
        crate::config_store::set_multivar_in_file(
            &path,
            &key,
            &key,
            key.rfind('.').expect("the key has a section"),
            Some(value.as_slice()),
            ValuePattern::Any,
            None,
            false,
        )
        .map_err(|e| anyhow::anyhow!("could not set '{key}': {e:?}"))?;
    }
    Ok(())
}

/// The two keys `create_default_files()` writes only when no configuration
/// sets them: `core.logallrefupdates` when `repo_config_get_string_tmp()` finds
/// no value (setup.c:2636-2637), and `core.precomposeunicode` when
/// `probe_utf8_pathname_composition()` finds the key already read
/// (compat/precompose_utf8.c:58-59). gix writes both into every new
/// non-bare repository.
const CONDITIONAL_DEFAULTS: [&str; 2] = ["core.logallrefupdates", "core.precomposeunicode"];

/// The normalised keys a template's `config` spells.
fn template_keys(config: &Path) -> std::collections::HashSet<String> {
    let mut keys = std::collections::HashSet::new();
    let Ok(file) = gix::config::File::from_path_no_includes(config.to_path_buf(), gix::config::Source::Local) else {
        return keys;
    };
    for section in file.sections() {
        let header = section.header();
        let base = match header.subsection_name() {
            Some(sub) => format!("{}.{sub}", header.name().to_string().to_ascii_lowercase()),
            None => header.name().to_string().to_ascii_lowercase(),
        };
        for name in section.value_names() {
            keys.insert(format!("{base}.{}", name.to_string().to_ascii_lowercase()));
        }
    }
    keys
}

/// The last value of `key` outside the repository's own `config` — system,
/// global and command line, the scopes `repo_config()` reads around it — with
/// `None` for a key no scope sets and `Some(None)` for a valueless one.
fn configured_outside(key: &str) -> Option<Option<String>> {
    crate::config::config_entries_in_order(None)
        .into_iter()
        .filter(|(k, _)| k == key)
        .last()
        .map(|(_, value)| value)
}

/// Take back the [`CONDITIONAL_DEFAULTS`] gix wrote into a fresh repository
/// where git would not have written them: the template's `config` (`template`,
/// as resolved) already spells the key, which [`adopt_template_config`] kept,
/// or another scope sets it — any value for `core.precomposeunicode`, a
/// non-valueless last one for `core.logallrefupdates`.
pub(super) fn drop_defaults_set_elsewhere(git_dir: &Path, template: Option<&str>) -> Result<()> {
    use crate::config_store::ValuePattern;
    let spelled = template
        .and_then(|t| template_source(t, false).ok().flatten())
        .map(|src| template_keys(&src.join("config")))
        .unwrap_or_default();
    let path = config_path(git_dir);
    for key in CONDITIONAL_DEFAULTS {
        if spelled.contains(key) {
            continue;
        }
        let elsewhere = match (key, configured_outside(key)) {
            ("core.logallrefupdates", Some(value)) => value.is_some(),
            (_, found) => found.is_some(),
        };
        let written = local_config(git_dir).is_some_and(|f| f.raw_value(key).is_ok());
        if elsewhere && written {
            crate::config_store::set_multivar_in_file(
                &path,
                key,
                key,
                key.rfind('.').expect("the key has a section"),
                None,
                ValuePattern::Any,
                None,
                false,
            )
            .map_err(|e| anyhow::anyhow!("could not unset '{key}': {e:?}"))?;
        }
    }
    Ok(())
}

/// Remove gix's built-in default-template files so the template that init
/// resolved — a `--template` directory, or git's own [`DEFAULT_TEMPLATE`] — can
/// fully replace them. Only the template-provided paths are touched
/// (`description`, `info/exclude` + the now-empty `info/`, and everything under
/// `hooks/` + the now-empty `hooks/`); structural files are left in place. Empty
/// directories are removed only when they end up empty, so a template that omits
/// them leaves them absent, matching git.
fn strip_default_template(git_dir: &Path) -> Result<()> {
    let _ = std::fs::remove_file(git_dir.join("description"));
    let _ = std::fs::remove_file(git_dir.join("info").join("exclude"));
    let _ = std::fs::remove_dir(git_dir.join("info"));

    let hooks = git_dir.join("hooks");
    if let Ok(entries) = std::fs::read_dir(&hooks) {
        for entry in entries {
            let _ = std::fs::remove_file(entry?.path());
        }
    }
    let _ = std::fs::remove_dir(&hooks);
    Ok(())
}

/// Seed `git_dir` from git's own compiled-in default template
/// ([`DEFAULT_TEMPLATE`]), with `copy_templates_1`'s never-overwrite rule: a
/// path the repository already has is left exactly as it is, which is the whole
/// of what a reinitialization does to the payload.
///
/// This is the branch stock git reaches when no `--template`, no
/// `GIT_TEMPLATE_DIR` and no `init.templateDir` names a directory:
/// `template_dir = system_path(DEFAULT_GIT_TEMPLATE_DIR)`, the copy of
/// git's `templates/` tree that `make install` put under
/// `$(prefix)/share/git-core/templates`. A port has no such directory to read —
/// and must not read another git installation's, which would make the payload a
/// property of what else is on the machine — so the tree is vendored in this
/// file instead.
///
/// The two mode values are what `templates/Makefile` produces: `chmod a+rx` for
/// a source file that is executable in git's tree (all fourteen hooks) and
/// `chmod a+r` for one that is not (`description`, `info/exclude`), both under
/// `umask 022`. They are passed as the *creation* mode rather than applied
/// afterwards so the caller's umask narrows them exactly as it narrows the
/// `open()` inside git's own `copy_file()`.
pub(super) fn copy_default_template(git_dir: &Path) -> Result<()> {
    use std::io::Write;

    for file in DEFAULT_TEMPLATE {
        let dst = git_dir.join(file.path);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(if file.exec { 0o755 } else { 0o644 });
        }
        let mut out = match opts.open(&dst) {
            Ok(out) => out,
            // `copy_templates_1` skips a path that already exists rather than
            // replacing it: `if (!lstat(path.buf, &st_git)) ... exists = 1`.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        };
        out.write_all(file.body.replace("@PERL_PATH@", PERL_PATH).as_bytes())?;
    }
    Ok(())
}

/// `copy_file()` (copy.c:36-64): a new file opened `O_CREAT | O_EXCL` with
/// `0777` when `mode` is executable by anyone and `0666` otherwise, so the
/// umask decides the rest, and with the times of the copy, not the source's.
/// Returns the copy, for `copy_file_with_time()` to stamp.
pub(super) fn copy_file(dst: &Path, src: &Path, mode: u32) -> Result<std::fs::File> {
    let mut input = std::fs::File::open(src)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(if mode & 0o111 != 0 { 0o777 } else { 0o666 });
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut output = opts.open(dst)?;
    std::io::copy(&mut input, &mut output)?;
    Ok(output)
}

/// The permission bits of `meta`, `st_mode` as `copy_file()` is handed it.
fn st_mode(meta: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0o644
    }
}

/// Recursively copy `src` into `dst` with git's `copy_templates_1` semantics.
fn copy_template_dir(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let s = entry.path();
        let d = dst.join(&name);
        let meta = std::fs::symlink_metadata(&s)?;
        let ft = meta.file_type();
        if ft.is_dir() {
            copy_template_dir(&s, &d)?;
        } else if std::fs::symlink_metadata(&d).is_ok() {
            // copy_templates_1() never replaces what `lstat()` finds there
            // (setup.c:2336-2341), a dangling symlink included.
            continue;
        } else if ft.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(&s)?, &d)?;
            #[cfg(not(unix))]
            {
                std::fs::copy(&s, &d)?;
            }
        } else if ft.is_file() {
            copy_file(&d, &s, st_mode(&meta))?;
        } else {
            eprintln!("error: ignoring template {}", s.display());
        }
    }
    Ok(())
}

/// Parse a `--shared=<value>` argument into git's `git_config_perm` result:
/// `umask`/`false` → 0; `group`/`true` → `0o660`; `all`/`world`/`everybody` →
/// `0o664`; a `0`/`1`/`2` compatibility number → 0/`0o660`/`0o664`; any other
/// octal `0xxx` file mode → `-(mode & 0o666)` (stored negated). An octal mode
/// that would deny the owner read+write is rejected, exactly like git.
pub(crate) fn parse_shared_value(value: &str) -> Result<i32> {
    match value {
        "umask" => return Ok(0),
        "group" => return Ok(0o660),
        "all" | "world" | "everybody" => return Ok(0o664),
        _ => {}
    }
    match parse_octal_full(value) {
        Some(0) => Ok(0),
        Some(1) => Ok(0o660),
        Some(2) => Ok(0o664),
        Some(mode) => {
            if (mode & 0o600) != 0o600 {
                crate::git_fatal!(
                    "problem with core.sharedRepository filemode value (0{mode:03o}).\n\
                     The owner of files must always have read and write permissions."
                );
            }
            Ok(-(mode & 0o666))
        }
        // Not an octal number: fall back to boolean, like git_config_bool —
        // which is `git_parse_maybe_bool` plus a `die()` on anything it cannot
        // read, not a silent "false". The variable name in the message is
        // literally `arg`, because `git_config_perm("arg", arg)` is how
        // `cmd_init_db`'s `--shared` callback spells it.
        None => match parse_maybe_bool(value) {
            Some(true) => Ok(0o660),
            Some(false) => Ok(0),
            None => crate::git_fatal!("bad boolean config value '{value}' for 'arg'"),
        },
    }
}

/// Whole-string octal parse mirroring C's `strtol(value, &endptr, 8)` with
/// `*endptr == 0`: leading whitespace and one sign are skipped, an empty string
/// is 0 (no digits leaves `endptr` at the start, which is its NUL), a string
/// that is octal digits to the end is its value — truncated to `int` the way
/// `i = strtol(…)` assigns it — and anything else is `None` (falls through to
/// boolean).
fn parse_octal_full(s: &str) -> Option<i32> {
    if s.is_empty() {
        return Some(0);
    }
    let body = s.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, digits) = match body.as_bytes().first() {
        Some(b'-') => (true, &body[1..]),
        Some(b'+') => (false, &body[1..]),
        _ => (false, body),
    };
    if digits.is_empty() || !digits.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return None;
    }
    // `strtol()` saturates at `LONG_MAX`; the assignment to `int` then truncates.
    let value = i64::from_str_radix(digits, 8).unwrap_or(i64::MAX);
    Some((if negative { value.wrapping_neg() } else { value }) as i32)
}

/// Port of `git_parse_maybe_bool()` (`config.c`): the three truthy and three
/// falsy spellings, the empty string as false, and — failing those —
/// `git_parse_int()` (parse.c:197-198), unit suffixes included, read as C's
/// `!!value`: `2m` is true. `None` is git's `-1`, the answer that makes
/// `git_config_bool()` die.
fn parse_maybe_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "" => Some(false),
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" => Some(false),
        _ => super::range_diff::git_parse_signed(s, i64::from(i32::MIN), i64::from(i32::MAX)).ok().map(|v| v != 0),
    }
}

/// Write `core.sharedrepository` and `receive.denyNonFastforwards` into the git
/// dir's config, porting the config write in git's `create_default_files`.
/// The stored value uses git's compatibility encoding: `1` for group, `2` for
/// everybody, `0xxx` for an explicit file mode.
fn write_shared_config(git_dir: &Path, shared: i32) -> Result<()> {
    let value = if shared < 0 {
        format!("0{:o}", -shared)
    } else if shared == 0o660 {
        "1".to_string()
    } else if shared == 0o664 {
        "2".to_string()
    } else {
        crate::git_fatal!("invalid value for shared repository");
    };

    // `repo_config_set()` (setup.c:2916-2917) rewrites an assignment already
    // there as a whole line, so a `sharedRepository = group` someone wrote reads
    // `sharedrepository = 1` afterwards.
    let path = config_path(git_dir);
    for (key, value) in [("core.sharedrepository", value.as_str()), ("receive.denyNonFastforwards", "true")] {
        crate::config_store::set_multivar_in_file(
            &path,
            key,
            &key.to_ascii_lowercase(),
            key.rfind('.').expect("the key has a section"),
            Some(value.as_bytes()),
            crate::config_store::ValuePattern::Any,
            None,
            false,
        )
        .map_err(|e| anyhow::anyhow!("could not set '{key}': {e:?}"))?;
    }
    Ok(())
}

/// git's `FORCE_DIR_SET_GID`: `git-compat-util.h` defaults it to `S_ISGID`
/// (`#ifndef FORCE_DIR_SET_GID #define FORCE_DIR_SET_GID S_ISGID`), so a shared
/// directory that grants any group access is forced set-gid. No config.mak.uname
/// entry for the platforms zvcs targets (Darwin, Linux) undefines it — verified
/// against stock git, which stamps `.git/` `2775` under `--shared=group`.
#[cfg(unix)]
const FORCE_DIR_SET_GID: bool = true;

/// Port of git's `calc_shared_perm` (`path.c`): widen `mode` according to the
/// stored shared value. Positive values OR in extra bits; a negative value forces
/// the low 9 bits to the requested file mode.
#[cfg(unix)]
pub(crate) fn calc_shared_perm(shared: i32, mode: u32) -> u32 {
    const S_IWUSR: u32 = 0o200;
    const S_IXUSR: u32 = 0o100;

    let mut tweak: i32 = if shared < 0 { -shared } else { shared };
    if mode & S_IWUSR == 0 {
        tweak &= !0o222;
    }
    if mode & S_IXUSR != 0 {
        // Copy read bits to execute bits.
        tweak |= (tweak & 0o444) >> 2;
    }
    let mode = mode as i32;
    let new = if shared < 0 {
        (mode & !0o777) | tweak
    } else {
        mode | tweak
    };
    new as u32
}

/// Port of git's `adjust_shared_perm` (`path.c`), applied recursively so the
/// whole git dir git built up file-by-file ends up with the same modes. For
/// directories, read bits are copied to execute bits and — where git does — the
/// set-gid bit is forced when any group access is granted. Symlinks are left
/// untouched (git init creates none, and chmod through them is undesirable).
#[cfg(unix)]
pub(crate) fn adjust_shared_perm_recursive(path: &Path, shared: i32) -> Result<()> {
    if adjust_shared_perm(path, shared)? {
        for entry in std::fs::read_dir(path)? {
            adjust_shared_perm_recursive(&entry?.path(), shared)?;
        }
    }
    Ok(())
}

/// `adjust_shared_perm()` (path.c:762-789) on one path. Answers whether `path`
/// is a directory, so a walk knows to descend; a symlink is left alone and is
/// not one.
#[cfg(unix)]
pub(super) fn adjust_shared_perm(path: &Path, shared: i32) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;

    const S_ISGID: u32 = 0o2000;

    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(false);
    }
    let old = meta.permissions().mode();
    let is_dir = meta.is_dir();

    let mut new = calc_shared_perm(shared, old);
    if is_dir {
        new |= (new & 0o444) >> 2;
        if FORCE_DIR_SET_GID && (new & 0o60) != 0 {
            new |= S_ISGID;
        }
    }

    if (old & 0o7777) != (new & 0o7777) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(new & 0o7777))?;
    }

    Ok(is_dir)
}

/// Every path under `git_dir`, relative to it, before `init` creates anything:
/// what [`adjust_shared_perm_created`] must leave alone.
fn existing_paths(git_dir: &Path) -> std::collections::HashSet<PathBuf> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::HashSet<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(rel) = path.strip_prefix(root) {
                out.insert(rel.to_path_buf());
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                walk(root, &path, out);
            }
        }
    }
    let mut out = std::collections::HashSet::new();
    walk(git_dir, git_dir, &mut out);
    out
}

/// The modes `init_db()` leaves under `--shared`. git adjusts each path as it
/// creates it, never one it found: `safe_create_dir()` only after its own
/// `mkdir()` succeeded (path.c:791-801), `copy_file()` on the file it just
/// opened `O_EXCL` (copy.c:61), a lock file before it is renamed into place
/// (tempfile.c:152) while `git_config_set()` gives a rewritten `config` its old
/// mode back. Beyond those, `create_default_files()` adjusts the git directory
/// itself (setup.c:2608-2610), the files backend its `refs/` (refs/files-backend.c:3679-3680)
/// and the reftable stubs their `HEAD` and `refs/heads` (refs.c:2207-2219). So
/// a reinitialization opens up `.git` and `.git/refs` and leaves `hooks/`,
/// `objects/` and every file it already had as they were. `preexisting` is
/// [`existing_paths`] taken before anything was written.
#[cfg(unix)]
fn adjust_shared_perm_created(
    git_dir: &Path,
    shared: i32,
    reftable: bool,
    preexisting: &std::collections::HashSet<PathBuf>,
) -> Result<()> {
    fn walk(root: &Path, dir: &Path, shared: i32, keep: &std::collections::HashSet<PathBuf>) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let is_dir = if keep.contains(rel) {
                std::fs::symlink_metadata(&path)?.is_dir()
            } else {
                adjust_shared_perm(&path, shared)?
            };
            if is_dir {
                walk(root, &path, shared, keep)?;
            }
        }
        Ok(())
    }
    adjust_shared_perm(git_dir, shared)?;
    walk(git_dir, git_dir, shared, preexisting)?;
    let explicit: &[&str] = if reftable { &["HEAD", "refs/heads"] } else { &["refs"] };
    for rel in explicit {
        let path = git_dir.join(rel);
        if std::fs::symlink_metadata(&path).is_ok() {
            adjust_shared_perm(&path, shared)?;
        }
    }
    Ok(())
}

/// Render a git-dir path the way stock git does in the init message: an absolute,
/// symlink-resolved path with a trailing slash. Falls back to the given path when
/// canonicalization is unavailable (should not happen for a just-created dir).
fn display_git_dir(git_dir: &Path) -> String {
    let abs = std::fs::canonicalize(git_dir).unwrap_or_else(|_| git_dir.to_path_buf());
    format!("{}/", abs.display())
}

/// Port of `real_pathdup(path, 1)` (`abspath.c`) as `cmd_init_db` uses it for
/// `--separate-git-dir` and `--template`: resolve `path` against the current
/// directory and die on a path git cannot resolve. The empty string is refused
/// outright, matching `strbuf_realpath`'s first test.
pub(super) fn real_pathdup(path: &str) -> Result<String> {
    if path.is_empty() {
        crate::git_fatal!("The empty string is not a valid path");
    }
    let base = std::env::current_dir()?;
    let full = match Path::new(path).is_absolute() {
        true => PathBuf::from(path),
        false => base.join(path),
    };
    Ok(real_path(full)?.to_string_lossy().into_owned())
}

/// Port of `strbuf_realpath(&out, path, die_on_error=1)` (`abspath.c`): walk the
/// already-absolute `path` one component at a time, resolving symlinks as they
/// are met. A component that does not exist is tolerated only as the *last* one
/// ("error out unless this was the last component"); anything earlier is
/// `die_errno(_("Invalid path '%s'"), resolved)` with only the part resolved so
/// far named, which is the diagnostic `git init --separate-git-dir=sub/gd sub`
/// produces before `sub` exists.
fn real_path(path: PathBuf) -> Result<PathBuf> {
    let components: Vec<_> = path.components().collect();
    let last = components.len().saturating_sub(1);
    let mut resolved = PathBuf::new();
    for (i, component) in components.iter().enumerate() {
        match component {
            std::path::Component::Prefix(p) => {
                resolved.push(p.as_os_str());
                continue;
            }
            std::path::Component::RootDir => {
                resolved.push(std::path::MAIN_SEPARATOR_STR);
                continue;
            }
            std::path::Component::CurDir => continue,
            std::path::Component::ParentDir => {
                resolved.pop();
                continue;
            }
            std::path::Component::Normal(name) => resolved.push(name),
        }
        match std::fs::symlink_metadata(&resolved) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Ok(target) = std::fs::canonicalize(&resolved) {
                    resolved = target;
                }
            }
            Ok(_) => {}
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound || i != last {
                    crate::git_fatal!(
                        "Invalid path '{}': {}",
                        resolved.display(),
                        crate::external::strerror(&e)
                    );
                }
            }
        }
    }
    Ok(resolved)
}

/// Port of `guess_repository_type()` (`builtin/init-db.c`): with no `--bare` on
/// the command line, the git directory's own spelling decides whether the
/// repository is bare. `.`, the current directory itself, `.git` and `*/.git`
/// are worktree repositories; everything else "is often bare … at this point we
/// are just guessing".
fn guess_repository_type(git_dir: &str, cwd: &Path) -> bool {
    if git_dir == "." {
        return true;
    }
    if Path::new(git_dir) == cwd {
        return true;
    }
    if git_dir == ".git" {
        return false;
    }
    !git_dir.ends_with("/.git")
}

/// Port of `read_gitfile()` (`setup.c`) as `repo_set_gitdir()` calls it: a
/// regular file whose only line is `gitdir: <path>` names the real git
/// directory, relative paths being taken from the link file's own directory.
/// Anything else — a directory, a missing path, a file with another shape — is
/// not a gitfile.
fn read_gitfile(path: &Path) -> Option<PathBuf> {
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let target = text.trim_end_matches(['\n', '\r']).strip_prefix("gitdir: ")?;
    let target = PathBuf::from(target);
    match target.is_absolute() {
        true => Some(target),
        false => Some(path.parent()?.join(target)),
    }
}

/// Port of `separate_git_dir()` (`setup.c`) for the reinitialization case: an
/// existing git directory named by `link` (either the directory itself or a
/// `gitdir:` file pointing at it) is moved to `real`, and a fresh `gitdir:` link
/// file is written in its place. A `link` that does not exist yet leaves nothing
/// to move — the caller lays the repository down at `real` and this only writes
/// the link.
fn migrate_git_dir(real: &Path, link: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(link) {
        let src = if meta.is_file() {
            match read_gitfile(link) {
                Some(p) => p,
                None => crate::git_fatal!("unable to handle file type {}", link.display()),
            }
        } else if meta.is_dir() {
            link.to_path_buf()
        } else {
            crate::git_fatal!("unable to handle file type {}", link.display());
        };
        if let Some(parent) = real.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        if let Err(e) = std::fs::rename(&src, real) {
            crate::git_fatal!(
                "unable to move {} to {}: {}",
                src.display(),
                real.display(),
                crate::external::strerror(&e)
            );
        }
    }
    std::fs::write(link, format!("gitdir: {}\n", real.display()))?;
    Ok(())
}

/// The object format an existing repository records, as
/// `check_repository_format()` reads it: `extensions.objectFormat` when the
/// config carries one, else git's compiled-in `sha1`.
fn repository_object_format(git_dir: &Path) -> String {
    local_config(git_dir)
        .and_then(|f| {
            f.string_by("extensions", None, "objectFormat")
                .map(|v| v.to_string())
        })
        .unwrap_or_else(|| "sha1".to_string())
}

/// `core.sharedRepository` as `git_default_core_config` parses it into
/// `get_shared_repository()`. `0`/`umask` reads as "not shared", which is the
/// same falsy answer as an absent key, so it is reported as `None`.
/// `create_default_files()` reads it with `repo_config(repo, git_default_config)`
/// (setup.c:2588-2590), every scope: the global file and `-c` share a new
/// repository as well as its own `config` does, the last value winning.
fn configured_shared(git_dir: &Path) -> Option<i32> {
    use gix::sec::trust::DefaultForLevel as _;
    let open = gix::open::Options::default_for_level(gix::sec::Trust::Full).open_path_as_is(true);
    let repo = gix::open_opts(git_dir, open).ok();
    let value = crate::config::config_entries_in_order(repo.as_ref())
        .into_iter()
        .filter(|(key, _)| key == "core.sharedrepository")
        .last()?
        .1;
    // `git_config_perm()`: a valueless key is `PERM_GROUP` (setup.c:2137-2138).
    let shared = match value {
        Some(value) => parse_shared_value(&value).ok()?,
        None => 0o660,
    };
    Some(shared).filter(|&s| s != 0)
}

/// The repository's own `config` file, parsed without following `include`s —
/// the same file every write below edits in place.
fn local_config(git_dir: &Path) -> Option<gix::config::File> {
    gix::config::File::from_path_no_includes(config_path(git_dir), gix::config::Source::Local).ok()
}

/// Port of `get_common_dir()` (`setup.c`): a linked worktree's git directory
/// carries a `commondir` file naming the repository every worktree shares, and
/// the configuration, the object store and the ref database all live there
/// rather than in the per-worktree directory. Without that file the git
/// directory is its own common directory.
fn common_dir(git_dir: &Path) -> PathBuf {
    let Ok(text) = std::fs::read_to_string(git_dir.join("commondir")) else {
        return git_dir.to_path_buf();
    };
    let target = PathBuf::from(text.trim_end_matches(['\n', '\r']));
    match target.is_absolute() {
        true => target,
        false => git_dir.join(target),
    }
}

/// The config file `git_config_set()` writes: the shared one when `git_dir` is a
/// linked worktree, its own otherwise.
fn config_path(git_dir: &Path) -> PathBuf {
    common_dir(git_dir).join("config")
}

/// `git_config_set(<section>.<key>, <value>)` against the repository's own
/// config, skipped when the file already spells that value — so a reinit that
/// changes nothing rewrites nothing.
fn set_config_value(git_dir: &Path, section: &str, key: &str, value: &str) -> Result<()> {
    let path = config_path(git_dir);
    let mut file =
        gix::config::File::from_path_no_includes(path.clone(), gix::config::Source::Local)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    if file
        .string_by(section, None, key)
        .is_some_and(|v| v.to_string() == value)
    {
        return Ok(());
    }
    // `git_config_set` rewrites the value where it already stands; gix's
    // `set_raw_value_by` would instead write into the *last* section block and
    // leave the earlier assignment behind.
    match file.raw_value_mut_by(section, None, key) {
        Ok(mut existing) => existing.set_string(value)?,
        Err(_) => {
            file.set_raw_value_by(section, None, key, value)?;
        }
    }
    std::fs::write(&path, file.to_bstring())?;
    Ok(())
}

/// `if (log_all_ref_updates == LOG_REFS_UNSET) git_config_set(...)`: seed a key
/// only when the configuration does not define it at all, leaving an explicit
/// value — including an explicit `false` — alone.
fn set_config_default(git_dir: &Path, section: &str, key: &str, value: &str) -> Result<()> {
    let path = config_path(git_dir);
    let mut file =
        gix::config::File::from_path_no_includes(path.clone(), gix::config::Source::Local)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    if file.string_by(section, None, key).is_some() {
        return Ok(());
    }
    // `repo_config_get_string_tmp()` reads every scope, not only this file.
    if configured_outside(&format!("{section}.{key}").to_ascii_lowercase()).is_some_and(|v| v.is_some()) {
        return Ok(());
    }
    file.set_raw_value_by(section, None, key, value)?;
    std::fs::write(&path, file.to_bstring())?;
    Ok(())
}

/// Move the `[core]` keys `create_default_files()` writes from its filesystem
/// probes (setup.c, after `bare`/`logallrefupdates`/`worktree`) to the end of
/// the section, in their order, so keys written after gix's skeleton precede
/// them as they do in git's file.
fn probe_keys_last(git_dir: &Path) -> Result<()> {
    let path = config_path(git_dir);
    let mut file =
        gix::config::File::from_path_no_includes(path.clone(), gix::config::Source::Local)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    {
        let mut core = file.section_mut("core", None)?;
        let mut moved = Vec::new();
        for key in ["ignorecase", "symlinks", "precomposeunicode"] {
            if let Some(value) = core.remove(key) {
                moved.push((key, value));
            }
        }
        for (key, value) in moved {
            core.push(key, Some(value.as_ref()))?;
        }
    }
    std::fs::write(&path, file.to_bstring())?;
    Ok(())
}

/// Port of `create_object_directory()` (`setup.c`): the object store is
/// `<git-dir>/objects` unless `GIT_OBJECT_DIRECTORY` names another, in which
/// case git creates *only* that one — `info/` and `pack/` inside it and no
/// `<git-dir>/objects` at all. gix always lays the default store down, so the
/// unwanted one is removed here (only when empty, so an existing store is never
/// destroyed).
fn create_object_directory(git_dir: &Path, cwd: &Path) -> Result<()> {
    let default = common_dir(git_dir).join("objects");
    let objects = match std::env::var_os("GIT_OBJECT_DIRECTORY") {
        Some(v) if !v.is_empty() => {
            let p = PathBuf::from(v);
            match p.is_absolute() {
                true => p,
                false => cwd.join(p),
            }
        }
        _ => default.clone(),
    };
    if objects != default {
        let _ = std::fs::remove_dir(default.join("info"));
        let _ = std::fs::remove_dir(default.join("pack"));
        let _ = std::fs::remove_dir(&default);
    }
    std::fs::create_dir_all(objects.join("info"))?;
    std::fs::create_dir_all(objects.join("pack"))?;
    Ok(())
}

/// `get_template_dir()` (setup.c:2275-2297): the `--template` value, else
/// `GIT_TEMPLATE_DIR`, else `init.templateDir` from the *protected*
/// configuration (`git_protected_config()`: system, global and command line,
/// never the repository's own `config`), else `None` for the compiled-in
/// default. An explicit empty value is kept: `copy_templates()` then copies
/// nothing and does not warn. Shared with `git clone`, whose `init_db()` call
/// resolves its `--template` the same way.
pub(super) fn get_template_dir(option_template: Option<String>) -> Option<String> {
    option_template
        .or_else(|| std::env::var("GIT_TEMPLATE_DIR").ok())
        .or_else(protected_template_dir)
}

/// `template_dir_cb()` (setup.c:2253-2273) over the protected configuration, in
/// order: a valueless `init.templateDir` forgets any earlier value, and a value
/// is `git_config_pathname()`'s expansion of it, or the value as written when
/// that yields no path (a missing `:(optional)` file).
fn protected_template_dir() -> Option<String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut path = None;
    for (key, value) in crate::config::config_entries_in_order(None) {
        if key != "init.templatedir" {
            continue;
        }
        path = value.map(|value| {
            let (optional, raw) = match value.strip_prefix(":(optional)") {
                Some(rest) => (true, rest),
                None => (false, value.as_str()),
            };
            let Some(expanded) = crate::setup::interpolate_path(raw) else {
                crate::config::die_128(&format!("failed to expand user dir in: '{raw}'"))
            };
            if optional
                && std::fs::metadata(cwd.join(&expanded))
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                value
            } else {
                expanded.to_string_lossy().into_owned()
            }
        });
    }
    path
}

// ---------------------------------------------------------------------------
// git's compiled-in default template, vendored
// ---------------------------------------------------------------------------

/// One file of git's default template: where it lands under the git directory,
/// whether git installs it executable, and its bytes.
struct TemplateFile {
    /// Path under the git directory, always `/`-separated.
    path: &'static str,
    /// Whether the file is executable in git's own `templates/` tree, which is
    /// what decides between `chmod a+rx` and `chmod a+r` in
    /// `templates/Makefile`. All fourteen hook samples are; `description` and
    /// `info/exclude` are not. This is the one mode bit that is a fact about
    /// behaviour rather than about the umask — a hook that is not executable
    /// does not run — and gix's built-in payload leaves it clear, so a
    /// repository this port wrote had fourteen hooks stock git would never have
    /// run.
    exec: bool,
    /// The file's bytes exactly as git's source tree carries them, `@PERL_PATH@`
    /// placeholder included — see [`PERL_PATH`].
    body: &'static str,
}

/// The interpreter git's build substitutes for `@PERL_PATH@` when it installs
/// the templates.
///
/// `templates/Makefile` runs three substitutions over every template on its way
/// into `blt/`: `1s|#!.*/sh|#!$(SHELL_PATH)|`, `s|@SHELL_PATH@|…|` and
/// `s|@PERL_PATH@|…|g`. Only the third has anything to do on this payload —
/// every shell sample already begins `#!/bin/sh`, no file contains
/// `@SHELL_PATH@`, and `@PERL_PATH@` appears four times across
/// `hooks/prepare-commit-msg.sample` and `hooks/pre-rebase.sample`. Doing it at
/// write time rather than baking the answer into [`DEFAULT_TEMPLATE`] keeps the
/// vendored bodies byte-identical to git's own sources, so refreshing them is a
/// copy rather than a copy plus an edit.
///
/// The value is git's top-level `Makefile` default (`PERL_PATH = /usr/bin/perl`),
/// which is what an installation has to override to differ.
const PERL_PATH: &str = "/usr/bin/perl";

/// git's `templates/` tree, verbatim, as of v2.55.0.
///
/// # Why the bytes are here and not read off the machine
///
/// `create_default_files()` copies this payload out of
/// `system_path(DEFAULT_GIT_TEMPLATE_DIR)` — the directory `make install` fills
/// under `$(prefix)/share/git-core/templates`. This port ships one binary and no
/// share directory, and reading *another* git installation's template dir would
/// make the payload a property of what else happens to be installed rather than
/// of the port. So the tree is vendored: sixteen files, the same sixteen
/// `templates/Makefile` lists, in the same bytes.
///
/// Until this existed the payload came from gitoxide's built-in default, which
/// is a deliberately different one — its own `description` wording ("everything
/// before the `;` is the name of the repository"), its own rewritten hook
/// samples, and no executable bit on any of them. Every file of a `git init`
/// differed from stock's.
///
/// # They live on disk, not in this file, because they are not ours
///
/// The bodies are `include_str!`d out of the repository's top-level `templates/`
/// directory rather than written inline here. That directory is the licence
/// boundary: zvcs is MIT, git is GPL-2.0-only, and these sixteen files stay
/// under git's licence however they are stored. Keeping them as files under a
/// directory carrying git's own `COPYING` (as `templates/LICENSE.GPL-2.0`) and a
/// `templates/NOTICE` states that in the one place a reader — or a licence
/// scanner — will look, which a raw string buried in a Rust source file cannot.
/// The distribution declares the pair as `license = "MIT AND GPL-2.0-only"`.
///
/// # Refreshing it
///
/// Copy `templates/description`, `templates/info/exclude` and
/// `templates/hooks/*.sample` out of the git tag being targeted into this
/// repository's `templates/`, leaving `@PERL_PATH@` in place — the substitution
/// happens at write time, so what is stored stays byte-identical to git's
/// sources rather than to one machine's install. No Rust change is needed unless
/// git adds or removes a file, which is the only thing the table below records.
///
/// # One file is version-dependent
///
/// `hooks/commit-msg.sample` is not the same file in every release —
/// v2.55.0's checks the message for an embedded diff and honours
/// `core.comment{char,string}` where 2.50.1's does neither — and
/// `hooks/fsmonitor-watchman.sample` changed its retry handling between those
/// two releases as well. The other fourteen files are byte-identical across
/// them. This port targets the newest git, so the newest bytes are the ones
/// vendored; a machine whose stock git is older will disagree about those two
/// files and about nothing else.
const DEFAULT_TEMPLATE: &[TemplateFile] = &[
    TemplateFile {
        path: "description",
        exec: false,
        body: include_str!("../../../../templates/description"),
    },
    TemplateFile {
        path: "info/exclude",
        exec: false,
        body: include_str!("../../../../templates/info/exclude"),
    },
    TemplateFile {
        path: "hooks/applypatch-msg.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/applypatch-msg.sample"),
    },
    TemplateFile {
        path: "hooks/commit-msg.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/commit-msg.sample"),
    },
    TemplateFile {
        path: "hooks/fsmonitor-watchman.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/fsmonitor-watchman.sample"),
    },
    TemplateFile {
        path: "hooks/post-update.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/post-update.sample"),
    },
    TemplateFile {
        path: "hooks/pre-applypatch.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/pre-applypatch.sample"),
    },
    TemplateFile {
        path: "hooks/pre-commit.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/pre-commit.sample"),
    },
    TemplateFile {
        path: "hooks/pre-merge-commit.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/pre-merge-commit.sample"),
    },
    TemplateFile {
        path: "hooks/pre-push.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/pre-push.sample"),
    },
    TemplateFile {
        path: "hooks/pre-rebase.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/pre-rebase.sample"),
    },
    TemplateFile {
        path: "hooks/pre-receive.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/pre-receive.sample"),
    },
    TemplateFile {
        path: "hooks/prepare-commit-msg.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/prepare-commit-msg.sample"),
    },
    TemplateFile {
        path: "hooks/push-to-checkout.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/push-to-checkout.sample"),
    },
    TemplateFile {
        path: "hooks/sendemail-validate.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/sendemail-validate.sample"),
    },
    TemplateFile {
        path: "hooks/update.sample",
        exec: true,
        body: include_str!("../../../../templates/hooks/update.sample"),
    },
];
