//! Errors that are git's, told apart from errors that are this port's.
//!
//! git's `die()` writes `fatal: <message>` to stderr and exits 128. Nearly every
//! diagnostic a caller can provoke — a bad revision, a contradictory pair of
//! options, an unmerged path — arrives in that shape, and callers read it: a
//! client checks the exit code, and some parse the text.
//!
//! This port also has to say things git never says: that a feature is not ported.
//! That is a different claim, and it must not wear git's clothes. `fatal: …` with
//! exit 128 asserts "this is what git does here"; a port that has not implemented
//! something and says so in git's voice is lying about its own coverage, which is
//! worse than the gap it is papering over.
//!
//! So the two are distinct types. [`Fatal`] is the first — a message git itself
//! would `die()` with, rendered exactly as git renders it. An ordinary
//! `anyhow::bail!` is the second, and keeps the `zvcs: <verb>: …` prefix and exit
//! 1 that mark it as this binary speaking for itself. `run_command` in `lib.rs`
//! is the one place that tells them apart.

use std::fmt;

/// A message git would `die()` with: `fatal: <message>` on stderr, exit 128.
#[derive(Debug)]
pub struct Fatal(pub String);

impl fmt::Display for Fatal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Without the prefix: the renderer adds it, and a `Fatal` that ends up
        // inside someone else's context chain should read as the bare message.
        f.write_str(&self.0)
    }
}

impl std::error::Error for Fatal {}

/// git's exit code for `die()`.
pub const EXIT_FATAL: u8 = 128;

/// What `vreportf()` (usage.c) writes for a message: every control character but tab and newline
/// is shown as `?`, so a CR inside a quoted refspec cannot rewrite the terminal line.
pub fn report_text(message: &str) -> String {
    message
        .chars()
        .map(|c| if c.is_ascii_control() && c != '\t' && c != '\n' { '?' } else { c })
        .collect()
}

/// `vfreportf()` (usage.c:12-38): `<prefix><message>\n` built in one buffer and
/// handed to stderr with a single `write_in_full()`. `eprintln!` writes each
/// format piece separately, so a reader relaying a child's stderr (receive-pack's
/// band 2) can split one line across two packets where git sends one.
pub fn write_report(prefix: &str, message: &str) {
    use std::io::Write;
    let mut line = crate::gitsig::report(prefix, message);
    line.push('\n');
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

/// A diagnostic already written to stderr; only the exit code is left to carry.
///
/// Not every git diagnostic is a `die()`. `report_path_error()` writes `error: …`
/// and lets the caller return 1; `parse_options` writes `error: …` followed by the
/// usage block and exits 129. Those have already said their piece by the time they
/// unwind, so the renderer must add nothing — printing `zvcs: <verb>: …` after
/// them would double the message and change the exit code.
#[derive(Debug)]
pub struct Silent(pub u8);

impl fmt::Display for Silent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("")
    }
}

impl std::error::Error for Silent {}

/// Return early with a message git would `die()` with — `bail!` for git's voice.
///
/// ```ignore
/// git_fatal!("No paths with --include/--only does not make sense.");
/// git_fatal!("could not lookup commit {rev}");
/// ```
#[macro_export]
macro_rules! git_fatal {
    ($($arg:tt)*) => {
        return ::std::result::Result::Err(
            ::anyhow::Error::new($crate::fatal::Fatal(::std::format!($($arg)*)))
        )
    };
}

/// The same message as [`git_fatal!`] as a value, for the places that build an
/// error instead of returning one — `ok_or_else`, `map_err`, and friends.
pub fn die(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Fatal(message.into()))
}

/// git's `setup_work_tree()`: the commands that need a work tree die with this
/// when setup did not find one, which is what standing in a `.git` directory or
/// a bare repository leaves them with.
///
/// A repository setup marked bogus answers first (setup.c:500-501), whether or
/// not a work tree would otherwise have been found:
///
/// ```c
/// if (repo->worktree_config_is_bogus)
///         die(_("unable to set up work tree using invalid config"));
/// ```
pub fn need_work_tree() -> anyhow::Error {
    if crate::config::worktree_config_is_bogus() {
        return die("unable to set up work tree using invalid config");
    }
    die("this operation must be run in a work tree")
}

