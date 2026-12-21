//! The listening connection: a PostgreSQL connection of Lamport's own that waits for notifications.

use std::collections::BTreeSet;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{FutureExt as _, Stream, StreamExt as _};
use lamport_core::{Error, Result};
use laravel::config::database::{ConnectionConfig, Host, PasswordRequest, PostgresOptions, Source, SslMode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
use tokio_postgres::{AsyncMessage, Client, NoTls, Socket};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::statement::storage;

/// The most messages one [`Listener::wait`] reads past the first, so that a flood can't hold it
/// forever. It keeps each distinct notification once, so what it holds stays small.
// ponytail: a caller that runs work between waits reads at most this many messages a wait; a
// server sending more, for as long, backs up PostgreSQL's notification queue behind this listener.
// Read on a task of its own then.
const MOST: usize = 1 << 16;

/// A channel that Lamport notifies when it commits.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Channel {
    /// Appended events, with the context's name as the payload.
    Events,
    /// Submitted durable commands, with the context's name as the payload.
    Commands,
}

impl Channel {
    /// Returns the channel's name in PostgreSQL, such as `lamport_events`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Events => "lamport_events",
            Self::Commands => "lamport_commands",
        }
    }

    /// Returns the channel named `name`, if it is one of Lamport's.
    fn named(name: &str) -> Option<Self> {
        [Self::Events, Self::Commands]
            .into_iter()
            .find(|channel| channel.name() == name)
    }
}

/// A notification a [`Listener`] received: its channel and its payload.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Notification {
    /// The channel it came on.
    pub channel: Channel,
    /// What the sender attached, such as a context's name.
    pub payload: String,
}

/// What the connection sends besides query results, such as notifications.
type Messages = Pin<Box<dyn Stream<Item = std::result::Result<AsyncMessage, tokio_postgres::Error>> + Send>>;

/// A PostgreSQL connection of its own that waits for notifications on Lamport's channels.
///
/// It runs no task of its own: the connection makes progress only while [`listen`](Self::listen)
/// or [`wait`](Self::wait) runs, and the server holds what it sends meanwhile. It connects as the
/// database connection's writer does, with the same URL, TLS mode, certificates, and password
/// provider, since a notification reaches only the server and database it was sent on.
pub struct Listener {
    client: Client,
    messages: Messages,
    /// The server's `host:port` or socket, for errors. It never holds credentials.
    endpoint: String,
    received: BTreeSet<Notification>,
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listener")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl Listener {
    /// Opens a listening connection to the writer of the database connection `connection`, or of
    /// the default connection.
    ///
    /// The writer is the connection's first write host, or else its source. `listen_url`, when
    /// given, replaces both, for a connection that goes through a pooler in transaction mode,
    /// where `LISTEN` doesn't work. The connection's password provider gives the password either
    /// way, and its acquire timeout bounds the login.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the connection or `listen_url` isn't PostgreSQL, and
    /// [`Error::Storage`] if the connection isn't configured, the password provider fails, or the
    /// server can't be reached or refuses the login.
    pub async fn open(connection: Option<&str>, listen_url: Option<&str>) -> Result<Self> {
        let database = match connection {
            Some(name) => laravel::db::connection(name),
            None => laravel::db::default_connection(),
        }
        .map_err(storage)?;
        let config = database.configuration();
        let mut options = writer_options(config, listen_url)?;
        login(config, &mut options).await?;
        Self::connect(&options, *config.acquire_timeout).await
    }

    /// Opens a listening connection with `options`, giving up after `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the TLS files can't be read, and [`Error::Storage`] if the
    /// server can't be reached in time or refuses the login.
    pub(crate) async fn connect(options: &PostgresOptions, timeout: Duration) -> Result<Self> {
        #[cfg(not(unix))]
        if let Some(socket) = &options.socket {
            return Err(Error::Invalid(format!(
                "PostgreSQL can't connect through the Unix socket {} on this platform",
                socket.display()
            )));
        }
        let endpoint = endpoint(options);
        let mut config = settings(options, timeout);

        let (client, messages) = match client_config(
            options.ssl_mode,
            options.ssl_root_cert.as_deref(),
            options.ssl_client_cert.as_deref(),
            options.ssl_client_key.as_deref(),
        )? {
            None => {
                config.ssl_mode(tokio_postgres::config::SslMode::Disable);
                connect_with(&config, NoTls, timeout, &endpoint).await?
            }
            Some(tls) => {
                config.ssl_mode(match options.ssl_mode {
                    SslMode::Prefer => tokio_postgres::config::SslMode::Prefer,
                    _ => tokio_postgres::config::SslMode::Require,
                });
                connect_with(&config, MakeRustlsConnect::new(tls), timeout, &endpoint).await?
            }
        };

        Ok(Self {
            client,
            messages,
            endpoint,
            received: BTreeSet::new(),
        })
    }

