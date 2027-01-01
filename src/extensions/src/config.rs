//! `[zvcs]` gitconfig — the switches that make the coordination layer autonomous.
//!
//! Configure once in `.gitconfig` (or `.git/config`) and the daemon does the
//! work on a timer; nothing is run by hand:
//!
//! ```gitconfig
//! [zvcs]
//!     autoreconcile = true   ; keep every CLEAN repo (this one + submodules) at origin/main
//!     autobump      = true   ; forward-only submodule gitlink bumps
//!     interval      = 30     ; seconds between autonomous passes (default 30)
//!     replvimode    = true   ; vi keybindings in the `git zrepl` console (default emacs)
//! ```
//!
//! `replvimode` is a `git zrepl` UI setting rather than daemon behavior, but it
//! lives in the same `[zvcs]` namespace and is read via [`config_bool`] so it
//! works whether or not `zrepl` is launched inside a repository.
//!
//! # Stock-git config primitives
//!
//! The second half of this module is not about `[zvcs]` at all: it holds the
//! readers for *git's own* configuration that more than one porcelain verb needs,
//! so the same key is parsed and diagnosed the same way everywhere:
//!
//! * the value parsers — [`parse_config_ulong`] / [`parse_config_int`] (git's
//!   `git_parse_ulong`/`git_parse_int`) and [`parse_config_key`] /
//!   [`check_config_key`] (`git_config_parse_key`);
//! * the *lookup* readers, which keep the last value the way
//!   `repo_config_get_*` does: [`last_value_with_origin`],
//!   [`last_value_implicit`], [`config_ulong`], [`config_int`];
//! * the *callback* reader, [`walk_config`], which hands back every configured
//!   value in parse order with the origin each of git's two source-naming
//!   diagnostics needs ([`ValueOrigin`]). That is what the ports of
//!   `git_default_config` and the callbacks stacked on it are built from —
//!   [`crate::default_config`], [`crate::diff_config`], [`crate::status_config`],
//!   [`crate::log_config`], [`crate::cmd_config`];
//! * and [`FsyncPolicy`] (`core.fsync`, `core.fsyncMethod`,
//!   `core.fsyncObjectFiles`), which is read at the write site rather than at
//!   parse time — see [`crate::default_config`] for why.

use std::path::PathBuf;
use std::time::Duration;

/// Expand a leading `~` / `~/` to `$HOME` (git expands `~` for path-typed config
/// keys; `zvcs.crawlroots` is read as a raw string, so we do it here).
fn expand_tilde(tok: &str) -> PathBuf {
    if tok == "~" {
        if let Some(h) = std::env::var_os("HOME") {
            return PathBuf::from(h);
        }
    } else if let Some(rest) = tok.strip_prefix("~/") {
        if let Some(h) = std::env::var_os("HOME") {
            return PathBuf::from(h).join(rest);
        }
    }
    PathBuf::from(tok)
}

/// Resolved `[zvcs]` settings for a repository.
pub struct ZvcsConfig {
    /// Reconcile every clean repo (top-level + submodules) to origin/main on `interval`.
    pub autoreconcile: bool,
    /// Forward-only submodule gitlink bumps on `interval`.
    pub autobump: bool,
    /// Debounce window for coalescing watch-driven reaction bursts.
    pub interval: Duration,
    /// Roots for the repo crawler (`zvcs.crawlroots`, whitespace/comma separated).
    /// Empty means "use `$HOME`".
    pub crawlroots: Vec<PathBuf>,
    /// Crawl the configured roots for git repos in the background on daemon start
    /// (`zvcs.autocrawl`). Off by default — a whole-device scan is opt-in.
    pub autocrawl: bool,
    /// A `zvcs.hook` command to run on ref-change in any watched repo. When set,
    /// the daemon watches every indexed repo (not just the working submodules)
    /// and fires the hook per repo. `None` means no hooks.
    pub hook: Option<String>,
    /// Maintain each watched repo's cached status in the db on ref-change
    /// (`zvcs.autostatus`), so `git zstatus --all` is instant. Off by default.
    pub autostatus: bool,
    /// Watch every indexed repo and fire each repo's *own* `zvcs.hook` on
    /// ref-change (`zvcs.autohook`). This is the master switch that makes
    /// **per-repo (local) hooks** work without also setting a hook on the
    /// daemon's repo. Off by default.
    pub autohook: bool,
    /// On a commit to any indexed checkout, fast-forward every **local dup** of
    /// that repo (other checkouts with the same `origin` URL) to it, offline and
    /// in parallel — the automatic form of `git zsync`'s dup fan-out
    /// (`zvcs.autodups`). Off by default.
    pub autodups: bool,
    /// On ref-change in any watched repo, precompute the log caches for the
    /// commits that just arrived (`zvcs.precache`, on by default).
    ///
    /// Abbreviations and tree-diff tallies are pure functions of immutable
    /// objects, so they can be computed the moment a commit exists rather than
    /// the moment someone runs `log --stat`. The daemon is already awake and
    /// already knows the refs moved; doing it there is free from the user's
    /// point of view. git cannot do this at all — nothing of git is running
    /// between two commands.
    pub precache: bool,
}

impl Default for ZvcsConfig {
    /// Everything off — used when the daemon runs outside a repository but still
    /// has directory triggers to watch.
    fn default() -> Self {
        Self {
            autoreconcile: false,
            autobump: false,
            interval: Duration::from_secs(30),
            crawlroots: Vec::new(),
            autocrawl: false,
            hook: None,
            autostatus: false,
            autohook: false,
            autodups: false,
            // Nothing is watched in the default config, so there is nothing to
            // warm; the switch matters only once a watch set exists.
            precache: false,
        }
    }
}

impl ZvcsConfig {
    /// Read `[zvcs]` from the repository's merged config. Absent keys default to
    /// off; `interval` defaults to 30s and ignores non-positive values.
    pub fn load(repo: &gix::Repository) -> Self {
        let snap = repo.config_snapshot();
        let interval = snap
            .integer("zvcs.interval")
            .filter(|s| *s > 0)
            .unwrap_or(30) as u64;
        let crawlroots = snap
            .string("zvcs.crawlroots")
            .map(|s| {
                s.to_string()
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|t| !t.is_empty())
                    .map(expand_tilde)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            autoreconcile: snap.boolean("zvcs.autoreconcile").unwrap_or(false),
            autobump: snap.boolean("zvcs.autobump").unwrap_or(false),
            interval: Duration::from_secs(interval),
            crawlroots,
            autocrawl: snap.boolean("zvcs.autocrawl").unwrap_or(false),
            hook: snap
                .string("zvcs.hook")
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty()),
            autostatus: snap.boolean("zvcs.autostatus").unwrap_or(false),
            autohook: snap.boolean("zvcs.autohook").unwrap_or(false),
            autodups: snap.boolean("zvcs.autodups").unwrap_or(false),
            precache: snap.boolean("zvcs.precache").unwrap_or(true),
        }
    }

    /// Whether any autonomous (working-tree) behavior is enabled.
    pub fn any_autonomous(&self) -> bool {
        self.autoreconcile || self.autobump
    }

    /// Whether the daemon should run the watch loop at all — autonomy, hooks,
    /// status maintenance, or dup fan-out.
    pub fn should_watch(&self) -> bool {
        self.any_autonomous() || self.hooks_enabled() || self.autostatus || self.autodups
    }

    /// Whether the watcher should cover every indexed repo (not just working
    /// submodules): needed for machine-wide hooks, status, or dup fan-out.
    pub fn watch_all_repos(&self) -> bool {
        self.hooks_enabled() || self.autostatus || self.autodups
    }

    /// Whether hooks should fire: a hook set here, or the `autohook` master
    /// switch (which fires each repo's own local hook).
    pub fn hooks_enabled(&self) -> bool {
        self.hook.is_some() || self.autohook
    }
}

/// The global+system config `git config` reads outside a repository: system and
/// per-user (`~/.gitconfig`) files, with `GIT_CONFIG_*` environment overrides
/// layered on top (highest precedence). Empty (never an error) when no such
/// files exist.
///
/// This is `File::from_globals()` minus its `Source::GitInstallation` scope, and
/// with the system path derived by [`system_config_path`] rather than by
/// `Source::System.storage_location()`. Both of those locate their file by
/// running `git config -lz --show-origin --name-only`
/// (gix-path/src/env/git/mod.rs:181), and the `git` they run is the one on
/// `PATH` — which, for a shadow binary named `git`, is this process. The child
/// then reaches this same function and spawns its own child, without bound.
///
/// [`config_file_sequence`] already carries that reasoning for the early gate,
/// and [`system_config_path`] for the scope itself: `do_git_config_sequence()`
/// (config.c:1547-1613) has no installation scope at all, so dropping it is not
/// a compromise but the C behavior. This function is on the same footing — it is
/// reached by `init`, by `git config` outside a repository, and by
/// [`config_bool`] — and must obey the same no-subprocess rule.
///
/// Regression-tested by `config_file_refusals::the_early_gate_terminates_with_a_git_shim_on_path`,
/// which puts a `git` shim on `PATH` and requires `git init -q --bare` to
/// terminate.
pub fn global_config() -> gix::config::File {
    use gix::config::Source;

    let mut env = |name: &str| std::env::var_os(name);
    let mut metas: Vec<gix::config::file::Metadata> = Vec::new();
    let mut push = |path: Option<PathBuf>, source: Source, metas: &mut Vec<_>| {
        // `from_globals()` keeps a `None` path for a scope whose file is absent,
        // which `from_paths_metadata` then skips; matching that keeps the scope
        // list identical in shape to the one this replaces.
        let path = path.and_then(|p| p.is_file().then_some(p));
        metas.push(gix::config::file::Metadata {
            path,
            source,
            level: 0,
            trust: gix::sec::Trust::Full,
        });
    };
    push(system_config_path(&mut env), Source::System, &mut metas);
    for source in [Source::Git, Source::User] {
        push(source.storage_location(&mut env), source, &mut metas);
    }

    let home = gix::path::env::home_dir();
    let options = gix::config::file::init::Options {
        includes: gix::config::file::includes::Options::follow_without_conditional(home.as_deref()),
        ..Default::default()
    };
    let mut file = gix::config::File::from_paths_metadata(metas, options)
        .ok()
        .flatten()
        .unwrap_or_default();
    if let Ok(env) = gix::config::File::from_environment_overrides() {
        // `append` only errors on a malformed section header it just parsed from
        // the environment; ignore that and keep the good global read rather than
        // discarding it wholesale.
        let _ = file.append(env);
    }
    file
}

/// Read a boolean `[zvcs]` key from the current directory's config whether or
/// not it is inside a repository: the repo's merged snapshot when present, else
/// the [`global_config`] cascade. Used by verbs (e.g. `git zrepl`) that must
/// honor settings even when run outside a repo. `None` if the key is unset.
pub fn config_bool(key: &str) -> Option<bool> {
    match crate::setup::discover() {
        Ok(repo) => repo.config_snapshot().boolean(key),
        Err(_) => global_config().boolean(key).ok().flatten(),
    }
}

// ---------------------------------------------------------------------------
// Stock-git config primitives
// ---------------------------------------------------------------------------

/// git's `git_parse_ulong`, the parser behind `git_config_ulong` and hence behind
/// every byte-sized config value (`gc.maxCruftSize`, `pack.packSizeLimit`,
/// `core.bigFileThreshold`, …). Returns the value, or the reason string git's
/// `die_bad_number` prints after it: `"invalid unit"` for a value it cannot read,
/// `"out of range"` for one that overflows an `unsigned long`.
///
/// The grammar is C `strtoumax` with base 0 (`0x400` is hex, `010` is octal,
/// everything else decimal) followed by `get_unit_factor`: an optional single
/// `k`/`m`/`g` magnitude suffix, either case, with nothing after it. A leading `+`
/// is accepted and leading ASCII whitespace is skipped; a leading `-`, an empty
/// value, or any trailing junk (a stray character, a second suffix) is an invalid
/// unit. Verified one value at a time against git 2.55.0's `gc.maxcruftsize` and
/// `pack.packsizelimit` diagnostics — `1k`/`0x400`/`010`/`0k` parse, `-1`/`1.5`/
/// `1x`/``/`5 ` are invalid units, and a 24-digit value is out of range.
pub fn parse_config_ulong(raw: &str) -> Result<u64, &'static str> {
    crate::optint::config_ulong(raw).map_err(reason_text)
}

/// git's `git_parse_int`, the parser behind `git_config_int` and hence behind the
/// plain-integer config values (`core.maxTreeDepth`, `gc.auto`, …). Identical to
/// [`parse_config_ulong`] except that `strtoimax` accepts a leading `-`, so a
/// negative value is a *number* rather than an invalid unit — which is why
/// `core.maxTreeDepth=-1` rejects every tree instead of dying.
///
/// The bound is a C `int`, not an `int64_t`: `git_parse_int()` passes
/// `maximum_signed_value_of_type(int)` down to `git_parse_signed()`
/// (parse.c:92-99), so `gc.auto=3000000000` and `diff.renameLimit=5g` are
/// `out of range` and not values. `git config --type=int` is the one reader
/// that is *not* this — it is `git_config_int64()` (builtin/config.c:270-283)
/// and reaches [`crate::optint::config_int64`] instead.
pub fn parse_config_int(raw: &str) -> Result<i64, &'static str> {
    crate::optint::config_int(raw).map_err(reason_text)
}

/// The word `die_bad_number()` prints for an `errno` (config.c:1190-1191):
/// `ERANGE` is `out of range`, everything else `invalid unit`.
fn reason_text(e: crate::optint::NumError) -> &'static str {
    match e {
        crate::optint::NumError::OutOfRange => OUT_OF_RANGE,
        crate::optint::NumError::InvalidUnit => INVALID_UNIT,
    }
}

/// config.c's `iskeychar()`: the bytes a section or variable name may contain.
/// git's `isalnum` is its own ASCII-only table (`ctype.c`), not the locale's, so
/// a non-ASCII byte is never a key character no matter what `LC_CTYPE` says.
fn is_key_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-'
}

/// Port of config.c's `git_config_parse_key()`: sanity-check `key` and return it
/// canonicalized — section and variable name lower-cased, the extended basename
/// (the `[section "Sub Section"]` part between the first and last dot) left
/// exactly as typed.
///
/// The error strings are git's own `error()` text, printed by the caller as
/// `error: <text>` before it dies with `unable to parse command-line config`:
///
/// * `key does not contain a section: <key>` — no dot, or a leading one
///   (`last_dot == NULL || last_dot == key`).
/// * `key does not contain variable name: <key>` — a trailing dot (`!last_dot[1]`).
/// * `invalid key: <key>` — a byte outside [`is_key_char`] in the section or the
///   variable name, or a variable name whose first byte is not a letter.
/// * `invalid key (newline): <key>` — a newline inside the extended basename,
///   which is the one byte git rejects there.
pub fn parse_config_key(key: &str) -> Result<String, String> {
    let bytes = key.as_bytes();
    // `strrchr(key, '.')`, then git's `last_dot == NULL || last_dot == key`.
    let Some(baselen) = bytes.iter().rposition(|&c| c == b'.').filter(|&i| i != 0) else {
        return Err(format!("key does not contain a section: {key}"));
    };
    // `!last_dot[1]`: the dot is the last byte, so there is no variable name.
    if baselen + 1 >= bytes.len() {
        return Err(format!("key does not contain variable name: {key}"));
    }

    let mut canonical = Vec::with_capacity(bytes.len());
    let mut dot = false;
    for (i, &raw) in bytes.iter().enumerate() {
        let mut c = raw;
        if c == b'.' {
            dot = true;
        }
        // Everything before the first dot is the section and everything after
        // the last is the variable name; both are validated and lower-cased.
        // What lies between is the extended basename, left untouched.
        if !dot || i > baselen {
            if !is_key_char(c) || (i == baselen + 1 && !c.is_ascii_alphabetic()) {
                return Err(format!("invalid key: {key}"));
            }
            c = c.to_ascii_lowercase();
        } else if c == b'\n' {
            return Err(format!("invalid key (newline): {key}"));
        }
        canonical.push(c);
    }
    Ok(String::from_utf8_lossy(&canonical).into_owned())
}

/// The check config.c's `config_parse_pair()` runs over a `-c`/`--config-env`
/// key before [`parse_config_key`]: an empty key is its own diagnostic.
///
/// Returns `Ok(())` for a key git would accept, or the `error()` text it prints
/// for one it would not.
pub fn check_config_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("empty config key".to_string());
    }
    parse_config_key(key).map(|_| ())
}

/// The reason string git's `die_bad_number` prints for a value it cannot read.
const INVALID_UNIT: &str = "invalid unit";
/// The reason string git's `die_bad_number` prints for a value that overflows.
const OUT_OF_RANGE: &str = "out of range";

/// The last value configured for the dotted `<section>.<key>` anywhere in the
/// merged config, paired with git's origin clause for the diagnostic it prints
/// when the value is unreadable.
///
/// The merged config is walked in order and the last match kept, reproducing git's
/// last-value-wins, and the winning value's source is carried so a rejection can
/// name it exactly as `git_config_ulong` does: a file-backed value adds
/// ` in file <path>` (git renders the repository config as `.git/config`, so the
/// leading `./` gitoxide reports is trimmed), while a value from `-c`/environment
/// adds nothing — matching git 2.55.0's output for both sources.
///
/// Only the sub-section-less form is understood, which is all any of the keys read
/// through here have; a `key` containing no `.` yields `None`.
pub fn last_value_with_origin(repo: &gix::Repository, key: &str) -> Option<(String, String)> {
    key.split_once('.')?;
    let last = last_occurrence(repo, key)?;
    let origin = match &last.path {
        Some(p) => format!(" in file {}", shown_path(p)),
        None => String::new(),
    };
    Some((last.value.unwrap_or_default(), origin))
}

/// The last occurrence of the dotted `key` in [`ordered_occurrences`] order —
/// git's last-value-wins over the same sequence the callback walk sees, so a
/// `-c` value is the bytes typed rather than gitoxide's re-parse of them.
fn last_occurrence(repo: &gix::Repository, key: &str) -> Option<Occurrence> {
    let wanted = normalize_key(key);
    ordered_occurrences(repo).into_iter().rev().find(|o| o.key == wanted)
}

/// The last value configured for the dotted `<section>.<key>`, distinguishing a
/// key gitoxide reports as having **no** value from one whose value is empty.
///
/// `None` for a key that is not set anywhere, `Some(None)` for the valueless form,
/// `Some(Some(v))` for a value. [`last_value_with_origin`] flattens the first two
/// together, which is right for the numeric readers (they treat both as
/// unreadable) and wrong for a reader that has to tell git's `NULL` value from
/// git's `""` — `git_config_bool(var, NULL)` is *true* (`parse.c:168-169`) while
/// `git_config_bool(var, "")` is false, and `git_config_string(var, NULL)` is
/// `config_error_nonbool` while `""` is an empty string.
///
/// # How the distinction survives the parser
///
/// gitoxide's parser emits an empty `Event::Value` for a key with no `=`
/// (`gix-config/src/parse/from_bytes/mod.rs:294-303`), so the raw event stream
/// looks the same for both spellings — but it is the event's *position* that
/// carries the difference, and `key_and_value_range_by_in`
/// (`gix-config/src/file/section/body.rs:182-217`) reads it: a `Value` sitting
/// directly after the name event is the valueless form and reports no value at
/// all. That is what `value_implicit()` returns and what this function forwards.
/// The plainer `values()` accessor does not — it renders the same occurrence as
/// an empty string — so a reader that needs the distinction has to come through
/// here.
///
/// Only the **last** occurrence of a name within one section is classified this
/// way; earlier repeats of the same name are only reachable through `values()`.
pub fn last_value_implicit(repo: &gix::Repository, key: &str) -> Option<Option<String>> {
    key.split_once('.')?;
    last_occurrence(repo, key).map(|o| o.value)
}

/// git's `git_config_ulong` for the dotted `key`: `Ok(None)` when unset,
/// `Ok(Some(v))` for a value git can read, and `Err(<message>)` carrying the exact
/// `fatal:` line git dies with otherwise — `bad numeric config value '<raw>' for
/// '<key>'<origin>: <reason>`, with the key lowercased the way git's config reader
/// has already normalised it by the time `die_bad_number` sees it.
///
/// Callers print the message and exit 128, which is what `die()` does.
pub fn config_ulong(repo: &gix::Repository, key: &str) -> Result<Option<u64>, String> {
    let Some((raw, origin)) = last_value_with_origin(repo, key) else {
        return Ok(None);
    };
    match parse_config_ulong(&raw) {
        Ok(v) => Ok(Some(v)),
        Err(reason) => Err(bad_number(&raw, key, &origin, reason)),
    }
}

/// git's `git_config_int` for the dotted `key`, the signed counterpart of
/// [`config_ulong`] with the same `Err` contract.
pub fn config_int(repo: &gix::Repository, key: &str) -> Result<Option<i64>, String> {
    config_int_named(repo, key, &key.to_lowercase())
}

/// [`config_int`] for the callers whose diagnostic does **not** lower-case the key.
///
/// `die_bad_number()` prints whatever string its caller passed as the variable
/// name, and that string is a literal in the C source rather than the normalised
/// key the parser produced. Most of them are written lowercase, so lower-casing is
/// the right default — but not all: `parallel-checkout.c:60,65` spell
/// `checkout.workers` and `checkout.thresholdForParallelism` in camelCase, and git
/// 2.55.0 reports them that way verbatim:
///
/// ```text
/// fatal: bad numeric config value 'bogus' for 'checkout.thresholdForParallelism': invalid unit
/// ```
///
/// `key` is what is looked up (case-insensitively, as always); `reported_as` is
/// what the message says.
pub fn config_int_named(
    repo: &gix::Repository,
    key: &str,
    reported_as: &str,
) -> Result<Option<i64>, String> {
    let Some((raw, origin)) = last_value_with_origin(repo, key) else {
        return Ok(None);
    };
    match parse_config_int(&raw) {
        Ok(v) => Ok(Some(v)),
        Err(reason) => Err(format!(
            "bad numeric config value '{raw}' for '{reported_as}'{origin}: {reason}"
        )),
    }
}