// ---------------------------------------------------------------------------
// setup.c: "setup did not find a repository"
// ---------------------------------------------------------------------------

/// `DEFAULT_GIT_DIR_ENVIRONMENT` in `environment.h`. git fills the discovery
/// message with this constant, not with a path: when the upward search comes up
/// empty the message names the thing it was looking *for*, and is the same in
/// every directory.
const DEFAULT_GIT_DIR: &str = ".git";

/// `GIT_DIR_HIT_CEILING` in `setup_git_directory_gently()`: the upward search
/// reached the top — of the filesystem, or of a `GIT_CEILING_DIRECTORIES` entry
/// — without finding a repository. Both endings print this same line; git does
/// not say which one stopped it, nor how far it walked.
///
/// After the command's gentle setup refused the repository's format, the walk is
/// not empty: it re-finds that repository and dies with the refusal instead, see
/// [`crate::setup::ignored_format_refusal`].
pub fn no_repository_walked() -> String {
    if let Some(refusal) = crate::setup::ignored_format_refusal() {
        return refusal.to_owned();
    }
    format!("not a git repository (or any of the parent directories): {DEFAULT_GIT_DIR}")
}

/// `GIT_DIR_HIT_MOUNT_POINT`: the search would have had to leave the filesystem
/// it started on, which it will not do unless `GIT_DISCOVERY_ACROSS_FILESYSTEM`
/// says so. `dir` is the directory the crossing was detected at.
pub fn no_repository_at_mount_point(dir: &std::path::Path) -> String {
    format!(
        "not a git repository (or any parent up to mount point {})\n\
         Stopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).",
        dir.display()
    )
}

/// `setup_explicit_git_dir()`: `$GIT_DIR` was set, so nothing was searched for
/// — the named directory simply is not a repository, and git quotes it back.
pub fn no_repository_explicit(git_dir: &str) -> String {
    format!("not a git repository: '{git_dir}'")
}

/// The line `setup_git_directory_gently()` would die with *here*, for the call
/// sites that know only that they found no repository and never held the error.
///
/// Only the two endings reachable without one are distinguished: an explicit
/// `$GIT_DIR` skips discovery entirely, and everything else walked and failed.
/// A filesystem boundary is invisible from here — it is a property of the walk
/// — so a site that has the error should map it with [`discovery_message`].
pub fn no_repository() -> String {
    match std::env::var_os("GIT_DIR") {
        Some(dir) => no_repository_explicit(&dir.to_string_lossy()),
        None => no_repository_walked(),
    }
}

/// The same, as an error to return: `fatal: <message>`, exit 128.
pub fn no_repository_error() -> anyhow::Error {
    die(no_repository())
}

/// How git's setup would have reported a `gix::discover()` failure, or `None`
/// when the failure is not one setup has a diagnostic for — an unreadable
/// directory, a dubious-ownership refusal, a config that would not parse. Those
/// keep the port's own voice rather than borrowing a message git never prints
/// for them.
pub fn discovery_message(err: &gix::discover::Error) -> Option<String> {
    match err {
        gix::discover::Error::Discover(err) => upwards_message(err),
        // `discover()` reaches `open()` two ways: `$GIT_DIR` short-circuits the
        // search (git's `GIT_DIR_EXPLICIT`), and a successful walk still has to
        // open what it found. Only the first is `setup_explicit_git_dir()`, and
        // only it names a path in the message — so the variable has to be set
        // for this to be that branch at all.
        gix::discover::Error::Open(gix::open::Error::NotARepository { .. }) => {
            std::env::var_os("GIT_DIR").map(|dir| no_repository_explicit(&dir.to_string_lossy()))
        }
        gix::discover::Error::Open(_) => None,
    }
}