    /// Starts listening on `channel`. Listening twice on one channel does nothing more.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] if the connection fails or closes.
    pub async fn listen(&mut self, channel: Channel) -> Result<()> {
        self.run(&format!("LISTEN {}", channel.name())).await
    }

    /// Runs `sql`, for the tests that notify.
    #[cfg(test)]
    pub(crate) async fn execute(&mut self, sql: &str) -> Result<()> {
        self.run(sql).await
    }

    /// Runs the trusted statement `sql`, keeping what the connection sends meanwhile.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] if the statement or the connection fails.
    async fn run(&mut self, sql: &str) -> Result<()> {
        let Self {
            client,
            messages,
            endpoint,
            received,
        } = self;
        let mut command = std::pin::pin!(client.batch_execute(sql));
        loop {
            tokio::select! {
                done = &mut command => return done.map_err(|error| failure(endpoint, &error)),
                message = messages.next() => take(endpoint, received, message)?,
            }
        }
    }

    /// Waits up to `longest` for a notification, then returns it and every other that has
    /// arrived, each distinct one once, or nothing once `longest` has passed.
    ///
    /// The notifications of one transaction arrive together when it commits. PostgreSQL sends
    /// one notification for each distinct payload a transaction sends on a channel, and this
    /// keeps one for each that several transactions sent. With a `longest` of zero, it only
    /// reads what has arrived, which keeps the server from holding notifications back for this
    /// connection while its caller is busy.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] if the connection fails or closes. Open another then: what was
    /// sent while none listened is lost.
    pub async fn wait(&mut self, longest: Duration) -> Result<Vec<Notification>> {
        let deadline = tokio::time::Instant::now() + longest;
        while self.received.is_empty() {
            match tokio::time::timeout_at(deadline, self.messages.next()).await {
                Ok(message) => take(&self.endpoint, &mut self.received, message)?,
                Err(_) => return Ok(Vec::new()),
            }
        }
        for _ in 0..MOST {
            let Some(message) = self.messages.next().now_or_never() else {
                break;
            };
            take(&self.endpoint, &mut self.received, message)?;
        }
        Ok(std::mem::take(&mut self.received).into_iter().collect())
    }
}

/// Returns the connection's settings from `options`, giving up on connecting after `timeout`.
///
/// TCP keepalives notice a connection that died without a word, such as after a failover or
/// behind a firewall that forgets it, within about a minute, instead of the operating system's
/// two hours: a listening connection otherwise only waits.
fn settings(options: &PostgresOptions, timeout: Duration) -> tokio_postgres::Config {
    let mut config = tokio_postgres::Config::new();
    match &options.socket {
        #[cfg(unix)]
        Some(socket) => {
            config.host_path(socket);
        }
        // `connect` refuses a socket where there are none.
        _ => {
            config.host(&options.host);
        }
    }
    config.port(options.port);
    config.user(&options.username);
    if let Some(password) = &options.password {
        config.password(password);
    }
    if let Some(database) = &options.database {
        config.dbname(database);
    }
    if let Some(application_name) = &options.application_name {
        config.application_name(application_name);
    }
    if let Some(pg_options) = &options.options {
        config.options(pg_options);
    }
    config.connect_timeout(timeout);
    config.keepalives(true);
    config.keepalives_idle(Duration::from_secs(30));
    config.keepalives_interval(Duration::from_secs(10));
    config.keepalives_retries(3);
    config
}

/// Connects with `tls`, and returns the client and what the connection sends besides results.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the server can't be reached in time or refuses the login.
async fn connect_with<T>(
    config: &tokio_postgres::Config,
    tls: T,
    timeout: Duration,
    endpoint: &str,
) -> Result<(Client, Messages)>
where
    T: MakeTlsConnect<Socket> + Send + 'static,
    T::Stream: Send + 'static,
    T::TlsConnect: Send,
    <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
{
    let (client, mut connection) = tokio::time::timeout(timeout, config.connect(tls))
        .await
        .map_err(|_elapsed| Error::Storage(format!("the listening connection to {endpoint} timed out")))?
        .map_err(|error| failure(endpoint, &error))?;
    let messages = futures_util::stream::poll_fn(move |context| connection.poll_message(context));
    Ok((client, Box::pin(messages)))
}

/// Keeps a notification on one of Lamport's channels, and turns the connection's end into an
/// error.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the connection failed or closed.
fn take(
    endpoint: &str,
    received: &mut BTreeSet<Notification>,
    message: Option<std::result::Result<AsyncMessage, tokio_postgres::Error>>,
) -> Result<()> {
    match message {
        None => Err(Error::Storage(format!("the listening connection to {endpoint} closed"))),
        Some(Err(error)) => Err(failure(endpoint, &error)),
        Some(Ok(AsyncMessage::Notification(notification))) => {
            if let Some(channel) = Channel::named(notification.channel()) {
                received.insert(Notification {
                    channel,
                    payload: notification.payload().to_owned(),
                });
            }
            Ok(())
        }
        Some(Ok(_)) => Ok(()),
    }
}