/// [`config_int`] for a reader that may run outside a repository:
/// `repo_config_get_int(the_repository, …)` with no repository found reads the
/// system/global cascade and the command line only.
pub fn config_int_gently(repo: Option<&gix::Repository>, key: &str) -> Result<Option<i64>, String> {
    let wanted = normalize_key(key);
    let Some(last) = occurrences_for(repo).into_iter().rev().find(|o| o.key == wanted) else {
        return Ok(None);
    };
    let origin = match &last.path {
        Some(p) => format!(" in file {}", shown_path(p)),
        None => String::new(),
    };
    let raw = last.value.unwrap_or_default();
    parse_config_int(&raw)
        .map(Some)
        .map_err(|reason| format!("bad numeric config value '{raw}' for '{wanted}'{origin}: {reason}"))
}

/// git's `die_bad_number` message, minus the `fatal: ` prefix the caller adds.
/// The key is lowercased because git's config reader has already normalised it by
/// the time the number is parsed.
fn bad_number(raw: &str, key: &str, origin: &str, reason: &str) -> String {
    format!(
        "bad numeric config value '{raw}' for '{}'{origin}: {reason}",
        key.to_lowercase()
    )
}

/// The index-write options `repo`'s configuration asks for.
///
/// Two keys land here, both verified against git 2.55.0 by looking at the bytes
/// of the index it produced:
///
/// * `index.recordEndOfIndexEntries` — whether to append the `EOIE` extension.
///   git's documented default is "true if `index.threads` has been explicitly
///   enabled, false otherwise", and "enabled" means a threads value that is not
///   `1`/`false`: `index.threads` of `0`, `true`, `2` and `4` each produce an
///   `EOIE`, while `1`, `false` and an unset value do not.
/// * `index.skipHash` — whether to zero the index's trailing checksum instead of
///   computing it. Its *default* is not a constant: `feature.manyFiles=true`
///   flips it on (`repo-settings.c:59-63`, then `:79`, which passes the cascaded
///   value in as this key's fallback), so the trailer of an index written under
///   `feature.manyFiles` is twenty zero bytes with no `index.skipHash` set
///   anywhere. That cascade is resolved by [`crate::repo_settings::RepoSettings`],
///   which also validates the two `feature.*` booleans the way git does.
///
/// Note that `EOIE` is only ever appended when some *other* extension was
/// written, since it exists to record where the extensions begin; an index
/// carrying neither a tree-cache nor the sparse marker has none either way.
pub fn index_write_options(repo: &gix::Repository) -> gix::index::write::Options {
    use gix::bstr::ByteSlice as _;

    let snap = repo.config_snapshot();
    // `git_config_get_index_threads`: `true` means "one per core" (0), `false`
    // means "one thread" (1), and anything else is the literal count.
    let threads_enabled = snap
        .string("index.threads")
        .and_then(|v| v.to_str().ok().map(str::to_owned))
        .map(|v| match v.as_str() {
            "true" | "yes" | "on" => true,
            "false" | "no" | "off" | "" => false,
            other => other.trim().parse::<i64>().map(|n| n != 1).unwrap_or(false),
        })
        .unwrap_or(false);
    let end_of_index_entry = snap
        .boolean("index.recordEndOfIndexEntries")
        .unwrap_or(threads_enabled);

    gix::index::write::Options {
        // `do_write_index()` only chooses a version for a state that has none;
        // an index read off disk and rewritten keeps its own. The commands that
        // build a state from scratch say so with [`index_write_options_fresh`].
        version: None,
        extensions: gix::index::write::Extensions::Given {
            // The tree-cache is written whenever the caller left one in place;
            // only `EOIE` is under config control here.
            tree_cache: true,
            end_of_index_entry,
        },
        // `index.skipHash` over the `feature.manyFiles` cascade. A repository whose
        // settings block cannot be resolved has already been refused by the
        // dispatcher's gate for every verb that writes an index, so an `Err` here
        // can only come from a verb outside that list; fall back to git's
        // unconfigured default rather than fail an index write over it.
        skip_hash: crate::repo_settings::RepoSettings::load(repo)
            .map(|s| s.index_skip_hash)
            .unwrap_or(false),
    }
}

/// [`index_write_options`] for an index state git would have built from scratch,
/// so the version has to be chosen rather than carried over.
///
/// `unpack_trees()` hands `do_write_index()` a result state whose `version` is
/// zero whenever the command never read the index it replaces — plain
/// `read-tree <tree-ish>` and `read-tree --empty` are exactly that, while
/// `--reset` / `-m` / `--prefix` read the index first (builtin/read-tree.c:236)
/// and so carry its version through. Only the zero case reaches
/// [`index_format_default`].
pub fn index_write_options_fresh(repo: &gix::Repository) -> gix::index::write::Options {
    gix::index::write::Options {
        version: Some(index_format_default(repo)),
        ..index_write_options(repo)
    }
}

/// `git_config_get_split_index()`: `core.splitIndex` as `tweak_split_index()`
/// (read-cache.c:1932-1946) reads it — `None` for unset or unparseable, which is the
/// `case -1: /* unset: do nothing */` that leaves an index in whatever shape it was read.
pub fn split_index(repo: &gix::Repository) -> Option<bool> {
    repo.config_snapshot().boolean("core.splitIndex")
}

/// `git_config_get_max_percent_split_change()`: `splitIndex.maxPercentChange` as
/// `too_many_not_shared_entries()` (read-cache.c:3283) reads it.
///
/// git rejects a value outside `0..=100` with a warning and falls back to the default,
/// which is what `None` asks for here.
pub fn split_index_max_percent_change(repo: &gix::Repository) -> Option<u32> {
    let value = repo.config_snapshot().integer("splitIndex.maxPercentChange")?;
    u32::try_from(value).ok().filter(|v| *v <= 100)
}

/// `INDEX_FORMAT_LB` / `INDEX_FORMAT_UB` / `INDEX_FORMAT_DEFAULT`
/// (`read-cache.h:9-11`): the supported range, and the version git falls back to
/// when a request lands outside it.
const INDEX_FORMAT_LB: i64 = 2;
const INDEX_FORMAT_UB: i64 = 4;
const INDEX_FORMAT_DEFAULT: i64 = 3;

/// `get_index_format_default()` (read-cache.c:2830-2861): the version git writes
/// for a state that carries none of its own.
///
/// ```c
/// char *envversion = getenv("GIT_INDEX_VERSION");
/// unsigned int version = INDEX_FORMAT_DEFAULT;
///
/// if (!envversion) {
///         prepare_repo_settings(r);
///         if (r->settings.index_version >= 0)
///                 version = r->settings.index_version;
///         if (version < INDEX_FORMAT_LB || INDEX_FORMAT_UB < version) {
///                 warning(_("index.version set, but the value is invalid.\n"
///                           "Using version %i"), INDEX_FORMAT_DEFAULT);
///                 return INDEX_FORMAT_DEFAULT;
///         }
///         return version;
/// }
///
/// version = strtoul(envversion, &endp, 10);
/// if (*endp || version < INDEX_FORMAT_LB || INDEX_FORMAT_UB < version) {
///         warning(_("GIT_INDEX_VERSION set, but the value is invalid.\n"
///                   "Using version %i"), INDEX_FORMAT_DEFAULT);
///         return INDEX_FORMAT_DEFAULT;
/// }
/// return version;
/// ```
///
/// Two things follow from the shape of that function and are reproduced here:
/// the environment variable is consulted *instead of* the configuration rather
/// than before it — a `GIT_INDEX_VERSION` that is set decides the answer even
/// when it is nonsense — and version 3 is what an invalid request lands on,
/// which the writer then demotes to 2 unless an entry needs the extended flags.
///
/// `r->settings.index_version` is `-1` until `feature.manyFiles` sets it to 4
/// (`repo-settings.c:59`) and `index.version` overrides whatever it holds.
pub fn index_format_default(repo: &gix::Repository) -> gix::index::Version {
    let version = match std::env::var("GIT_INDEX_VERSION") {
        Ok(raw) => match raw.parse::<i64>() {
            Ok(n) if (INDEX_FORMAT_LB..=INDEX_FORMAT_UB).contains(&n) => n,
            _ => {
                eprintln!(
                    "warning: GIT_INDEX_VERSION set, but the value is invalid.\nUsing version {INDEX_FORMAT_DEFAULT}"
                );
                INDEX_FORMAT_DEFAULT
            }
        },
        Err(_) => {
            // `r->settings.index_version`, which is where git has already
            // resolved the `feature.manyFiles` cascade against an explicit
            // `index.version` — see [`crate::repo_settings::RepoSettings`],
            // which quotes the C that resolves the two. A value git would have
            // died on has stopped the command in the dispatcher's settings gate,
            // so an unreadable settings block here can only mean the key is
            // absent.
            let configured = crate::repo_settings::RepoSettings::load(repo)
                .ok()
                .and_then(|s| s.index_version);
            match configured {
                None => INDEX_FORMAT_DEFAULT,
                Some(n) if (INDEX_FORMAT_LB..=INDEX_FORMAT_UB).contains(&n) => n,
                Some(_) => {
                    eprintln!(
                        "warning: index.version set, but the value is invalid.\nUsing version {INDEX_FORMAT_DEFAULT}"
                    );
                    INDEX_FORMAT_DEFAULT
                }
            }
        }
    };
    index_version(version)
}

/// One of git's three index versions as `gix` spells it. Anything outside the
/// supported range has already been mapped onto [`INDEX_FORMAT_DEFAULT`].
pub fn index_version(version: i64) -> gix::index::Version {
    match version {
        2 => gix::index::Version::V2,
        4 => gix::index::Version::V4,
        _ => gix::index::Version::V3,
    }
}

/// `add_patterns_from_file()` (dir.c:1013), the `core.excludesFile` half of
/// `setup_standard_excludes()`:
///
/// ```c
/// void add_patterns_from_file(struct dir_struct *dir, const char *fname)
/// {
///         if (add_patterns(fname, "", 0, &dir->exclude_list_group[EXC_FILE].pl[0],
///                          NULL, 0, NULL) < 0)
///                 die(_("cannot use %s as an exclude file"), fname);
/// }
/// ```
///
/// `add_patterns()` answers `-1` for a path it cannot read, and a *missing* file
/// is not one of those: `warn_on_fopen_errors()` stays silent for `ENOENT` and
/// git carries on with no exclude file at all. A **directory** is one — the
/// `open()` succeeds and the read does not — which is why
/// `git -c core.excludesFile=<dir> status` dies before it prints a line, with no
/// `--ignored` needed to provoke it.
///
/// Returns the `fatal:` line to print, or `None` when the exclude file is usable
/// (or absent). The path is named as `git_config_pathname()` leaves it in
/// `fname`: a relative path as configured, and a `~/` path expanded against
/// `$HOME` (and `~user/`, `%(prefix)/`) by `interpolate_path()` (path.c:698-737),
/// which is what stock prints.
pub fn excludes_file_fatal(repo: &gix::Repository) -> Option<String> {
    use gix::bstr::ByteSlice;
    let snapshot = repo.config_snapshot();
    let raw = snapshot.string("core.excludesFile")?;
    let shown = raw.to_str_lossy().into_owned();
    if shown.is_empty() {
        return None;
    }
    let path = crate::setup::interpolate_path(&shown)
        .unwrap_or_else(|| gix::path::from_bstr(gix::bstr::BStr::new(&raw)).into_owned());
    let shown = path.to_string_lossy().into_owned();
    match std::fs::read(&path) {
        Ok(_) => None,
        // `ENOENT` is git's silent case: no exclude file, no diagnostic.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(format!("cannot use {shown} as an exclude file")),
    }
}

/// One repository component that `core.fsync` can harden, as named in
/// `git-config(1)`. The aggregates (`objects`, `derived-metadata`, `committed`,
/// `added`, `all`) expand into sets of these.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum FsyncComponent {
    /// `loose-object` — objects added to the repo in loose-object form.
    LooseObject,
    /// `pack` — objects added to the repo in packfile form.
    Pack,
    /// `pack-metadata` — packfile bitmaps and indexes (and the `.rev`/`.mtimes`
    /// sidecars written beside them).
    PackMetadata,
    /// `commit-graph` — the commit-graph file.
    CommitGraph,
    /// `index` — the index, when it is modified.
    Index,
    /// `reference` — references modified in the repo.
    Reference,
}

impl FsyncComponent {
    /// The single bit this component occupies in a [`FsyncPolicy`]'s set.
    const fn bit(self) -> u8 {
        match self {
            Self::LooseObject => 1 << 0,
            Self::Pack => 1 << 1,
            Self::PackMetadata => 1 << 2,
            Self::CommitGraph => 1 << 3,
            Self::Index => 1 << 4,
            Self::Reference => 1 << 5,
        }
    }
}

/// `FSYNC_COMPONENT_OBJECT_MAP` (write-or-die.h:24): no writer here produces
/// one, but `all` names it, so it keeps its bit.
const FSYNC_OBJECT_MAP: u8 = 1 << 6;
/// `FSYNC_COMPONENTS_OBJECTS` (write-or-die.h:27-28).
const FSYNC_OBJECTS: u8 = FsyncComponent::LooseObject.bit() | FsyncComponent::Pack.bit();
/// `FSYNC_COMPONENTS_DERIVED_METADATA` (write-or-die.h:30-31).
const FSYNC_DERIVED_METADATA: u8 = FsyncComponent::PackMetadata.bit() | FsyncComponent::CommitGraph.bit();
/// `FSYNC_COMPONENTS_COMMITTED` (write-or-die.h:37-38): the objects and the refs
/// that name them.
const FSYNC_COMMITTED: u8 = FSYNC_OBJECTS | FsyncComponent::Reference.bit();
/// `FSYNC_COMPONENTS_ADDED` (write-or-die.h:40-41).
const FSYNC_ADDED: u8 = FSYNC_COMMITTED | FsyncComponent::Index.bit();
/// `FSYNC_COMPONENTS_ALL` (write-or-die.h:43-49).
const FSYNC_ALL: u8 = FSYNC_OBJECTS | FSYNC_DERIVED_METADATA | FsyncComponent::Index.bit()
    | FsyncComponent::Reference.bit() | FSYNC_OBJECT_MAP;
/// `FSYNC_COMPONENTS_PLATFORM_DEFAULT`, which is `FSYNC_COMPONENTS_DEFAULT` off
/// Windows (write-or-die.h:33-35, :51-52): objects and derived metadata, less the
/// loose objects.
const FSYNC_DEFAULT: u8 = (FSYNC_OBJECTS | FSYNC_DERIVED_METADATA) & !FsyncComponent::LooseObject.bit();

/// `fsync_component_names[]` (environment.c:220-235), in its order.
const FSYNC_COMPONENT_NAMES: &[(&str, u8)] = &[
    ("loose-object", FsyncComponent::LooseObject.bit()),
    ("pack", FsyncComponent::Pack.bit()),
    ("pack-metadata", FsyncComponent::PackMetadata.bit()),
    ("commit-graph", FsyncComponent::CommitGraph.bit()),
    ("index", FsyncComponent::Index.bit()),
    ("objects", FSYNC_OBJECTS),
    ("reference", FsyncComponent::Reference.bit()),
    ("derived-metadata", FSYNC_DERIVED_METADATA),
    ("committed", FSYNC_COMMITTED),
    ("added", FSYNC_ADDED),
    ("all", FSYNC_ALL),
];

/// How `core.fsyncMethod` says a hardened file should be flushed.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum FsyncMethod {
    /// `fsync` — the `fsync()` system call or the platform equivalent. On macOS
    /// the platform equivalent of a *durable* flush is `fcntl(F_FULLFSYNC)`,
    /// which is what git issues there and what [`FsyncPolicy::harden`] issues too.
    Fsync,
    /// `writeout-only` — a pagecache writeback request without waiting for the
    /// disk cache to flush (`fcntl(F_BARRIERFSYNC)` on macOS, `fdatasync()`
    /// elsewhere). git documents this as the default on macOS.
    WriteoutOnly,
    /// `batch` — writeout-only flushes staged behind a single full fsync at the
    /// end. git documents this as applying to loose object files only, with
    /// everything else hardened "as if `fsync` was specified"; nothing here writes
    /// loose objects in a batch, so it behaves as [`FsyncMethod::Fsync`].
    Batch,
}

/// The resolved `core.fsync` / `core.fsyncMethod` hardening policy: which
/// components get flushed, and how.
///
/// Reproduced from `git-config(1)`'s `core.fsync` entry (git 2.55.0), including
/// its two diagnostics, both verified byte-for-byte:
///
/// ```text
/// $ git -c core.fsync=bogus write-tree
/// warning: ignoring unknown core.fsync component 'bogus'
/// $ git -c core.fsyncMethod=bogus write-tree
/// warning: ignoring unknown core.fsyncMethod value 'bogus'
/// ```
///
/// Both are warnings: an unreadable component or method is dropped and the run
/// continues. `core.fsyncObjectFiles` is handled by [`FsyncPolicy::load`] too,
/// since git reads it in the same place.
#[derive(Copy, Clone, Debug)]
pub struct FsyncPolicy {
    /// The set of [`FsyncComponent`] bits to harden.
    components: u8,
    /// How to harden them.
    method: FsyncMethod,
}

impl Default for FsyncPolicy {
    /// The platform default: `committed,-loose-object` hardened with the method
    /// git defaults to on this platform (`writeout-only` on macOS, `fsync`
    /// elsewhere).
    fn default() -> Self {
        Self {
            components: FSYNC_DEFAULT,
            method: if cfg!(target_os = "macos") {
                FsyncMethod::WriteoutOnly
            } else {
                FsyncMethod::Fsync
            },
        }
    }
}

impl FsyncPolicy {
    /// Read `core.fsync`, `core.fsyncMethod` and `core.fsyncObjectFiles` from
    /// `repo`, warning on stderr exactly as git does for each unreadable piece.
    ///
    /// `Err(<message>)` carries the one `fatal:` line git dies with here — a
    /// `core.fsyncObjectFiles` value that is not a boolean — for the caller to
    /// print before exiting 128.
    pub fn load(repo: &gix::Repository) -> Result<Self, String> {
        let mut policy = Self::default();
        let snap = repo.config_snapshot();
        // A verb whose configuration went through `git_default_config()` has
        // printed these diagnostics at parse time already, where git prints them.
        let warn = !crate::default_config::walked();

        // `core.fsync` is parsed afresh from the platform default by every
        // occurrence (environment.c:475-480), so only the last one matters.
        if let Some((raw, _)) = last_value_with_origin(repo, "core.fsync") {
            policy.components = parse_fsync_components(&raw, warn);
        }

        // Deprecated, but still read: git warns whenever it is set at all, and
        // then dies if the value is not a boolean. It is a separate switch, not a
        // component: `close_loose_object()` (object-file.c:578-595) fsyncs a loose
        // object when it is on and otherwise asks the component set, so `false`
        // takes nothing away.
        if let Some((raw, origin)) = last_value_with_origin(repo, "core.fsyncObjectFiles") {
            if warn && crate::default_config::first_fsync_object_files() {
                eprintln!("warning: core.fsyncObjectFiles is deprecated; use core.fsync instead");
            }
            match snap.boolean("core.fsyncObjectFiles") {
                Some(true) => policy.components |= FsyncComponent::LooseObject.bit(),
                Some(false) => {}
                None => {
                    return Err(format!(
                        "bad boolean config value '{raw}' for 'core.fsyncobjectfiles'{origin}"
                    ))
                }
            }
        }

        if let Some((raw, _)) = last_value_with_origin(repo, "core.fsyncMethod") {
            match raw.as_str() {
                "fsync" => policy.method = FsyncMethod::Fsync,
                "writeout-only" => policy.method = FsyncMethod::WriteoutOnly,
                "batch" => policy.method = FsyncMethod::Batch,
                other if warn => eprintln!("warning: ignoring unknown core.fsyncMethod value '{other}'"),
                _ => {}
            }
        }

        Ok(policy)
    }

    /// Whether `component` is in the hardened set.
    pub fn hardens(&self, component: FsyncComponent) -> bool {
        self.components & component.bit() != 0
    }

    /// Flush `file` if `component` is hardened, using the configured method.
    ///
    /// Errors are deliberately swallowed the way git's `fsync_or_die` cannot be:
    /// a filesystem that rejects the flush (a `tmpfs`, a network mount) must not
    /// turn a successful write into a failure, so the durability guarantee is
    /// best-effort and the write itself still stands.
    pub fn harden(&self, component: FsyncComponent, file: &std::fs::File) {
        if !self.hardens(component) {
            return;
        }
        match self.method {
            // `batch` applies to loose objects only; everything else is hardened
            // "as if fsync was specified", and nothing here batches.
            FsyncMethod::Fsync | FsyncMethod::Batch => full_fsync(file),
            FsyncMethod::WriteoutOnly => writeout_only(file),
        }
    }

    /// [`FsyncPolicy::harden`] for a file named by path — the shape every writer
    /// that closes its handle before this point (a pack, an index) needs.
    pub fn harden_path(&self, component: FsyncComponent, path: &std::path::Path) {
        if !self.hardens(component) {
            return;
        }
        if let Ok(file) = std::fs::File::open(path) {
            self.harden(component, &file);
        }
    }
}

