//! The transports `transport_get()` (transport.c:1223-1308) picks ahead of the built-in
//! smart ones: a bundle file, and a `<helper>::<address>` URL.
//!
//! Both end up as a byte stream the ordinary client reads, so the commands map, report
//! and store what comes out of them as they do for any other remote.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use gix::bstr::ByteSlice;
use gix::protocol::transport::client::blocking_io::Transport;
use gix::protocol::transport::client::git::{blocking_io::Connection, ConnectMode};
use gix::protocol::transport::Protocol;

use super::bundle::{BundleSource, Header};

/// An open transport of one of the two kinds.
pub(super) struct Special {
    pub(super) transport: Box<dyn Transport + Send>,
    /// Set for a bundle.
    pub(super) bundle: Option<BundleState>,
}

/// What a fetch has to know about the bundle it read.
#[derive(Clone)]
pub(super) struct BundleState {
    refused: Arc<AtomicBool>,
}

impl BundleState {
    /// `unbundle()` failed in `verify_bundle()`, which has reported why.
    pub(super) fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }
}

/// The transport for `url`, when it is not a built-in smart one. `remote_name` is
/// `remote->name`, and `upload_pack` the program `--upload-pack` or
/// `remote.<name>.uploadpack` names.
pub(super) fn open(
    repo: Option<&gix::Repository>,
    url: &gix::Url,
    remote_name: Option<&str>,
    upload_pack: Option<&str>,
) -> Result<Option<Special>> {
    let service = Service { name: "git-upload-pack", program: upload_pack };
    if let gix::url::Scheme::Ext(helper) = &url.scheme {
        if !url.serialize_alternative_form {
            return Ok(None);
        }
        let shown = url.to_bstring().to_string();
        let name = remote_name.unwrap_or(&shown);
        return connect_helper(repo, helper, name, &url.path.to_string(), service).map(Some);
    }
    match bundle_file(url, repo.and_then(crate::setup::setup_cwd).as_deref()) {
        Some(path) => open_bundle(repo, &path, &url.path.to_string()).map(Some),
        None => Ok(None),
    }
}

/// The service a helper is asked to connect to, and the program configured to provide it.
struct Service<'a> {
    name: &'static str,
    program: Option<&'a str>,
}

/// [`open`] for a remote helper, as the connections `clone` makes ask for it
/// ([`gix::remote::connect::Options::open`]).
pub(super) fn open_helper(
    repo: &gix::Repository,
    url: &gix::Url,
    upload_pack: Option<&gix::bstr::BStr>,
) -> Option<Box<dyn Transport + Send>> {
    matches!(url.scheme, gix::url::Scheme::Ext(_)).then_some(())?;
    let program = upload_pack.map(ToString::to_string);
    match open(Some(repo), url, None, program.as_deref()) {
        Ok(special) => special.map(|special| special.transport),
        Err(err) => {
            crate::fatal::write_report("fatal: ", &err.to_string());
            crate::hosted::exit(128)
        }

    }
}

/// The helper `url` names, connected to `git-receive-pack` for a push.
pub(super) fn open_push(
    repo: &gix::Repository,
    url: &gix::Url,
    remote_name: Option<&str>,
    receive_pack: Option<&str>,
) -> Result<Option<Box<dyn Transport + Send>>> {
    let gix::url::Scheme::Ext(helper) = &url.scheme else { return Ok(None) };
    if !url.serialize_alternative_form {
        return Ok(None);
    }
    let shown = url.to_bstring().to_string();
    let service = Service { name: "git-receive-pack", program: receive_pack };
    connect_helper(Some(repo), helper, remote_name.unwrap_or(&shown), &url.path.to_string(), service)
        .map(|special| Some(special.transport))
}

/// The file `url` names, read from `cwd`, when `transport_get()` takes it for a bundle:
/// `url_is_local_not_ssh(url) && is_file(url) && is_bundle(url, 1)` (transport.c:1258).
pub(super) fn bundle_file(url: &gix::Url, cwd: Option<&Path>) -> Option<PathBuf> {
    // A `file://` URL is not "local" there.
    if url.scheme != gix::url::Scheme::File || !url.serialize_alternative_form {
        return None;
    }
    let typed = gix::path::from_bstr(url.path.as_bstr());
    let path = cwd.map_or_else(|| typed.to_path_buf(), |cwd| cwd.join(&typed));
    (path.is_file() && super::clone::looks_like_bundle(&path)).then_some(path)
}