/// The discovery-walk half of [`discovery_message`].
fn upwards_message(err: &gix::discover::upwards::Error) -> Option<String> {
    use gix::discover::upwards::Error as E;
    match err {
        // git collapses "ran out of parents" and "hit a ceiling" into one
        // ending, `GIT_DIR_HIT_CEILING`, and one message.
        E::NoGitRepository { .. } | E::NoGitRepositoryWithinCeiling { .. } => {
            Some(no_repository_walked())
        }
        E::NoGitRepositoryWithinFs { limit, .. } => Some(no_repository_at_mount_point(limit)),
        // `if (strbuf_getcwd(&cwd)) die_errno(_("Unable to read current working directory"));`
        // (setup.c:1948-1949), before the walk starts: a deleted cwd.
        E::CurrentDir(io) => Some(format!(
            "Unable to read current working directory: {}",
            crate::external::strerror(io)
        )),
        _ => None,
    }
}

/// [`discovery_message`] for an error that has already been wrapped: the whole
/// `anyhow` chain is searched, since a discovery failure usually arrives inside
/// whatever context the command added on the way out.
pub fn discovery_fatal(err: &anyhow::Error) -> Option<String> {
    err.chain().find_map(|cause| {
        if let Some(err) = cause.downcast_ref::<gix::discover::Error>() {
            return discovery_message(err);
        }
        cause.downcast_ref::<gix::discover::upwards::Error>().and_then(upwards_message)
    })
}

// ---------------------------------------------------------------------------
// read-cache.c and refs.c: data git cannot read is a `die()`, not a return 1
// ---------------------------------------------------------------------------

/// Whether the failure is "the on-disk repository data could not be read at the
/// width the repository declares", which git ends at exit 128 rather than 1.
///
/// Two front doors reach the same ending in git:
///
/// * **The index.** Every path into `do_read_index()` that cannot produce a
///   state calls `die()`: `"%s: index file open failed"`, `"index file smaller
///   than expected"`, `"bad index file sha1 signature"`, `"index file corrupt"`,
///   and — the one this port meets most often — `"unknown index entry format
///   0x%08x"` from `create_from_disk()`. There is no arm that returns a
///   non-fatal failure, so an unreadable index is 128 without exception.
/// * **A loose ref whose contents will not parse.** `refs.c` reports it as a
///   *broken ref* rather than as an error on the store, and what happens next is
///   the verb's decision: `for-each-ref` warns (`warning: ignoring broken ref
///   <name>`) and exits 0, while `log`, `show-ref`, `branch` and
///   `symbolic-ref` die at 128 with their own sentences. The verbs that
///   tolerate it handle it themselves before the error ever reaches here; what
///   arrives here is the half git dies on.
///
/// Measured on git 2.55.0 against a repository declaring
/// `extensions.objectFormat = sha256` over a SHA-1 store, and again against a
/// SHA-1 repository with a hand-corrupted `.git/index` and `.git/refs/heads/main`
/// — the exit codes are the same in both, so this is the general condition and
/// not a property of the mislabelled-hash fixture.
///
/// **Only the exit code is borrowed here, never the sentence.** The caller keeps
/// the port's own `zvcs: <verb>: …` diagnostic and changes only the status, which
/// is the part a caller branches on. The one index sentence this port can say in
/// git's words — because it computes the same word from the same bytes — is
/// [`index_entry_format_fatal`], which `run_command` tries first.
pub fn unreadable_repository_data(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        // The index. `gix::worktree::open_index::Error` is the wrapper every
        // call site in this port returns, and it is the *outermost* type in the
        // chain — every layer beneath it is `#[error(transparent)]`, and
        // `transparent` forwards `source()` as well as `Display`, so
        // `gix_index::file::init::Error` and `gix_index::decode::Error` are
        // skipped entirely and downcasting to them finds nothing. The two
        // narrower types are still tried for the call sites that open an index
        // file directly rather than through the repository.
        if let Some(err) = cause.downcast_ref::<gix::worktree::open_index::Error>() {
            // Only the two arms that are about the *file*. The config arms are
            // a bad `index.threads`/`index.skipHash` value, which is a
            // configuration failure and belongs to `config::setup_fatal`.
            return matches!(
                err,
                gix::worktree::open_index::Error::IndexFile(_)
                    | gix::worktree::open_index::Error::IndexCorrupt(_)
            );
        }
        if cause.downcast_ref::<gix::index::file::init::Error>().is_some()
            || cause.downcast_ref::<gix::index::decode::Error>().is_some()
        {
            return true;
        }
        // A ref file whose body is neither an object id of this repository's
        // width nor a valid `ref:` line. This is the *leaf* of the chain for the
        // same transparency reason as above — `gix_ref::file::find::Error` and
        // both of its `gix` wrappers forward straight past themselves — so it is
        // the one link that is always reachable whichever front door the verb
        // used. `RefnameValidation` is excluded: a symbolic ref pointing at an
        // invalid name is a different condition and git does not die alike on it.
        if let Some(err) = cause.downcast_ref::<gix::refs::file::loose::reference::decode::Error>() {
            return matches!(err, gix::refs::file::loose::reference::decode::Error::Parse { .. });
        }
        false
    })
}