/// `parse_fsync_components()` (environment.c:237-290), warnings included when
/// `warn` is set.
///
/// ```c
/// string = string + strspn(string, ", \t\n\r");
/// ep = strchrnul(string, ',');
/// len = ep - string;
/// if (!strcmp(string, "none")) { current = FSYNC_COMPONENT_NONE; goto next_name; }
/// if (*string == '-') { negated = 1; string++; len--;
///         if (!len) warning(_("invalid value for variable %s"), var); }
/// if (!len) break;
/// for (…) if (!strncmp(n->name, string, len)) { found = 1; … }
/// if (!found) warning(_("ignoring unknown core.fsync component '%s'"), component);
/// …
/// return (current & ~negative) | positive;
/// ```
///
/// Only a comma ends a name — `bogus index` is one unknown name — and a name is
/// matched as a prefix of every table entry, so `ind` is `index` and `pack` is
/// both `pack` and `pack-metadata`. `none` is recognised only as the *whole rest*
/// of the value, and clears the platform default, never what a positive name
/// added: `objects,none` keeps `objects`, and `none,objects` warns about `none`.
/// A negation only ever subtracts from the platform default for the same reason.
pub(crate) fn parse_fsync_components(raw: &str, warn: bool) -> u8 {
    let mut current = FSYNC_DEFAULT;
    let (mut positive, mut negative) = (0u8, 0u8);
    let mut rest = raw;
    loop {
        rest = rest.trim_start_matches([',', ' ', '\t', '\n', '\r']);
        let end = rest.find(',').unwrap_or(rest.len());
        let (mut name, next) = rest.split_at(end);
        if rest == "none" {
            current = 0;
        } else {
            let negated = name.starts_with('-');
            if negated {
                name = &name[1..];
                if name.is_empty() && warn {
                    eprintln!("warning: invalid value for variable core.fsync");
                }
            }
            if name.is_empty() {
                break;
            }
            let mut found = false;
            for &(_, bits) in FSYNC_COMPONENT_NAMES.iter().filter(|(full, _)| full.starts_with(name)) {
                found = true;
                match negated {
                    true => negative |= bits,
                    false => positive |= bits,
                }
            }
            if !found && warn {
                eprintln!("warning: ignoring unknown core.fsync component '{name}'");
            }
        }
        rest = next;
    }
    (current & !negative) | positive
}

/// A durable flush: `fcntl(F_FULLFSYNC)` on macOS, where plain `fsync()` only
/// reaches the drive's write cache, and `fsync()` everywhere else.
fn full_fsync(file: &std::fs::File) {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: `fcntl` with `F_FULLFSYNC` takes no argument beyond the
        // descriptor, and the descriptor is owned by the borrowed `File`.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } == 0 {
            return;
        }
        // Not every filesystem implements it; git falls back to `fsync()`.
    }
    let _ = file.sync_all();
}

/// A writeout-only flush: `fcntl(F_BARRIERFSYNC)` on macOS, which orders the
/// write against later ones without waiting for the disk cache, and `fdatasync()`
/// elsewhere (`File::sync_data`).
fn writeout_only(file: &std::fs::File) {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        /// `F_BARRIERFSYNC` from `<sys/fcntl.h>`; the `libc` crate does not
        /// export it, and its value is part of the macOS kernel ABI.
        const F_BARRIERFSYNC: libc::c_int = 85;
        // SAFETY: as in `full_fsync` — a no-argument `fcntl` on a borrowed fd.
        if unsafe { libc::fcntl(file.as_raw_fd(), F_BARRIERFSYNC) } == 0 {
            return;
        }
    }
    let _ = file.sync_data();
}

#[cfg(test)]
mod stock_config_tests {
    use super::*;

    /// git's `git_parse_ulong` grammar, one value at a time against the
    /// diagnostics git 2.55.0 prints for `gc.maxcruftsize`.
    #[test]
    fn config_ulong_grammar_matches_git() {
        assert_eq!(parse_config_ulong("1k"), Ok(1024));
        assert_eq!(parse_config_ulong("0x400"), Ok(1024));
        assert_eq!(parse_config_ulong("010"), Ok(8));
        assert_eq!(parse_config_ulong("0k"), Ok(0));
        assert_eq!(parse_config_ulong("2m"), Ok(2 * 1024 * 1024));
        assert_eq!(parse_config_ulong("-1"), Err("invalid unit"));
        assert_eq!(parse_config_ulong("1.5"), Err("invalid unit"));
        assert_eq!(parse_config_ulong("1x"), Err("invalid unit"));
        assert_eq!(parse_config_ulong(""), Err("invalid unit"));
        assert_eq!(parse_config_ulong("5 "), Err("invalid unit"));
        assert_eq!(parse_config_ulong(&"9".repeat(24)), Err("out of range"));
    }

    /// The signed parser differs from the unsigned one in exactly one place: a
    /// leading `-` is a sign, not junk. `core.maxTreeDepth=-1` depends on it —
    /// git accepts the value and then rejects every tree with it.
    #[test]
    fn config_int_accepts_the_negatives_ulong_rejects() {
        assert_eq!(parse_config_int("-1"), Ok(-1));
        assert_eq!(parse_config_int("-1k"), Ok(-1024));
        assert_eq!(parse_config_int("2048"), Ok(2048));
        assert_eq!(parse_config_int("abc"), Err("invalid unit"));
        assert_eq!(parse_config_int(&"9".repeat(24)), Err("out of range"));
    }

    /// `parse_fsync_components()` (environment.c:237-290) and the component sets
    /// of write-or-die.h:18-52. The warnings this parse prints are measured
    /// against stock git 2.55.0 in `tests/config_parity_fsync_components.rs`; the
    /// bits themselves are only visible as durability, so they are pinned to the
    /// C here.
    #[test]
    fn fsync_components_follow_parse_fsync_components() {
        let bit = |c: FsyncComponent| c.bit();
        let (loose, pack, index) = (bit(FsyncComponent::LooseObject), bit(FsyncComponent::Pack), bit(FsyncComponent::Index));
        let reference = bit(FsyncComponent::Reference);

        // `(objects | derived-metadata) & ~loose-object`: pack, pack metadata and
        // the commit graph — not the index, not the refs.
        assert_eq!(FSYNC_DEFAULT, pack | bit(FsyncComponent::PackMetadata) | bit(FsyncComponent::CommitGraph));
        assert_eq!(FSYNC_COMMITTED, loose | pack | reference);

        assert_eq!(parse_fsync_components("", false), FSYNC_DEFAULT);
        assert_eq!(parse_fsync_components("index", false), FSYNC_DEFAULT | index);
        // A prefix names every entry it starts: `pack` is `pack` and `pack-metadata`.
        assert_eq!(parse_fsync_components("-pack", false), bit(FsyncComponent::CommitGraph));
        assert_eq!(parse_fsync_components("ind", false), FSYNC_DEFAULT | index);
        // `none` clears the default only when it is the whole rest of the value,
        // and never what a positive name added.
        assert_eq!(parse_fsync_components("none", false), 0);
        assert_eq!(parse_fsync_components("objects,none", false), FSYNC_OBJECTS);
        assert_eq!(parse_fsync_components("none,index", false), FSYNC_DEFAULT | index);
        // Positives win over negatives whatever the order.
        assert_eq!(parse_fsync_components("all,-loose-object", false), FSYNC_ALL);
        assert_eq!(parse_fsync_components("-loose-object,all", false), FSYNC_ALL);
        // Only a comma separates names.
        assert_eq!(parse_fsync_components("bogus index", false), FSYNC_DEFAULT);
        assert_eq!(parse_fsync_components(" ,bogus,index", false), FSYNC_DEFAULT | index);
    }
}

// ---------------------------------------------------------------------------
// The config callback walk: every occurrence, in parse order, with its origin
// ---------------------------------------------------------------------------

/// Where one configured value came from, in the terms `git_die_config_linenr()`
/// (config.c:2552-2559) reasons about.
///
/// ```c
/// NORETURN
/// void git_die_config_linenr(const char *key, const char *filename, int linenr)
/// {
///         if (!filename)
///                 die(_("unable to parse '%s' from command-line config"), key);
///         else
///                 die(_("bad config variable '%s' in file '%s' at line %d"),
///                     key, filename, linenr);
/// }
/// ```
///
/// The branch is on `kvi->filename` being `NULL`, which is exactly the
/// `CONFIG_ORIGIN_CMDLINE` case: `-c`, `--config-env`, `GIT_CONFIG_PARAMETERS`
/// and the `GIT_CONFIG_KEY_<n>`/`GIT_CONFIG_VALUE_<n>` pairs all arrive through
/// `git_config_from_parameters()` with no file behind them, and all three spell
/// themselves "command-line config" in the message no matter which one was used.
/// Verified against git 2.55.0 for `-c core.checkstat=bogus` and for the
/// `GIT_CONFIG_KEY_0`/`GIT_CONFIG_VALUE_0` pair — byte-identical output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueOrigin {
    /// `kvi->filename == NULL`.
    CommandLine,
    /// `CONFIG_ORIGIN_FILE`, with the line the variable sits on.
    File {
        /// The path as git names it — `.git/config` for the repository config.
        path: String,
        /// 1-based line number, which is what `cs->linenr` counts.
        line: usize,
    },
}

impl ValueOrigin {
    /// `git_die_config_linenr(key, …)`, minus the `fatal: ` prefix `die()` adds.
    ///
    /// This is the *second* line of the two-line refusal git prints when a config
    /// callback returns negative rather than dying itself: the callback's own
    /// `error()` text comes first, then `configset_iter()` (config.c:1654-1673)
    /// turns the negative return into this.
    pub fn die_linenr(&self, key: &str) -> String {
        match self {
            ValueOrigin::CommandLine => {
                format!("unable to parse '{key}' from command-line config")
            }
            ValueOrigin::File { path, line } => {
                format!("bad config variable '{key}' in file '{path}' at line {line}")
            }
        }
    }

    /// The origin clause `die_bad_number()` (config.c:1188-1223) appends instead:
    /// ` in file <path>`, with no line number and no quotes, or nothing at all for
    /// a command-line value. Kept in step with [`last_value_with_origin`], which
    /// builds the same clause for the last-value-wins readers.
    pub fn bad_number_clause(&self) -> String {
        match self {
            ValueOrigin::CommandLine => String::new(),
            ValueOrigin::File { path, .. } => format!(" in file {path}"),
        }
    }
}

/// One `<key> <value>` pair as a config callback receives it.
#[derive(Clone, Debug)]
pub struct ConfigValue {
    /// The full dotted key, normalised the way git's parser normalises it before
    /// the callback sees it: section and variable name lower-cased, a
    /// `[section "Sub Section"]` subsection left exactly as written.
    pub key: String,
    /// `None` is git's `NULL` value — the `[core]\n\tbare\n` spelling with no `=`
    /// at all, which `git_config_bool` reads as *true* and `git_config_string`
    /// refuses with `config_error_nonbool`. `Some("")` is the distinct
    /// `bare =` spelling.
    pub value: Option<String>,
    /// Where it came from, for the two diagnostics that name their source.
    pub origin: ValueOrigin,
}

/// Every configured `<key> <value>` pair, in the order a config callback would be
/// handed them — git's `configset_iter()` (config.c:1654-1673).
///
/// # Why order, and why every occurrence
///
/// A callback-shaped reader is not a lookup. `repo_config(r, fn, data)` walks the
/// configset's insertion list and calls `fn` once per *value*, so a key spelled
/// twice is validated twice and the **first** bad spelling is the one that kills
/// the command — even when a later line would have overridden it. That is the
/// opposite of the targeted `repo_config_get_*` readers ([`config_ulong`],
/// [`config_int`], [`crate::repo_settings::config_bool_strict`]), which keep the
/// last value and never see the earlier ones. Both behaviours are real and both
/// were measured against git 2.55.0:
///
/// ```text
/// $ git -c core.createObject=bogus -c core.createObject=rename status -s
/// fatal: invalid mode for object creation: bogus
/// $ git -c core.packedGitLimit=bogus -c core.packedGitLimit=1m status -s
/// ?? b.bundle
/// ```
///
/// The insertion list is built as the sources are parsed, in
/// `do_git_config_sequence()` order (config.c:1570-1602): system, XDG, user,
/// repository, worktree, then everything from `-c`/environment. gitoxide's
/// snapshot presents its sections in that same order, so walking the sections and
/// their values in order reproduces it.
///
/// # The valueless form
///
/// gitoxide's parser emits an empty `Event::Value` for a name written without `=`,
/// so the two spellings look alike in `values()`; only `value_implicit()`
/// distinguishes them, and only for the **last** occurrence of a name in a section
/// (`key_and_value_range_by_in`, gix-config/src/file/section/body.rs:182-217,
/// scans backwards). So the last occurrence is classified through
/// `value_implicit()` and the earlier repeats are taken from `values()` — exact
/// for a section that spells a name once, which is every real config file.
///
/// # Line numbers
///
/// The snapshot carries each section's source path but not the line any value sits
/// on, and `bad config variable '<key>' in file '<path>' at line <n>` needs the
/// line. So each distinct file is re-parsed once through
/// [`gix::config::parse::Events`] to build [`FileLines`], and the walk asks it for
/// the line of the next occurrence of a given `(section, subsection, name)`.
/// Every configured value of `key`, in configuration order; a valueless occurrence
/// is left out.
pub fn multi_values(repo: &gix::Repository, key: &str) -> Vec<String> {
    let wanted = normalize_key(key);
    walk_config(repo)
        .into_iter()
        .filter(|v| normalize_key(&v.key) == wanted)
        .filter_map(|v| v.value)
        .collect()
}

