#![allow(clippy::result_large_err)]

use std::borrow::Cow;

#[cfg(feature = "async-network-client")]
use gix_transport::client::async_io::{Transport, connect};
#[cfg(feature = "blocking-network-client")]
use gix_transport::client::blocking_io::{Transport, connect};

use crate::{Remote, config::tree::Protocol, remote::Connection};

mod error {
    use super::connect;
    use crate::{bstr::BString, config, remote};

    /// The error returned by [connect()][crate::Remote::connect()].
    #[derive(Debug, thiserror::Error)]
    #[expect(missing_docs)]
    pub enum Error {
        #[error("Could not obtain options for connecting via ssh")]
        SshOptions(#[from] config::ssh_connect_options::Error),
        #[error("Could not obtain the current directory")]
        CurrentDir(#[from] std::io::Error),
        #[error("Could not access remote repository at \"{}\"", directory.display())]
        InvalidRemoteRepositoryPath { directory: std::path::PathBuf },
        #[error(transparent)]
        SchemePermission(#[from] config::protocol::allow::Error),
        #[error("Protocol {scheme:?} of url {url:?} is denied per configuration")]
        ProtocolDenied { url: BString, scheme: gix_url::Scheme },
        #[error(transparent)]
        Connect(#[from] connect::Error),
        #[error("The {} url was missing - don't know where to establish a connection to", direction.as_str())]
        MissingUrl { direction: remote::Direction },
        #[error("The given protocol version was invalid. Choose between 1 and 2")]
        UnknownProtocol { source: config::key::GenericErrorWithValue },
        #[error("Could not verify that \"{}\" url is a valid git directory before attempting to use it", url.to_bstring())]
        FileUrl {
            source: Box<gix_discover::is_git::Error>,
            url: gix_url::Url,
            /// The directory a relative path in `url` was looked for from, where git's
            /// `upload-pack`/`receive-pack` child would have been started.
            cwd: std::path::PathBuf,
        },
    }

    impl gix_protocol::transport::IsSpuriousError for Error {
        /// Return `true` if retrying might result in a different outcome due to IO working out differently.
        fn is_spurious(&self) -> bool {
            match self {
                Error::Connect(err) => err.is_spurious(),
                _ => false,
            }
        }
    }
}
pub use error::Error;

/// Additional knobs for [`Remote::connect_with_options()`] that affect how the transport itself is built.
#[derive(Debug, Default, Clone)]
pub struct Options {
    /// The program to run in place of `git-upload-pack` on the other end, from git's `--upload-pack <path>`
    /// or `remote.<name>.uploadpack`.
    ///
    /// Only `file://`/local and `ssh://` transports spawn the service themselves and can honour it, which is
    /// exactly where git applies it too.
    pub upload_pack: Option<crate::bstr::BString>,
    /// The program to run in place of `git-receive-pack` on the other end, from git's
    /// `--receive-pack <path>` (a.k.a. `--exec`) or `remote.<name>.receivepack`.
    ///
    /// git keeps the two directions apart and passes `git_connect()` whichever matches the one being
    /// connected (`connect_setup()`, transport.c:310-317). As with `upload_pack`, only `file://`/local
    /// and `ssh://` spawn the service themselves and can honour it.
    pub receive_pack: Option<crate::bstr::BString>,
    /// Restrict the connection to one IP address family, from git's `--ipv4`/`--ipv6`.
    ///
    /// This is git's `transport_family`: it narrows address resolution for `git://` and `http(s)://`
    /// and becomes `ssh`'s `-4`/`-6`. `file://` opens no socket and ignores it.
    pub address_family: Option<gix_transport::AddressFamily>,
    /// git's current directory after setup, when it is not this process's: a relative local
    /// repository path is resolved from it and a local service program is started in it.
    ///
    /// git `chdir()`s to the top of the work tree while setting up a command started below it
    /// (setup.c:960-971, 1014-1015), so by the time `git_connect()` runs, a remote URL such as
    /// `../up.git` names a directory next to the work tree, not next to the directory the command
    /// was typed in. `None` is this process's current directory.
    pub current_dir: Option<std::path::PathBuf>,
    /// Asked first for the transport of a URL, with [`Self::upload_pack`]; `None` from it leaves the
    /// URL to the built-in transports. git's `transport_get()` takes a remote helper and a bundle
    /// ahead of those (transport.c:1247-1264).
    pub open: Option<OpenTransport>,
}

/// See [`Options::open`].
pub type OpenTransport =
    fn(&crate::Repository, &gix_url::Url, Option<&crate::bstr::BStr>) -> Option<Box<dyn Transport + Send>>;

/// Establishing connections to remote hosts (without performing a git-handshake).
impl<'repo> Remote<'repo> {
    /// Create a new connection using `transport` to communicate, with `progress` to indicate changes.
    ///
    /// Note that this method expects the `transport` to be created by the user, which would involve the [`url()`](Self::url()).
    /// It's meant to be used when async operation is needed with runtimes of the user's choice.
    pub fn to_connection_with_transport<T>(&self, transport: T) -> Connection<'_, 'static, 'repo, T>
    where
        T: Transport,
    {
        let trace = self.repo.config.trace_packet();
        Connection {
            remote: self,
            authenticate: None,
            transport_options: None,
            handshake: None,
            transport: gix_protocol::SendFlushOnDrop::new(transport, trace),
            trace,
            server_options: Vec::new(),
            no_progress: false,
            sideband: None,
        }
    }

    /// Connect to the url suitable for `direction` and return a handle through which operations can be performed.
    ///
    /// Note that the `protocol.version` configuration key affects the transport protocol used to connect,
    /// with `2` being the default.
    ///
    /// The transport used for connection can be configured via `transport_mut().configure()` assuming the actually
    /// used transport is well known. If that's not the case, the transport can be created by hand and passed to
    /// [to_connection_with_transport()][Self::to_connection_with_transport()].
    #[cfg(any(feature = "blocking-network-client", feature = "async-network-client-async-std"))]
    #[gix_protocol::maybe_async::maybe_async]
    pub async fn connect(
        &self,
        direction: crate::remote::Direction,
    ) -> Result<Connection<'_, 'static, 'repo, Box<dyn Transport + Send>>, Error> {
        self.connect_with_options(direction, Options::default()).await
    }

    /// Like [`connect()`](Self::connect()), but with additional control over how the transport is built.
    #[cfg(any(feature = "blocking-network-client", feature = "async-network-client-async-std"))]
    #[gix_protocol::maybe_async::maybe_async]
    pub async fn connect_with_options(
        &self,
        direction: crate::remote::Direction,
        options: Options,
    ) -> Result<Connection<'_, 'static, 'repo, Box<dyn Transport + Send>>, Error> {
        let (url, version) = self.sanitized_url_and_version_in(direction, options.current_dir.as_deref())?;
        if let Some((open, url)) = options.open.zip(self.url(direction)) {
            if let Some(transport) = open(self.repo, url, options.upload_pack.as_ref().map(|p| p.as_ref())) {
                return Ok(self.to_connection_with_transport(transport));
            }
        }
        #[cfg(feature = "blocking-network-client")]
        let scheme_is_ssh = url.scheme == gix_url::Scheme::Ssh;
        let transport = connect::connect(
            url,
            connect::Options {
                version,
                #[cfg(feature = "blocking-network-client")]
                ssh: scheme_is_ssh
                    .then(|| self.repo.ssh_connect_options())
                    .transpose()?
                    .unwrap_or_default(),
                trace: self.repo.config.trace_packet(),
                upload_pack: options.upload_pack,
                receive_pack: options.receive_pack,
                address_family: options.address_family,
                current_dir: options.current_dir,
            },
        )
        .await?;
        Ok(self.to_connection_with_transport(transport))
    }

    /// Produce the sanitized URL and protocol version to use as obtained by querying the repository configuration.
    ///
    /// This can be useful when using custom transports to allow additional configuration.
    pub fn sanitized_url_and_version(
        &self,
        direction: crate::remote::Direction,
    ) -> Result<(gix_url::Url, gix_protocol::transport::Protocol), Error> {
        self.sanitized_url_and_version_in(direction, None)
    }

    /// [`sanitized_url_and_version()`](Self::sanitized_url_and_version()) with a relative local path
    /// read from `current_dir` instead of this process's current directory.
    pub fn sanitized_url_and_version_in(
        &self,
        direction: crate::remote::Direction,
        current_dir: Option<&std::path::Path>,
    ) -> Result<(gix_url::Url, gix_protocol::transport::Protocol), Error> {
        let sanitize = |mut url: gix_url::Url| -> Result<gix_url::Url, Error> {
            if url.scheme == gix_url::Scheme::File {
                let mut dir = gix_path::to_native_path_on_windows(Cow::Borrowed(url.path.as_ref()));
                let cwd = match current_dir {
                    Some(dir) => dir.to_owned(),
                    None => gix_fs::current_dir(false)?,
                };
                // `enter_repo()` (setup.c), which `upload-pack`/`receive-pack` run on the
                // path they are handed, tries `<path>/.git`, `<path>`, `<path>.git/.git`
                // and `<path>.git` in that order, so `git clone src` reaches a lone
                // `src.git`, bare or not.
                let base = dir.clone().into_owned();
                let mut found = None;
                let mut first_err = None;
                for suffix in ["/.git", "", ".git/.git", ".git"] {
                    let mut candidate = base.clone().into_os_string();
                    candidate.push(suffix);
                    let candidate = std::path::PathBuf::from(candidate);
                    match gix_discover::is_git(&cwd.join(&candidate)) {
                        Ok(kind) => {
                            found = Some((candidate, kind));
                            break;
                        }
                        Err(err) => {
                            first_err.get_or_insert(err);
                        }
                    }
                }
                let kind = match found {
                    Some((candidate, kind)) => {
                        // `.` and `./` have no file name of their own: they name the directory the
                        // probe above resolved against `cwd`, and a `.git` directory reached that way
                        // (`enter_repo` standing inside it) would otherwise be read as a work tree
                        // whose `.git` sits below it.
                        dir = Cow::Owned(match candidate.file_name() {
                            Some(_) => candidate,
                            None => cwd.join(candidate),
                        });
                        kind
                    }
                    None => {
                        return Err(Error::FileUrl {
                            source: first_err.expect("at least one candidate was tried").into(),
                            url: url.clone(),
                            cwd: cwd.clone(),
                        })
                    }
                };
                let (git_dir, _work_dir) = gix_discover::repository::Path::from_dot_git_dir(
                    dir.clone().into_owned(),
                    kind,
                    // precomposed unicode doesn't matter here as long as the produced path is accessible,
                    // which is a given either way.
                    &cwd,
                )
                .ok_or_else(|| Error::InvalidRemoteRepositoryPath {
                    directory: dir.into_owned(),
                })?
                .into_repository_and_work_tree_directories();
                url.path = gix_path::into_bstr(git_dir).into_owned();
            }
            Ok(url)
        };

        let mut version = crate::config::tree::Protocol::VERSION
            .try_into_protocol_version(self.repo.config.resolved.integer(Protocol::VERSION))
            .map_err(|err| Error::UnknownProtocol { source: err })?;
        // ```c
        // /*
        //  * NEEDSWORK: If we are trying to use protocol v2 and we are planning
        //  * to perform any operation that doesn't involve upload-pack (i.e. a
        //  * fetch, ls-remote, etc), then fallback to v0 since we don't know how
        //  * to do anything else (like push or remote archive) via v2.
        //  */
        // if (version == protocol_v2 && service != GIT_CONNECT_UPLOAD_PACK)
        //         version = protocol_v0;
        // ```
        //
        // (`git_connect()`, connect.c:1408-1417.) There is no v2 receive-pack, so
        // a push under the default `protocol.version=2` is negotiated as v0 —
        // which is visible from outside the process, because `push_ssh_options()`
        // only asks `ssh` to forward `GIT_PROTOCOL` while the version is greater
        // than zero.
        if direction == crate::remote::Direction::Push && version == gix_protocol::transport::Protocol::V2 {
            version = gix_protocol::transport::Protocol::V0;
        }

        let url = self.url(direction).ok_or(Error::MissingUrl { direction })?.to_owned();
        if !self.repo.config.url_scheme()?.allow(&url.scheme) {
            return Err(Error::ProtocolDenied {
                url: url.to_bstring(),
                scheme: url.scheme,
            });
        }
        Ok((sanitize(url)?, version))
    }
}
