//! `git credential` — the scriptable front end to git's credential-helper
//! protocol, a port of credential.c and builtin/credential.c.
//!
//! Supported actions, with stdout byte-identical to stock git:
//! ```text
//!   * `git credential fill`       — read a credential description on stdin,
//!                                    consult the configured helpers (and, if
//!                                    they come up short, prompt), then print
//!                                    the completed description.
//!   * `git credential approve`    — send `store` to every configured helper.
//!   * `git credential reject`     — send `erase` to every configured helper.
//!   * `git credential capability` — print the fixed capability announcement.
//! ```
//!
//! The command itself runs `credential_read()`, `credential_fill()`,
//! `credential_approve()`, `credential_reject()` and `credential_write()` as
//! credential.c has them: every attribute git knows (`capability[]`,
//! `authtype`, `credential`, `ephemeral`, `state[]`, `continue`, `wwwauth[]`,
//! `password_expiry_utc`, `oauth_refresh_token`, `quit`, `url`), each leg's
//! capability bookkeeping, helpers run as `sh -c "<helper> <op>"` the way
//! `credential_do()` builds them, and `credential_apply_config()`'s walk of
//! every `credential.*` entry through `urlmatch_config_entry()` with
//! `select_all` and the `match_partial_url()` fallback. `git credential` is
//! `RUN_SETUP_GENTLY`, so outside a repository the same walk covers the
//! system/global configuration and the command line.
//!
//! Prompting is git's own `credential_getpass()`/`credential_ask_one()`, so the
//! prompt reads exactly as git words it and both switches that govern it are
//! honored — `credential.interactive` (`false`/`never` turns a prompt into
//! `fatal: unable to get password from user`) and `credential.sanitizePrompt`
//! (on by default; percent-encodes the url in the prompt so a hostile host or
//! user name cannot forge one).
//!
//! Exit codes match stock git: `0` on success, `129` for a usage error, `128`
//! for a fatal error, and `134` for the `BUG()` a complete credential without a
//! `protocol` or `host` reaches.
//!
//! The transports (`fetch`, `ls-remote`, `push` over http) authenticate
//! through [`transport_authenticate`], which still drives the vendored
//! `gix-credentials` cascade and keeps its known divergences: `gix_url` drops a
//! port that equals the scheme default, so `https://host:443` reaches a helper
//! as `host=host` where git sends `host=host:443`, and a helper that returns a
//! password but no user name has that password asked for again, since the
//! cascade hands back only a redacted copy.

use anyhow::Result;
use std::io::Write;
use std::process::ExitCode;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::credentials::helper::Action;
use gix::credentials::protocol::Context;

/// Stock git's usage line, verbatim (it omits `capability`, as git's does).
const USAGE: &str = "usage: git credential (fill|approve|reject)";

/// The action requested on the command line.
#[derive(Clone, Copy)]
enum Op {
    Fill,
    Approve,
    Reject,
}

/// `git credential (fill|approve|reject|capability)`.
///
/// `args[0]` is the subcommand name itself; exactly one further argument — the
/// action — is accepted, matching git's own arity check.
pub fn credential(args: &[String]) -> Result<ExitCode> {
    // Dispatch strips the verb; every element here is a real argument.
    let rest = args;
    // `show_usage_if_asked(argc, argv, usage_msg)` runs before the arity check and
    // fires only for a lone `-h` or `--help-all`. Unlike `usage()` below, it
    // prints to *stdout*.
    if rest.len() == 1 && matches!(rest[0].as_str(), "-h" | "--help-all") {
        return Ok(super::show_usage(&format!("{USAGE}\n")));
    }
    if rest.len() != 1 {
        eprintln!("{USAGE}");
        return Ok(ExitCode::from(129));
    }
    match rest[0].as_str() {
        // A fixed string: the protocol version, then one line per capability
        // this side of the protocol understands.
        "capability" => {
            print!("version 0\ncapability authtype\ncapability state\n");
            Ok(ExitCode::SUCCESS)
        }
        "fill" => run(Op::Fill),
        "approve" => run(Op::Approve),
        "reject" => run(Op::Reject),
        _ => {
            eprintln!("{USAGE}");
            Ok(ExitCode::from(129))
        }
    }
}

/// `TIME_MAX` (git-compat-util.h): `timestamp_t` is `uintmax_t`, and the unset
/// `password_expiry_utc` is its largest value.
const TIME_MAX: u64 = u64::MAX;

/// `enum credential_op_type` (credential.h): which leg of the conversation a
/// `capability[]` line or a write belongs to.
#[derive(Clone, Copy)]
enum OpType {
    Initial,
    Helper,
    Response,
}

/// `struct credential_capability` (credential.h).
#[derive(Clone, Copy, Default)]
struct Capability {
    request_initial: bool,
    request_helper: bool,
    response: bool,
}

impl Capability {
    /// `credential_set_capability()` (credential.c:54-69).
    fn set(&mut self, op: OpType) {
        match op {
            OpType::Initial => self.request_initial = true,
            OpType::Helper => self.request_helper = true,
            OpType::Response => self.response = true,
        }
    }

    /// `credential_has_capability()` (credential.c:296-312): each earlier leg
    /// must have announced it before it is passed on.
    fn has(&self, op: OpType) -> bool {
        match op {
            OpType::Helper => self.request_initial,
            OpType::Response => self.request_initial && self.request_helper,
            OpType::Initial => false,
        }
    }
}

/// `struct credential` (credential.h): git's attribute set, kept as raw bytes
/// so values round-trip unchanged, with the bookkeeping `credential_fill()`,
/// `credential_approve()` and `credential_reject()` carry between helpers.
struct Cred {
    helpers: Vec<String>,
    password: Option<BString>,
    credential: Option<BString>,
    protocol: Option<BString>,
    host: Option<BString>,
    path: Option<BString>,
    username: Option<BString>,
    authtype: Option<BString>,
    oauth_refresh_token: Option<BString>,
    password_expiry_utc: u64,
    wwwauth_headers: Vec<BString>,
    state_headers: Vec<BString>,
    state_headers_to_send: Vec<BString>,
    approved: bool,
    ephemeral: bool,
    configured: bool,
    multistage: bool,
    quit: bool,
    use_http_path: bool,
    username_from_proto: bool,
    sanitize_prompt: bool,
    protect_protocol: bool,
    capa_authtype: Capability,
    capa_state: Capability,
}

/// `CREDENTIAL_INIT` (credential.h): everything unset, except that the expiry
/// is `TIME_MAX` and both `sanitize_prompt` and `protect_protocol` start on.
impl Default for Cred {
    fn default() -> Self {
        Cred {
            helpers: Vec::new(),
            password: None,
            credential: None,
            protocol: None,
            host: None,
            path: None,
            username: None,
            authtype: None,
            oauth_refresh_token: None,
            password_expiry_utc: TIME_MAX,
            wwwauth_headers: Vec::new(),
            state_headers: Vec::new(),
            state_headers_to_send: Vec::new(),
            approved: false,
            ephemeral: false,
            configured: false,
            multistage: false,
            quit: false,
            use_http_path: false,
            username_from_proto: false,
            sanitize_prompt: true,
            protect_protocol: true,
            capa_authtype: Capability::default(),
            capa_state: Capability::default(),
        }
    }
}