/// `bundle_vtable` (transport.c:1194-1198).
fn open_bundle(repo: Option<&gix::Repository>, path: &Path, shown: &str) -> Result<Special> {
    let (header, source) = match super::bundle::open_bundle(&path.to_string_lossy()) {
        Ok(pair) => pair,
        Err(err) => {
            super::bundle::report(shown, err)?;
            crate::git_fatal!("could not read bundle '{shown}'");
        }
    };
    let state = BundleState { refused: Arc::default() };
    let served = Arc::new(Mutex::new(Served::new(
        repo.map(|repo| repo.clone().into_sync()),
        header,
        source,
        state.refused.clone(),
    )));
    let transport = Connection::new(
        ServedEnd(served.clone()),
        ServedEnd(served),
        Protocol::V1,
        shown,
        None::<(&str, _)>,
        ConnectMode::Process,
        false,
    );
    Ok(Special {
        transport: Box::new(transport),
        bundle: Some(state),
    })
}

/// A bundle answering as a protocol v0 `upload-pack` that has nothing in common with anybody:
/// its references are the advertisement, and whatever is wanted, its pack is the answer.
struct Served {
    /// `None` outside a repository, where refs are listed and nothing is fetched.
    repo: Option<gix::ThreadSafeRepository>,
    header: Header,
    source: BundleSource,
    refused: Arc<AtomicBool>,
    /// Request bytes that are not a whole packet line yet.
    request: Vec<u8>,
    /// The flush that ends the `want` lines was seen.
    wants_ended: bool,
    /// What is ready to be read.
    answer: std::collections::VecDeque<u8>,
    /// More of the pack follows `answer`.
    sending_pack: bool,
}

impl Served {
    fn new(
        repo: Option<gix::ThreadSafeRepository>,
        header: Header,
        source: BundleSource,
        refused: Arc<AtomicBool>,
    ) -> Self {
        let mut answer = std::collections::VecDeque::new();
        // `get_refs_from_bundle()` (transport.c:152-174) prepends each reference to its
        // list, so the last one in the header comes first.
        for (at, (id, name)) in header.refs.iter().rev().enumerate() {
            let mut line = format!("{id} ").into_bytes();
            line.extend_from_slice(name);
            if at == 0 {
                line.extend_from_slice(format!("\0multi_ack_detailed side-band-64k ofs-delta include-tag object-format={}", header.hash).as_bytes());
            }
            line.push(b'\n');
            answer.extend(packet(&line));
        }
        answer.extend(b"0000");
        Served {
            repo,
            header,
            source,
            refused,
            request: Vec::new(),
            wants_ended: false,
            answer,
            sending_pack: false,
        }
    }

    /// Act on every whole packet line of the request.
    fn take_request(&mut self) {
        while let Some(len) = self.request.get(..4).and_then(|hex| usize::from_str_radix(hex.to_str().ok()?, 16).ok()) {
            let end = len.max(4);
            if self.request.len() < end {
                return;
            }
            let line: Vec<u8> = self.request.drain(..end).skip(4).collect();
            if len == 0 {
                if self.wants_ended {
                    self.answer.extend(packet(b"NAK\n"));
                }
                self.wants_ended = true;
            } else if line.trim_end() == b"done" {
                // `fetch_refs_from_bundle()` → `unbundle()` (bundle.c:617-651).
                let complete = self
                    .repo
                    .as_ref()
                    .is_some_and(|repo| super::bundle::verify_bundle(&repo.to_thread_local(), &self.header, false));
                if complete {
                    self.answer.extend(packet(b"NAK\n"));
                    self.sending_pack = true;
                } else {
                    self.refused.store(true, Ordering::Relaxed);
                }
            }
        }
    }
}

fn packet(line: &[u8]) -> Vec<u8> {
    let mut out = format!("{:04x}", line.len() + 4).into_bytes();
    out.extend_from_slice(line);
    out
}

/// The client's two ends of a [`Served`] bundle.
struct ServedEnd(Arc<Mutex<Served>>);