/// [`multi_values`] with `repo_config_get_string_multi()`'s refusal in hand.
///
/// The configset reader checks every value it is about to hand back and ends at
///
/// ```c
/// return error(_("missing value for '%s'"), var);
/// ```
///
/// (config.c:3554) as soon as one of them has no value. That is an `error()`, not
/// a `die()`: the caller sees a non-zero return, treats the key as carrying *no*
/// values at all, and the command carries on at its usual exit status with the
/// line already written to stderr. `Err` here is that message, for the caller to
/// report and then behave as though the key were unset.
pub fn multi_values_checked(repo: &gix::Repository, key: &str) -> Result<Vec<String>, String> {
    let wanted = normalize_key(key);
    let mut out = Vec::new();
    for v in walk_config(repo).into_iter().filter(|v| normalize_key(&v.key) == wanted) {
        match v.value {
            Some(value) => out.push(value),
            None => return Err(format!("missing value for '{key}'")),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// repo_config_get_string() / repo_config_get_pathname() and git_die_config()
// ---------------------------------------------------------------------------

/// The merged configuration a `repo_config_get_*()` reader consults: the
/// repository's, or with no repository the system/global cascade plus the
/// command line, which is what `the_repository`'s configset holds before setup
/// finds a git directory.
fn occurrences_for(repo: Option<&gix::Repository>) -> Vec<Occurrence> {
    match repo {
        Some(repo) => ordered_occurrences(repo),
        None => ordered_occurrences_in(&global_config()),
    }
}

/// Every configured key, normalised, in the order a `repo_config(r, fn, data)`
/// callback is handed them — each occurrence once, the command line spelled as
/// typed — from the same merged read [`config_get_string`] uses.
pub fn config_keys_in_order(repo: Option<&gix::Repository>) -> Vec<String> {
    occurrences_for(repo).into_iter().map(|o| o.key).collect()
}

/// [`config_keys_in_order`] with each occurrence's value — `None` for git's
/// valueless `NULL` — for a callback that parses as it walks.
pub fn config_entries_in_order(repo: Option<&gix::Repository>) -> Vec<(String, Option<String>)> {
    occurrences_for(repo).into_iter().map(|o| (o.key, o.value)).collect()
}

/// `git_die_config()` (config.c:2561-2577): report `err` through `error()`, then
/// die naming where the **last** value of `key` came from.
///
/// ```c
/// if (err) { … error_fn(err, params); … }
/// if (repo_config_get_value_multi(r, key, &values))
///         BUG("for key '%s' we must have a value to report on", key);
/// kv_info = values->items[values->nr - 1].util;
/// git_die_config_linenr(key, kv_info->filename, kv_info->linenr);
/// ```
///
/// `key` is printed as the caller spells it — git passes its own literal — and
/// looked up case-insensitively. The exit is taken here, as `die()` takes it:
/// both lines go to stderr first, then whatever stdout still holds is flushed,
/// as `exit()` flushes stdio.
pub fn die_config(repo: Option<&gix::Repository>, key: &str, err: Option<&str>) -> ! {
    if let Some(err) = err {
        eprintln!("error: {err}");
    }
    die_128(&die_config_linenr(repo, key))
}

/// The `fatal:` message [`die_config`] ends with — `git_die_config_linenr()` for
/// the last value of `key` — for a reader whose `die()` has to wait (the lazily
/// built ref store).
pub fn die_config_linenr(repo: Option<&gix::Repository>, key: &str) -> String {
    let wanted = normalize_key(key);
    let occurrences: Vec<Occurrence> = occurrences_for(repo);
    let Some(last) = with_lines(occurrences).into_iter().rev().find(|v| v.key == wanted) else {
        panic!("BUG: for key '{key}' we must have a value to report on");
    };
    last.origin.die_linenr(key)
}

/// `die()`: `fatal: <message>` on stderr, flush stdout as `exit()` does, exit 128.
pub(crate) fn die_128(message: &str) -> ! {
    use std::io::Write as _;

    eprintln!("fatal: {message}");
    let _ = std::io::stdout().flush();
    crate::hosted::exit(i32::from(crate::fatal::EXIT_FATAL));
}

/// `repo_config_get_string()` (config.c:2374-2383): the last value of `key`, or
/// `None` when it is not set. A valueless last occurrence is
/// `git_config_string()`'s `config_error_nonbool()` (config.c:1300-1306,
/// 3552-3555), which the reader turns into [`die_config`]:
///
/// ```text
/// error: missing value for '<key>'
/// fatal: unable to parse '<key>' from command-line config
/// ```
pub fn config_get_string(repo: Option<&gix::Repository>, key: &str) -> Option<String> {
    let wanted = normalize_key(key);
    let last = occurrences_for(repo).into_iter().rev().find(|o| o.key == wanted)?;
    match last.value {
        Some(value) => Some(value),
        None => die_config(repo, key, Some(&format!("missing value for '{key}'"))),
    }
}

/// `repo_config_get_pathname()` (config.c:2436-2445) through
/// `git_config_pathname()` (config.c:1308-1329): the value with `~` expanded, or
/// `None` when unset or when a `:(optional)` path names a missing file (stat'd
/// from `cwd`, the directory git is standing in). A valueless key dies as
/// [`config_get_string`] does; a `~user` that cannot be expanded dies on its own:
///
/// ```c
/// path = interpolate_path(value, 0);
/// if (!path)
///         die(_("failed to expand user dir in: '%s'"), value);
/// ```
pub fn config_get_pathname(
    repo: Option<&gix::Repository>,
    key: &str,
    cwd: &std::path::Path,
) -> Option<PathBuf> {
    let raw = config_get_string(repo, key)?;
    let (optional, value) = match raw.strip_prefix(":(optional)") {
        Some(rest) => (true, rest),
        None => (false, raw.as_str()),
    };
    let Some(path) = crate::setup::interpolate_path(value) else {
        die_128(&format!("failed to expand user dir in: '{value}'"))
    };
    // `is_missing_file()` (wrapper.c): `stat()` failing with `ENOENT`.
    if optional
        && std::fs::metadata(cwd.join(&path)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return None;
    }
    Some(path)
}

/// `repo_settings_get_big_file_threshold()`'s `git_config_ulong()` refusing
/// `core.bigFileThreshold`, as the message after `fatal: `, or `None` when the
/// effective value parses (or is not set).
///
/// git 2.55.0 reads this key lazily, the first time a blob is hashed from the
/// work tree, not while `git_default_config()` parses the configuration. Measured:
/// with `-c core.bigFileThreshold=warn`, `ls-files`, `add -N` and adding only a
/// symlink exit 0, while `add <file>` dies — before `-v` prints anything — and a
/// value from a file names it: `… for 'core.bigfilethreshold' in file .git/config:
/// invalid unit`. The last value wins, as for every single-valued key.
pub fn big_file_threshold_refusal(repo: &gix::Repository) -> Option<String> {
    big_file_threshold(Some(repo)).err()
}

/// `repo_settings_get_big_file_threshold()` (repo-settings.c:167-173) for a command that may run
/// outside a repository: the size, or the message after `fatal: `.
pub fn big_file_threshold(repo: Option<&gix::Repository>) -> Result<u64, String> {
    let values = walk_config_gently(repo);
    let Some(value) = values.iter().rev().find(|v| v.key == "core.bigfilethreshold") else {
        return Ok(512 * 1024 * 1024);
    };
    let raw = value.value.clone().unwrap_or_default();
    parse_config_ulong(&raw).map_err(|reason| bad_number(&raw, &value.key, &value.origin.bad_number_clause(), reason))
}

pub fn walk_config(repo: &gix::Repository) -> Vec<ConfigValue> {
    with_lines(ordered_occurrences(repo))
}

/// [`walk_config`] for a server program that `enter_repo()` has set up
/// (`receive-pack`, `upload-pack`). `enter_repo()` chdirs into the git
/// directory and calls `set_git_dir(".")` (path.c:760-834), so the repository's
/// own config file is `./config`, which `strbuf_cleanup_path()` prints as
/// `config` — `… for 'receive.unpacklimit' in file config: invalid unit`. Files
/// outside the git directory (global, system, `include.path` targets elsewhere)
/// keep the names they had.
pub fn walk_config_after_enter_repo(repo: &gix::Repository) -> Vec<ConfigValue> {
    let git_dir = repo.common_dir();
    let mut values = walk_config(repo);
    for v in &mut values {
        if let ValueOrigin::File { path, .. } = &mut v.origin {
            if let Ok(inside) = std::path::Path::new(path.as_str()).strip_prefix(git_dir) {
                *path = inside.to_string_lossy().into_owned();
            }
        }
    }
    values
}

/// [`walk_config`] as a git child sees it when its parent exported
/// `GIT_DIR=absolute_path(repo_get_git_dir())` — the `git status` that
/// `do_apply_stash()` runs (builtin/stash.c:762-768). The child's git directory is
/// that absolute spelling (`strbuf_add_absolute_path()`, abspath.c:293-316), so
/// the files under it are named through it: `… in file
/// /abs/repo/.git/config.worktree: invalid unit`. A linked worktree's common
/// directory is `get_common_dir_noenv()`'s `strbuf_add_real_path()` of
/// `<gitdir>/<commondir>` (setup.c), symlink-free. Files outside both keep the
/// names they had.
pub fn walk_config_under_exported_git_dir(repo: &gix::Repository) -> Vec<ConfigValue> {
    let spelled = match crate::setup::after_setup(repo) {
        Some(s) => s.git_dir,
        None => crate::hooks::absolutize(repo.git_dir()),
    };
    let abs_git_dir = crate::setup::absolute_path_spelled(repo, &spelled);
    let real = |p: &std::path::Path| std::fs::canonicalize(p).ok();
    let (real_git_dir, real_common_dir) = (real(repo.git_dir()), real(repo.common_dir()));
    let mut values = walk_config(repo);
    for v in &mut values {
        let ValueOrigin::File { path, .. } = &mut v.origin else {
            continue;
        };
        let Some(file) = real(std::path::Path::new(path.as_str())) else {
            continue;
        };
        let renamed = if let Some(rest) = real_git_dir.as_deref().and_then(|d| file.strip_prefix(d).ok()) {
            abs_git_dir.join(rest)
        } else if let Some((dir, rest)) =
            real_common_dir.as_deref().and_then(|d| file.strip_prefix(d).ok().map(|r| (d, r)))
        {
            dir.join(rest)
        } else {
            continue;
        };
        *path = renamed.to_string_lossy().into_owned();
    }
    values
}

/// [`walk_config`] for a `RUN_SETUP_GENTLY` verb: the repository's merged read
/// when there is one, otherwise the system/global cascade plus the command line
/// that `repo_config(the_repository, fn, data)` walks before setup has found a
/// git directory (config.c:1547-1613).
pub fn walk_config_gently(repo: Option<&gix::Repository>) -> Vec<ConfigValue> {
    with_lines(occurrences_for(repo))
}

/// Attach each occurrence's [`ValueOrigin`], re-reading every file once for the
/// line numbers.
fn with_lines(occurrences: Vec<Occurrence>) -> Vec<ConfigValue> {
    use std::collections::HashMap;

    let mut lines: HashMap<PathBuf, FileLines> = HashMap::new();
    occurrences
        .into_iter()
        .map(|o| {
            let origin = match &o.path {
                None => ValueOrigin::CommandLine,
                Some(p) => {
                    let index = lines.entry(p.clone()).or_insert_with(|| FileLines::read(p));
                    match index.next_line(&o.section, o.subsection.as_deref(), &o.name) {
                        Some(line) => ValueOrigin::File {
                            path: shown_path(p),
                            line,
                        },
                        // A file whose text could not be re-parsed leaves the
                        // origin unknown; naming a line we did not find would be
                        // worse than naming none, and the command-line shape is
                        // the one git prints when it has no file to name.
                        None => ValueOrigin::CommandLine,
                    }
                }
            };
            ConfigValue {
                key: o.key,
                value: o.value,
                origin,
            }
        })
        .collect()
}

/// One configured value in callback order, before [`walk_config`] looks up the
/// line it sits on. The targeted last-value readers need the order and the
/// value but not the line, and skipping [`FileLines`] keeps them from re-reading
/// every config file per lookup.
#[derive(Clone)]
struct Occurrence {
    /// Normalised as [`ConfigValue::key`] is.
    key: String,
    value: Option<String>,
    /// The file behind the value, `None` for command-line and environment ones.
    path: Option<PathBuf>,
    section: String,
    subsection: Option<String>,
    name: String,
}

/// Every configured value in git's callback order.
///
/// `do_git_config_sequence()` (config.c:1570-1602) ends with
/// `git_config_from_parameters()` (config.c:731-790), which hands the callback
/// the `GIT_CONFIG_COUNT` entries first and then every `GIT_CONFIG_PARAMETERS` entry,
/// each `-c` in the order it was typed, valued and valueless interleaved. gitoxide's
/// `Source::Env` layer is built the same way (`File::from_env()`), one section per
/// entry with the value as typed, so the snapshot's order is the callback's.
fn ordered_occurrences(repo: &gix::Repository) -> Vec<Occurrence> {
    ordered_occurrences_in(repo.config_snapshot().plumbing())
}

/// [`ordered_occurrences`] over any merged read — the repository snapshot, or
/// [`global_config`] where there is no repository.
fn ordered_occurrences_in(config: &gix::config::File) -> Vec<Occurrence> {
    use gix::bstr::ByteSlice as _;
    use gix::config::Source;
    use std::collections::HashMap;

    let mut snapshot: Vec<Occurrence> = Vec::new();
    for sec in config.sections() {
        // gitoxide's environment layer (`GIT_NO_REPLACE_OBJECTS` →
        // `core.useReplaceRefs`, `GIT_NAMESPACE`, `GIT_SSL_NO_VERIFY`, …) has no
        // place in `do_git_config_sequence()` (config.c:1570-1602): git reads
        // those variables with `getenv()` and never hands them to a config
        // callback. Walking them made `GIT_NO_REPLACE_OBJECTS=bogus log` die on
        // `core.usereplacerefs`, which git 2.55.0 runs cleanly.
        if sec.meta().source == Source::EnvOverride {
            continue;
        }
        // `configset_add_value()` refuses a key with no section (config.c:1743-1745,
        // 1764-1767), so the entries above a file's first `[...]` line never reach a
        // `git_config()` callback.
        if sec.header().is_headerless() {
            continue;
        }
        let header = sec.header();
        let section = header.name().to_string().to_ascii_lowercase();
        let subsection = header
            .subsection_name()
            .map(|s| s.to_str_lossy().into_owned());
        let meta = sec.meta();
        let path = origin_path(meta);
        let body = sec.body();

        // Positional cursors, one per distinct value name in this section, so a
        // name repeated inside one section reads its values in order.
        let mut seen: HashMap<String, usize> = HashMap::new();
        for raw_name in body.value_names() {
            let name = raw_name.to_ascii_lowercase();
            let at = seen.entry(name.clone()).or_insert(0);
            let index = *at;
            *at += 1;

            let all = body.values(&name);
            let is_last = index + 1 == all.len();
            let value = if is_last && body.value_implicit(&name) == Some(None) {
                None
            } else {
                all.get(index).map(|v| v.to_str_lossy().into_owned())
            };
            let key = match &subsection {
                Some(sub) => format!("{section}.{sub}.{name}"),
                None => format!("{section}.{name}"),
            };
            snapshot.push(Occurrence {
                key,
                value,
                path: path.clone(),
                section: section.clone(),
                subsection: subsection.clone(),
                name,
            });
        }
    }
    snapshot
}

/// A config key in the spelling the snapshot walk produces: section and value
/// name lower-cased, subsection left alone (`git_config_parse_key`).
pub(crate) fn normalize_key(key: &str) -> String {
    let Some((section, rest)) = key.split_once('.') else {
        return key.to_ascii_lowercase();
    };
    match rest.rsplit_once('.') {
        Some((subsection, name)) => format!(
            "{}.{subsection}.{}",
            section.to_ascii_lowercase(),
            name.to_ascii_lowercase()
        ),
        None => format!("{}.{}", section.to_ascii_lowercase(), rest.to_ascii_lowercase()),
    }
}

/// The file behind a section, or `None` for the `-c`/environment sources git
/// reports as command-line config.
///
/// `Source::Cli` and `Source::Env` are the two gitoxide assigns to values that
/// reach the snapshot without a file, which is exactly `CONFIG_ORIGIN_CMDLINE`.
/// A section that has neither a recognised source nor a path is treated the same
/// way, since there is no file name to print.
fn origin_path(meta: &gix::config::file::Metadata) -> Option<PathBuf> {
    use gix::config::Source;

    match meta.source {
        Source::Cli | Source::Env => None,
        _ => meta.path.clone(),
    }
}

/// The path as git prints it: gitoxide reports the repository config as
/// `./.git/config`, git as `.git/config`.
pub(crate) fn shown_path(path: &std::path::Path) -> String {
    let shown = path.to_string_lossy();
    shown.strip_prefix("./").unwrap_or(&shown).to_string()
}

/// The line each variable in one config file sits on.
///
/// Built by re-parsing the file with gitoxide's event parser and counting the
/// newlines that precede each `SectionValueName` event. Counting `Event::Newline`
/// runs rather than measuring rendered spans is what makes this exact: the parser
/// emits the line ending *inside* a `\`-continued value as its own `Newline`
/// event too (gix-config's own doc example renders `file=a\<LF>    c` as
/// `["file", "=", "a\\", "\n", "    c"]`), so a continuation advances the count
/// just as `cs->linenr` advances in `get_value()`.
struct FileLines {
    /// `(section, subsection, name, line)` for every variable, in file order.
    entries: Vec<(String, Option<String>, String, usize)>,
    /// How far the walk has consumed, so repeats of one name read successive lines.
    cursor: usize,
}

impl FileLines {
    fn read(path: &std::path::Path) -> Self {
        let mut entries = Vec::new();
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(events) = gix::config::parse::Events::from_bytes(&bytes, None) {
                collect_lines(&events, &mut entries);
            }
        }
        FileLines { entries, cursor: 0 }
    }

    /// The line of the next not-yet-consumed occurrence of this variable.
    ///
    /// The scan runs forward from the cursor and then, if that finds nothing,
    /// from the start — so a file pulled into the snapshot twice (the same
    /// `include.path` reached by two routes) reports its first line again rather
    /// than nothing at all.
    fn next_line(&mut self, section: &str, subsection: Option<&str>, name: &str) -> Option<usize> {
        let matches = |e: &(String, Option<String>, String, usize)| {
            e.0 == section && e.1.as_deref() == subsection && e.2 == name
        };
        let at = self.entries[self.cursor..]
            .iter()
            .position(matches)
            .map(|i| i + self.cursor)
            .or_else(|| self.entries.iter().position(matches))?;
        self.cursor = at + 1;
        Some(self.entries[at].3)
    }
}

/// Walk one parsed file's events, tracking the current section header and the
/// running line count, and record where each variable name appears.
fn collect_lines(
    events: &gix::config::parse::Events,
    out: &mut Vec<(String, Option<String>, String, usize)>,
) {
    use gix::bstr::ByteSlice as _;
    use gix::config::parse::EventRef;

    let mut line = 1usize;
    let mut section = String::new();
    let mut subsection: Option<String> = None;
    for event in events.iter() {
        match event {
            EventRef::Newline(nl) => line += nl.iter().filter(|&&b| b == b'\n').count(),
            EventRef::SectionHeader {
                name,
                subsection_name,
                ..
            } => {
                section = name.to_str_lossy().to_ascii_lowercase();
                subsection = subsection_name.map(|s| s.to_str_lossy().into_owned());
            }
            EventRef::SectionValueName(name) => out.push((
                section.clone(),
                subsection.clone(),
                name.to_str_lossy().to_ascii_lowercase(),
                line,
            )),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// The config *file* reader's own refusals
// ---------------------------------------------------------------------------
//
// Everything above this line is about the *values* a config file holds. This
// section is about the file itself failing to parse, and about the repository
// format the file declares — two diagnostics that only a file can reach, and
// that `-c` therefore cannot be used to test.
//
// git's parser dies where it stands. `git_parse_source()` (config.c:1141-1170)
// builds the message from the source it was reading,
//
// ```c
// case CONFIG_ORIGIN_FILE:
//         error_msg = xstrfmt(_("bad config line %d in file %s"),
//                               cs->linenr, cs->name);
//         break;
// ```
//
// and then (config.c:1171-1185) picks what to do with it:
//
// ```c
// switch (opts && opts->error_action ?
//         opts->error_action :
//         cs->default_error_action) {
// case CONFIG_ERROR_DIE:
//         die("%s", error_msg);
// ```
//
// `do_config_from_file()` (config.c:1394) sets `top.default_error_action =
// CONFIG_ERROR_DIE`, and `do_git_config_sequence()` passes a literal `NULL` for
// `opts` to every one of its five `git_config_from_file_with_options()` calls, so
// every on-disk config file in the sequence dies. That is why the refusal is
// `fatal:` at exit 128 rather than an ordinary error — and why it comes out of
// the *reader*, before any command has run.

/// The two moments git reads configuration from a file, which decide *when* a
/// malformed one is fatal and therefore which files a given check may name.
///
/// * [`ConfigScopes::EarlyGlobal`] is `read_very_early_config()`, reached from
///   `tr2_sysenv_load()` inside `trace2_initialize()` — which `init_git()`
///   (common-init.c:77) runs *before* `cmd_main()`. It reads system, XDG and
///   user configuration and nothing else, so a malformed one of those kills
///   every invocation, `git --version` and `git --exec-path` included, before a
///   single argument has been looked at. Measured against git 2.55.0: with `[]`
///   in `~/.gitconfig`, all of `--version`, `--exec-path`, `--html-path`,
///   `--man-path`, `--help`, `version`, `help`, `stripspace` and an unknown verb
///   exit 128 with `fatal: bad config line 1 in file <path>`.
/// * [`ConfigScopes::Repository`] is the repository half of
///   `do_git_config_sequence()` — `$GIT_COMMON_DIR/config` and, when
///   `extensions.worktreeConfig` is on, `$GIT_DIR/config.worktree`. git reaches
///   it from `run_builtin()` (git.c:479-491): `setup_git_directory()` and then
///   `check_pager_config()`, both before the builtin's own `fn` is called. So it
///   applies to every `RUN_SETUP`/`RUN_SETUP_GENTLY` entry of the `commands[]`
///   table and to none of the others. Measured with `[]` in `.git/config`:
///   `status -h`, `commit -h`, `merge-index`, `hash-object -`, `column`,
///   `patch-id`, `shortlog`, `http-backend` and an unknown verb all exit 128,
///   while `version`, `help`, `stripspace`, `credential-cache exit` and
///   `url-parse` — none of which take repository setup — exit 0.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConfigScopes {
    /// System, XDG and `~/.gitconfig`: what `read_very_early_config()` covers.
    EarlyGlobal,
    /// `$GIT_COMMON_DIR/config` and `$GIT_DIR/config.worktree`.
    Repository,
    /// `$GIT_COMMON_DIR/config` alone: the `read_early_config()` an external command (`git
    /// jump`, a script) is run through never learns `extensions.worktreeConfig`, so
    /// `config.worktree` is not read.
    EarlyRepository,
}

/// The `fatal:` the configuration reader dies with on the first file in `scopes`
/// git would refuse — `bad config line <n> in file <path>`, or the
/// `exceeded maximum include depth` advice of a circular `include.path` — or
/// `None` when the whole sequence reads.
///
/// The returned string is the message without the `fatal: ` prefix, so it can be
/// handed to [`crate::fatal::die`] or printed by a gate that already knows it is
/// leaving with 128.
pub fn bad_config_line(scopes: ConfigScopes, naming: GitDirNaming) -> Option<String> {
    let stop = first_unparsable_config_file(scopes, naming)?;
    stop.print_preface();
    Some(stop.message())
}

/// [`bad_config_line`] reading each file on its own, without following any
/// `include.path`: the read `read_repository_format()` makes of the repository
/// config for setup (setup.c), which refuses a malformed line but never looks at
/// what the file includes.
pub fn bad_config_line_without_includes(scopes: ConfigScopes, naming: GitDirNaming) -> Option<String> {
    config_file_sequence(scopes, naming)
        .iter()
        .find_map(|candidate| read_config_file_like_git(&candidate.path, &candidate.shown, false, 0, None).err())
        .map(|stop| stop.message())
}

/// `MAX_INCLUDE_DEPTH` (config.c:135): how many nested `include.path` hops git
/// follows before it decides the chain is circular.
pub const MAX_INCLUDE_DEPTH: usize = 10;

/// Where git's configuration reader died while reading one file, with what it
/// would print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigReadStop {
    /// `git_parse_source()`'s `bad config line %d in file %s` (config.c:1147-1150).
    /// `preface` is what the callback said before it failed the parse, when it was
    /// `handle_path_include()` refusing an `include.path`: the `error()` or
    /// `warning()` git prints ahead of the `fatal:`.
    BadLine { shown: String, line: usize, preface: Option<String> },
    /// `handle_path_include()`'s `die(_(include_depth_advice), …)` (config.c:136-141,
    /// :177-182): `path` is the include it refused to open, `from` the
    /// `kvi->filename` of the file that named it.
    IncludeDepth { path: String, from: String },
    /// `forbid_remote_url()`'s `die()` (config.c:352-366): a named remote's `url`
    /// in a file `populate_remote_urls()` reached through a
    /// `hasconfig:remote.*.url:` include.
    RemoteUrlInHasconfig,
}

impl ConfigReadStop {
    /// Whether this is `handle_path_include()` refusing an `include.path` that names
    /// no readable file — no value, or a directory — rather than a line the parser
    /// refused or a circular chain.
    pub fn is_include_refusal(&self) -> bool {
        matches!(self, ConfigReadStop::BadLine { preface: Some(_), .. })
    }

    /// Whether `git_config_include()` stopped the read rather than the parser: an
    /// include [`is_include_refusal`](Self::is_include_refusal) covers, a circular
    /// chain, or `forbid_remote_url()`.
    pub fn is_include_stop(&self) -> bool {
        self.is_include_refusal()
            || matches!(self, ConfigReadStop::IncludeDepth { .. } | ConfigReadStop::RemoteUrlInHasconfig)
    }

    /// Put the callback's own diagnostic on stderr, ahead of the `fatal:` that
    /// [`ConfigReadStop::message`] carries.
    pub fn print_preface(&self) {
        if let ConfigReadStop::BadLine { preface: Some(preface), .. } = self {
            eprintln!("{preface}");
        }
    }

    /// The text after `fatal: `.
    pub fn message(&self) -> String {
        match self {
            ConfigReadStop::BadLine { shown, line, .. } => format!("bad config line {line} in file {shown}"),
            ConfigReadStop::IncludeDepth { path, from } => format!(
                "exceeded maximum include depth ({MAX_INCLUDE_DEPTH}) while including\n\t{path}\nfrom\n\t{from}\nThis might be due to circular includes."
            ),
            ConfigReadStop::RemoteUrlInHasconfig => "remote URLs cannot be configured in file directly or indirectly included by includeIf.hasconfig:remote.*.url".to_owned(),
        }
    }
}

/// One stretch of a configuration file that git's reader handed to its callback
/// before it died: the events re-serialized as text that parses on its own, and
/// the `kvi->filename` its entries carry.
///
/// A file is cut into several of these when an `include.path` splits it,
/// because git reads the included file *at* the include, between the parent's
/// entries (`git_config_include()`, config.c:419-440). A stretch that resumes a
/// section after an include starts with that section's header again.
pub struct ConfigSegment {
    pub shown: String,
    /// `kvi->scope`: the scope of the file of the sequence the entries came from,
    /// which an included file inherits (config.c:183-184).
    pub scope: gix::config::Source,
    pub text: Vec<u8>,
}

/// git's `git_config_from_file()` over `path` under `git_config_include()`
/// (config.c:419-460): every entry `git_parse_source()` reads before it stops is
/// passed along, and an `include.path`, or an `includeIf.<condition>.path` whose
/// condition holds, is followed at the point it is read, through
/// `handle_path_include()` (config.c:142-191). `shown` is the `kvi->filename` the
/// file is read under, which the diagnostics quote and a relative include is
/// resolved against.
///
/// `includes` is `opts->respect_includes`. `depth` is `inc->depth` as this file is
/// entered. When `segments` is given, the stretches read are appended to it in
/// callback order, which is what `config --list` prints ahead of the `fatal:`.
///
/// The file is its own `config_source`, as `git config --file` hands it to
/// `config_with_options()` (builtin/config.c:604-606), so a
/// `hasconfig:remote.*.url:` condition looks for its URLs in this file and what
/// it includes alone (config.c:338-350).
pub fn read_config_file_like_git(
    path: &std::path::Path,
    shown: &str,
    includes: bool,
    depth: usize,
    segments: Option<&mut Vec<ConfigSegment>>,
) -> Result<(), ConfigReadStop> {
    let source = UrlSource::File(ConfigCandidate {
        path: path.to_owned(),
        shown: shown.to_owned(),
        scope: gix::config::Source::Cli,
    });
    let mut inc = IncludeData::new(includes, IncludeRepo::current(true), source);
    read_config_file_with(path, shown, depth, segments, &mut inc)
}

/// `inc->fn` of git's `struct config_include_data` (config.c:120-128): the
/// callback each entry is handed to ahead of the include handling.
#[derive(Clone, Copy, PartialEq, Eq)]
enum IncludeCallback {
    /// The caller's own callback, whose output is the `segments` text.
    Caller,
    /// `add_remote_url()` (config.c:322-336), for `populate_remote_urls()`.
    AddRemoteUrl,
    /// `forbid_remote_url()` (config.c:352-366), swapped in for a file a
    /// `hasconfig:remote.*.url:` condition includes while the URLs are gathered.
    ForbidRemoteUrl,
}

/// `inc->config_source`: what `populate_remote_urls()` hands back to
/// `config_with_options()` (config.c:338-350) to gather the remote URLs from.
#[derive(Clone)]
enum UrlSource {
    /// `do_git_config_sequence()` (config.c:1547-1613): these files in order, then
    /// the command line unless `opts->ignore_cmdline`.
    Sequence { files: Vec<ConfigCandidate>, cmdline: bool },
    /// `config_source->file` (config.c:1648-1651).
    File(ConfigCandidate),
}

/// What `include_condition_is_true()` (config.c:393-417) knows about the
/// repository: `opts->git_dir` for `gitdir:`, and whether `inc->repo` is set,
/// which `worktree:` and `onbranch:` need.
#[derive(Clone)]
struct IncludeRepo {
    /// Whether `opts->git_dir` is the repository setup found, which is located on
    /// first need: most configuration has no condition to ask.
    has_git_dir: bool,
    git_dir: std::cell::OnceCell<Option<PathBuf>>,
    /// `inc->repo`, which `read_early_config()` and `read_very_early_config()`
    /// leave `NULL` (config.c:1711, :1727).
    repo: bool,
}

impl IncludeRepo {
    /// The repository setup found, with `inc->repo` set when `repo` says so.
    fn current(repo: bool) -> Self {
        IncludeRepo { has_git_dir: true, git_dir: Default::default(), repo }
    }

    /// `read_very_early_config()` (config.c:1717-1728): no `git_dir`, no `repo`.
    fn none() -> Self {
        IncludeRepo { has_git_dir: false, git_dir: Default::default(), repo: false }
    }

    /// `opts->git_dir`.
    fn git_dir(&self) -> Option<PathBuf> {
        if !self.has_git_dir {
            return None;
        }
        self.git_dir.get_or_init(|| repository_directories().map(|dirs| dirs.git_dir)).clone()
    }
}

/// git's `struct config_include_data` (config.c:120-128) together with the
/// `config_options` fields the include handling reads.
struct IncludeData {
    /// `opts->respect_includes`.
    respect: bool,
    /// `opts->unconditional_remote_url`.
    unconditional_remote_url: bool,
    fn_: IncludeCallback,
    repo: IncludeRepo,
    source: UrlSource,
    /// `inc->remote_urls`, gathered on first need.
    remote_urls: Option<Vec<String>>,
    /// `kvi->scope` of the file of the sequence being read.
    scope: gix::config::Source,
}

impl IncludeData {
    fn new(respect: bool, repo: IncludeRepo, source: UrlSource) -> Self {
        IncludeData {
            respect,
            unconditional_remote_url: false,
            fn_: IncludeCallback::Caller,
            repo,
            source,
            remote_urls: None,
            scope: gix::config::Source::Cli,
        }
    }
}

/// [`read_config_file_like_git`] under an include context already set up.
fn read_config_file_with(
    path: &std::path::Path,
    shown: &str,
    depth: usize,
    mut segments: Option<&mut Vec<ConfigSegment>>,
    inc: &mut IncludeData,
) -> Result<(), ConfigReadStop> {
    use gix::bstr::ByteSlice as _;
    use gix::config::parse::EventRef;

    let Ok(bytes) = std::fs::read(path) else {
        // `git_config_from_file_with_options()` opens with `fopen_or_warn()` and
        // simply returns -1 when that fails, so an unreadable file is not this
        // diagnostic.
        return Ok(());
    };
    // `git_parse_source()` calls the callback for each entry as it completes, so
    // whatever precedes the line it refuses has been delivered when it dies.
    let (read, bad) = match gix::config::parse::Events::from_bytes(&bytes, None) {
        Err(err) => (&bytes[..bytes.len() - err.remaining_data().len()], Some(err.line_number())),
        Ok(events) => match unterminated_valueless_key(&events) {
            Some(line) => {
                let start = bytes
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| **b == b'\n')
                    .nth(line.saturating_sub(2))
                    .map_or(0, |(at, _)| at + 1);
                (&bytes[..if line > 1 { start } else { 0 }], Some(line))
            }
            None => (&bytes[..], None),
        },
    };
    let parsed = gix::config::parse::Events::from_bytes(read, None).unwrap_or_default();
    let mut events: Vec<EventRef<'_>> = parsed.iter().collect();
    // A refusal that is not at the start of a line is one inside the entry that
    // line began: `parse_value()` failing on an unterminated quote or an unknown
    // escape returns before `get_value()` calls the callback (config.c:854-944),
    // so that entry is not delivered, though gitoxide hands back its name.
    // Only blanks between the last newline and the refusal mean it is the next
    // line that failed, and the entry before it was delivered.
    let line_start = read.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
    if !read[line_start..].iter().all(|b| matches!(b, b' ' | b'\t')) {
        if let Some(name) = events.iter().rposition(|e| matches!(e, EventRef::SectionValueName(_))) {
            events.truncate(name);
        }
    }

    let mut text = Vec::new();
    let mut header: Vec<u8> = Vec::new();
    // The `<section>` (lowercased, as `git_parse_source()` hands it on) and the
    // `<subsection>` of the entries being read, and the entry's own key.
    let mut section = String::new();
    let mut subsection: Option<String> = None;
    let mut key = String::new();
    // Whether the entry being read has its `=`: one without is git's NULL value.
    let mut separated = false;
    let mut pending: Option<Vec<u8>> = None;
    // `cs->linenr` of the entry being read: one past the line ends written so far.
    let mut line = 1usize;
    for event in &events {
        let start = text.len();
        event.write_to(&mut text).expect("writing to a Vec cannot fail");
        let entry_line = line;
        line += text[start..].iter().filter(|b| **b == b'\n').count();
        // The entry this event completes: `Some(None)` is a valueless one.
        let value: Option<Option<Vec<u8>>> = match event {
            EventRef::SectionHeader { name, subsection_name, .. } => {
                header.clear();
                event.write_to(&mut header).expect("writing to a Vec cannot fail");
                section = name.to_str_lossy().to_ascii_lowercase();
                subsection = subsection_name.as_ref().map(|s| s.to_str_lossy().into_owned());
                None
            }
            EventRef::SectionValueName(name) => {
                key = name.to_str_lossy().to_ascii_lowercase();
                separated = false;
                None
            }
            EventRef::KeyValueSeparator => {
                separated = true;
                None
            }
            // gitoxide reports a name with no `=` as an empty value, so only the
            // missing separator tells it from `key =`.
            EventRef::Value(raw) => Some(separated.then(|| raw.to_vec())),
            EventRef::ValueNotDone(raw) => {
                pending.get_or_insert_with(Vec::new).extend_from_slice(raw);
                None
            }
            EventRef::ValueDone(raw) => {
                let mut whole = pending.take().unwrap_or_default();
                whole.extend_from_slice(raw);
                Some(Some(whole))
            }
            _ => None,
        };
        let Some(value) = value else { continue };
        let value = value.map(|raw| gix::config::value::normalize(raw.as_bstr()).to_str_lossy().into_owned());

        // `ret = inc->fn(var, value, ctx, inc->data)` (config.c:428-430).
        // `add_remote_url()` and `forbid_remote_url()` both ask
        // `parse_config_key(var, "remote", …)` for a named remote's `url`.
        if section == "remote" && subsection.is_some() && key == "url" {
            match inc.fn_ {
                IncludeCallback::Caller => {}
                IncludeCallback::AddRemoteUrl => {
                    if let (Some(urls), Some(url)) = (inc.remote_urls.as_mut(), value.as_ref()) {
                        urls.push(url.clone());
                    }
                }
                IncludeCallback::ForbidRemoteUrl => return Err(ConfigReadStop::RemoteUrlInHasconfig),
            }
        }
        // `git_config_include()` is only installed under `opts->respect_includes`
        // (config.c:1630-1640).
        if !inc.respect {
            continue;
        }

        // ```c
        // if (!strcmp(var, "include.path"))
        //         ret = handle_path_include(ctx->kvi, value, inc);
        //
        // if (!parse_config_key(var, "includeif", &cond, &cond_len, &key) &&
        //     cond && include_condition_is_true(ctx->kvi, inc, cond, cond_len) &&
        //     !strcmp(key, "path")) {
        //         config_fn_t old_fn = inc->fn;
        //
        //         if (inc->opts->unconditional_remote_url)
        //                 inc->fn = forbid_remote_url;
        //         ret = handle_path_include(ctx->kvi, value, inc);
        //         inc->fn = old_fn;
        // }
        // ```
        //
        // (config.c:435-447.) The condition is evaluated before the key is looked
        // at, so `includeIf.hasconfig:remote.*.url:<glob>.<anything>` gathers the
        // URLs, and dies on one it may not hold, whatever `<key>` is.
        let follow = match (section.as_str(), subsection.as_deref()) {
            ("include", None) => key == "path",
            ("includeif", Some(cond)) => match include_condition_is_true(path, cond, inc) {
                Ok(holds) => holds && key == "path",
                // The entry was handed on before its condition died gathering URLs.
                Err(stop) => {
                    if let Some(out) = segments.as_deref_mut() {
                        out.push(ConfigSegment { shown: shown.to_owned(), scope: inc.scope, text });
                    }
                    return Err(stop);
                }
            },
            _ => false,
        };
        if !follow {
            continue;
        }
        if let Some(out) = segments.as_deref_mut() {
            out.push(ConfigSegment { shown: shown.to_owned(), scope: inc.scope, text: std::mem::take(&mut text) });
        }
        text = header.clone();
        let old_fn = inc.fn_;
        if section == "includeif" && inc.unconditional_remote_url {
            inc.fn_ = IncludeCallback::ForbidRemoteUrl;
        }
        let followed = handle_path_include(path, shown, value.as_deref(), entry_line, depth, segments.as_deref_mut(), inc);
        inc.fn_ = old_fn;
        followed?;
    }
    if let Some(out) = segments {
        out.push(ConfigSegment { shown: shown.to_owned(), scope: inc.scope, text });
    }
    match bad {
        Some(line) => Err(ConfigReadStop::BadLine { shown: shown.to_owned(), line, preface: None }),
        None => Ok(()),
    }
}

/// `include_condition_is_true()` (config.c:393-417) for the condition `cond` of
/// an `includeIf.<cond>.<key>` read from the file at `from`.
fn include_condition_is_true(
    from: &std::path::Path,
    cond: &str,
    inc: &mut IncludeData,
) -> Result<bool, ConfigReadStop> {
    if let Some(holds) = include_condition_by_repo(cond, Some(from), &inc.repo) {
        // `prepare_include_condition_pattern()`'s `error()` (config.c:214-219) is
        // only for a value with no file behind it, which this is not.
        return Ok(holds.unwrap_or(true));
    }
    let Some(glob) = cond.strip_prefix("hasconfig:remote.*.url:") else {
        // Unknown conditionals are always false.
        return Ok(false);
    };
    // ```c
    // if (inc->opts->unconditional_remote_url)
    //         return 1;
    // if (!inc->remote_urls)
    //         populate_remote_urls(inc);
    // return at_least_one_url_matches_glob(cond, cond_len, inc->remote_urls);
    // ```
    //
    // (`include_by_remote_url()`, config.c:385-394.)
    if inc.unconditional_remote_url {
        return Ok(true);
    }
    if inc.remote_urls.is_none() {
        inc.remote_urls = Some(populate_remote_urls(inc)?);
    }
    // `at_least_one_url_matches_glob()` (config.c:368-383): `wildmatch()` with
    // `WM_PATHNAME`.
    let urls = inc.remote_urls.as_deref().unwrap_or_default();
    Ok(urls.iter().any(|url| {
        gix::glob::wildmatch(glob.into(), url.as_str().into(), gix::glob::wildmatch::Mode::NO_MATCH_SLASH_LITERAL)
    }))
}

/// `populate_remote_urls()` (config.c:338-350): the whole of `inc->config_source`
/// read again with `add_remote_url()` as the callback and
/// `opts.unconditional_remote_url` set, so every `hasconfig:remote.*.url:`
/// include is followed under `forbid_remote_url()`. A refusal on the way is the
/// refusal of the read that asked.
fn populate_remote_urls(inc: &IncludeData) -> Result<Vec<String>, ConfigReadStop> {
    use gix::bstr::ByteSlice as _;

    let mut gather = IncludeData {
        respect: inc.respect,
        unconditional_remote_url: true,
        fn_: IncludeCallback::AddRemoteUrl,
        repo: inc.repo.clone(),
        source: inc.source.clone(),
        remote_urls: Some(Vec::new()),
        scope: inc.scope,
    };
    match &inc.source {
        UrlSource::File(file) => {
            gather.scope = file.scope;
            read_config_file_with(&file.path, &file.shown, 0, None, &mut gather)?;
        }
        UrlSource::Sequence { files, cmdline } => {
            for file in files {
                gather.scope = file.scope;
                read_config_file_with(&file.path, &file.shown, 0, None, &mut gather)?;
            }
            // `git_config_from_parameters()` (config.c:731-790) ends the sequence;
            // gitoxide's environment layer is built from the same two variables in
            // the same order.
            if *cmdline {
                let params = gix::config::File::from_env(Default::default()).ok().flatten();
                if let (Some(params), Some(urls)) = (params, gather.remote_urls.as_mut()) {
                    for remote in params.sections_by_name("remote").into_iter().flatten() {
                        if remote.header().subsection_name().is_some() {
                            urls.extend(remote.values("url").iter().map(|url| url.to_str_lossy().into_owned()));
                        }
                    }
                }
            }
        }
    }
    Ok(gather.remote_urls.unwrap_or_default())
}

/// `handle_path_include()` (config.c:142-191) for the include value `value` read
/// from `from` (spelled `from_shown`) on line `line` at include depth `depth`.
fn handle_path_include(
    from: &std::path::Path,
    from_shown: &str,
    value: Option<&str>,
    line: usize,
    depth: usize,
    segments: Option<&mut Vec<ConfigSegment>>,
    inc: &mut IncludeData,
) -> Result<(), ConfigReadStop> {
    // ```c
    // if (!path)
    //         return config_error_nonbool("include.path");
    // ```
    //
    // (config.c:150-151.) The entry has been passed along already; the callback's
    // failure then ends the parse on the entry's own line.
    let Some(value) = value else {
        return Err(ConfigReadStop::BadLine {
            shown: from_shown.to_owned(),
            line,
            preface: Some("error: missing value for 'include.path'".to_owned()),
        });
    };
    // ```c
    // expanded = interpolate_path(path, 0);
    // if (!expanded)
    //         return error(_("could not expand include path '%s'"), path);
    // ```
    //
    // (config.c:153-155.)
    let Some(expanded) = crate::setup::interpolate_path(value) else {
        return Err(ConfigReadStop::BadLine {
            shown: from_shown.to_owned(),
            line,
            preface: Some(format!("error: could not expand include path '{value}'")),
        });
    };
    // ```c
    // if (!is_absolute_path(path)) {
    //         slash = find_last_dir_sep(kvi->filename);
    //         if (slash)
    //                 strbuf_add(&buf, kvi->filename, slash - kvi->filename + 1);
    //         strbuf_addstr(&buf, path);
    // ```
    //
    // The name is built by text, so the diagnostic spells it as the including
    // file was spelled; the file opened is the same one, found from where this
    // process actually reads `from`.
    let (path, shown) = if expanded.is_absolute() {
        (expanded.clone(), expanded.to_string_lossy().into_owned())
    } else {
        let dir = from_shown.rfind('/').map_or("", |slash| &from_shown[..=slash]);
        let shown = format!("{dir}{}", expanded.to_string_lossy());
        let path = match from.parent() {
            Some(parent) => parent.join(&expanded),
            None => expanded.clone(),
        };
        (path, shown)
    };
    // `if (!access_or_die(path, R_OK, 0))`: a missing include is skipped.
    if std::fs::File::open(&path).is_err() {
        return Ok(());
    }
    // `if (++inc->depth > MAX_INCLUDE_DEPTH) die(_(include_depth_advice), …)`.
    if depth + 1 > MAX_INCLUDE_DEPTH {
        return Err(ConfigReadStop::IncludeDepth { path: shown, from: from_shown.to_owned() });
    }
    // `git_config_from_file_with_options()` opens it with `fopen_or_warn()`, and
    // `git_fopen()` refuses a directory with EISDIR (FREAD_READS_DIRECTORIES), so
    // the include fails with a warning and the includer's parse ends on its line.
    if path.is_dir() {
        return Err(ConfigReadStop::BadLine {
            shown: from_shown.to_owned(),
            line,
            preface: Some(format!("warning: unable to access '{shown}': Is a directory")),
        });
    }
    read_config_file_with(&path, &shown, depth + 1, segments, inc)
}

/// How the message spells `$GIT_DIR`, which is not a constant: git prints what
/// setup left in `$GIT_DIR`, and not every command gets there the same way.
///
/// `setup_git_directory()` chdirs to the top of the work tree and keeps the
/// relative `.git` the discovery walk found, so every `RUN_SETUP` verb names
/// `.git/config` from anywhere inside the work tree. `cmd_init_db()` does not use
/// that setup at all — it resolves the directory itself and calls
/// `set_git_dir(real_path(...))` — so `git init` in a repository whose config is
/// malformed names the *absolute* path. Both measured against git 2.55.0 in the
/// same repository:
///
/// ```text
/// $ git status
/// fatal: bad config line 8 in file .git/config
/// $ git init
/// fatal: bad config line 8 in file /tmp/rr/.git/config
/// ```
///
/// Ignored by [`ConfigScopes::EarlyGlobal`], whose files are named by absolute
/// path in every case.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GitDirNaming {
    /// `.git/config` — what `setup_git_directory()` leaves behind.
    AsDiscovered,
    /// The resolved path, as `cmd_init_db()`'s `real_path()` produces.
    Absolute,
}

/// The first config file in `scopes` that will not parse, as
/// `(path as git would print it, 1-based line)`.
///
/// The walk has to be its own thing rather than a question asked of a loaded
/// snapshot: by the time gitoxide reports the failure the file is gone from the
/// error — `gix_config::file::init::Error::Parse` carries only
/// `gix_config::parse::Error`, which knows the line but not the path. So the
/// candidates are re-derived in `do_git_config_sequence()` order (config.c:
/// system, XDG, user, repository, worktree) and each is parsed on its own; the
/// first refusal is the one git would have died on, because git aborts the whole
/// sequence at that same point.
///
/// `include.path` is followed where it is read, as [`read_config_file_like_git`]
/// does — an included file that will not parse is named by its own path, not the
/// includer's, and a circular chain dies at `MAX_INCLUDE_DEPTH` — and so is an
/// `includeIf.<condition>.path` whose condition holds for the reader `scopes`
/// stands for: `read_very_early_config()` and `read_early_config()` pass no
/// repository (config.c:1711, :1727), so `onbranch:` and `worktree:` never hold
/// there, and the former has no `git_dir` for `gitdir:` either. A
/// `hasconfig:remote.*.url:` condition gathers its URLs from the whole sequence
/// that reader covers, the command line included unless it is the very early one
/// (`opts.ignore_cmdline`, config.c:1724).
pub fn first_unparsable_config_file(scopes: ConfigScopes, naming: GitDirNaming) -> Option<ConfigReadStop> {
    // `read_early_config()` and `repo_read_config()` (config.c:1687-1711,
    // :2299-2315) hand `config_with_options()` the whole sequence, so the system,
    // XDG and user files are read again under this reader's `git_config_include()`
    // (config.c:419-447): a condition the very early read could not take — a
    // `gitdir:`, an `onbranch:`, a `hasconfig:remote.*.url:` whose URL is in the
    // repository's config — holds now, and its include is followed or refused
    // where it sits in the global file. A line those files cannot parse already
    // ended the run in the very early read.
    let mut files = match scopes {
        ConfigScopes::EarlyGlobal => Vec::new(),
        ConfigScopes::Repository | ConfigScopes::EarlyRepository => {
            config_file_sequence(ConfigScopes::EarlyGlobal, naming)
        }
    };
    files.extend(config_file_sequence(scopes, naming));
    first_unparsable_of(scopes, naming, &files, None)
}

/// The read `git config --list` makes of the whole sequence under
/// `show_all_config()` (builtin/config.c:1055-1063): system, XDG and user
/// configuration, then the repository's, with includes. On a refusal, the stop
/// and every stretch the callback was handed ahead of it, which `--list` has
/// printed by the time git dies.
pub fn listing_stop(naming: GitDirNaming) -> Option<(ConfigReadStop, Vec<ConfigSegment>)> {
    let mut files = config_file_sequence(ConfigScopes::EarlyGlobal, naming);
    files.extend(config_file_sequence(ConfigScopes::Repository, naming));
    let mut segments = Vec::new();
    let stop = first_unparsable_of(ConfigScopes::Repository, naming, &files, Some(&mut segments))?;
    Some((stop, segments))
}

/// [`first_unparsable_config_file`] over `files`, read as the reader `scopes`
/// stands for reads them.
fn first_unparsable_of(
    scopes: ConfigScopes,
    naming: GitDirNaming,
    files: &[ConfigCandidate],
    mut segments: Option<&mut Vec<ConfigSegment>>,
) -> Option<ConfigReadStop> {
    let (repo, urls_from) = match scopes {
        ConfigScopes::EarlyGlobal => (IncludeRepo::none(), files.to_vec()),
        ConfigScopes::EarlyRepository | ConfigScopes::Repository => {
            let mut all = config_file_sequence(ConfigScopes::EarlyGlobal, naming);
            all.extend(config_file_sequence(scopes, naming));
            (IncludeRepo::current(scopes == ConfigScopes::Repository), all)
        }
    };
    let cmdline = scopes != ConfigScopes::EarlyGlobal;
    let mut inc = IncludeData::new(true, repo, UrlSource::Sequence { files: urls_from, cmdline });
    files.iter().find_map(|candidate| {
        inc.scope = candidate.scope;
        read_config_file_with(&candidate.path, &candidate.shown, 0, segments.as_deref_mut(), &mut inc).err()
    })
}

/// One file of the config sequence: where it lives, and how git names it.
#[derive(Clone)]
struct ConfigCandidate {
    /// The path to open.
    path: PathBuf,
    /// The path as git's message spells it — the string git passed to
    /// `git_config_from_file()`, which is absolute for the global scopes and
    /// `$GIT_DIR`-relative for a discovered repository.
    shown: String,
    /// The scope git reads it under.
    scope: gix::config::Source,
}

/// The 1-based line `git_parse_source()` would refuse in `bytes`, or `None` when
/// git's parser would accept the whole thing.
///
/// Two refusals, because gitoxide's parser is the stricter one in some places
/// and the looser one in others: whatever its own parser rejects outright, plus
/// [`unterminated_valueless_key`] for the form it accepts and git does not.
pub fn first_bad_config_line(bytes: &[u8]) -> Option<usize> {
    match gix::config::parse::Events::from_bytes(bytes, None) {
        Err(err) => Some(err.line_number()),
        Ok(events) => unterminated_valueless_key(&events),
    }
}

/// git's `handle_extension()` (setup.c) refusing an `extensions.<key>` *value*,
/// as `(the `error:` line, the `fatal:` line)`, or `None` when every one of them
/// names a value git knows.
///
/// `check_repo_format()` is a config *callback*, so `return -1` from it stops
/// `git_parse_source()` where it stands: the value diagnostic prints first and
/// the reader's own `bad config line <n> in file <path>` follows, naming the line
/// the offending key sits on. That is why this is not part of
/// [`repository_format_refusal`] — the refusal happens while the file is being
/// read, before `verify_repository_format()` looks at the version at all.
///
/// ```text
/// error: invalid value for 'extensions.objectformat': 'bogus'
/// fatal: bad config line 12 in file .git/config
/// ```
///
/// Covers the extensions whose value git looks up in a table
/// ([`validated_extension`]). The valueless form is left alone: git answers that
/// one with `config_error_nonbool()`'s `missing value for '<key>'`, a different
/// message, and gitoxide's parser renders it as an empty value rather than as an
/// absent one — so an empty value is passed over here rather than reported as the
/// wrong half of the pair.
///
/// The two boolean v0 extensions are the exception to the pair:
/// `handle_extension_v0()` reads them with `git_config_bool()`, which `die()`s
/// on a value it cannot parse, so there is no `error:` line and the `fatal:` line
/// is `bad boolean config value '<value>' for 'extensions.<key>'`.
pub fn extension_value_refusal(naming: GitDirNaming) -> Option<(Option<String>, String)> {
    for candidate in config_file_sequence(ConfigScopes::Repository, naming) {
        let Ok(bytes) = std::fs::read(&candidate.path) else {
            continue;
        };
        // `read_repository_format()` runs `handle_extension()` over `<commondir>/config` alone
        // (setup.c); an `extensions.<key>` in `config.worktree` is never examined. The valueless
        // `core.worktree` is a different arm and does reach it.
        let in_worktree_config = candidate.path.file_name().is_some_and(|name| name == "config.worktree");
        // Every refusal comes from the one `check_repo_format()` pass over the
        // file, so whichever key sits first is the one reported.
        let extension = if in_worktree_config { None } else { first_invalid_extension_value(&bytes) };
        let worktree = first_valueless_core_worktree(&bytes).map(|line| {
            let refusal = ExtensionRefusal::Invalid {
                key: "core.worktree",
                value: None,
            };
            (refusal, line)
        });
        let Some((refusal, line)) = [extension, worktree]
            .into_iter()
            .flatten()
            .min_by_key(|(_, line)| *line)
        else {
            continue;
        };
        let bad_line = || format!("bad config line {line} in file {}", candidate.shown);
        return Some(match refusal {
            ExtensionRefusal::Invalid {
                key,
                value: Some(value),
            } => (Some(format!("invalid value for '{key}': '{value}'")), bad_line()),
            ExtensionRefusal::Invalid { key, value: None } => {
                (Some(format!("missing value for '{key}'")), bad_line())
            }
            // `git_config_bool()` dies itself (config.c), so the reader never
            // gets to add its `bad config line`.
            ExtensionRefusal::BadBool { key, value } => {
                (None, format!("bad boolean config value '{value}' for '{key}'"))
            }
        });
    }
    None
}

/// Why `check_repo_format()` stopped on an `extensions.<key>` (or
/// `core.worktree`) line.
enum ExtensionRefusal {
    /// `handle_extension()`'s `error(_("invalid value for '%s': '%s'"))`, or
    /// `config_error_nonbool()`'s `missing value for '%s'` when `value` is `None`
    /// — both `return -1`, so the reader's `bad config line` follows.
    Invalid {
        key: &'static str,
        value: Option<String>,
    },
    /// `handle_extension_v0()`'s `git_config_bool()` on `preciousobjects` /
    /// `worktreeconfig` (setup.c:622, 630) — a direct `die()`.
    BadBool { key: &'static str, value: String },
}

/// The 1-based line of the first valueless `core.worktree` in `bytes`.
///
/// `check_repo_format()` ends by handing every key to `read_worktree_config()`
/// (setup.c:613), which answers `if (!value) return config_error_nonbool(var);`
/// for `core.worktree` (setup.c:519-521) — so a bare `worktree` under `[core]`
/// stops the reader with `missing value for 'core.worktree'` and the reader's
/// `bad config line`. `worktree =` carries the empty string, not NULL, and passes.
/// gitoxide represents the NULL form as a `Value` that no `KeyValueSeparator`
/// preceded.
fn first_valueless_core_worktree(bytes: &[u8]) -> Option<usize> {
    use gix::bstr::ByteSlice as _;
    use gix::config::parse::EventRef;

    let events = gix::config::parse::Events::from_bytes(bytes, None).ok()?;
    let mut line = 1usize;
    let mut in_core = false;
    let mut at_worktree = false;
    for event in events.iter() {
        match event {
            EventRef::Newline(nl) => {
                line += nl.iter().filter(|&&b| b == b'\n').count();
            }
            EventRef::SectionHeader {
                name,
                subsection_name,
                ..
            } => {
                in_core = subsection_name.is_none()
                    && name.to_str_lossy().eq_ignore_ascii_case("core");
                at_worktree = false;
            }
            EventRef::SectionValueName(name) => {
                at_worktree = in_core && name.to_str_lossy().eq_ignore_ascii_case("worktree");
            }
            EventRef::Whitespace(_) => {}
            EventRef::Value(_) if at_worktree => return Some(line),
            _ => at_worktree = false,
        }
    }
    None
}

/// The first `extensions.<key> = <value>` in `bytes` whose value git refuses, as
/// `(the refusal, the 1-based line)`.
fn first_invalid_extension_value(bytes: &[u8]) -> Option<(ExtensionRefusal, usize)> {
    use gix::bstr::ByteSlice as _;
    use gix::config::parse::EventRef;

    let events = gix::config::parse::Events::from_bytes(bytes, None).ok()?;
    let mut line = 1usize;
    let mut in_extensions = false;
    let mut pending: Option<(&'static str, ExtensionValue)> = None;
    for event in events.iter() {
        match event {
            EventRef::Newline(nl) => {
                line += nl.iter().filter(|&&b| b == b'\n').count();
            }
            EventRef::SectionHeader {
                name,
                subsection_name,
                ..
            } => {
                // `skip_prefix(var, "extensions.", &ext)` runs on the key
                // `git_config_parse_key()` built, so `[extensions "x"]` yields
                // `extensions.x.<name>` and matches no extension git knows.
                in_extensions = subsection_name.is_none()
                    && name.to_str_lossy().eq_ignore_ascii_case("extensions");
                pending = None;
            }
            EventRef::SectionValueName(name) => {
                pending = if in_extensions {
                    validated_extension(name.to_str_lossy().as_ref())
                } else {
                    None
                };
            }
            EventRef::Value(raw) => {
                let Some((key, check)) = pending.take() else {
                    continue;
                };
                let value = gix::config::value::normalize(raw);
                if value.is_empty() {
                    continue;
                }
                let text = value.to_str_lossy().into_owned();
                match check {
                    ExtensionValue::Table(allowed) if !allowed.contains(&text.as_str()) => {
                        let value = Some(text);
                        return Some((ExtensionRefusal::Invalid { key, value }, line));
                    }
                    ExtensionValue::Bool if crate::optint::maybe_bool(&text).is_none() => {
                        return Some((ExtensionRefusal::BadBool { key, value: text }, line));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    None
}

/// The `extensions.<key>`s whose value `handle_extension()` (setup.c) resolves
/// through a lookup table and refuses when the lookup misses, with git's own
/// lower-case spelling of the key — the literal it passes to `error()`, not the
/// spelling the file used — and the names its table holds.
///
/// `hash_algo_by_name()` (hash.c) and `ref_storage_format_by_name()` (refs.c)
/// both compare with `strcmp`, so the value is case-*sensitive* even though the
/// key is not.
///
/// `handle_extension_v0()` adds the two it reads with `git_config_bool()`
/// (setup.c:622, 630), whose value must be one `git_parse_maybe_bool()` accepts.
fn validated_extension(name: &str) -> Option<(&'static str, ExtensionValue)> {
    const HASHES: &[&str] = &["sha1", "sha256"];
    const REF_STORAGES: &[&str] = &["files", "reftable"];
    Some(match name.to_ascii_lowercase().as_str() {
        "objectformat" => ("extensions.objectformat", ExtensionValue::Table(HASHES)),
        "compatobjectformat" => ("extensions.compatobjectformat", ExtensionValue::Table(HASHES)),
        "refstorage" => ("extensions.refstorage", ExtensionValue::Table(REF_STORAGES)),
        "preciousobjects" => ("extensions.preciousobjects", ExtensionValue::Bool),
        "worktreeconfig" => ("extensions.worktreeconfig", ExtensionValue::Bool),
        _ => return None,
    })
}

/// How [`validated_extension`]'s keys have their value checked.
enum ExtensionValue {
    /// One of the names a lookup table holds.
    Table(&'static [&'static str]),
    /// Anything `git_parse_maybe_bool()` accepts.
    Bool,
}


/// The line of the first valueless key that is not the last thing on its line,
/// which git's `get_value()` refuses and gitoxide's parser accepts.
///
/// git reads the name, skips spaces and tabs, and then allows exactly two
/// continuations — end of line, or `=` and a value (config.c, `get_value()`):
///
/// ```c
/// while (c == ' ' || c == '\t')
///         c = get_next_char(cs);
///
/// value = NULL;
/// if (c != '\n') {
///         if (c != '=')
///                 return -1;
///         value = parse_value(cs);
///         if (!value)
///                 return -1;
/// }
/// ```
///
/// `return -1` is what `git_parse_source()` turns into `bad config line %d in
/// file %s`. gitoxide's parser instead ends the implicit-boolean form wherever it
/// stands and carries on, so `garbage line` becomes the two valueless names
/// `garbage` and `line` rather than a refusal, and `b ; c` becomes a valueless
/// `b` followed by a comment. Measured against git 2.55.0, with the file as the
/// global config and `git config --list` reading it:
///
/// ```text
/// [a]\nb\n          rc=0, lists `a.b`      [a]\nb ; c\n   fatal: bad config line 2
/// [a]\nb   \n       rc=0, lists `a.b`      [a]\nb # c\n   fatal: bad config line 2
/// [a]\nb            rc=0, lists `a.b`      [a]\nb;c\n     fatal: bad config line 2
/// [a]\nb\t\n        rc=0, lists `a.b`      [a]\nb c\n     fatal: bad config line 2
/// ```
///
/// This is a check over the event stream gitoxide already produced rather than a
/// second parser: a valueless key is a `Value` event sitting directly after its
/// name (with only `Whitespace` between), and git's rule is that the next event
/// must be the line ending or the end of the file.
fn unterminated_valueless_key(events: &gix::config::parse::Events) -> Option<usize> {
    use gix::config::parse::EventRef;

    let mut line = 1usize;
    // Whether the last significant event was a name, and then whether the value
    // that followed it was the implicit (valueless) one.
    let mut after_name = false;
    let mut after_implicit_value = false;
    for event in events.iter() {
        match event {
            EventRef::Whitespace(_) => continue,
            EventRef::Newline(nl) => {
                line += nl.iter().filter(|&&b| b == b'\n').count();
                after_name = false;
                after_implicit_value = false;
            }
            EventRef::SectionValueName(_) => {
                if after_implicit_value {
                    return Some(line);
                }
                after_name = true;
                after_implicit_value = false;
            }
            EventRef::Value(_) if after_name => {
                after_name = false;
                after_implicit_value = true;
            }
            other => {
                if after_implicit_value && matches!(other, EventRef::Comment { .. }) {
                    return Some(line);
                }
                after_name = false;
                after_implicit_value = false;
            }
        }
    }
    None
}

/// The files `do_git_config_sequence()` would open for `scopes`, in its order.
///
/// The two *global* scopes are delegated to gitoxide's
/// `Source::storage_location()`, which already implements git's environment rules
/// for them — `GIT_CONFIG_GLOBAL` replacing a scope outright, `XDG_CONFIG_HOME`
/// falling back to `$HOME/.config` — and reads nothing but the environment to do
/// it. Duplicates are possible (`GIT_CONFIG_GLOBAL` answers for both the XDG and
/// the user scope); reading the same file twice reaches the same verdict, so
/// [`first_unparsable_config_file`] answers as git, which reads it once.
///
/// The *system* scope is not, and `Source::GitInstallation` is absent entirely:
/// both can start a `git` subprocess, and this list is built on every invocation.
/// See [`system_config_path`] for the whole of that reasoning — it is the reason
/// this function must not grow a `storage_location()` call for either scope.
fn config_file_sequence(scopes: ConfigScopes, naming: GitDirNaming) -> Vec<ConfigCandidate> {
    use gix::config::Source;

    let mut out = Vec::new();
    if scopes == ConfigScopes::EarlyGlobal {
        let mut env = |name: &str| std::env::var_os(name);
        if let Some(path) = system_config_path(&mut env) {
            let shown = path.to_string_lossy().into_owned();
            out.push(ConfigCandidate { path, shown, scope: Source::System });
        }
        // The two global scopes, in `do_git_config_sequence()` order — XDG
        // before user. Neither reads anything but the environment.
        for source in [Source::Git, Source::User] {
            if let Some(path) = source.storage_location(&mut env) {
                let shown = path.to_string_lossy().into_owned();
                out.push(ConfigCandidate { path, shown, scope: source });
            }
        }
        return out;
    }

    let Some(dirs) = repository_directories() else {
        return out;
    };
    // `opts.commondir` is what the repository config is read from, so a linked
    // worktree reads the main repository's `config` and only `config.worktree`
    // is its own (config.c:1590-1600).
    out.push(dirs.candidate(&dirs.common_dir, "config", Source::Local, naming));
    if scopes == ConfigScopes::Repository && worktree_config_enabled(&dirs.common_dir.join("config")) {
        out.push(dirs.candidate(&dirs.git_dir, "config.worktree", Source::Worktree, naming));
    }
    out
}

/// git's `git_system_config()` (config.c:1499-1506) — the *only* system-scope
/// file `do_git_config_sequence()` reads.
///
/// ```c
/// char *git_system_config(void)
/// {
///         char *system_config = xstrdup_or_null(getenv("GIT_CONFIG_SYSTEM"));
///         if (!system_config)
///                 system_config = system_path(ETC_GITCONFIG);
///         normalize_path_copy(system_config, system_config);
///         return system_config;
/// }
/// ```
///
/// # Why this is hand-rolled instead of `Source::storage_location()`
///
/// **It must not be able to spawn a process, and `storage_location()` can.**
///
/// The gate this feeds runs on *every* invocation, before any argument is looked
/// at. `Source::GitInstallation.storage_location()` calls
/// `gix_path::env::installation_config()`, which locates the file by running
/// `git config -lz --show-origin --name-only` (gix-path/src/env/git/mod.rs:181)
/// — its own documentation says "both may spawn git once". zvcs's shipped
/// installation model is a `git` on `PATH` that *is* zvcs
/// (`~/.zvcs/bin/git` shadows git), so that child runs the gate, which spawns
/// another child, which runs the gate: an unbounded process fan-out that never
/// terminates. It was reproduced as `git init -q --bare` hanging with a `git`
/// shim first on `PATH`, and disappearing under `GIT_CONFIG_NOSYSTEM=1` —
/// exactly the variable `installation_config()` honours.
/// `Source::System.storage_location()` has the same hazard on Windows, where it
/// falls back to `system_prefix()` → `core_dir()` → `git --exec-path`.
///
/// Of the ways to break that loop, this is the one the C source settles:
///
/// * **Memoising the probe does not work.** The recursion is *across* processes.
///   Each child is a fresh process with a fresh `LazyLock`, so a per-process
///   cache still leaves one spawn per generation and the fan-out is unchanged.
/// * **Resolving the installation config without a subprocess is not possible**
///   off Windows. The value is *defined* as "ask the `git` in `PATH` where its
///   configuration is", and for zvcs that `git` is zvcs.
/// * **`installation_config_unsuppressed()` answers a different question** ("where
///   is git installed", for `etc/gitattributes` and friends) and spawns just the
///   same, so it is no use here either.
/// * **Dropping the scope is correct on its own terms.** `do_git_config_sequence()`
///   (config.c:1547-1613) reads `git_system_config()`, then `xdg_config`, then
///   `user_config`, then the repository pair, then the command line — and nothing
///   else. There is no installation-config scope anywhere in git. It is a
///   gitoxide concept for behaving like the git that is installed *alongside* it,
///   which is not a relationship zvcs has with itself. Naming such a file in
///   `bad config line <n> in file <path>` would be inventing a diagnostic git
///   cannot produce.
///
/// So the scope is gone from the sequence and the system path is derived the way
/// `git_system_config()` derives it, from the environment and a compiled-in
/// default. Nothing on this path starts a process.
///
/// `GIT_CONFIG_NOSYSTEM` is honoured because `git_config_system()`
/// (config.c:1542-1545) — `return !git_env_bool("GIT_CONFIG_NOSYSTEM", 0);` —
/// gates the whole system read on it in `do_git_config_sequence()` (config.c:1574).
///
/// The truthiness test is `git_parse_maybe_bool()`'s, through
/// [`crate::optint::maybe_bool`]: the words, the empty string for false, and any
/// base-0 integer as its truthiness — so `0x10` and `1k` switch the scope off and
/// `0x0` leaves it on, as they do in git. It used to be gitoxide's
/// `config::Boolean::try_from`, which accepts a narrower grammar and *silently
/// keeps the scope enabled* for anything it cannot read; git dies instead.
///
/// The refusal itself is not raised here. `git_config_system()` is reached from
/// `read_very_early_config()`, which `init_git()` runs before `cmd_main()` sees
/// the command line, so a malformed value refuses the invocation before any verb
/// exists to report it against — including `git --version`. `run_command()`
/// (lib.rs) makes that call at the top of the process for exactly that reason,
/// and by the time this function runs the value is already known to parse. The
/// call is kept here as well because [`crate::alias`] and the config-listing
/// paths reach this without going through the dispatcher.
fn system_config_path(env: &mut dyn FnMut(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    let nosystem = env("GIT_CONFIG_NOSYSTEM")
        .map(|raw| raw.to_string_lossy().into_owned())
        .is_some_and(|raw| crate::setup::git_env_bool_value("GIT_CONFIG_NOSYSTEM", &raw));
    if nosystem {
        return None;
    }
    if let Some(path) = env("GIT_CONFIG_SYSTEM") {
        return Some(PathBuf::from(path));
    }
    system_path_etc_gitconfig()
}

/// `system_path(ETC_GITCONFIG)` for this build.
///
/// On a Unix build `ETC_GITCONFIG` is absolute and `system_path()` returns it
/// unchanged, which is the same answer gitoxide reaches through
/// `system_prefix()` — that function is a constant `/` off Windows
/// (gix-path/src/env/mod.rs:230-240), so there is no difference to preserve and
/// no reason to call it.
///
/// On Windows the prefix is discovered by running `git --exec-path`, which is the
/// spawn this whole function exists to avoid. The scope is skipped there rather
/// than probed: the gate then names no file, the command falls back to the port's
/// own diagnostic, and nothing recurses. Naming nothing is a degradation; a
/// process fan-out is a hang.
pub(crate) fn system_path_etc_gitconfig() -> Option<PathBuf> {
    if cfg!(windows) {
        None
    } else {
        Some(PathBuf::from("/etc/gitconfig"))
    }
}

/// The `$GIT_DIR` and `$GIT_COMMON_DIR` of the repository the current directory
/// is in, plus what setup would have made `$GIT_DIR` *look* like.
struct RepositoryDirs {
    git_dir: PathBuf,
    common_dir: PathBuf,
    /// `Some(top)` for a repository with a work tree, used to decide whether
    /// git's message would say the bare `.git`.
    work_tree: Option<PathBuf>,
    /// `$GIT_DIR` named the repository outright, which is git's
    /// `GIT_DIR_EXPLICIT`: `setup_explicit_git_dir()` installs the variable's
    /// own spelling and never chdirs, so the message repeats it verbatim —
    /// `GIT_DIR=.git` gives `.git/config` and an absolute one gives an absolute
    /// path. Both measured against git 2.55.0.
    explicit: bool,
}

impl RepositoryDirs {
    /// One candidate under `dir`, named the way git's message names it.
    ///
    /// `setup_git_directory()` chdirs to the top of the work tree and leaves
    /// `$GIT_DIR` as the relative `.git` it discovered, which is why git prints
    /// `.git/config` from anywhere inside the work tree and an absolute path for
    /// an explicit `$GIT_DIR` or a `--separate-git-dir` repository. Both were
    /// measured against git 2.55.0.
    fn candidate(&self, dir: &std::path::Path, file: &str, scope: gix::config::Source, naming: GitDirNaming) -> ConfigCandidate {
        let shown_dir = match &self.work_tree {
            _ if naming == GitDirNaming::Absolute => crate::setup::realpath(dir),
            _ if self.explicit => dir.to_path_buf(),
            Some(top)
                if crate::setup::realpath(dir) == crate::setup::realpath(&top.join(".git")) =>
            {
                std::path::Path::new(".git").to_path_buf()
            }
            // A git directory the walk found by standing in it (a bare repository, or the
            // inside of a `.git`): `setup_bare_git_dir()` chdirs to its top and calls
            // `set_git_dir(".")`, so the message says `./config` from every depth.
            None => std::path::Path::new(".").to_path_buf(),
            _ => dir.to_path_buf(),
        };
        let shown = shown_dir.join(file).to_string_lossy().into_owned();
        ConfigCandidate {
            path: dir.join(file),
            shown,
            scope,
        }
    }
}

/// `include_condition_is_true()` (config.c:393-417, git 2.56) for an `includeIf.<cond>.path`
/// read from the command line, which `do_git_config_sequence()` evaluates against
/// the repository setup found (`opts->git_dir`, `data->repo`). Located without
/// opening the repository: opening reads this very configuration.
///
/// * `gitdir:` / `gitdir/i:` — `include_by_path()` (:238-292): the pattern is
///   `~`-expanded, made `**/`-relative unless absolute, `**`-completed when it
///   names a directory, and wildmatched with `WM_PATHNAME` against the realpath
///   of the git directory, then against its plain absolute path. A `./` pattern
///   is `prepare_include_condition_pattern()`'s own error (:214-219), the `Err`:
///   a command-line value has no file for it to be relative to.
/// * `worktree:` / `worktree/i:` — the same `include_by_path()` against the work
///   tree (git 2.56); a bare repository has none, which is false.
/// * `onbranch:` — `include_by_branch()` (:297-320): the short name of the branch
///   `HEAD` points at, same pattern completion, `WM_PATHNAME`.
/// * `hasconfig:remote.*.url:` — `include_by_remote_url()` (:385-394) has to
///   read the remote URLs first, and `populate_remote_urls()` reads the whole
///   sequence with `unconditional_remote_url` set, which treats this very
///   condition as true. So for a relative path the answer is always yes.
///
/// Anything else is an unknown condition, which is false.
pub(crate) fn command_line_include_condition(cond: &str) -> Result<bool, String> {
    match include_condition_by_repo(cond, None, &IncludeRepo::current(true)) {
        Some(Some(holds)) => Ok(holds),
        Some(None) => Err("relative config include conditionals must come from files".to_owned()),
        None => Ok(cond.starts_with("hasconfig:remote.*.url:")),
    }
}

/// The repository conditions of `include_condition_is_true()` (config.c:393-417):
/// `gitdir:`, `gitdir/i:`, `worktree:`, `worktree/i:` and `onbranch:`, for an
/// `includeIf` read from the file at `from`, or from no file at all (the command
/// line). `None` when `cond` is none of them; `Some(None)` for
/// `prepare_include_condition_pattern()`'s `error()` (config.c:214-219), a `./`
/// pattern with no file behind it.
fn include_condition_by_repo(cond: &str, from: Option<&std::path::Path>, repo: &IncludeRepo) -> Option<Option<bool>> {
    let complete = |mut pattern: String| {
        // `add_trailing_starstar_for_dir()` (config.c:193-197).
        if pattern.ends_with('/') {
            pattern.push_str("**");
        }
        pattern
    };
    let matches = |pattern: &str, text: &str, icase: bool| {
        let mut mode = gix::glob::wildmatch::Mode::NO_MATCH_SLASH_LITERAL;
        if icase {
            mode |= gix::glob::wildmatch::Mode::IGNORE_CASE;
        }
        gix::glob::wildmatch(pattern.into(), text.into(), mode)
    };
    // `include_by_path()` (config.c:238-292) against the git directory or, for
    // `worktree:`, `repo_get_work_tree()`.
    let by_path = |path: Option<PathBuf>, pattern: &str, icase: bool| {
        // `if (!path) goto done;`
        let Some(path) = path else { return Some(false) };
        // `prepare_include_condition_pattern()` (config.c:199-236): `~` expanded
        // (a failure leaves the pattern as written), a `./` pattern made relative
        // to the realpath of the including file's directory with that directory
        // as a literal prefix, anything else not absolute put under `**/`.
        let expanded = crate::setup::interpolate_path(pattern)
            .map_or_else(|| pattern.to_owned(), |p| p.to_string_lossy().into_owned());
        let (pattern, prefix) = if let Some(rest) = expanded.strip_prefix("./") {
            let from = from?;
            let real = crate::setup::realpath(from);
            let dir = real.parent().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default();
            let prefix = dir.len() + 1;
            (complete(format!("{dir}/{rest}")), prefix)
        } else if std::path::Path::new(&expanded).is_absolute() {
            (complete(expanded), 0)
        } else {
            (complete(format!("**/{expanded}")), 0)
        };
        // `strbuf_realpath(&text, path, 1)`, then on a miss
        // `strbuf_add_absolute_path(&text, path)` once more (config.c:257-289).
        let absolute = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
        for text in [crate::setup::realpath(&path), absolute] {
            let text = text.to_string_lossy().into_owned();
            if prefix > 0 {
                // Literal matching on the prefix; a mismatch is `goto done`,
                // with no second try.
                let (Some(want), Some(have)) = (pattern.get(..prefix), text.get(..prefix)) else {
                    return Some(false);
                };
                let same = if icase { want.eq_ignore_ascii_case(have) } else { want == have };
                if !same {
                    return Some(false);
                }
            }
            if matches(&pattern[prefix..], &text[prefix..], icase) {
                return Some(true);
            }
        }
        Some(false)
    };
    // Setup gives a repository named by `$GIT_DIR` alone the current directory as
    // its work tree (`setup_explicit_git_dir()`), unless `core.bare` or
    // `core.worktree` say otherwise — which is not read here.
    let work_tree = || {
        if !repo.repo {
            return None;
        }
        repository_directories().and_then(|dirs| match (dirs.work_tree, dirs.explicit) {
            (Some(top), _) => Some(top),
            (None, true) => std::env::current_dir().ok(),
            (None, false) => None,
        })
    };
    for (prefix, icase) in [("gitdir:", false), ("gitdir/i:", true)] {
        if let Some(pattern) = cond.strip_prefix(prefix) {
            return Some(by_path(repo.git_dir(), pattern, icase));
        }
    }
    for (prefix, icase) in [("worktree:", false), ("worktree/i:", true)] {
        if let Some(pattern) = cond.strip_prefix(prefix) {
            return Some(by_path(work_tree(), pattern, icase));
        }
    }
    let pattern = cond.strip_prefix("onbranch:")?;
    // `include_by_branch()` (config.c:297-320): no `data->repo` is false.
    if !repo.repo {
        return Some(Some(false));
    }
    let Some(dirs) = repository_directories() else { return Some(Some(false)) };
    let branch = match reftable_head_branch(&dirs) {
        Some(branch) => branch,
        None => {
            let head = std::fs::read_to_string(dirs.git_dir.join("HEAD")).unwrap_or_default();
            head.trim_end().strip_prefix("ref: refs/heads/").map(str::to_owned)
        }
    };
    let Some(short) = branch else { return Some(Some(false)) };
    Some(Some(matches(&complete(pattern.to_owned()), &short, false)))
}

/// `include_by_branch()`'s read of `HEAD` (config.c:305-310, git 2.56) in a
/// repository whose references live in reftables, or `None` for any other
/// repository.
///
/// ```c
/// refname = refs_resolve_ref_unsafe(get_main_ref_store(data->repo),
///                                   "HEAD", 0, NULL, &flags);
/// if (!refname || !(flags & REF_ISSYMREF) ||
///     !skip_prefix(refname, "refs/heads/", &shortname))
///         return 0;
/// ```
///
/// The `HEAD` file of such a repository is the stub `ref: refs/heads/.invalid`
/// (refs.c:2199-2220), so the branch has to come from the backend. Without
/// `RESOLVE_REF_READING` the chain may end at a reference that does not exist
/// (an unborn branch); it is followed for at most `SYMREF_MAXDEPTH` hops. The
/// inner `Option` is the branch's short name, `None` where git returns 0.
///
/// The repository is opened isolated: the command line's configuration is
/// what is being read, and the reference store does not depend on it.
fn reftable_head_branch(dirs: &RepositoryDirs) -> Option<Option<String>> {
    let bytes = std::fs::read(dirs.common_dir.join("config")).ok()?;
    let file = gix::config::File::from_bytes_no_includes(
        &bytes,
        gix::config::file::Metadata::from(gix::config::Source::Local),
        Default::default(),
    )
    .ok()?;
    // `extensions.refStorage` counts only at repository format version 1.
    let version = file.integer("core.repositoryformatversion").ok().flatten().unwrap_or(0);
    if version < 1 || file.string("extensions.refstorage").is_none_or(|v| v.as_slice() != b"reftable") {
        return None;
    }
    let Ok(repo) = gix::open_opts(&dirs.git_dir, gix::open::Options::isolated()) else {
        return Some(None);
    };
    // git's `SYMREF_MAXDEPTH`.
    const MAX_DEPTH: usize = 5;
    let mut name = String::from("HEAD");
    let mut is_symref = false;
    for _ in 0..MAX_DEPTH {
        let found = repo.refs.try_find(name.as_str()).ok().flatten();
        match found.filter(|r| r.name.as_bstr() == name.as_str()).map(|r| r.target) {
            Some(gix::refs::Target::Symbolic(next)) => {
                is_symref = true;
                name = next.as_bstr().to_string();
            }
            _ => {
                let short = name.strip_prefix("refs/heads/").filter(|_| is_symref);
                return Some(short.map(str::to_owned));
            }
        }
    }
    Some(None)
}

/// Locate the repository without opening it — opening is what fails when the
/// config will not parse, so the location has to come from the discovery walk
/// alone.
fn repository_directories() -> Option<RepositoryDirs> {
    // A command that sets up gently has been told `*nongit_ok = 1` — setup refused
    // every candidate (`$GIT_OBJECT_DIRECTORY` unusable, ownership, `safe.bareRepository`) —
    // and never reads the repository's configuration.
    if crate::setup::repository_ignored() {
        return None;
    }
    // `setup_git_directory_gently_1()` reads `$GIT_DIR` before it walks anywhere
    // and returns `GIT_DIR_EXPLICIT` when it is set, so the variable short-circuits
    // discovery entirely.
    let (git_dir, work_tree, explicit) = match std::env::var_os("GIT_DIR") {
        Some(dir) => {
            let git_dir = PathBuf::from(dir);
            if !git_dir.is_dir() {
                return None;
            }
            let work_tree = std::env::var_os("GIT_WORK_TREE").map(PathBuf::from);
            (git_dir, work_tree, true)
        }
        None => {
            let (path, _trust) = gix::discover::upwards(std::path::Path::new(".")).ok()?;
            let (git_dir, work_tree) = path.into_repository_and_work_tree_directories();
            (git_dir, work_tree, false)
        }
    };
    let common_dir = common_dir_of(&git_dir);
    Some(RepositoryDirs {
        git_dir,
        common_dir,
        work_tree,
        explicit,
    })
}

/// `get_common_dir()`: `$GIT_COMMON_DIR`, else a `commondir` file inside
/// `$GIT_DIR` redirecting the shared half of the repository elsewhere, which is
/// how a linked worktree is wired up. The file's content is a path, relative to
/// `$GIT_DIR` unless absolute; git's message shows it resolved, so a
/// `worktrees/<name>/../..` round trip is normalised away rather than printed.
fn common_dir_of(git_dir: &std::path::Path) -> PathBuf {
    match std::env::var_os("GIT_COMMON_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(text) => {
                let trimmed = text.trim_end_matches(['\n', '\r']);
                let candidate = PathBuf::from(trimmed);
                if trimmed.is_empty() {
                    git_dir.to_path_buf()
                } else if candidate.is_absolute() {
                    candidate
                } else {
                    normalize_lexically(&git_dir.join(candidate))
                }
            }
            Err(_) => git_dir.to_path_buf(),
        },
    }
}

/// Collapse `.` and `x/..` in a path without touching the filesystem, the way
/// `strbuf_normalize_path()` does — a linked worktree's `commondir` says `../..`
/// and git prints the collapsed result, not the round trip.
fn normalize_lexically(path: &std::path::Path) -> PathBuf {
    use std::path::Component;

    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // Only a real directory name may be popped; `../..` at the front
                // of a relative path has to stay.
                if out.components().next_back().is_some_and(|c| matches!(c, Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `extensions.worktreeConfig` is on, read straight out of the
/// repository config file.
///
/// It has to be read from the file rather than from a snapshot for the same
/// reason the rest of this section exists: the snapshot is what failed. The read
/// is deliberately forgiving — a file that will not parse never gets here,
/// because the caller checks it first.
fn worktree_config_enabled(config_path: &std::path::Path) -> bool {
    let Ok(bytes) = std::fs::read(config_path) else {
        return false;
    };
    let Ok(file) = gix::config::File::from_bytes_no_includes(
        &bytes,
        gix::config::file::Metadata::from(gix::config::Source::Local),
        Default::default(),
    ) else {
        return false;
    };
    matches!(file.boolean("extensions.worktreeConfig"), Ok(Some(true)))
}

/// How git's setup would have reported a repository this port could not open
/// because of its *configuration*, or `None` when the failure is not one of the
/// three that reach a user in git's own words.
///
/// The three are all raised by `read_and_verify_repository_format()`
/// (setup.c:751-816) reading `$GIT_COMMON_DIR/config` and handing the result to
/// `verify_repository_format()` (setup.c:888-925):
///
/// ```c
/// if (GIT_REPO_VERSION_READ < format->version) {
///         strbuf_addf(err, _("Expected git repo version <= %d, found %d"),
///                     GIT_REPO_VERSION_READ, format->version);
///         return -1;
/// }
/// ...
/// if (format->version == 0 && format->v1_only_extensions.nr) {
///         strbuf_addstr(err,
///                       Q_("repo version is 0, but v1-only extension found:",
///                          "repo version is 0, but v1-only extensions found:",
///                          format->v1_only_extensions.nr));
///
///         for (i = 0; i < format->v1_only_extensions.nr; i++)
///                 strbuf_addf(err, "\n\t%s",
///                             format->v1_only_extensions.items[i].string);
///         return -1;
/// }
/// ```
///
/// Each offender is appended as `"\n\t%s"`, so the message is two lines, and
/// `read_repository_format()` (setup.c:866-876) reads **only that one file** —
/// which is why `-c extensions.objectFormat=sha256` is accepted by both git and
/// this port while the same key in `.git/config` is refused by both. Measured
/// against git 2.55.0.
pub fn repository_format_message(err: &gix::config::Error) -> Option<String> {
    use gix::config::Error as E;
    match err {
        // `handle_extension()` (setup.c:653-716) classifies `objectformat` as
        // v1-only, and `check_repo_format()` (setup.c:718-749) appends the
        // extension's *suffix* — already lower-cased by the config parser — to
        // `v1_only_extensions`.
        E::ObjectFormatRequiresV1 => {
            Some("repo version is 0, but v1-only extension found:\n\tobjectformat".to_owned())
        }
        // `GIT_REPO_VERSION_READ` is 1.
        E::UnsupportedRepositoryFormatVersion { version } => {
            Some(format!("Expected git repo version <= 1, found {version}"))
        }
        _ => None,
    }
}

/// `handle_extension_v0()` (setup.c:614-634): the four extensions git honours at
/// *any* repository version, "respected even in v0-format repositories for
/// historical compatibility". They are consumed by that function and never reach
/// either offender list, so they are invisible to
/// [`verify_repository_format`] whatever the version says.
const EXTENSIONS_V0: &[&str] = &["noop", "preciousobjects", "partialclone", "worktreeconfig"];

/// `handle_extension()` (setup.c:655-716): every extension git knows about that
/// requires repository format version 1. `check_repo_format()` (setup.c:738-741)
/// appends each of these to `v1_only_extensions`, which
/// [`verify_repository_format`] complains about only when the version is 0.
///
/// The C is a chain of `strcmp(ext, …)` and this is its exact membership, in
/// source order. Anything absent from **both** lists lands in
/// `unknown_extensions`, which is the other half of the same function.
const EXTENSIONS_V1: &[&str] = &[
    "noop-v1",
    "objectformat",
    "compatobjectformat",
    "refstorage",
    "relativeworktrees",
    "submodulepathconfig",
];

/// `GIT_REPO_VERSION_READ` (repository.h): the highest `core.repositoryformatversion`
/// this build will read.
const GIT_REPO_VERSION_READ: i64 = 1;

/// What `read_repository_format()` (setup.c:857-877) collected from one config
/// file, in the shape `verify_repository_format()` consumes.
///
/// `version` is `-1` for a file that names no `core.repositoryformatversion` at
/// all, which is `REPOSITORY_FORMAT_INIT`'s value and the reason
/// `check_repository_format_gently()` (setup.c:766-769) treats a missing config
/// as a silent success:
///
/// ```c
/// /*
///  * For historical use of check_and_apply_repository_format() in git-init,
///  * we treat a missing config as a silent "ok", even when nongit_ok
///  * is unset.
///  */
/// if (candidate->version < 0)
///         return 0;
/// ```
#[derive(Default)]
struct RepositoryFormat {
    version: i64,
    /// `die_bad_number()`'s message for a `core.repositoryformatversion` that `git_config_int()`
    /// refuses: `read_repository_format()` dies on it while it reads the file, before any
    /// verdict about the format exists.
    bad_version: Option<(String, &'static str)>,
    v1_only_extensions: Vec<String>,
    unknown_extensions: Vec<String>,
}

/// `read_repository_format()` (setup.c:857-877) over one file: the whole of
/// `check_repo_format()`'s classification, and nothing else.
///
/// ```c
/// if (strcmp(var, "core.repositoryformatversion") == 0)
///         data->version = git_config_int(var, value, ctx->kvi);
/// else if (skip_prefix(var, "extensions.", &ext)) {
///         switch (handle_extension_v0(var, value, ext, data)) { … }
///         switch (handle_extension(var, value, ext, data)) {
///         case EXTENSION_OK:
///                 string_list_append(&data->v1_only_extensions, ext);
///                 return 0;
///         case EXTENSION_UNKNOWN:
///                 string_list_append(&data->unknown_extensions, ext);
///                 return 0;
///         }
/// }
/// ```
///
/// Three details are load-bearing and each is measurable:
///
/// * **One file, no includes.** `read_repository_format()` calls
///   `git_config_from_file()` directly, so an `[include]` in `.git/config` does
///   not contribute and neither does any other scope — which is why
///   `-c extensions.objectFormat=sha256` is accepted by git while the same key
///   in the file is refused.
/// * **The name is the parser's, already lower-cased.** `extensions.objectFormat`
///   reaches the callback as `extensions.objectformat`, and that lower-cased
///   suffix is what the message prints.
/// * **The version is the last one seen.** The callback runs per occurrence and
///   assigns, so a file naming the key twice keeps the second value.
///
/// The `EXTENSION_ERROR` arms — an `extensions.objectformat` naming a hash git
/// does not have, a repeated `compatobjectformat` — are deliberately not
/// reproduced: they are a different diagnostic (`error: invalid value for …`)
/// raised from inside the config reader, and guessing at it would invent a
/// refusal rather than port one. Such a value is classified here as the known
/// extension it names, so this can only ever report *less* than git, never more.
fn read_repository_format(path: &std::path::Path) -> RepositoryFormat {
    let mut format = RepositoryFormat {
        version: -1,
        ..Default::default()
    };
    let Ok(bytes) = std::fs::read(path) else {
        return format;
    };
    let Ok(file) = gix::config::File::from_bytes_no_includes(
        &bytes,
        gix::config::file::Metadata::from(gix::config::Source::Local),
        Default::default(),
    ) else {
        return format;
    };
    // `File::sections()` walks in file order, and `BodyRef::value_names()` yields
    // one entry per *occurrence*, so a key written twice is seen twice — which is
    // what `string_list_append()` per callback invocation amounts to.
    for section in file.sections() {
        let header = section.header();
        let name = String::from_utf8_lossy(header.name()).to_ascii_lowercase();
        let subsection = header
            .subsection_name()
            .map(|s| String::from_utf8_lossy(s).into_owned());
        let body = section.body();
        for key in body.value_names() {
            let key_lower = key.to_ascii_lowercase();
            // `git_config_parse_key()` lower-cases the section and the variable
            // and leaves a subsection alone, so the full key is rebuilt the same
            // way before `skip_prefix(var, "extensions.", &ext)` looks at it.
            let full = match &subsection {
                Some(sub) => format!("{name}.{sub}.{key_lower}"),
                None => format!("{name}.{key_lower}"),
            };
            if full == "core.repositoryformatversion" {
                // `git_config_int()`, last occurrence wins — `value()` already
                // answers with the last one. A value git's parser would refuse is
                // left alone here rather than guessed at; see the
                // `EXTENSION_ERROR` note above.
                if let Some(value) = body.value(&key) {
                    let text = String::from_utf8_lossy(value.as_slice()).into_owned();
                    match crate::optint::config_int(&text) {
                        Ok(v) => format.version = v,
                        Err(e) => {
                            format.bad_version.get_or_insert((text, reason_text(e)));
                        }
                    }
                }
                continue;
            }
            let Some(ext) = full.strip_prefix("extensions.") else {
                continue;
            };
            if EXTENSIONS_V0.contains(&ext) {
                continue;
            }
            if EXTENSIONS_V1.contains(&ext) {
                format.v1_only_extensions.push(ext.to_string());
            } else {
                format.unknown_extensions.push(ext.to_string());
            }
        }
    }
    format
}

/// `verify_repository_format()` (setup.c:881-917), rendered as the `err` strbuf
/// it fills — the exact text `check_repository_format_gently()` then passes to
/// `die()`.
///
/// ```c
/// if (GIT_REPO_VERSION_READ < format->version) {
///         strbuf_addf(err, _("Expected git repo version <= %d, found %d"),
///                     GIT_REPO_VERSION_READ, format->version);
///         return -1;
/// }
///
/// if (format->version >= 1 && format->unknown_extensions.nr) {
///         strbuf_addstr(err, Q_("unknown repository extension found:",
///                               "unknown repository extensions found:",
///                               format->unknown_extensions.nr));
///         for (i = 0; i < format->unknown_extensions.nr; i++)
///                 strbuf_addf(err, "\n\t%s", format->unknown_extensions.items[i].string);
///         return -1;
/// }
///
/// if (format->version == 0 && format->v1_only_extensions.nr) { … }
/// ```
///
/// The three arms are ordered and mutually exclusive, and the two extension arms
/// are each other's inverse: an *unknown* extension is only ever a problem at
/// version 1 or above, and a *known v1-only* one only at version 0. So
/// `extensions.bogus` in a v0 repository is silently ignored by git — the port
/// must ignore it too — while the same key at version 1 is fatal.
///
/// `Q_()` is the plural selector, so a second offender changes `extension` to
/// `extensions` in the first line. Each offender then follows as its own
/// tab-indented line.
fn verify_repository_format(format: &RepositoryFormat) -> Option<String> {
    if GIT_REPO_VERSION_READ < format.version {
        return Some(format!(
            "Expected git repo version <= {GIT_REPO_VERSION_READ}, found {}",
            format.version
        ));
    }
    if format.version >= 1 && !format.unknown_extensions.is_empty() {
        return Some(offender_list(
            "unknown repository extension found:",
            "unknown repository extensions found:",
            &format.unknown_extensions,
        ));
    }
    if format.version == 0 && !format.v1_only_extensions.is_empty() {
        return Some(offender_list(
            "repo version is 0, but v1-only extension found:",
            "repo version is 0, but v1-only extensions found:",
            &format.v1_only_extensions,
        ));
    }
    None
}

/// `Q_(singular, plural, n)` followed by one `"\n\t%s"` per offender.
fn offender_list(singular: &str, plural: &str, offenders: &[String]) -> String {
    let mut out = String::from(if offenders.len() == 1 { singular } else { plural });
    for name in offenders {
        out.push_str("\n\t");
        out.push_str(name);
    }
    out
}

/// `read_and_verify_repository_format()` (setup.c:753-777) for the repository the
/// current directory is in: the message git would `die()` with, or `None` when
/// the format is one this build reads.
///
/// The file is `$GIT_COMMON_DIR/config`, which is what
/// `check_repository_format_gently()` builds with `get_common_dir()` — a linked
/// worktree shares the main repository's format, so the format of
/// `worktrees/<name>/config` is never consulted.
///
/// `None` also covers "there is no repository here": with nothing found there is
/// nothing to verify, and the caller's command carries on to fail (or not) on its
/// own terms.
/// `git_config_int()` dying on the repository's own `core.repositoryformatversion`, from
/// inside `read_repository_format()` (setup.c:866-876): `fatal: bad numeric config value '<v>'
/// for 'core.repositoryformatversion' in file .git/config: invalid unit` (or `out of range`).
/// It is a `die()` of the config reader, so it applies to the `RUN_SETUP_GENTLY` verbs as well.
pub fn repository_version_refusal() -> Option<String> {
    let dirs = repository_directories()?;
    let format = read_repository_format(&dirs.common_dir.join("config"));
    let (text, reason) = format.bad_version?;
    let shown = dirs.candidate(&dirs.common_dir, "config", gix::config::Source::Local, GitDirNaming::AsDiscovered).shown;
    Some(format!(
        "bad numeric config value '{text}' for 'core.repositoryformatversion' in file {shown}: {reason}"
    ))
}

pub fn repository_format_refusal() -> Option<String> {
    let dirs = repository_directories()?;
    let format = read_repository_format(&dirs.common_dir.join("config"));
    // `if (candidate->version < 0) return 0;` — the historical silent "ok" for a
    // repository whose config names no version at all.
    if format.version < 0 {
        return None;
    }
    verify_repository_format(&format)
}

/// `read_and_verify_repository_format(&fmt, ".", NULL)` from `enter_repo()`
/// (setup.c:1898), run in the git directory the suffix scan settled on: the
/// `err` text `die("%s", err.buf)` reports (setup.c:779), or `None` to carry on.
pub fn repository_format_refusal_in(git_dir: &std::path::Path) -> Option<String> {
    let format = read_repository_format(&common_dir_of(git_dir).join("config"));
    if format.version < 0 {
        return None;
    }
    verify_repository_format(&format)
}

/// What a gently set-up command needs to carry on outside a repository whose
/// format `verify_repository_format()` refuses: the walk found a work tree,
/// `repo_discover_implicit_gitdir()` (setup.c:1238-1244) reached
/// `read_and_verify_repository_format()` with a non-`NULL` `nongit_ok`, and that
/// warned and set `*nongit_ok = -1` (setup.c:771-777).
pub struct GentleFormatRefusal {
    /// The `err` strbuf, printed as `warning: <message>` by setup and again by
    /// `discover_git_directory_reason()` as `ignoring git dir '<dir>': <message>`.
    pub message: String,
    /// The directory the walk stopped in. `setup_git_directory_gently()` chdir()ed
    /// there before verifying (setup.c:1957-1959) and never comes back on this arm.
    pub top: PathBuf,
    /// The git directory as `discover_git_directory_reason()` names it from `top`:
    /// the relative `.git`, or the `strbuf_realpath()` `read_gitfile_gently()`
    /// returns for a `.git` file (setup.c:987).
    pub git_dir_shown: String,
}

/// [`GentleFormatRefusal`] for the repository the current directory is in, or
/// `None` when there is nothing to refuse or the setup is one this reading does
/// not cover: an explicit `$GIT_DIR` (`repo_discover_explicit_gitdir()`), and a
/// walk that stopped inside a git directory (`GIT_DIR_BARE`).
pub fn gentle_repository_format_refusal() -> Option<GentleFormatRefusal> {
    let dirs = repository_directories()?;
    if dirs.explicit {
        return None;
    }
    let top = crate::setup::realpath(dirs.work_tree.as_deref()?);
    let git_dir = crate::setup::realpath(&dirs.git_dir);
    let cwd = crate::setup::realpath(&std::env::current_dir().ok()?);
    if cwd.starts_with(&git_dir) {
        return None;
    }
    let message = repository_format_refusal()?;
    let git_dir_shown = if top.join(".git").is_dir() {
        ".git".to_owned()
    } else {
        git_dir.to_string_lossy().into_owned()
    };
    Some(GentleFormatRefusal { message, top, git_dir_shown })
}

/// `copy_templates()`'s vintage check (setup.c:2401-2417): the `config` a
/// template directory carries is read as a repository format, and when it names
/// a version at all, the message `verify_repository_format()` fills is the
/// reason the template is not copied. `None` copies it.
pub fn template_format_refusal(template_config: &std::path::Path) -> Option<String> {
    let format = read_repository_format(template_config);
    if format.version < 0 {
        return None;
    }
    verify_repository_format(&format)
}

/// `repo->worktree_config_is_bogus` — set once [`check_bare_and_worktree`] has
/// warned, and read by every port of `setup_work_tree()` through
/// [`crate::fatal::need_work_tree`].
static WORKTREE_CONFIG_IS_BOGUS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether setup found `core.bare = true` next to a `core.worktree` and so left
/// the repository unable to set up a work tree (setup.c:1147-1148).
pub fn worktree_config_is_bogus() -> bool {
    WORKTREE_CONFIG_IS_BOGUS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The `core.bare` / `core.worktree` half of `setup_git_directory_gently()`:
/// warn when the repository's own config asks for both, and remember it for
/// `setup_work_tree()`.
///
/// `check_repository_format_gently()` (setup.c:753-809) collects the two keys
/// through `read_worktree_config()` (setup.c:587-602) — from
/// `$GIT_COMMON_DIR/config` during `read_repository_format()`, then, when
/// `extensions.worktreeConfig` is on, from `$GIT_DIR/config.worktree` on top —
/// and installs them only when there is no common directory or the per-worktree
/// file was read:
///
/// ```c
/// if (candidate->version < 0)
///         return 0;
/// …
/// if (!has_common) {
///         if (candidate->is_bare != -1)
///                 is_bare_repository_cfg = candidate->is_bare;
///         if (candidate->work_tree)
///                 git_work_tree_cfg = xstrdup(candidate->work_tree);
/// }
/// ```
///
/// Every discovery path that holds a `git_work_tree_cfg` ends in
/// `setup_explicit_git_dir()` (setup.c:1217, 1267), whose second arm is the one
/// reproduced here (setup.c:1142-1155):
///
/// ```c
/// if (work_tree_env)
///         set_git_work_tree(repo, work_tree_env);
/// else if (is_bare_repository_cfg > 0) {
///         if (git_work_tree_cfg) {
///                 warning("core.bare and core.worktree do not make sense");
///                 repo->worktree_config_is_bogus = true;
///         }
/// ```
///
/// Only the files count: `read_repository_format()` uses
/// `git_config_from_file()`, so neither `-c core.bare=false` nor an `[include]`
/// changes the answer. A format `verify_repository_format()` refuses returns
/// before any of this, as does a config that names no version.
///
/// The arm after it is the one that can die (setup.c:1156-1170): with the
/// repository not bare, a *relative* `core.worktree` is installed by `chdir()`ing
/// to the git directory and then to the value, and a value naming no directory —
/// the empty string included, which `chdir("")` refuses with `ENOENT` — is
/// `die_errno(_("cannot chdir to '%s'"), git_work_tree_cfg)` for every verb that
/// runs setup, before the builtin says a word. The error is that `die()`.
pub fn check_bare_and_worktree() -> anyhow::Result<()> {
    let Some(dirs) = repository_directories() else {
        return Ok(());
    };
    let common_config = dirs.common_dir.join("config");
    // `read_worktree_config()` runs `git_config_bool()` on every `core.bare` while
    // `read_repository_format()` walks the file, so an unparsable value dies before the
    // format is judged.
    let (mut is_bare, mut work_tree) = read_bare_and_worktree(&common_config)?;
    let format = read_repository_format(&common_config);
    if format.version < 0 || verify_repository_format(&format).is_some() {
        return Ok(());
    }
    // `get_common_dir()`: `$GIT_COMMON_DIR`, or a `commondir` file in `$GIT_DIR`.
    let mut has_common = std::env::var_os("GIT_COMMON_DIR").is_some()
        || dirs.git_dir.join("commondir").is_file();
    if worktree_config_enabled(&common_config) {
        let (bare, tree) = read_bare_and_worktree(&dirs.git_dir.join("config.worktree"))?;
        is_bare = bare.or(is_bare);
        work_tree = tree.or(work_tree);
        has_common = false;
    }
    // `$GIT_WORK_TREE` overrides `core.worktree` only after `read_and_verify_repository_format()`
    // has read both files (setup.c:1175-1190), so an unparsable `core.bare` above still dies
    // with the variable set.
    if std::env::var_os("GIT_WORK_TREE").is_some() {
        return Ok(());
    }
    // `git --bare` starts `is_bare_repository_cfg` at 1 (git.c:258); a
    // `core.bare` in the files replaces it.
    let is_bare = is_bare.or(gix::open::bare_repository_cfg().then_some(true));
    let Some(work_tree) = work_tree.filter(|_| !has_common) else {
        return Ok(());
    };
    if is_bare == Some(true) {
        eprintln!("warning: core.bare and core.worktree do not make sense");
        WORKTREE_CONFIG_IS_BOGUS.store(true, std::sync::atomic::Ordering::Relaxed);
        return Ok(());
    }
    if std::path::Path::new(&work_tree).is_absolute() {
        return Ok(());
    }
    let chdir = if work_tree.is_empty() {
        Err(std::io::Error::from_raw_os_error(libc::ENOENT))
    } else {
        std::fs::read_dir(dirs.git_dir.join(&work_tree)).map(drop)
    };
    chdir.map_err(|err| {
        crate::fatal::die(format!(
            "cannot chdir to '{work_tree}': {}",
            crate::external::strerror(&err)
        ))
    })
}

/// `read_worktree_config()` over one file: the last `core.bare` and the last
/// `core.worktree` it names. A valueless `core.worktree` never gets here — the
/// read refuses it first ([`extension_value_refusal`]).
fn read_bare_and_worktree(path: &std::path::Path) -> anyhow::Result<(Option<bool>, Option<String>)> {
    let Ok(bytes) = std::fs::read(path) else {
        return Ok((None, None));
    };
    let Ok(file) = gix::config::File::from_bytes_no_includes(
        &bytes,
        gix::config::file::Metadata::from(gix::config::Source::Local),
        Default::default(),
    ) else {
        return Ok((None, None));
    };
    // `git_config_bool()` on each occurrence, the first unparsable one fatal; a key written
    // with no `=` is true.
    let mut is_bare = file.boolean("core.bare").ok().flatten();
    if let Ok(values) = file.raw_values("core.bare") {
        for value in values {
            let text = value.to_string();
            match crate::optint::maybe_bool(&text) {
                Some(parsed) => is_bare = Some(parsed),
                None => {
                    return Err(crate::fatal::die(format!(
                        "bad boolean config value '{text}' for 'core.bare'"
                    )))
                }
            }
        }
    }
    let work_tree = file.string("core.worktree").map(|v| v.to_string());
    Ok((is_bare, work_tree))
}

/// The `fatal:` line git would have printed for a repository this port failed to
/// open, searched for anywhere in an `anyhow` chain.
///
/// Two failures reach here and neither is this port's to describe in its own
/// voice: a configuration file that will not parse (which git reports from the
/// reader, [`bad_config_line`]) and a repository format the build cannot honour
/// ([`repository_format_message`]). Everything else keeps the `zvcs: <verb>: …`
/// prefix that marks it as this binary speaking for itself.
pub fn setup_fatal(err: &anyhow::Error) -> Option<String> {
    err.chain().find_map(|cause| {
        if let Some(open) = cause.downcast_ref::<gix::open::Error>() {
            return open_error_message(open);
        }
        if let Some(discover) = cause.downcast_ref::<gix::discover::Error>() {
            return match discover {
                gix::discover::Error::Open(open) => open_error_message(open),
                gix::discover::Error::Discover(_) => None,
            };
        }
        if is_gitmodules_failure(cause) {
            return gitmodules_message();
        }
        cause.downcast_ref::<gix::config::Error>().and_then(config_error_message)
    })
}

/// `bad config line <n> in file <path>` for the worktree's `.gitmodules`.
///
/// `config_from_gitmodules()` (submodule-config.c:784-814) reads the on-disk file
/// through `git_config_from_file_with_options(fn, config_source->file, data,
/// scope, NULL)` — `NULL` options, so the per-source `CONFIG_ERROR_DIE` applies
/// and a malformed `.gitmodules` is as fatal as a malformed `.git/config`. The
/// only tolerance in that file is `repo_read_gitmodules()`'s unmerged-index guard
/// (submodule-config.c:840); the `CONFIG_ERROR_SILENT` that does swallow a parse
/// failure lives in `fsck_blob()` (fsck.c:1212), which reports
/// `gitmodulesParse` itself instead. So the file is tolerated only by *not being
/// read* — see [`gix::status::index_worktree::BuiltinSubmoduleStatus`].
///
/// The path is absolute because `repo_worktree_path(repo, GITMODULES_FILE)`
/// builds it from the worktree root. Measured against git 2.55.0.
/// Whether this link in the chain is one of the errors that can only come from
/// reading `.gitmodules`.
///
/// The types below are the *outermost* wrappers, and they have to be, because
/// everything under them is `#[error(transparent)]` — and `transparent` forwards
/// `source()` as well as `Display`, so each inner layer is skipped entirely and
/// the `gix_config::parse::Error` at the bottom never appears in the chain at
/// all. `gix::submodule::modules::Error` is what `Repository::submodules()`
/// returns, and `gix_status::index_as_worktree::Error::SubmoduleStatus` is the
/// (non-transparent) wrapper the index-versus-worktree walk puts around it.
fn is_gitmodules_failure(cause: &(dyn std::error::Error + 'static)) -> bool {
    if cause.downcast_ref::<gix::submodule::modules::Error>().is_some()
        || cause.downcast_ref::<gix::submodule::open_modules_file::Error>().is_some()
    {
        return true;
    }
    // The index-versus-worktree walk boxes the submodule error and every layer
    // above it is transparent, so this is the one nameable type left in the chain
    // that says the failure came from reading `.gitmodules`.
    matches!(
        cause.downcast_ref::<gix::status::index_worktree::submodule_status::Error>(),
        Some(gix::status::index_worktree::submodule_status::Error::Modules(_))
    )
}

/// `bad config line <n> in file <path>` for the worktree's `.gitmodules`, or
/// `None` when that file parses after all.
///
/// The file is re-read rather than described from the error, for the same reason
/// as [`first_unparsable_config_file`]: the surviving error carries a line but
/// not a path, and re-parsing gives both from the one file git would have named.
fn gitmodules_message() -> Option<String> {
    let dirs = repository_directories()?;
    gitmodules_bad_line(&dirs.work_tree?)
}

/// `bad config line <n> in file <path>` for `work_tree`'s `.gitmodules`, or
/// `None` when git's parser would accept the file — including when there is no
/// such file.
///
/// Asked of the file rather than of a failed load, because the two parsers do
/// not refuse the same input: gitoxide ends an implicit-boolean name wherever it
/// stands, so `this is not a config line` parses there as four valueless names
/// while `git_parse_source()` returns -1 at the first space and dies. The extra
/// rule is [`unterminated_valueless_key`], the same one
/// [`first_unparsable_config_file`] applies to `.git/config`.
///
/// The path is absolute because `repo_worktree_path(repo, GITMODULES_FILE)`
/// builds it from the worktree root.
pub fn gitmodules_bad_line(work_tree: &std::path::Path) -> Option<String> {
    let path = crate::setup::realpath(work_tree).join(".gitmodules");
    let bytes = std::fs::read(&path).ok()?;
    let line = match gix::config::parse::Events::from_bytes(&bytes, None) {
        Err(err) => err.line_number(),
        Ok(events) => unterminated_valueless_key(&events)?,
    };
    Some(format!("bad config line {line} in file {}", path.display()))
}

/// [`setup_fatal`] for one `gix::open::Error`.
fn open_error_message(err: &gix::open::Error) -> Option<String> {
    match err {
        gix::open::Error::Config(config) => config_error_message(config),
        _ => None,
    }
}

/// [`setup_fatal`] for one `gix::config::Error`.
///
/// A parse failure arrives here with no file attached, so the file is found by
/// re-walking the sequence. Both scopes are searched, global first, because that
/// is the order git reads them in and therefore the order it would have died in.
fn config_error_message(err: &gix::config::Error) -> Option<String> {
    use gix::config::Error as E;
    match err {
        E::Init(_) | E::ResolveIncludes(_) | E::Span(_) | E::ConfigValue(_) => {
            bad_config_line(ConfigScopes::EarlyGlobal, GitDirNaming::AsDiscovered)
                .or_else(|| bad_config_line(ConfigScopes::Repository, GitDirNaming::AsDiscovered))
        }
        other => repository_format_message(other),
    }
}

#[cfg(test)]
mod watch_gate_tests {
    use super::ZvcsConfig;
    use crate::superset::zconfig::{setting_names, value_hints};

    /// A scratch repository whose `[zvcs]` section is exactly `body`.
    fn repo_with(tag: &str, body: &str) -> (std::path::PathBuf, gix::Repository) {
        let dir = std::env::temp_dir().join(format!("zvcs-watchgate-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = gix::init(&dir).expect("init scratch repo");
        if !body.is_empty() {
            let cfg = repo.git_dir().join("config");
            let mut text = std::fs::read_to_string(&cfg).unwrap_or_default();
            text.push_str("\n[zvcs]\n");
            text.push_str(body);
            std::fs::write(&cfg, text).unwrap();
        }
        // Isolated: the gate under test is the repository's own `[zvcs]` section, so
        // the machine's global config must not reach it. A developer with
        // `zvcs.autohook = true` set globally would otherwise see this test fail
        // on an unconfigured repository, which is the opposite of what it asserts.
        let repo = gix::open_opts(&dir, gix::open::Options::isolated())
            .expect("reopen with the written config");
        (dir, repo)
    }

    #[test]
    fn a_repository_with_no_zvcs_section_does_not_make_the_daemon_watch() {
        // Every autonomy switch must default off. A new one defaulting on would
        // make the daemon work in a repository that never asked for it — and
        // `git zconfig all off` could not take it back, because "off" is written
        // from the settings table and a key that is not in the table is not
        // written at all.
        let (dir, repo) = repo_with("default", "");
        let cfg = ZvcsConfig::load(&repo);
        assert!(!cfg.should_watch(), "an unconfigured repository must not start the watch loop");
        assert!(!cfg.any_autonomous(), "an unconfigured repository must have no autonomy");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_settings_tables_off_state_stops_the_watch_loop() {
        // The off state is derived from `git zconfig`'s own table rather than
        // typed here: booleans go false, counts go 0, which is exactly what
        // `git zconfig all off` writes. If a future input to `should_watch` is
        // not in that table, this is where it shows up — the daemon would keep
        // watching after the user turned everything off.
        let mut body = String::new();
        for name in setting_names() {
            if name == "all" {
                continue;
            }
            let off = if value_hints(name).contains(&"on") { "false" } else { "0" };
            body.push_str(&format!("\t{name} = {off}\n"));
        }
        let (dir, repo) = repo_with("alloff", &body);
        let cfg = ZvcsConfig::load(&repo);
        assert!(
            !cfg.should_watch(),
            "`zconfig all off` left the daemon watching; a watch input is missing from the settings table"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_switch_alone_is_enough_to_start_the_watch_loop() {
        // The converse, so the case above cannot pass because nothing can ever
        // start the loop. Each of these is one of `should_watch`'s inputs.
        for key in ["autoreconcile", "autobump", "autostatus", "autodups", "autohook"] {
            let (dir, repo) = repo_with(key, &format!("\t{key} = true\n"));
            let cfg = ZvcsConfig::load(&repo);
            assert!(cfg.should_watch(), "`zvcs.{key} = true` must start the watch loop");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