/// Returns a failure of the listening connection as the store reports it: the server's code,
/// never its message, or what went wrong on the way to it.
fn failure(endpoint: &str, error: &tokio_postgres::Error) -> Error {
    match error.code() {
        Some(code) => Error::Storage(format!(
            "the listening connection to {endpoint} failed: SQLSTATE {}",
            code.code()
        )),
        None => Error::Storage(format!("the listening connection to {endpoint} failed: {error}")),
    }
}

/// Returns the server's `host:port`, or its socket.
fn endpoint(options: &PostgresOptions) -> String {
    match &options.socket {
        Some(socket) => socket.display().to_string(),
        None if options.host.contains(':') => format!("[{}]:{}", options.host, options.port),
        None => format!("{}:{}", options.host, options.port),
    }
}

/// Checks that `url` is a PostgreSQL URL a listening connection can use, for the checks at boot.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if it is not, saying why without quoting it, since it can hold a
/// password.
pub fn check_listen_url(url: &str) -> Result<()> {
    parse_url(url).map(drop)
}

/// Returns the options of the connection's writer: `listen_url`, or else the connection's first
/// write host, or else its source.
///
/// A write host is a URL of its own, or an address such as `primary:5432` that replaces the
/// source's host, and its port when it gives one, as Laravel for Rust's connections apply it.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if that is not a PostgreSQL URL or PostgreSQL's options, or if an
/// address has an invalid port.
pub(crate) fn writer_options(config: &ConnectionConfig, listen_url: Option<&str>) -> Result<PostgresOptions> {
    if let Some(url) = listen_url {
        return parse_url(url);
    }
    let address = match config.write.iter().flat_map(|write| &write.hosts).next() {
        Some(Host::Url(url)) => return parse_url(url),
        Some(Host::Address(address)) => Some(address),
        None => None,
    };
    let mut options = match &config.source {
        Source::Url(url) => parse_url(url)?,
        Source::Postgres(options) => options.clone(),
        _ => {
            return Err(Error::Invalid(
                "Lamport listens only on a PostgreSQL connection".to_owned(),
            ));
        }
    };
    if let Some(address) = address {
        let (host, port) = host_and_port(address)?;
        host.clone_into(&mut options.host);
        options.socket = None;
        if let Some(port) = port {
            options.port = port;
        }
    }
    Ok(options)
}

/// Splits an address such as `primary`, `10.0.0.6:5432`, or `[::1]:5432` into its host and port,
/// as Laravel for Rust does.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the port is not a number.
fn host_and_port(address: &str) -> Result<(&str, Option<u16>)> {
    let (host, port) = match address.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((host, "")) => (host, None),
        Some((host, rest)) => (host, Some(rest.strip_prefix(':').unwrap_or(rest))),
        None => match address.split_once(':') {
            Some((host, port)) if !port.contains(':') => (host, Some(port)),
            _ => (address, None),
        },
    };
    let port = port
        .map(|port| {
            port.parse()
                .map_err(|_unparsed| Error::Invalid(format!("the database host `{address}` has an invalid port")))
        })
        .transpose()?;
    Ok((host, port))
}

/// Replaces the password with the one the connection's password provider gives, if it has one,
/// within the connection's acquire timeout.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the password provider fails or takes longer.
pub(crate) async fn login(config: &ConnectionConfig, options: &mut PostgresOptions) -> Result<()> {
    let Some(provider) = &config.password_provider else {
        return Ok(());
    };
    let host = match &options.socket {
        Some(socket) => socket.display().to_string(),
        None => options.host.clone(),
    };
    let request = PasswordRequest::new(host, options.port, options.username.clone());
    let password = tokio::time::timeout(*config.acquire_timeout, provider.password(request))
        .await
        .map_err(|_elapsed| Error::Storage("the password provider timed out".to_owned()))?
        .map_err(|error| Error::Storage(format!("the password provider failed: {error}")))?;
    options.password = Some(password);
    Ok(())
}