impl Read for ServedEnd {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut served = self.0.lock().expect("no panic while serving");
        if served.answer.is_empty() && served.sending_pack {
            // Band 1, as much as a packet line of `side-band-64k` takes.
            let mut line = vec![1];
            (&mut served.source).take(65515).read_to_end(&mut line)?;
            if line.len() == 1 {
                served.sending_pack = false;
                served.answer.extend(b"0000");
            } else {
                served.answer.extend(packet(&line));
            }
        }
        served.answer.read(buf)
    }
}

impl Write for ServedEnd {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut served = self.0.lock().expect("no panic while serving");
        served.request.extend_from_slice(buf);
        served.take_request();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `get_helper()` and `process_connect_service()` (transport-helper.c:129-244, :638-675)
/// for a helper that offers `connect`, after which its pipes carry the service itself.
fn connect_helper(
    repo: Option<&gix::Repository>,
    helper: &str,
    remote_name: &str,
    address: &str,
    service: Service<'_>,
) -> Result<Special> {
    let mut cmd = Command::new(crate::hosted::git_exe()?);
    cmd.arg(format!("remote-{helper}"));
    if let Some(repo) = repo {
        cmd.env("GIT_DIR", repo.git_dir());
    }
    cmd.args([remote_name, address])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            crate::git_fatal!("unable to find remote helper for '{helper}'")
        }
        Err(err) => return Err(err.into()),
    };
    let mut to = HelperInput(Arc::new(Mutex::new(child.stdin.take())));
    let mut from = HelperOutput {
        out: child.stdout.take().expect("piped"),
        input: to.clone(),
        child,
    };
    let aborted = || crate::fatal::die(format!("remote helper '{helper}' aborted session"));

    to.write_all(b"capabilities\n").map_err(|_| aborted())?;
    let mut connects = false;
    loop {
        let line = from.line()?.ok_or_else(aborted)?;
        match line.strip_prefix('*').unwrap_or(&line) {
            "" => break,
            "connect" => connects = true,
            _ => {}
        }
    }
    if service.program.is_some_and(|program| program != service.name) {
        crate::fatal::write_report("warning: ", "setting remote service path not supported by protocol");
    }
    if !connects {
        crate::git_fatal!("the remote helper for '{helper}' does not offer `connect`, and no other kind is supported");
    }
    to.write_all(format!("connect {}\n", service.name).as_bytes()).map_err(|_| aborted())?;
    match from.line()?.ok_or_else(aborted)?.as_str() {
        "" => {}
        "fallback" => crate::git_fatal!("can't connect to subservice {}", service.name),
        other => crate::git_fatal!("unknown response to connect: {other}"),
    }
    let half = to.clone();
    Ok(Special {
        transport: Box::new(Connection::<HelperOutput, HelperInput>::new(
            from,
            to,
            Protocol::V1,
            // Any path: the helper knows where it leads.
            "/",
            None::<(&str, _)>,
            ConnectMode::Process,
            false,
        )
        .with_write_half_closer(move || half.close())),
        bundle: None,
    })
}

/// A helper's stdin, until either end is done with it.
#[derive(Clone)]
struct HelperInput(Arc<Mutex<Option<ChildStdin>>>);

impl HelperInput {
    fn close(&self) {
        drop(self.0.lock().expect("not poisoned").take());
    }
}

impl Write for HelperInput {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.0.lock().expect("not poisoned").as_mut() {
            Some(stdin) => stdin.write(buf),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A helper's stdout. Its end is the end of the conversation: whoever still wrote to the
/// helper would only make it complain. Dropping this waits for it, as `finish_connect()` does.
struct HelperOutput {
    out: ChildStdout,
    input: HelperInput,
    child: Child,
}

impl HelperOutput {
    /// One line of the helper protocol, read unbuffered: what follows belongs to the
    /// service. `None` at the end of the output.
    fn line(&mut self) -> Result<Option<String>> {
        let mut line = Vec::new();
        let mut byte = [0u8];
        loop {
            match self.out.read(&mut byte)? {
                0 => return Ok(None),
                _ if byte[0] == b'\n' => return Ok(Some(String::from_utf8_lossy(&line).into_owned())),
                _ => line.push(byte[0]),
            }
        }
    }
}

impl Read for HelperOutput {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.out.read(buf)?;
        if read == 0 && !buf.is_empty() {
            self.input.close();
        }
        Ok(read)
    }
}

impl Drop for HelperOutput {
    fn drop(&mut self) {
        self.input.close();
        self.child.wait().ok();
    }
}