impl Cred {
    /// `credential_next_state()` (credential.c:42-46): the `state[]` the last
    /// helper returned is what the next one is sent.
    fn next_state(&mut self) {
        self.state_headers_to_send = std::mem::take(&mut self.state_headers);
    }

    /// `credential_clear_secrets()` (credential.c:48-52).
    fn clear_secrets(&mut self) {
        self.password = None;
        self.credential = None;
    }

    /// `credential_set_all_capabilities()` (credential.c:71-76).
    fn set_all_capabilities(&mut self, op: OpType) {
        self.capa_authtype.set(op);
        self.capa_state.set(op);
    }

    /// `(c->username && c->password) || c->credential`: what `credential_fill()`
    /// counts as done.
    fn is_complete(&self) -> bool {
        (self.username.is_some() && self.password.is_some()) || self.credential.is_some()
    }
}

/// `cmd_credential()` (builtin/credential.c:20-50) for `fill`, `approve` and
/// `reject`.
fn run(op: Op) -> Result<ExitCode> {
    // `git credential` is `RUN_SETUP_GENTLY`: outside a repository it still runs,
    // against whatever configuration `git config` would see there.
    let repo = crate::setup::discover().ok();
    let cfg: gix::config::File = match &repo {
        Some(repo) => repo.config_snapshot().plumbing().clone(),
        None => crate::config::global_config(),
    };

    let mut c = Cred::default();
    let stdin = std::io::stdin();
    // `if (credential_read(&c, stdin, CREDENTIAL_OP_INITIAL) < 0)
    //         die("unable to read credential from stdin");`
    if !credential_read(&mut c, &mut stdin.lock(), OpType::Initial)? {
        return Ok(fatal("unable to read credential from stdin"));
    }

    let ctx = Env { repo: repo.as_ref(), cfg: &cfg };
    match op {
        Op::Fill => {
            credential_fill(&ctx, &mut c)?;
            c.next_state();
            let (bytes, fail) = credential_write(&c, OpType::Response);
            if let Some(WriteFail::Bug(key)) = fail {
                bug_after_stdio_write(&bytes, key);
            }
            let mut out = std::io::stdout().lock();
            out.write_all(&bytes)?;
            out.flush()?;
            if let Some(fail) = fail {
                return Err(fail.raise());
            }
        }
        Op::Approve => {
            c.set_all_capabilities(OpType::Helper);
            credential_approve(&ctx, &mut c)?;
        }
        Op::Reject => {
            c.set_all_capabilities(OpType::Helper);
            credential_reject(&ctx, &mut c)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// What the credential routines read configuration from: the repository (for
/// the ordered walk `repo_config()` does) and the merged file (for the
/// `repo_config_get_*` lookups `credential_getpass()` makes).
struct Env<'a> {
    repo: Option<&'a gix::Repository>,
    cfg: &'a gix::config::File,
}

/// `credential_read()` (credential.c:314-390): `key=value` lines up to a blank
/// line or EOF. `Ok(false)` is its `-1`, after `warning: invalid credential
/// line`; the `die()`s inside it (a `url=` git cannot parse, a boolean it cannot
/// read) come back as `Err`.
fn credential_read(c: &mut Cred, input: &mut impl std::io::BufRead, op: OpType) -> Result<bool> {
    let mut raw = Vec::new();
    loop {
        raw.clear();
        if input.read_until(b'\n', &mut raw)? == 0 {
            break;
        }
        // `strbuf_getline()` drops the LF and a CR before it.
        if raw.last() == Some(&b'\n') {
            raw.pop();
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
        }
        if raw.is_empty() {
            break;
        }
        // The line is a C string from here on, so an embedded NUL ends it.
        let line = match raw.find_byte(0) {
            Some(nul) => &raw[..nul],
            None => &raw[..],
        };
        let Some(eq) = line.find_byte(b'=') else {
            eprintln!("warning: invalid credential line: {}", line.as_bstr());
            return Ok(false);
        };
        let (key, value) = (&line[..eq], &line[eq + 1..]);
        let owned = || Some(BString::from(value));
        match key {
            b"username" => {
                c.username = owned();
                c.username_from_proto = true;
            }
            b"password" => c.password = owned(),
            b"credential" => c.credential = owned(),
            b"protocol" => c.protocol = owned(),
            b"host" => c.host = owned(),
            b"path" => c.path = owned(),
            b"ephemeral" => c.ephemeral = config_bool("ephemeral", value)?,
            b"wwwauth[]" => c.wwwauth_headers.push(value.into()),
            b"state[]" => c.state_headers.push(value.into()),
            b"capability[]" => match value {
                b"authtype" => c.capa_authtype.set(op),
                b"state" => c.capa_state.set(op),
                _ => {}
            },
            b"continue" => c.multistage = config_bool("continue", value)?,
            b"password_expiry_utc" => {
                // `parse_timestamp(value, NULL, 10)`, with 0 and ERANGE both unset.
                c.password_expiry_utc = match strtoumax10(value) {
                    Some(0) | None => TIME_MAX,
                    Some(t) => t,
                };
            }
            b"oauth_refresh_token" => c.oauth_refresh_token = owned(),
            b"authtype" => c.authtype = owned(),
            b"url" => credential_from_url(c, value.as_bstr())?,
            b"quit" => c.quit = config_bool("quit", value)?,
            // "Ignore other lines; we don't know what they mean, but this
            // future-proofs us when later versions of git do learn new lines,
            // and the helpers are updated to match."
            _ => {}
        }
    }
    Ok(true)
}

/// `git_config_bool()` (config.c:1304-1310) as `credential_read()` uses it,
/// naming the attribute in its `die()`.
fn config_bool(name: &str, value: &[u8]) -> Result<bool> {
    let text = String::from_utf8_lossy(value);
    crate::optint::maybe_bool(&text)
        .ok_or_else(|| crate::fatal::die(format!("bad boolean config value '{text}' for '{name}'")))
}

/// `strtoumax(value, NULL, 10)` as `parse_timestamp()`: leading space and an
/// optional sign, then the longest run of digits; a negative number wraps as C's
/// conversion does. `None` is `ERANGE`.
fn strtoumax10(value: &[u8]) -> Option<u64> {
    let mut s = value;
    while let [b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r', rest @ ..] = s {
        s = rest;
    }
    let negative = match s {
        [b'-', rest @ ..] => {
            s = rest;
            true
        }
        [b'+', rest @ ..] => {
            s = rest;
            false
        }
        _ => false,
    };
    let mut n: u64 = 0;
    for &b in s.iter().take_while(|b| b.is_ascii_digit()) {
        n = n.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    Some(if negative { n.wrapping_neg() } else { n })
}

/// Why `credential_write()` stopped: a `die()` with its message, or the
/// `BUG()` for a missing required field (credential.c:396-397).
enum WriteFail {
    Die(String),
    Bug(&'static str),
}

impl WriteFail {
    /// Raise it as git does: `die()` is the caller's fatal error, `BUG()`
    /// prints its file:line and aborts (exit 134).
    fn raise(self) -> anyhow::Error {
        match self {
            WriteFail::Die(msg) => crate::fatal::die(msg),
            WriteFail::Bug(key) => {
                eprintln!("BUG: credential.c:397: credential value for {key} is missing");
                std::process::abort();
            }
        }
    }
}

/// `credential_write(&c, stdout, CREDENTIAL_OP_RESPONSE)` (builtin/credential.c:39)
/// stopped by the `BUG()` at credential.c:397. The lines before it went to
/// stdio's `stdout` through `fprintf()` (credential.c:406) and are still in its
/// buffer when `BUG_vfl()` calls `abort()` (usage.c:334-350); whether that
/// buffer reaches the stream is the C library's choice (glibc's `abort()` does
/// not flush, Darwin's does), so the bytes go into a C `FILE` on fd 1 and the C
/// library's own `abort()` decides, as it does for stock.
fn bug_after_stdio_write(bytes: &[u8], key: &str) -> ! {
    #[cfg(unix)]
    // SAFETY: fd 1 is open for the process; the `FILE` is never closed, as
    // stock never closes `stdout` before the abort.
    unsafe {
        let fp = libc::fdopen(1, c"w".as_ptr());
        if !fp.is_null() {
            libc::fwrite(bytes.as_ptr().cast(), 1, bytes.len(), fp);
        }
    }
    // `BUG_vfl_common()` reports through stderr, which is unbuffered.
    eprintln!("BUG: credential.c:397: credential value for {key} is missing");
    #[cfg(unix)]
    // SAFETY: `abort()` never returns.
    unsafe {
        libc::abort()
    }
    #[cfg(not(unix))]
    std::process::abort()
}

/// `credential_write()` (credential.c:409-442) for the leg `op`. The bytes are
/// what reached the stream before a `credential_write_item()` `die()` or `BUG()`
/// stopped it; that failure, if any, comes second.
fn credential_write(c: &Cred, op: OpType) -> (Vec<u8>, Option<WriteFail>) {
    let mut out = Vec::new();
    // `credential_write_item()` (credential.c:392-407).
    let mut item = |key: &'static str, value: Option<&[u8]>, required: bool| -> std::result::Result<(), WriteFail> {
        let Some(value) = value else {
            return match required {
                true => Err(WriteFail::Bug(key)),
                false => Ok(()),
            };
        };
        if value.contains(&b'\n') {
            return Err(WriteFail::Die(format!("credential value for {key} contains newline")));
        }
        if c.protect_protocol && value.contains(&b'\r') {
            return Err(WriteFail::Die(format!(
                "credential value for {key} contains carriage return\n\
                 If this is intended, set `credential.protectProtocol=false`"
            )));
        }
        out.extend_from_slice(key.as_bytes());
        out.push(b'=');
        out.extend_from_slice(value);
        out.push(b'\n');
        Ok(())
    };
    fn opt(v: &Option<BString>) -> Option<&[u8]> {
        v.as_ref().map(|v| v.as_slice())
    }
    let result = (|| {
        if c.capa_authtype.has(op) {
            item("capability[]", Some(b"authtype"), false)?;
        }
        if c.capa_state.has(op) {
            item("capability[]", Some(b"state"), false)?;
        }
        if c.capa_authtype.has(op) {
            item("authtype", opt(&c.authtype), false)?;
            item("credential", opt(&c.credential), false)?;
            if c.ephemeral {
                item("ephemeral", Some(b"1"), false)?;
            }
        }
        item("protocol", opt(&c.protocol), true)?;
        item("host", opt(&c.host), true)?;
        item("path", opt(&c.path), false)?;
        item("username", opt(&c.username), false)?;
        item("password", opt(&c.password), false)?;
        item("oauth_refresh_token", opt(&c.oauth_refresh_token), false)?;
        if c.password_expiry_utc != TIME_MAX {
            item("password_expiry_utc", Some(c.password_expiry_utc.to_string().as_bytes()), false)?;
        }
        for header in &c.wwwauth_headers {
            item("wwwauth[]", Some(header), false)?;
        }
        if c.capa_state.has(op) {
            if c.multistage {
                item("continue", Some(b"1"), false)?;
            }
            for state in &c.state_headers_to_send {
                item("state[]", Some(state), false)?;
            }
        }
        Ok(())
    })();
    (out, result.err())
}

/// `run_credential_helper()` (credential.c:444-482): `cmd` through the shell,
/// fed the credential on stdin and, for a `get`, read back with
/// `credential_read()`. Its `-1` (a child that would not start, a bad line, a
/// non-zero exit) is ignored by every caller, so only `die()`s come back.
fn run_credential_helper(c: &mut Cred, cmd: &str, want_output: bool) -> Result<()> {
    use std::process::Stdio;
    let mut helper = crate::external::prepare_shell_cmd_str(cmd, crate::external::NO_ARGS);
    helper.stdin(Stdio::piped());
    // `helper.no_stdout = 1` unless the answer is wanted.
    helper.stdout(if want_output { Stdio::piped() } else { Stdio::null() });
    if let Some(path) = path_with_exec_path() {
        helper.env("PATH", path);
    }
    let Ok(mut child) = helper.spawn() else {
        return Ok(());
    };

    let (bytes, fail) = credential_write(c, if want_output { OpType::Helper } else { OpType::Response });
    if let Some(mut stdin) = child.stdin.take() {
        // `sigchain_push(SIGPIPE, SIG_IGN)`: a helper that does not read is not
        // an error.
        let _ = stdin.write_all(&bytes);
    }
    if let Some(fail) = fail {
        let _ = child.wait();
        return Err(fail.raise());
    }

    if let Some(stdout) = child.stdout.take() {
        let read = credential_read(c, &mut std::io::BufReader::new(stdout), OpType::Helper);
        if !matches!(read, Ok(true)) {
            let _ = child.wait();
            return read.map(|_| ());
        }
    }
    let _ = child.wait();
    Ok(())
}

/// `PATH` with git's exec-path in front, as `setup_path()` (exec-cmd.c:316-335)
/// leaves it for every child, so a helper named `store` reaches this git's
/// `credential-store` through `git credential-store`.
fn path_with_exec_path() -> Option<std::ffi::OsString> {
    let exec_path = match std::env::var_os("GIT_EXEC_PATH").filter(|p| !p.is_empty()) {
        Some(p) => std::path::PathBuf::from(p),
        None => crate::hosted::git_exe().ok()?.parent()?.to_path_buf(),
    };
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![exec_path];
    dirs.extend(std::env::split_paths(&current));
    std::env::join_paths(dirs).ok()
}

/// `credential_do()` (credential.c:484-502): `!<script>` is run as written, an
/// absolute path as it is, and any other name as `git credential-<name>`, each
/// with the operation appended.
fn credential_do(c: &mut Cred, helper: &str, operation: &str) -> Result<()> {
    let mut cmd = if let Some(script) = helper.strip_prefix('!') {
        script.to_owned()
    } else if helper.starts_with('/') {
        helper.to_owned()
    } else {
        format!("git credential-{helper}")
    };
    cmd.push(' ');
    cmd.push_str(operation);
    run_credential_helper(c, &cmd, operation == "get")
}

/// `time(NULL)`, against which `password_expiry_utc` is compared.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `credential_fill()` (credential.c:504-545) with `all_capabilities = 0`.
fn credential_fill(ctx: &Env<'_>, c: &mut Cred) -> Result<()> {
    if c.is_complete() {
        return Ok(());
    }
    c.next_state();
    c.multistage = false;
    credential_apply_config(ctx, c)?;

    for i in 0..c.helpers.len() {
        let helper = c.helpers[i].clone();
        credential_do(c, &helper, "get")?;
        if c.password_expiry_utc < now() {
            // "Don't use credential_clear() here: callers such as
            // cmd_credential() expect to still be able to call
            // credential_write() on a struct credential whose secrets have
            // expired."
            c.clear_secrets();
            c.password_expiry_utc = TIME_MAX;
        }
        if c.is_complete() {
            c.wwwauth_headers.clear();
            return Ok(());
        }
        if c.quit {
            return Err(crate::fatal::die(format!("credential helper '{helper}' told us to quit")));
        }
    }

    let prompt = prompt_options(ctx.cfg);
    if let Err(msg) = credential_getpass(ctx.cfg, c, &prompt) {
        return Err(crate::fatal::die(msg));
    }
    if c.username.is_none() && c.password.is_none() && c.credential.is_none() {
        return Err(crate::fatal::die("unable to get password from user"));
    }
    Ok(())
}

/// `credential_approve()` (credential.c:547-563).
fn credential_approve(ctx: &Env<'_>, c: &mut Cred) -> Result<()> {
    if c.approved {
        return Ok(());
    }
    if ((c.username.is_none() || c.password.is_none()) && c.credential.is_none())
        || c.password_expiry_utc < now()
    {
        return Ok(());
    }
    c.next_state();
    credential_apply_config(ctx, c)?;
    for i in 0..c.helpers.len() {
        let helper = c.helpers[i].clone();
        credential_do(c, &helper, "store")?;
    }
    c.approved = true;
    Ok(())
}

/// `credential_reject()` (credential.c:565-581).
fn credential_reject(ctx: &Env<'_>, c: &mut Cred) -> Result<()> {
    c.next_state();
    credential_apply_config(ctx, c)?;
    for i in 0..c.helpers.len() {
        let helper = c.helpers[i].clone();
        credential_do(c, &helper, "erase")?;
    }
    c.clear_secrets();
    c.username = None;
    c.oauth_refresh_token = None;
    c.password_expiry_utc = TIME_MAX;
    c.approved = false;
    Ok(())
}

/// `credential_apply_config()` (credential.c:172-208): every `credential.*`
/// entry, in the order `repo_config()` walks them, goes through
/// `urlmatch_config_entry()` (urlmatch.c:572-634) with `select_all`, so a
/// `credential.<url>.<key>` counts whenever its url matches and no match ever
/// outranks another.
fn credential_apply_config(ctx: &Env<'_>, c: &mut Cred) -> Result<()> {
    if c.host.is_none() {
        return Err(crate::fatal::die("refusing to work with credential missing host field"));
    }
    if c.protocol.is_none() {
        return Err(crate::fatal::die("refusing to work with credential missing protocol field"));
    }
    if c.configured {
        return Ok(());
    }

    // `credential_format(c, &url); url_normalize(url.buf, &config.url);` — a
    // url that does not normalize leaves `config.url.url` NULL, which no
    // pattern matches (urlmatch.c:617-618).
    let url = super::config::url_normalize(&credential_format(c), false).ok();

    for entry in crate::config::walk_config_gently(ctx.repo) {
        let Some(key) = entry.key.strip_prefix("credential.") else {
            continue;
        };
        let key = match key.rfind('.') {
            Some(dot) => {
                let config_url = &key[..dot];
                let matched = match super::config::url_normalize(config_url, true) {
                    Ok(pattern) => url
                        .as_ref()
                        .is_some_and(|url| super::config::match_urls(url, &pattern).is_some()),
                    Err(_) => match_partial_url(config_url, c),
                };
                if !matched {
                    continue;
                }
                &key[dot + 1..]
            }
            None => key,
        };
        credential_config_callback(c, &format!("credential.{key}"), key, &entry)?;
    }

    c.configured = true;
    if !c.use_http_path && is_http(c.protocol.as_ref()) {
        c.path = None;
    }
    Ok(())
}

/// `credential_config_callback()` (credential.c:106-138), handed the synthesized
/// `credential.<key>` that `urlmatch_config_entry()` builds.
fn credential_config_callback(
    c: &mut Cred,
    var: &str,
    key: &str,
    entry: &crate::config::ConfigValue,
) -> Result<()> {
    let Some(value) = entry.value.as_deref() else {
        // `config_error_nonbool(var)`, whose `-1` `configset_iter()` turns into
        // `git_die_config_linenr()` for the key as it was spelled.
        eprintln!("error: missing value for '{var}'");
        return Err(crate::fatal::die(entry.origin.die_linenr(&entry.key)));
    };
    let bool_of = |value: &str| {
        crate::optint::maybe_bool(value)
            .ok_or_else(|| crate::fatal::die(format!("bad boolean config value '{value}' for '{var}'")))
    };
    match key {
        "helper" => {
            if value.is_empty() {
                c.helpers.clear();
            } else {
                c.helpers.push(value.to_owned());
            }
        }
        "username" => {
            if !c.username_from_proto {
                c.username = Some(value.into());
            }
        }
        "usehttppath" => c.use_http_path = bool_of(value)?,
        "sanitizeprompt" => c.sanitize_prompt = bool_of(value)?,
        "protectprotocol" => c.protect_protocol = bool_of(value)?,
        _ => {}
    }
    Ok(())
}

/// `match_partial_url()` (credential.c:156-170): a `credential.<url>.*` whose
/// url `url_normalize()` refused is read as a potentially-partial url, and the
/// fields it names must equal the credential's.
fn match_partial_url(url: &str, c: &Cred) -> bool {
    match credential_from_url_1(url.as_bytes().as_bstr(), true, false) {
        Ok(want) => credential_match(&want, c),
        Err(()) => {
            eprintln!("warning: skipping credential lookup for key: credential.{url}");
            false
        }
    }
}

/// `credential_match()` (credential.c:89-101) with `match_password = 0`: every
/// field `want` sets must be set to the same value in `have`.
fn credential_match(want: &Cred, have: &Cred) -> bool {
    let check = |w: &Option<BString>, h: &Option<BString>| w.is_none() || (h.is_some() && w == h);
    check(&want.protocol, &have.protocol)
        && check(&want.host, &have.host)
        && check(&want.path, &have.path)
        && check(&want.username, &have.username)
}

/// `git_prompt()`'s askpass choice: `GIT_ASKPASS`, else `core.askPass`, else
/// `SSH_ASKPASS` (prompt.c:47-60).
fn prompt_options(cfg: &gix::config::File) -> gix::prompt::Options {
    gix::prompt::Options {
        askpass: cfg
            .path("core.askpass")
            .and_then(|p| p.interpolate(Default::default()).ok()),
        mode: gix::prompt::Mode::default(),
    }
    .apply_environment(true, true, false)
}

/// The credential callback zvcs's own transports authenticate through: remote-curl's
/// `http_auth`, filled by `credential_fill()` after a `401` and settled by
/// `credential_approve()` or `credential_reject()` once the retry is answered
/// (http.c:1925-1955).
///
/// Every action re-reads `[credential]` the way `credential_apply_config()` does
/// (credential.c:172-207), through [`standalone_credential_helpers`]'s port of
/// `urlmatch_config_entry()` — so a `credential.<url>.helper` matches on the same
/// prefix rule `git credential fill` uses, and a `-c credential.helper=…` runs once.
///
/// A `get` runs the helpers with the cascade's own prompt switched off and then,
/// as `credential_fill()` does, falls back to `credential_getpass()` for what they
/// left out. Its failures are `credential_fill()`'s `die()`s: `could not read
/// Username for '<url>': terminal prompts disabled` under `GIT_TERMINAL_PROMPT=0`,
/// `unable to get password from user` under `credential.interactive=never`, exit
/// 128 — not an error handed back up the transport.
pub(crate) fn transport_authenticate(
    cfg: gix::config::File,
) -> impl FnMut(Action) -> gix::credentials::protocol::Result {
    move |action| {
        use gix::credentials::protocol::Error;

        let url = match &action {
            Action::Get(ctx) => ctx.url.clone().or_else(|| ctx.to_url()),
            Action::Store(payload) | Action::Erase(payload) => {
                Context::from_bytes(payload.as_slice(), Default::default())
                    .ok()
                    .and_then(|ctx| ctx.to_url())
            }
        }
        .ok_or(Error::UrlMissing)?;
        let url = gix::url::parse(url.as_bstr()).map_err(|e| Error::UrlParse(e))?;
        let (mut cascade, mut get, prompt) = match standalone_credential_helpers(&cfg, url) {
            Ok(parts) => parts,
            Err(msg) => {
                fatal(&msg);
                crate::hosted::exit(128);
            }
        };
        // The transport's `http_auth` carries the capabilities it announces and the server's challenge into
        // the `get` (credential.c:409-442); the request rebuilt for the cascade has to keep them.
        if let (Action::Get(from), Some(to)) = (&action, get.context_mut()) {
            to.capa_authtype = from.capa_authtype;
            to.capa_state = from.capa_state;
            to.wwwauth = from.wwwauth.clone();
        }

        if !matches!(action, Action::Get(_)) {
            return cascade.invoke(action, prompt);
        }
        let helpers_only = gix::prompt::Options {
            mode: gix::prompt::Mode::Disable,
            askpass: prompt.askpass.clone(),
        };
        let context = match cascade.invoke(get, helpers_only) {
            Err(Error::IdentityMissing { context }) => context,
            other => return other,
        };

        // What the helpers did produce comes back redacted; a secret that reads
        // `<redacted>` is unusable and is asked for again.
        let unredacted = |v: Option<String>| v.filter(|v| v != "<redacted>");
        let mut cred = Cred {
            protocol: context.protocol.clone().map(Into::into),
            host: context.host.clone().map(Into::into),
            path: context.path.clone(),
            username: context.username.clone().map(Into::into),
            password: unredacted(context.password.clone()).map(Into::into),
            // `c->sanitize_prompt` defaults to 1 (`CREDENTIAL_INIT`).
            sanitize_prompt: cfg
                .boolean("credential.sanitizePrompt")
                .ok()
                .flatten()
                .unwrap_or(true),
            ..Default::default()
        };
        if let Err(msg) = credential_getpass(&cfg, &mut cred, &prompt) {
            fatal(&msg);
            crate::hosted::exit(128);
        }
        let (Some(username), Some(password)) = (cred.username, cred.password) else {
            fatal("unable to get password from user");
            crate::hosted::exit(128);
        };
        let username = username.to_string();
        let password = password.to_string();
        let oauth_refresh_token = unredacted(context.oauth_refresh_token.clone());
        // The challenge belonged to the refused request; the `store` that follows a successful one carries
        // that response's, which `fwrite_wwwauth()` reset at its status line (http.c:303-312).
        let next = Context {
            username: Some(username.clone()),
            password: Some(password.clone()),
            oauth_refresh_token: oauth_refresh_token.clone(),
            url: None,
            wwwauth: Vec::new(),
            ..context
        };
        Ok(Some(gix::credentials::protocol::Outcome {
            identity: gix::sec::identity::Account {
                username,
                password,
                oauth_refresh_token,
            },
            next: next.into(),
            authorization: None,
        }))
    }
}

/// Hand [`transport_authenticate`] to the http transport itself, for the `credential_fill()` remote-curl's
/// `post_rpc()` runs when a `POST` is answered with a `401` (`http_reauth_prepare(0)`, remote-curl.c:1070-1074,
/// :943-950). The handshake's refill goes through the callback given to the handshake; the `POST`s happen deep
/// inside the transport, where only its options reach.
///
/// `options` is what [`gix::Repository::transport_options`] produced for `url`; any other transport's options
/// pass through untouched. An `http.proactiveAuth` cascade gix already put there keeps its request and has its
/// callback replaced, so both refills go through the same `credential_fill()`.
pub(crate) fn with_post_authentication(
    mut options: Box<dyn std::any::Any>,
    cfg: gix::config::File,
    url: &gix::bstr::BStr,
) -> Box<dyn std::any::Any> {
    use gix::protocol::transport::client::blocking_io::http;
    if let Some(opts) = options.downcast_mut::<http::Options>() {
        let action = opts
            .authenticate
            .take()
            .map(|(action, _)| action)
            .unwrap_or_else(|| gix::credentials::helper::Action::get_for_url(url));
        let mut fill = transport_authenticate(cfg);
        // A `die()` in the fill for a `POST` ends remote-curl, not the command, and the transport ends the
        // response the way the dead child leaves it (`http::RpcEnded`). The fill `http.proactiveAuth` runs ahead
        // of the handshake is the command's own and still exits.
        let authenticate = move |action: Action| {
            if !http::credential_fill_is_post_rpc() {
                return fill(action);
            }
            crate::hosted::catch_exit(|| fill(action))
                .unwrap_or_else(|code| Err(gix::credentials::protocol::Error::Exited { code }))
        };
        opts.authenticate = Some((
            action,
            std::sync::Arc::new(std::sync::Mutex::new(authenticate))
                as std::sync::Arc<std::sync::Mutex<http::options::AuthenticateFn>>,
        ));
    }
    options
}

/// The helper cascade for a `git credential` run that found no repository —
/// [`gix::config::Snapshot::credential_helpers`] needs one, but git's
/// `credential_apply_config` only ever reads configuration, so system and
/// per-user files (plus `GIT_CONFIG_*` overrides) are enough to build the same
/// cascade.
///
/// Matches gix's in-repository routine key for key: `credential.helper` (an
/// empty value clears everything collected so far), `credential.username`,
/// `credential.useHttpPath` and `credential.protectProtocol`, taken both from
/// the bare `[credential]` section and from every `[credential "<url>"]`
/// subsection whose scheme, host and port match the url being filled.
fn standalone_credential_helpers(
    cfg: &gix::config::File,
    url: gix::Url,
) -> std::result::Result<
    (
        gix::credentials::helper::Cascade,
        Action,
        gix::prompt::Options,
    ),
    String,
> {
    use gix::bstr::ByteSlice;

    let mut programs = Vec::new();
    let mut context_options = gix::credentials::protocol::ContextOptions::default();
    let mut use_http_path = false;
    let mut url = url;
    let url_had_user_initially = url.user().is_some();

    if let Some(sections) = cfg.sections_by_name("credential") {
        for section in sections {
            // A subsection is a url pattern; it only contributes when it matches.
            if let Some(pattern) = section.header().subsection_name() {
                if !url_pattern_matches(pattern, &url) {
                    continue;
                }
            }
            for value in section.values("helper") {
                if value.trim().is_empty() {
                    programs.clear();
                } else {
                    programs.push(gix::credentials::Program::from_custom_definition(value.to_owned()));
                }
            }
            if !url_had_user_initially {
                if let Some(user) = section
                    .value("username")
                    .filter(|n| !n.trim().is_empty())
                    .and_then(|n| n.to_str().map(str::to_owned).ok())
                {
                    url.set_user(Some(user));
                }
            }
            if let Some(v) = section.value("useHttpPath") {
                use_http_path = gix::config::Boolean::try_from(v.as_bstr())
                    .map_err(|e| format!("credential.useHttpPath: {e}"))?
                    .0;
            }
            if let Some(v) = section.value("protectProtocol") {
                context_options.protect_protocol = gix::config::Boolean::try_from(v.as_bstr())
                    .map_err(|e| format!("credential.protectProtocol: {e}"))?
                    .0;
            }
        }
    }

    // `git_prompt`'s askpass lookup: `GIT_ASKPASS` wins over `core.askpass`,
    // which wins over `SSH_ASKPASS`.
    let prompt = gix::prompt::Options {
        askpass: cfg
            .path("core.askpass")
            .and_then(|p| p.interpolate(Default::default()).ok()),
        mode: gix::prompt::Mode::default(),
    }
    .apply_environment(true, true, false);

    let action = Action::Get(gix::credentials::protocol::Context::from_url(
        url.to_bstring(),
        context_options,
    ));
    let query_user_only = url.scheme == gix::url::Scheme::Ssh;
    Ok((
        gix::credentials::helper::Cascade {
            programs,
            use_http_path,
            context_options,
            query_user_only,
            stderr: true,
        },
        action,
        prompt,
    ))
}

/// `url_match_prefix()` (urlmatch.c:570-600): `prefix` matches `path` when it is
/// an exact match or a prefix ending on a `/` boundary, with both treated as
/// having an implicit trailing `/`.
///
/// So `/foo` matches `/foo` and `/foo/bar` but not `/foobar`, and the root prefix
/// matches every path.
fn url_match_prefix(path: &[u8], prefix: &[u8]) -> bool {
    if prefix.is_empty() || prefix == b"/" {
        return path.is_empty() || path.starts_with(b"/");
    }
    let prefix = prefix.strip_suffix(b"/").unwrap_or(prefix);
    if !path.starts_with(prefix) {
        return false;
    }
    path.len() == prefix.len() || path[prefix.len()] == b'/'
}

/// Whether a `[credential "<pattern>"]` subsection applies to the url being
/// filled: `urlmatch_config_entry()`'s two arms (urlmatch.c:700-715).
///
/// A pattern that `url_normalize()` accepts — one with a scheme — goes through
/// `match_urls()` (urlmatch.c:602-669): same scheme, host (with `*` wildcards per
/// label, via `match_host()`), port and user, and a path that
/// [`url_match_prefix`] accepts. A pattern it rejects falls back to
/// `match_partial_url()` (credential.c:156-170), which re-reads the pattern with
/// `allow_partial_url = 1` and then asks `credential_match()` (credential.c:89)
/// for exact equality of only the fields the partial url actually set — which is
/// how the schemeless `credential.example.com.username` reaches an `https://`
/// credential.
///
/// `url_normalize()` lowercases the scheme and the host on both sides, so those
/// two compare case-insensitively while the path does not.
fn url_pattern_matches(pattern: &gix::bstr::BStr, url: &gix::Url) -> bool {
    let has_scheme = matches!(pattern.find("://"), Some(n) if n > 0);
    if !has_scheme {
        return partial_url_matches(pattern, url);
    }
    let Ok(pattern) = gix::url::parse(pattern) else {
        return false;
    };
    let is_http = matches!(
        pattern.scheme,
        gix::url::Scheme::Https | gix::url::Scheme::Http
    );
    if pattern.scheme != url.scheme {
        return false;
    }
    let ports = if is_http {
        (pattern.port_or_default(), url.port_or_default())
    } else {
        (pattern.port, url.port)
    };
    if ports.0 != ports.1 {
        return false;
    }
    if !url_match_prefix(&url.path, &pattern.path) {
        return false;
    }
    if pattern.user().is_some() && pattern.user() != url.user() {
        return false;
    }
    match (pattern.host(), url.host()) {
        (Some(p), Some(h)) => {
            let (lhs, rhs) = (p.split('.'), h.split('.'));
            lhs.clone().count() == rhs.clone().count()
                && lhs.zip(rhs).all(|(pat, value)| {
                    gix::glob::wildmatch(
                        pat.to_ascii_lowercase().as_str().into(),
                        value.to_ascii_lowercase().as_str().into(),
                        gix::glob::wildmatch::Mode::empty(),
                    )
                })
        }
        (None, None) => true,
        _ => false,
    }
}

/// `match_partial_url()` (credential.c:156-170) for a pattern with no scheme:
/// read it as a potentially-partial url and require every field it set to equal
/// the credential's, leaving the fields it did not set unconstrained.
fn partial_url_matches(pattern: &gix::bstr::BStr, url: &gix::Url) -> bool {
    // `credential_from_url_1(…, allow_partial_url = 1)`: with no `://` the whole
    // string starts at the user/host, and the host is set only when non-empty.
    let bytes: &[u8] = pattern;
    let at = bytes.find_byte(b'@');
    let colon = bytes.find_byte(b':');
    let slash = bytes
        .iter()
        .position(|b| matches!(b, b'/' | b'?' | b'#'))
        .unwrap_or(bytes.len());

    let (want_user, host_off) = match at {
        None => (None, 0),
        Some(at) if slash <= at => (None, 0),
        Some(at) if colon.is_none_or(|colon| at <= colon) => {
            (Some(url_decode(&bytes[..at])), at + 1)
        }
        Some(at) => (
            Some(url_decode(&bytes[..colon.expect("case (2) took the None arm")])),
            at + 1,
        ),
    };
    let want_host = (slash > host_off).then(|| url_decode(&bytes[host_off..slash]));
    let mut want_path = &bytes[slash..];
    while want_path.first() == Some(&b'/') {
        want_path = &want_path[1..];
    }
    let want_path = (!want_path.is_empty()).then(|| url_decode(want_path));

    // `CHECK(x)`: unset in the pattern is "no constraint", set is exact equality.
    let have_path = url.path.strip_prefix(b"/".as_ref()).unwrap_or(&url.path);
    want_host.is_none_or(|want| Some(want.to_string()) == url.host().map(str::to_owned))
        && want_path.is_none_or(|want| want == have_path)
        && want_user.is_none_or(|want| Some(want.to_string()) == url.user().map(str::to_owned))
}

/// Port of `credential_getpass()` (credential.c): ask for whatever the helpers
/// did not supply.
///
/// `credential.interactive` is git's off switch — `false`, or the string `never`,
/// makes this a hard failure instead of a prompt, which is how a non-interactive
/// job stops git from blocking on a terminal it does not have. Anything else
/// (including `auto`) prompts.
///
/// Returns the text of the `fatal:` message on failure.
fn credential_getpass(
    cfg: &gix::config::File,
    cred: &mut Cred,
    prompt: &gix::prompt::Options,
) -> std::result::Result<(), String> {
    // `repo_config_get_maybe_bool` first, then the literal `never`: an explicit
    // false and the `never` spelling both mean "do not ask". A non-boolean value
    // (`never`, `auto`) makes the boolean read come back empty, which is why both
    // reads are needed.
    let off = cfg.boolean("credential.interactive").ok().flatten() == Some(false)
        || cfg.string("credential.interactive").is_some_and(|v| v == "never");
    if off {
        return Err("unable to get password from user".into());
    }

    // `c->sanitize_prompt`, which `credential_apply_config()` set.
    let sanitize = cred.sanitize_prompt;

    if cred.username.is_none() {
        cred.username = Some(ask_one("Username", cred, sanitize, prompt)?.into());
    }
    if cred.password.is_none() {
        cred.password = Some(ask_one("Password", cred, sanitize, prompt)?.into());
    }
    Ok(())
}

/// Port of `credential_ask_one()`: `"<what> for '<description>': "`, or plain
/// `"<what>: "` when there is not even a protocol to describe.
fn ask_one(
    what: &str,
    cred: &Cred,
    sanitize: bool,
    prompt: &gix::prompt::Options,
) -> std::result::Result<String, String> {
    let desc = if sanitize {
        credential_format(cred)
    } else {
        credential_describe(cred)
    };
    let message = if desc.is_empty() {
        format!("{what}: ")
    } else {
        format!("{what} for '{desc}': ")
    };
    // `PROMPT_ASKPASS | PROMPT_ECHO` for the username, `PROMPT_ASKPASS` alone for
    // the password (credential.c:241-266).
    git_prompt(&message, what != "Password", prompt.askpass.as_deref())
}

/// Port of `git_prompt()` (prompt.c:47-77) with `PROMPT_ASKPASS`: the askpass
/// program, then the terminal, and `die("could not read %s%s", prompt, err)`
/// when neither answered — `err` being `strerror(errno)` of the failed terminal
/// prompt, or `terminal prompts disabled` under `GIT_TERMINAL_PROMPT=0`.
///
/// `askpass` is already `GIT_ASKPASS`, else `core.askPass`, else `SSH_ASKPASS`
/// ([`gix::prompt::Options::apply_environment`]); an empty one is set but not
/// run, as `askpass && *askpass` has it. Returns the `die()` text on failure.
fn git_prompt(
    prompt: &str,
    echo: bool,
    askpass: Option<&std::path::Path>,
) -> std::result::Result<String, String> {
    if let Some(cmd) = askpass.filter(|cmd| !cmd.as_os_str().is_empty()) {
        if let Some(answer) = do_askpass(cmd, prompt) {
            return Ok(answer);
        }
    }
    let err = if crate::setup::git_env_bool("GIT_TERMINAL_PROMPT", true) {
        let opts = gix::prompt::Options {
            mode: if echo {
                gix::prompt::Mode::Visible
            } else {
                gix::prompt::Mode::Hidden
            },
            askpass: None,
        };
        match gix::prompt::ask(prompt, &opts) {
            Ok(answer) => return Ok(answer),
            Err(gix::prompt::Error::TtyIo(e)) => crate::external::strerror(&e),
            Err(e) => e.to_string(),
        }
    } else {
        "terminal prompts disabled".to_owned()
    };
    // prompts already contain ": " at the end
    Err(format!("could not read {prompt}{err}"))
}

/// Port of `do_askpass()` (prompt.c:12-45): run `<cmd> <prompt>` without a
/// shell and keep its stdout up to the first CR or LF. A program that cannot be
/// started is `start_command()`'s own `error: cannot run …`; one that ran but
/// failed is `unable to read askpass response from '<cmd>'`. Either way the
/// terminal is asked next.
fn do_askpass(cmd: &std::path::Path, prompt: &str) -> Option<String> {
    let child = std::process::Command::new(cmd)
        .arg(prompt)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::piped())
        .spawn();
    let child = match child {
        Ok(child) => child,
        // A name with no `/` that `locate_in_PATH()` cannot find fails in the
        // parent as `error: cannot run <cmd>` (run-command.c:434-443, :757-762);
        // any other failure is the forked child's `exec`, reported up the notify
        // pipe through the die routine as `fatal: cannot exec '<cmd>'`
        // (run-command.c:403-405).
        Err(e) => {
            let shown = cmd.display();
            let err = crate::external::strerror(&e);
            let searched = !cmd.as_os_str().as_encoded_bytes().contains(&b'/');
            if searched && e.kind() == std::io::ErrorKind::NotFound {
                eprintln!("error: cannot run {shown}: {err}");
            } else {
                eprintln!("fatal: cannot exec '{shown}': {err}");
            }
            return None;
        }
    };
    match child.wait_with_output() {
        Ok(out) if out.status.success() => {
            let end = out
                .stdout
                .iter()
                .position(|&b| b == b'\r' || b == b'\n')
                .unwrap_or(out.stdout.len());
            Some(String::from_utf8_lossy(&out.stdout[..end]).into_owned())
        }
        _ => {
            eprintln!("error: unable to read askpass response from '{}'", cmd.display());
            None
        }
    }
}

/// `credential_describe()`: the credential as a url, verbatim.
fn credential_describe(cred: &Cred) -> String {
    build_description(cred, |part, _| String::from_utf8_lossy(part).into_owned())
}

/// `credential_format()`: the same url with every component percent-encoded, so
/// a host or user name carrying url punctuation cannot forge a different-looking
/// prompt. This is what `credential.sanitizePrompt` (default on) selects.
fn credential_format(cred: &Cred) -> String {
    build_description(cred, |part, field| {
        percent_encode(
            part,
            match field {
                Field::Username => EncodeFlags::SLASH,
                Field::Host => EncodeFlags::HOST_AND_PORT,
                Field::Path => EncodeFlags::NONE,
            },
        )
    })
}

/// Which credential component is being rendered, since each gets its own
/// `strbuf_add_percentencode` flags.
#[derive(Clone, Copy)]
enum Field {
    Username,
    Host,
    Path,
}

/// The shared shape of `credential_describe`/`credential_format`: nothing at all
/// without a protocol, then `<protocol>://[<user>@]<host>[/<path>]`. An empty
/// user name is skipped, as `*c->username` requires.
fn build_description(cred: &Cred, render: impl Fn(&[u8], Field) -> String) -> String {
    let Some(protocol) = &cred.protocol else {
        return String::new();
    };
    let mut out = format!("{}://", protocol);
    if let Some(user) = cred.username.as_ref().filter(|u| !u.is_empty()) {
        out.push_str(&render(user, Field::Username));
        out.push('@');
    }
    if let Some(host) = &cred.host {
        out.push_str(&render(host, Field::Host));
    }
    if let Some(path) = &cred.path {
        out.push('/');
        out.push_str(&render(path, Field::Path));
    }
    out
}

/// The `flags` of `strbuf_add_percentencode` (strbuf.h).
pub(crate) struct EncodeFlags;
impl EncodeFlags {
    const NONE: u8 = 0;
    pub(crate) const SLASH: u8 = 1;
    const HOST_AND_PORT: u8 = 2;
}

/// Port of `strbuf_add_percentencode()` (strbuf.c): `%XX` for every control
/// byte, every non-ASCII byte, and — depending on `flags` — the url punctuation
/// that would otherwise be read as structure.
pub(crate) fn percent_encode(src: &[u8], flags: u8) -> String {
    /// `URL_UNSAFE_CHARS` (strbuf.c).
    const URL_UNSAFE_CHARS: &[u8] = b" <>\"%{}|\\^`:?#[]@!$&'()*+,;=";
    let mut out = String::with_capacity(src.len());
    for &ch in src {
        let host_and_port = flags & EncodeFlags::HOST_AND_PORT != 0;
        let unsafe_here = if host_and_port {
            !ch.is_ascii_alphanumeric() && !b"-.:[]".contains(&ch)
        } else {
            URL_UNSAFE_CHARS.contains(&ch)
        };
        if ch <= 0x1F
            || ch >= 0x7F
            || (ch == b'/' && flags & EncodeFlags::SLASH != 0)
            || unsafe_here
        {
            out.push_str(&format!("%{ch:02X}"));
        } else {
            out.push(ch as char);
        }
    }
    out
}

/// git's `credential_apply_config` presence checks, in git's order.
/// `url_decode_mem()` (url.c): `%XX` becomes the byte it names and `+` is left
/// alone (git's `url_decode_internal` only folds `+` to a space for query
/// strings, which no credential component is). A `%` that is not followed by two
/// hex digits is copied through unchanged.
fn url_decode(bytes: &[u8]) -> BString {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[i], bytes.get(i + 1).copied(), bytes.get(i + 2).copied()) {
            (b'%', Some(h), Some(l)) => match (hex(h), hex(l)) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                }
                _ => {
                    out.push(b'%');
                    i += 1;
                }
            },
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out.into()
}