/// git's `unknown index entry format 0x%08x` if `err` carries the index entry
/// `create_from_disk()` dies on (read-cache.c:1821-1826): one declaring
/// `CE_EXTENDED` whose second flags word has a bit outside `CE_EXTENDED_FLAGS`.
///
/// The word is whatever two bytes sit where the entry's flags are expected. In a
/// SHA-1 index read as SHA-256 (`extensions.objectFormat = sha256` over a SHA-1
/// store) that is twelve bytes late, inside the next entry's stat data, so the
/// value changes whenever the index is rewritten — but it is a function of the
/// file's bytes, and `gix_index` reads the same two bytes git does, so the
/// sentence is git's for the same index.
///
/// Like every arm of `do_read_index()` this is a `die()`, below every command, so
/// it is wired in `run_command` rather than in the verbs that met it first. The
/// decode error is the leaf of a chain of `#[error(transparent)]` wrappers, whose
/// `source()` skips straight past it, so each wrapper that can carry it is opened.
pub fn index_entry_format_fatal(err: &anyhow::Error) -> Option<String> {
    use gix::index::{decode::Error as Decode, file::init::Error as Init};
    use gix::worktree::open_index::Error as OpenIndex;
    fn unknown(err: &Decode) -> Option<String> {
        matches!(err, Decode::UnknownEntryFormat { .. }).then(|| err.to_string())
    }
    fn from_init(err: &Init) -> Option<String> {
        match err {
            Init::Decode(err) => unknown(err),
            _ => None,
        }
    }
    err.chain().find_map(|cause| {
        if let Some(err) = cause.downcast_ref::<OpenIndex>() {
            return match err {
                OpenIndex::IndexFile(err) => from_init(err),
                _ => None,
            };
        }
        if let Some(err) = cause.downcast_ref::<Init>() {
            return from_init(err);
        }
        cause.downcast_ref::<Decode>().and_then(unknown)
    })
}

// ---------------------------------------------------------------------------
// refs/packed-backend.c: a record that will not parse is a `die()`
// ---------------------------------------------------------------------------