/// Parses a PostgreSQL URL as Laravel for Rust does, such as
/// `postgres://app:secret@db:5432/shop?sslmode=verify-full`.
///
/// The query may set `host` (a path is a Unix socket), `port`, `user`, `password`, `dbname`,
/// `sslmode`, `sslrootcert` (`system` means the system's roots, with `verify-full`), `sslcert`,
/// `sslkey`, `application_name`, and `options`. Other keys are left out.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `raw` is not a PostgreSQL URL, or holds an invalid port or SSL
/// mode, or `sslrootcert=system` with a mode other than `verify-full`.
pub(crate) fn parse_url(raw: &str) -> Result<PostgresOptions> {
    let invalid = |reason: String| Error::Invalid(format!("invalid PostgreSQL URL: {reason}"));
    let parsed = url::Url::parse(raw).map_err(|error| invalid(error.to_string()))?;
    if !matches!(parsed.scheme(), "postgres" | "postgresql") {
        return Err(invalid(format!("the scheme `{}` is not PostgreSQL's", parsed.scheme())));
    }

    let mut options = PostgresOptions::new();
    if let Some(host) = parsed.host_str()
        && !host.is_empty()
    {
        options.host = decode(host.trim_start_matches('[').trim_end_matches(']'));
    }
    if let Some(port) = parsed.port() {
        options.port = port;
    }
    if !parsed.username().is_empty() {
        options.username = decode(parsed.username());
    }
    if let Some(password) = parsed.password() {
        options.password = Some(decode(password));
    }
    let database = parsed.path().trim_start_matches('/');
    if !database.is_empty() {
        options.database = Some(decode(database));
    }

    let mut explicit_ssl_mode = false;
    let mut system_root_cert = false;
    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "host" if value.starts_with('/') => options.socket = Some(value.into_owned().into()),
            "host" if !value.is_empty() => options.host = value.into_owned(),
            "port" => {
                options.port = value
                    .parse()
                    .map_err(|_unparsed| invalid(format!("the port `{value}` is not a number")))?;
            }
            "user" => options.username = value.into_owned(),
            "password" => options.password = Some(value.into_owned()),
            "dbname" => options.database = Some(value.into_owned()),
            "sslmode" | "ssl-mode" => {
                explicit_ssl_mode = true;
                options.ssl_mode = value
                    .parse()
                    .map_err(|_unknown| invalid(format!("unknown SSL mode `{value}`")))?;
            }
            "sslrootcert" if value == "system" => {
                system_root_cert = true;
                options.ssl_root_cert = None;
            }
            "sslrootcert" => {
                system_root_cert = false;
                options.ssl_root_cert = Some(value.into_owned().into());
            }
            "sslcert" => options.ssl_client_cert = Some(value.into_owned().into()),
            "sslkey" => options.ssl_client_key = Some(value.into_owned().into()),
            "application_name" => options.application_name = Some(value.into_owned()),
            "options" => options.options = Some(value.into_owned()),
            _ => {}
        }
    }

    if system_root_cert {
        if !explicit_ssl_mode {
            options.ssl_mode = SslMode::VerifyFull;
        } else if options.ssl_mode != SslMode::VerifyFull {
            return Err(invalid(
                "`sslrootcert=system` requires `sslmode=verify-full`".to_owned(),
            ));
        }
    }
    Ok(options)
}

fn decode(value: &str) -> String {
    percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .into_owned()
}

/// Returns the TLS configuration of `mode`, as Laravel for Rust's own connections use it, or
/// `None` for [`SslMode::Disable`].
///
/// `prefer` and `require` encrypt without checking the server's certificate, as `libpq` does.
/// `verify-ca` checks that `root_cert`, or else the system's roots, signed it, whatever name it
/// holds, and `verify-full` checks its name too. `client_cert` and `client_key` identify the
/// client, and come together.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if a file can't be read or holds no valid certificate or key, or if
/// only one of `client_cert` and `client_key` is given.
pub(crate) fn client_config(
    mode: SslMode,
    root_cert: Option<&Path>,
    client_cert: Option<&Path>,
    client_key: Option<&Path>,
) -> Result<Option<ClientConfig>> {
    if mode == SslMode::Disable {
        return Ok(None);
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|error| Error::Invalid(format!("failed to configure TLS: {error}")))?;
    let verified = match mode {
        SslMode::Disable => return Ok(None),
        SslMode::Prefer | SslMode::Require => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification(provider))),
        SslMode::VerifyCa => {
            let roots = Arc::new(roots(root_cert)?);
            let inner = rustls::client::WebPkiServerVerifier::builder_with_provider(roots, provider)
                .build()
                .map_err(|error| Error::Invalid(format!("failed to build the TLS verifier: {error}")))?;
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(VerifyCaOnly(inner)))
        }
        SslMode::VerifyFull => builder.with_root_certificates(roots(root_cert)?),
    };

    let config = match (client_cert, client_key) {
        (Some(cert_path), Some(key_path)) => {
            let certs = CertificateDer::pem_file_iter(cert_path)
                .and_then(Iterator::collect::<std::result::Result<Vec<_>, _>>)
                .map_err(|error| {
                    Error::Invalid(format!(
                        "failed to read the TLS client certificate `{}`: {error}",
                        cert_path.display()
                    ))
                })?;
            let key = PrivateKeyDer::from_pem_file(key_path).map_err(|error| {
                Error::Invalid(format!(
                    "failed to read the TLS client key `{}`: {error}",
                    key_path.display()
                ))
            })?;
            verified
                .with_client_auth_cert(certs, key)
                .map_err(|error| Error::Invalid(format!("invalid TLS client identity: {error}")))?
        }
        (None, None) => verified.with_no_client_auth(),
        _ => {
            return Err(Error::Invalid(
                "TLS client authentication requires both `ssl_client_cert` and `ssl_client_key`".to_owned(),
            ));
        }
    };
    Ok(Some(config))
}