/// `proto_is_http()` (credential.c:140-145).
fn is_http(protocol: Option<&BString>) -> bool {
    protocol.is_some_and(|p| p == "http" || p == "https")
}

/// `check_url_component()` (credential.c:583-595): a newline inside any
/// component is a protocol smuggling attempt, and the whole url is refused.
fn check_url_component(url: &BStr, quiet: bool, name: &str, value: Option<&BString>) -> bool {
    if !value.is_some_and(|v| v.contains(&b'\n')) {
        return true;
    }
    if !quiet {
        eprintln!("warning: url contains a newline in its {name} component: {url}");
    }
    false
}

/// Port of `credential_from_url_1()` (credential.c:620-693), which starts from
/// a cleared credential.
///
/// This is a byte scanner, not a URL parser, and the difference is the whole
/// point: git accepts `https://` (empty host), `ht!tp://x` (a scheme no parser
/// would recognise) and `HTTPS://EXAMPLE.COM/X` (case preserved verbatim, so the
/// scheme is *not* recognised as http and the path survives), and it refuses only
/// a url whose `://` is missing or at offset zero unless `allow_partial_url`.
/// Each component is percent-decoded, so `https://ex%41mple.com` is host
/// `exAmple.com`.
fn credential_from_url_1(url: &BStr, allow_partial_url: bool, quiet: bool) -> std::result::Result<Cred, ()> {
    let mut c = Cred::default();
    let bytes: &[u8] = url;

    // `proto_end = strstr(url, "://")`, then
    // `if (!allow_partial_url && (!proto_end || proto_end == url))`.
    let proto_end = bytes.find("://");
    if !allow_partial_url && !matches!(proto_end, Some(n) if n > 0) {
        if !quiet {
            eprintln!("warning: url has no scheme: {url}");
        }
        return Err(());
    }
    let cp = proto_end.map_or(0, |n| n + 3);
    let rest = &bytes[cp..];
    let at = rest.find_byte(b'@').map(|n| cp + n);
    let colon = rest.find_byte(b':').map(|n| cp + n);
    // "A query or fragment marker before the slash ends the host portion."
    let slash = cp + rest
        .iter()
        .position(|b| matches!(b, b'/' | b'?' | b'#'))
        .unwrap_or(rest.len());

    let host = match at {
        // Case (1) `proto://<host>/…`
        None => cp,
        Some(at) if slash <= at => cp,
        // Case (2) `proto://<user>@<host>/…`
        Some(at) if colon.is_none_or(|colon| at <= colon) => {
            let user = url_decode(&bytes[cp..at]);
            c.username_from_proto = !user.is_empty();
            c.username = Some(user);
            at + 1
        }
        // Case (3) `proto://<user>:<pass>@<host>/…`
        Some(at) => {
            let colon = colon.expect("case (2) took the None arm");
            let user = url_decode(&bytes[cp..colon]);
            c.username_from_proto = !user.is_empty();
            c.username = Some(user);
            c.password = Some(url_decode(&bytes[colon + 1..at]));
            at + 1
        }
    };

    if let Some(end) = proto_end.filter(|&n| n > 0) {
        c.protocol = Some(bytes[..end].into());
    }
    if !allow_partial_url || slash > host {
        c.host = Some(url_decode(&bytes[host..slash]));
    }
    // "Trim leading and trailing slashes from path."
    let mut path = &bytes[slash..];
    while path.first() == Some(&b'/') {
        path = &path[1..];
    }
    if !path.is_empty() {
        let mut decoded = url_decode(path);
        while decoded.len() > 1 && decoded.last() == Some(&b'/') {
            decoded.pop();
        }
        c.path = Some(decoded);
    }

    let ok = check_url_component(url, quiet, "username", c.username.as_ref())
        && check_url_component(url, quiet, "password", c.password.as_ref())
        && check_url_component(url, quiet, "protocol", c.protocol.as_ref())
        && check_url_component(url, quiet, "host", c.host.as_ref())
        && check_url_component(url, quiet, "path", c.path.as_ref());
    if ok {
        Ok(c)
    } else {
        Err(())
    }
}

/// `credential_from_url()` (credential.c:706-710), the `url=` attribute's
/// handler: the credential is cleared and refilled from the url, which must have
/// a scheme. The fields set before the `url=` line are lost, as
/// `credential_clear()` loses them, the capabilities included.
fn credential_from_url(c: &mut Cred, url: &BStr) -> Result<()> {
    match credential_from_url_1(url, false, false) {
        Ok(parsed) => {
            *c = parsed;
            Ok(())
        }
        Err(()) => {
            *c = Cred::default();
            Err(crate::fatal::die(format!("credential url cannot be parsed: {url}")))
        }
    }
}

/// Report a fatal error the way git does and yield git's fatal exit code.
fn fatal(message: &str) -> ExitCode {
    eprintln!("fatal: {message}");
    ExitCode::from(128)
}