/// git's `die_invalid_line()` sentence for an unparsable `packed-refs` record,
/// if `err` carries one — `unexpected line in <path>: <line>`, or
/// `unterminated line in …` when the record has no line ending, at exit 128.
///
/// git reaches `die_invalid_line()` (refs/packed-backend.c:257-268, v2.39.0-rc2)
/// from four places: `sort_snapshot()` at :349-351, `verify_buffer_safe()` at
/// :460-463, the lookup in `packed_read_raw_ref()` at :747-748, and the iterator
/// in `next_record()` at :802-805 and :832-836. None of them is a verb's own
/// code — they are all inside the packed backend, below every command — so in
/// git *every* verb that reads a ref dies the same way, and none of them has to
/// arrange it.
///
/// That is why this belongs here and not in a verb: `run_command` is this port's
/// equivalent of being below every command, so wiring it there gives the whole
/// surface git's behaviour at once, including the verbs that reach the ref store
/// through code this module does not own.
///
/// [`gix::refs::packed::InvalidLine::in_error`] is what makes it narrow. It
/// matches four concrete error variants and nothing else — the eager check at
/// `packed::Buffer::open()`, the packed lookup, the packed iterator, and the
/// iterator seen through `LooseThenPacked` — every one of which is raised only
/// by the `packed-refs` parser refusing a record. No other failure in the tree
/// can produce them, so an error chain that carries one is always a record git
/// would have died on, and an error that does not carry one is untouched.
pub fn packed_refs_fatal(err: &anyhow::Error) -> Option<String> {
    err.chain().find_map(gix::refs::packed::InvalidLine::in_error).map(|line| line.to_string())
}

/// The `die()` `convert_to_working_tree_ca_internal()` raises when a `required` smudge
/// driver fails (convert.c:1514-1517): `<path>: smudge filter <driver> failed` at 128.
///
/// It is raised from `write_entry()` (entry.c:351-366), below every command that checks a
/// file out of the index — `restore`, `checkout`, `switch`, `reset --hard`, `clone` — so
/// it is wired into `run_command` once rather than into each verb. The checkout state
/// carries the conversion error inside its `Filter` variant, and a clone's checkout carries
/// that inside its `IndexCheckout` variant; both are transparent and so never show up as
/// separate links of the chain, so each carrier is unwrapped here.
pub fn smudge_filter_fatal(err: &anyhow::Error) -> Option<String> {
    use gix::clone::checkout::main_worktree::Error as MainWorktree;
    use gix::filter::plumbing::pipeline::convert::to_worktree::Error as ToWorktree;
    use gix::worktree::state::checkout::Error as Checkout;
    err.chain().find_map(|source| {
        let checkout = match source.downcast_ref::<MainWorktree>() {
            Some(MainWorktree::IndexCheckout(inner)) => Some(inner),
            Some(_) => return None,
            None => source.downcast_ref::<Checkout>(),
        };
        let failed = match checkout {
            Some(Checkout::Filter(inner)) => inner,
            Some(_) => return None,
            None => source.downcast_ref::<ToWorktree>()?,
        };
        matches!(failed, ToWorktree::RequiredSmudgeFilterFailed { .. }).then(|| failed.to_string())
    })
}

/// The `die()` `is_submodule_modified()` raises over a gitlink's `<path>/.git`
/// (submodule.c:1892-1899, and `read_gitfile()`'s setup.c:927-952), from inside
/// `match_stat_with_submodule()` — so below `diff-files`, `diff`, `diff-index`
/// and `status` alike.
///
/// It arrives in one of two shapes: straight from
/// [`gix::submodule::status::gitlink_status`], or boxed by the index-versus-worktree
/// walk inside the `submodule_status::Error` whose transparent variant hides the
/// inner error from the chain.
pub fn submodule_git_dir_fatal(err: &anyhow::Error) -> Option<String> {
    use gix::status::index_worktree::submodule_status::Error as Walk;
    use gix::submodule::status::Error as Probe;
    err.chain().find_map(|cause| {
        let probe = match cause.downcast_ref::<Walk>() {
            Some(Walk::SubmoduleStatus(inner)) => Some(inner),
            _ => cause.downcast_ref::<Probe>(),
        };
        match probe {
            Some(Probe::NotAGitRepository(message)) => Some(message.clone()),
            _ => None,
        }
    })
}