/// Returns the roots in the file `custom`, or else the Mozilla roots and the system's.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `custom` can't be read or holds an invalid certificate.
fn roots(custom: Option<&Path>) -> Result<RootCertStore> {
    let mut store = RootCertStore::empty();
    if let Some(path) = custom {
        let certs = CertificateDer::pem_file_iter(path)
            .and_then(Iterator::collect::<std::result::Result<Vec<_>, _>>)
            .map_err(|error| {
                Error::Invalid(format!(
                    "failed to read the TLS root certificate `{}`: {error}",
                    path.display()
                ))
            })?;
        for cert in certs {
            store
                .add(cert)
                .map_err(|error| Error::Invalid(format!("invalid TLS root certificate: {error}")))?;
        }
        return Ok(store);
    }
    store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for cert in rustls_native_certs::load_native_certs().certs {
        // A system root that rustls can't use is left out, as the framework leaves it out.
        let _ = store.add(cert);
    }
    Ok(store)
}

/// Accepts any certificate, for `prefer` and `require`.
#[derive(Debug)]
struct NoCertificateVerification(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Checks the certificate's chain and signatures, but not the name it holds, for `verify-ca`.
#[derive(Debug)]
struct VerifyCaOnly(Arc<rustls::client::WebPkiServerVerifier>);

impl ServerCertVerifier for VerifyCaOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForName | rustls::CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            verified => verified,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use lamport_core::Error;
    use laravel::config::database::{ConnectionConfig, Endpoint, PostgresOptions, Source, SslMode};
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    use rustls::pki_types::pem::PemObject as _;
    use rustls::pki_types::{PrivateKeyDer, ServerName};
    use rustls::{ClientConnection, ServerConfig, ServerConnection};

    use super::{client_config, login, parse_url, settings, writer_options};

    #[test]
    fn a_url_gives_the_host_port_user_password_and_database() {
        let options = parse_url("postgres://app:s%40cret@db.example:6432/shop").unwrap();

        assert_eq!(options.host, "db.example");
        assert_eq!(options.port, 6432);
        assert_eq!(options.username, "app");
        assert_eq!(options.password.as_deref(), Some("s@cret"));
        assert_eq!(options.database.as_deref(), Some("shop"));
        assert_eq!(options.ssl_mode, SslMode::Prefer);
        assert_eq!(options.socket, None);
    }

    #[test]
    fn the_query_sets_the_socket_login_and_tls_files() {
        let options = parse_url(
            "postgresql:///ignored?host=/var/run/postgresql&port=5544&user=worker&password=p&dbname=shop\
             &sslmode=verify-ca&sslrootcert=/etc/ca.pem&sslcert=/etc/c.pem&sslkey=/etc/k.pem\
             &application_name=lamport&options=-c%20search_path%3Dapp",
        )
        .unwrap();

        assert_eq!(options.socket, Some(PathBuf::from("/var/run/postgresql")));
        assert_eq!(options.port, 5544);
        assert_eq!(options.username, "worker");
        assert_eq!(options.password.as_deref(), Some("p"));
        assert_eq!(options.database.as_deref(), Some("shop"));
        assert_eq!(options.ssl_mode, SslMode::VerifyCa);
        assert_eq!(options.ssl_root_cert, Some(PathBuf::from("/etc/ca.pem")));
        assert_eq!(options.ssl_client_cert, Some(PathBuf::from("/etc/c.pem")));
        assert_eq!(options.ssl_client_key, Some(PathBuf::from("/etc/k.pem")));
        assert_eq!(options.application_name.as_deref(), Some("lamport"));
        assert_eq!(options.options.as_deref(), Some("-c search_path=app"));
    }

    #[test]
    fn an_ipv6_host_loses_its_brackets() {
        let options = parse_url("postgres://[::1]:5433/shop").unwrap();

        assert_eq!((options.host.as_str(), options.port), ("::1", 5433));
    }

    #[test]
    fn the_system_roots_mean_verify_full_and_refuse_a_weaker_mode() {
        let options = parse_url("postgres://db/shop?sslrootcert=system").unwrap();
        assert_eq!(options.ssl_mode, SslMode::VerifyFull);
        assert_eq!(options.ssl_root_cert, None);

        let refused = parse_url("postgres://db/shop?sslmode=require&sslrootcert=system").unwrap_err();
        assert!(matches!(refused, Error::Invalid(_)), "{refused}");
    }

    #[test]
    fn a_url_that_is_not_postgres_is_refused() {
        for raw in [
            "mysql://db/shop",
            "sqlite::memory:",
            "not a url",
            "postgres://db/shop?sslmode=sometimes",
        ] {
            let refused = parse_url(raw).unwrap_err();
            assert!(matches!(refused, Error::Invalid(_)), "{raw}: {refused}");
        }
    }

    #[test]
    fn a_connection_that_dies_without_a_word_is_noticed_within_about_a_minute() {
        let config = settings(&parse_url("postgres://app@db/shop").unwrap(), Duration::from_secs(5));

        assert!(config.get_keepalives());
        let (Some(interval), Some(retries)) = (config.get_keepalives_interval(), config.get_keepalives_retries())
        else {
            panic!("the operating system's keepalives notice it after two hours or more");
        };
        let noticed = config.get_keepalives_idle() + interval * retries;
        assert!(noticed <= Duration::from_secs(90), "noticed after {noticed:?}");
    }

    #[test]
    fn the_writer_url_wins_over_the_source_and_the_listen_url_over_both() {
        let mut config = ConnectionConfig::new("postgres://app@pooler:6432/shop");
        assert_eq!(writer_options(&config, None).unwrap().host, "pooler");

        // The first write host is the writer: a URL of its own, or an address that replaces the
        // source's host, and its port when it has one, keeping the rest.
        config.write = Some(
            "postgres://app@primary:5432/shop,replica:5432"
                .parse::<Endpoint>()
                .unwrap(),
        );
        assert_eq!(writer_options(&config, None).unwrap().host, "primary");
        config.write = Some("[::1]:5433,postgres://app@other/shop".parse::<Endpoint>().unwrap());
        let options = writer_options(&config, None).unwrap();
        assert_eq!(
            (
                options.host.as_str(),
                options.port,
                options.username.as_str(),
                options.database.as_deref()
            ),
            ("::1", 5433, "app", Some("shop"))
        );
        config.write = Some(Endpoint::hosts(["primary"]));
        let options = writer_options(&config, None).unwrap();
        assert_eq!((options.host.as_str(), options.port), ("primary", 6432));
        config.write = Some(Endpoint::hosts(["primary:port"]));
        assert!(matches!(writer_options(&config, None), Err(Error::Invalid(_))));

        let options = writer_options(&config, Some("postgres://app@direct:5432/shop")).unwrap();
        assert_eq!(options.host, "direct");
    }

    #[test]
    fn typed_options_are_used_as_written_and_other_drivers_refused() {
        let mut typed = PostgresOptions::new();
        typed.host = "typed".into();
        let mut config = ConnectionConfig::new("sqlite::memory:");
        config.source = Source::Postgres(typed);
        assert_eq!(writer_options(&config, None).unwrap().host, "typed");

        let refused = writer_options(&ConnectionConfig::new("sqlite::memory:"), None).unwrap_err();
        assert!(matches!(refused, Error::Invalid(_)), "{refused}");
    }

    #[tokio::test]
    async fn the_password_provider_replaces_the_password_for_the_server_and_user() {
        let config = ConnectionConfig::new("postgres://app:old@db:6432/shop").password_provider(|request| async move {
            Ok(format!("{}:{}:{}", request.host, request.port, request.username))
        });
        let mut options = writer_options(&config, None).unwrap();

        login(&config, &mut options).await.unwrap();

        assert_eq!(options.password.as_deref(), Some("db:6432:app"));
    }

    #[tokio::test]
    async fn without_a_password_provider_the_password_stays() {
        let config = ConnectionConfig::new("postgres://app:kept@db/shop");
        let mut options = writer_options(&config, None).unwrap();

        login(&config, &mut options).await.unwrap();

        assert_eq!(options.password.as_deref(), Some("kept"));
    }

    /// A certificate authority and a server certificate it signed for `db.internal`.
    struct Authority {
        ca: CertifiedIssuer<'static, KeyPair>,
        server: rcgen::Certificate,
        server_key: KeyPair,
    }

    impl Authority {
        fn new() -> Self {
            let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
            let server_key = KeyPair::generate().unwrap();
            let server = CertificateParams::new(vec!["db.internal".to_owned()])
                .unwrap()
                .signed_by(&server_key, &ca)
                .unwrap();
            Self { ca, server, server_key }
        }

        /// Writes the authority's certificate to a file of its own and returns its path.
        fn root_file(&self, name: &str) -> PathBuf {
            let path = std::env::temp_dir().join(format!("lamport-{}-{name}.pem", std::process::id()));
            std::fs::write(&path, self.ca.pem()).unwrap();
            path
        }

        fn server_config(&self) -> Arc<ServerConfig> {
            let key = PrivateKeyDer::from_pem_slice(self.server_key.serialize_pem().as_bytes()).unwrap();
            Arc::new(
                ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
                    .with_safe_default_protocol_versions()
                    .unwrap()
                    .with_no_client_auth()
                    .with_single_cert(vec![self.server.der().clone()], key)
                    .unwrap(),
            )
        }
    }

    /// Runs a TLS handshake in memory between a client of `mode` that connects to `name` and the
    /// server of `server`, and returns the client's error, if any.
    fn handshake(mode: SslMode, root: Option<&Path>, name: &str, server: &Authority) -> Result<(), rustls::Error> {
        let config = client_config(mode, root, None, None).unwrap().unwrap();
        let mut client = ClientConnection::new(Arc::new(config), ServerName::try_from(name.to_owned()).unwrap())?;
        let mut server = ServerConnection::new(server.server_config()).unwrap();
        while client.is_handshaking() || server.is_handshaking() {
            let mut sent = Vec::new();
            client.write_tls(&mut sent).unwrap();
            server.read_tls(&mut sent.as_slice()).unwrap();
            // The client's error is the one that matters; the server only sees its alert.
            let _ = server.process_new_packets();
            let mut answered = Vec::new();
            server.write_tls(&mut answered).unwrap();
            client.read_tls(&mut answered.as_slice()).unwrap();
            client.process_new_packets()?;
            if sent.is_empty() && answered.is_empty() {
                break;
            }
        }
        Ok(())
    }

    fn is_untrusted(result: &Result<(), rustls::Error>) -> bool {
        matches!(result, Err(rustls::Error::InvalidCertificate(_)))
    }

    #[test]
    fn disable_has_no_tls() {
        assert!(client_config(SslMode::Disable, None, None, None).unwrap().is_none());
    }

    #[test]
    fn prefer_and_require_accept_any_certificate_as_libpq_does() {
        let server = Authority::new();

        for mode in [SslMode::Prefer, SslMode::Require] {
            handshake(mode, None, "elsewhere.example", &server).unwrap();
        }
    }

    #[test]
    fn verify_ca_trusts_its_authority_for_any_name_and_nothing_else() {
        let server = Authority::new();
        let root = server.root_file("verify-ca");
        let stranger = Authority::new();
        let other = stranger.root_file("verify-ca-other");

        handshake(SslMode::VerifyCa, Some(&root), "elsewhere.example", &server).unwrap();
        assert!(is_untrusted(&handshake(
            SslMode::VerifyCa,
            Some(&other),
            "db.internal",
            &server
        )));
        assert!(is_untrusted(&handshake(
            SslMode::VerifyCa,
            None,
            "db.internal",
            &server
        )));
    }

    #[test]
    fn verify_full_needs_its_authority_and_the_name() {
        let server = Authority::new();
        let root = server.root_file("verify-full");

        handshake(SslMode::VerifyFull, Some(&root), "db.internal", &server).unwrap();
        assert!(is_untrusted(&handshake(
            SslMode::VerifyFull,
            Some(&root),
            "elsewhere.example",
            &server
        )));
        assert!(is_untrusted(&handshake(
            SslMode::VerifyFull,
            None,
            "db.internal",
            &server
        )));
    }

    #[test]
    fn a_client_certificate_needs_its_key_and_files_that_exist() {
        let server = Authority::new();
        let certificate = std::env::temp_dir().join(format!("lamport-{}-client-cert.pem", std::process::id()));
        std::fs::write(&certificate, server.server.pem()).unwrap();
        let key = std::env::temp_dir().join(format!("lamport-{}-client-key.pem", std::process::id()));
        std::fs::write(&key, server.server_key.serialize_pem()).unwrap();

        let identified = client_config(SslMode::Require, None, Some(&certificate), Some(&key)).unwrap();
        assert!(identified.unwrap().client_auth_cert_resolver.has_certs());

        let refused = client_config(SslMode::Require, None, Some(&certificate), None).unwrap_err();
        assert!(matches!(refused, Error::Invalid(_)), "{refused}");
        let missing = Path::new("/nonexistent/lamport-root.pem");
        let refused = client_config(SslMode::VerifyFull, Some(missing), None, None).unwrap_err();
        assert!(matches!(refused, Error::Invalid(_)), "{refused}");
    }

    /// Tests against the server of `compose.yaml`, or `LAMPORT_TEST_DATABASE_URL`.
    mod slow {
        use std::time::Duration;

        use lamport_core::Error;

        use super::super::{Channel, Listener, Notification, parse_url};

        const WAIT: Duration = Duration::from_secs(10);

        fn server(query: &str) -> laravel::config::database::PostgresOptions {
            let url = std::env::var("LAMPORT_TEST_DATABASE_URL")
                .unwrap_or_else(|_| "postgres://postgres:password@127.0.0.1:5433/lamport_test".to_owned());
            let (server, _) = url.rsplit_once('/').unwrap();
            parse_url(&format!("{server}/postgres{query}")).unwrap()
        }

        async fn listener() -> Listener {
            Listener::connect(&server(""), WAIT).await.unwrap()
        }

        /// Returns a payload no other test sends: tests share the server, and each sees every
        /// notification sent on its database.
        fn payload(name: &str) -> String {
            format!("{name}-{}", std::process::id())
        }

        /// Waits up to `longest` for notifications with one of `payloads`, until `count` of them.
        async fn received(
            listening: &mut Listener,
            payloads: &[&str],
            count: usize,
            longest: Duration,
        ) -> Vec<Notification> {
            let deadline = tokio::time::Instant::now() + longest;
            let mut found = Vec::new();
            while found.len() < count {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                found.extend(
                    listening
                        .wait(left)
                        .await
                        .unwrap()
                        .into_iter()
                        .filter(|notification| payloads.contains(&notification.payload.as_str())),
                );
            }
            found
        }

        #[tokio::test]
        async fn a_listener_receives_what_another_connection_notifies_on_its_channels() {
            let mut listening = listener().await;
            listening.listen(Channel::Events).await.unwrap();
            listening.listen(Channel::Commands).await.unwrap();
            let mut sending = listener().await;
            let (events, commands) = (payload("events"), payload("commands"));

            sending
                .execute(&format!(
                    "SELECT pg_notify('lamport_events', '{events}'), pg_notify('lamport_commands', '{commands}')"
                ))
                .await
                .unwrap();

            assert_eq!(
                received(&mut listening, &[&events, &commands], 2, WAIT).await,
                [
                    Notification {
                        channel: Channel::Events,
                        payload: events.clone()
                    },
                    Notification {
                        channel: Channel::Commands,
                        payload: commands.clone()
                    },
                ]
            );
        }

        #[tokio::test]
        async fn a_wait_ignores_other_channels_and_ends_empty_after_its_time() {
            // A connection that listens on nothing gets nothing: its wait ends empty.
            assert_eq!(listener().await.wait(Duration::from_millis(100)).await.unwrap(), []);

            let mut listening = listener().await;
            listening.listen(Channel::Events).await.unwrap();
            let mut sending = listener().await;
            let (other, sent) = (payload("other"), payload("sent"));

            sending
                .execute(&format!(
                    "SELECT pg_notify('lamport_commands', '{other}'), pg_notify('elsewhere', '{other}'); \
                     SELECT pg_notify('lamport_events', '{sent}')"
                ))
                .await
                .unwrap();

            // The last notification sent arrives, and nothing that came before it.
            let found = received(&mut listening, &[&other, &sent], 1, WAIT).await;
            assert_eq!(
                found,
                [Notification {
                    channel: Channel::Events,
                    payload: sent.clone()
                }]
            );
        }

        #[tokio::test]
        async fn a_wait_takes_every_notification_that_has_arrived_once_each() {
            let mut listening = listener().await;
            listening.listen(Channel::Events).await.unwrap();
            let prefix = payload("many");

            // Two transactions, each with the same 1,500 payloads: a session's own notifications
            // reach it once each commits, while its next statement runs.
            let send =
                format!("SELECT count(pg_notify('lamport_events', '{prefix}-' || n)) FROM generate_series(1, 1500) n");
            for sql in [send.as_str(), send.as_str(), "SELECT 1"] {
                listening.execute(sql).await.unwrap();
            }
            let taken = listening.wait(Duration::ZERO).await.unwrap();

            let mut mine: Vec<String> = taken
                .into_iter()
                .filter(|notification| notification.payload.starts_with(&prefix))
                .map(|notification| notification.payload)
                .collect();
            mine.sort();
            let mut expected: Vec<String> = (1..=1500).map(|n| format!("{prefix}-{n}")).collect();
            expected.sort();
            assert_eq!(mine, expected, "each payload once, all of them in one wait");
        }

        #[tokio::test]
        async fn a_notification_rolled_back_never_arrives() {
            let mut listening = listener().await;
            listening.listen(Channel::Events).await.unwrap();
            let mut sending = listener().await;
            let (rolled_back, committed) = (payload("rolled-back"), payload("committed"));

            sending
                .execute(&format!(
                    "BEGIN; SELECT pg_notify('lamport_events', '{rolled_back}'); ROLLBACK; \
                     SELECT pg_notify('lamport_events', '{committed}')"
                ))
                .await
                .unwrap();

            let found = received(&mut listening, &[&rolled_back, &committed], 1, WAIT).await;
            assert_eq!(
                found,
                [Notification {
                    channel: Channel::Events,
                    payload: committed.clone()
                }]
            );
        }

        #[tokio::test]
        async fn require_fails_on_a_server_without_tls() {
            let Err(error) = Listener::connect(&server("?sslmode=require"), WAIT).await else {
                panic!("connected over TLS to a server without it");
            };

            assert!(matches!(error, Error::Storage(_)), "{error}");
        }

        #[tokio::test]
        async fn a_failed_login_or_address_names_the_server_but_never_the_password() {
            let mut wrong = server("");
            wrong.password = Some("not-the-password-6Rk".to_owned());
            let Err(refused) = Listener::connect(&wrong, WAIT).await else {
                panic!("logged in with a wrong password");
            };
            let message = refused.to_string();
            assert!(message.contains("SQLSTATE 28P01"), "{message}");
            assert!(message.contains(&format!("{}:{}", wrong.host, wrong.port)), "{message}");
            assert!(!message.contains("not-the-password-6Rk"), "{message}");

            let unreachable = parse_url("postgres://app:hunter2-secret@127.0.0.1:1/shop?sslmode=disable").unwrap();
            let Err(refused) = Listener::connect(&unreachable, WAIT).await else {
                panic!("connected to port 1");
            };
            let message = refused.to_string();
            assert!(message.contains("127.0.0.1:1"), "{message}");
            assert!(!message.contains("hunter2-secret"), "{message}");
        }
    }
}