/// Turn an error that carries an unparsable `packed-refs` record into git's own
/// `die()` for it, leaving anything else untouched.
///
/// [`packed_refs_fatal`] is what `run_command` uses, and covers a command that
/// simply lets the error out. This is for the call sites that have to *decide*
/// something on the spot — `worktree list` forgives a `HEAD` gitoxide refuses
/// but not a `packed-refs` file git dies on, and telling the two apart means
/// converting one of them early.
pub fn packed_refs_die(err: anyhow::Error) -> anyhow::Error {
    match packed_refs_fatal(&err) {
        Some(message) => die(message),
        None => err,
    }
}

/// The ref-iteration error gitoxide hands back as a `Box<dyn Error>`, as an
/// `anyhow::Error` that still knows what it is.
///
/// `gix::Repository::references()` yields
/// `Result<Reference, Box<dyn Error + Send + Sync>>`, and a boxed error is opaque
/// to `anyhow`'s downcasting: `Error::from_boxed` keeps the `Display` but not the
/// type, so a caller that boxes one has thrown away every classification
/// `run_command` makes downstream — [`packed_refs_fatal`] included. Unboxing the
/// one concrete type the iterator actually yields is what keeps it.
pub fn ref_iteration_error(err: Box<dyn std::error::Error + Send + Sync + 'static>) -> anyhow::Error {
    match err.downcast::<gix::refs::file::iter::loose_then_packed::Error>() {
        Ok(typed) => anyhow::Error::new(*typed),
        Err(other) => anyhow::anyhow!("{other}"),
    }
}

/// What a ref iteration should do about a ref it could not read: `Some` is a
/// `packed-refs` record git dies on, `None` a broken ref git's `for_each_ref()`
/// walks past.
///
/// git's iteration never *yields* a record its packed backend refuses —
/// `next_record()` dies on the spot — but it does yield a loose ref whose file
/// will not parse, with a null id and `REF_ISBROKEN` set, and leaves what to do
/// about it to the caller. gitoxide reports both as an iteration error, so a
/// caller that walks past every error walks past git's `die()` too.
pub fn packed_refs_in_iteration(
    err: Box<dyn std::error::Error + Send + Sync + 'static>,
) -> Option<anyhow::Error> {
    packed_refs_fatal(&ref_iteration_error(err)).map(die)
}

/// One step of a ref iteration, classified the way git's `refs_for_each_ref()` hands it over.
///
/// git yields a loose ref whose file will not parse with a null id and `REF_ISBROKEN`, and
/// each caller decides: `for-each-ref`, `branch` and `tag` warn `ignoring broken ref` and go on,
/// `log` and `rev-list` die `bad object <name>` when the pseudo-option selects it, `rev-parse`
/// prints the null id. gitoxide reports it as an iteration error, so every caller needs this
/// split to avoid failing the whole walk on one bad file.
pub enum RefWalkEntry<'r> {
    Ref(gix::Reference<'r>),
    /// A loose ref that would not parse, named by its path relative to the git directory.
    Broken(String),
    /// A ref whose name is no valid refname (a dangling `ref:` stub): git omits it silently.
    Omitted,
}

/// [`RefWalkEntry`] for one item of `repo.references()?.all()` (or `prefixed`). A `packed-refs`
/// record that will not parse is git's `die()`, and any other failure is a real error.
pub fn ref_walk_entry<'r>(
    entry: Result<gix::Reference<'r>, Box<dyn std::error::Error + Send + Sync + 'static>>,
) -> anyhow::Result<RefWalkEntry<'r>> {
    use gix::refs::file::iter::loose_then_packed::Error as IterError;
    use gix::refs::file::loose::reference::decode::Error as DecodeError;
    let err = match entry {
        Ok(r) => return Ok(RefWalkEntry::Ref(r)),
        Err(e) => ref_iteration_error(e),
    };
    if packed_refs_fatal(&err).is_some() {
        return Err(packed_refs_die(err));
    }
    match err.downcast_ref::<IterError>() {
        Some(IterError::ReferenceCreation { source: DecodeError::RefnameValidation { .. }, .. }) => {
            Ok(RefWalkEntry::Omitted)
        }
        Some(IterError::ReferenceCreation { relative_path, .. }) => Ok(RefWalkEntry::Broken(
            relative_path.to_string_lossy().replace('\\', "/"),
        )),
        _ => Err(err),
    }
}

/// A lock git takes with `LOCK_DIE_ON_ERROR` that another process already holds.
///
/// git's `unable_to_lock_die()` is `die("%s", unable_to_lock_message(path, err))`: `fatal:
/// Unable to create '<absolute path>.lock': File exists.`, the holder paragraph, exit 128. The
/// port takes the same locks through gitoxide, whose acquisition failure
/// ([`gix::lock::acquire::Error::PermanentlyLocked`]) says `EEXIST` and nothing else, so that is
/// what is reconstructed here. A lock that failed for any other reason is not recognised.
pub fn lock_held_fatal(err: &anyhow::Error) -> Option<String> {
    let held = err.chain().find_map(|source| {
        match source.downcast_ref::<gix::lock::acquire::Error>()? {
            gix::lock::acquire::Error::PermanentlyLocked { resource_path, .. } => Some(
                gix::lock::pid::unable_to_lock_message(resource_path, &std::io::Error::from_raw_os_error(libc_eexist())),
            ),
            gix::lock::acquire::Error::Io(_) => None,
        }
    })?;
    // A loose reference's lock is reported by `lock_raw_ref()` as `cannot lock ref '<name>': `
    // plus the same message, naming the ref the caller asked to change (`HEAD` for a commit).
    Some(match locked_ref_name(err) {
        Some(name) => format!("cannot lock ref '{name}': {held}"),
        None => held,
    })
}

/// The reference a failed ref transaction could not lock, from whichever carrier the porcelain
/// handed back (see `crate::lock::is_ref_race` for why each has to be named).
fn locked_ref_name(err: &anyhow::Error) -> Option<String> {
    use gix::refs::file::transaction::prepare::Error as Prepare;
    match ref_prepare_error(err)? {
        Prepare::LockAcquire { full_name, .. } => Some(full_name.to_string()),
        _ => None,
    }
}

/// The failure of a ref transaction's prepare step, from whichever carrier wraps it.
fn ref_prepare_error(err: &anyhow::Error) -> Option<&gix::refs::file::transaction::prepare::Error> {
    err.chain().find_map(|e| {
        if let Some(p) = e.downcast_ref::<gix::refs::file::transaction::prepare::Error>() {
            return Some(p);
        }
        if let Some(gix::reference::edit::Error::FileTransactionPrepare(p)) =
            e.downcast_ref::<gix::reference::edit::Error>()
        {
            return Some(p);
        }
        match e.downcast_ref::<gix::commit::Error>() {
            Some(gix::commit::Error::ReferenceEdit(gix::reference::edit::Error::FileTransactionPrepare(p))) => Some(p),
            _ => None,
        }
    })
}

/// What `ref_transaction_commit()` leaves in `err` when another process is in the way: the
/// held lock of [`lock_held_fatal`], or the moved value of `check_old_oid()`
/// (refs/files-backend.c:2634-2665). `None` for any other failure.
pub fn ref_update_refusal(err: &anyhow::Error) -> Option<String> {
    use gix::refs::file::transaction::prepare::Error as Prepare;
    if let Some(message) = lock_held_fatal(err) {
        return Some(message);
    }
    match ref_prepare_error(err)? {
        Prepare::ReferenceOutOfDate { full_name, expected, actual } => Some(format!(
            "cannot lock ref '{full_name}': is at {} but expected {}",
            actual.try_id()?,
            expected.try_id()?
        )),
        _ => None,
    }
}

/// `EEXIST`, the errno `O_EXCL` answers with; 17 on every platform this port targets.
const fn libc_eexist() -> i32 {
    17
}
