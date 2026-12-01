//! Opening a client connection to a collaboration hub: TLS when the server
//! has it, the login when the server asks for one, and the first Sync.
//!
//! TLS uses the server's self-signed certificate, trusted on first use the
//! way SSH trusts a host key: the first connection to a host records the
//! certificate's fingerprint in a known-hosts file, and later connections
//! refuse a different one. Only this channel is encrypted — chat, files,
//! commands — never the pixel or video streams, so it costs no frame speed.

use crate::auth;
use crate::collab_wire::{ClientMsg, ServerMsg};
use anyhow::{anyhow, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines, ReadHalf, WriteHalf};
use tokio::net::TcpStream;

/// A byte stream either way: TLS or plain TCP.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub type BoxIo = Box<dyn Io>;

/// Why a connection to a hub failed, for the ones a person has to act on.
#[derive(Debug)]
pub enum CollabError {
    /// Something listens there, but it isn't a collaboration hub.
    NotHub,
    /// The server has a password and none was given.
    PasswordRequired,
    /// The server turned the login down.
    LoginFailed(String),
    /// The server's TLS identity isn't the one recorded for it: a different
    /// server, a reinstall, or someone in between.
    IdentityChanged { host: String, expected: String, got: String },
    /// The server used TLS before and now doesn't.
    TlsMissing { host: String },
    /// A password would go over an unencrypted connection.
    Unencrypted,
    Other(anyhow::Error),
}

impl fmt::Display for CollabError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotHub => write!(f, "not a CollabVNC collaboration server"),
            Self::PasswordRequired => write!(f, "this server needs a password"),
            Self::LoginFailed(r) => write!(f, "login failed: {}", r),
            Self::IdentityChanged { host, expected, got } => write!(
                f,
                "the server at {host} has a different identity than last time \
                 (was {expected}, now {got}). If it was reinstalled, forget its \
                 identity and connect again; otherwise someone may be intercepting \
                 the connection"
            ),
            Self::TlsMissing { host } => write!(
                f,
                "the server at {host} used an encrypted connection before and now \
                 doesn't; refusing. Forget its identity if it was downgraded"
            ),
            Self::Unencrypted => write!(
                f,
                "the server asked for a password over an unencrypted connection; \
                 refusing (update the server)"
            ),
            Self::Other(e) => write!(f, "{:#}", e),
        }
    }
}

impl std::error::Error for CollabError {}

impl From<anyhow::Error> for CollabError {
    fn from(e: anyhow::Error) -> Self {
        Self::Other(e)
    }
}
impl From<std::io::Error> for CollabError {
    fn from(e: std::io::Error) -> Self {
        Self::Other(e.into())
    }
}

/// An open, logged-in hub connection.
pub struct Connection {
    pub lines: Lines<BufReader<ReadHalf<BoxIo>>>,
    pub writer: WriteHalf<BoxIo>,
    /// The first Sync (always the first state message).
    pub sync: ServerMsg,
    /// Whether the channel is encrypted.
    pub tls: bool,
    /// The server's TLS identity, when encrypted.
    pub fingerprint: Option<String>,
    /// Admits this client to the server's video stream (empty without login).
    pub ticket: String,
}

/// Known server identities: `host:port` → certificate fingerprint.
pub struct KnownHosts {
    path: Option<PathBuf>,
}

impl KnownHosts {
    /// Kept in `path` (JSON). `None`: remember nothing (every server is new).
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path }
    }

    fn load(&self) -> BTreeMap<String, String> {
        self.path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn store(&self, map: &BTreeMap<String, String>) {
        if let Some(p) = &self.path {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(b) = serde_json::to_vec_pretty(map) {
                let _ = std::fs::write(p, b);
            }
        }
    }

    pub fn get(&self, host_port: &str) -> Option<String> {
        self.load().get(host_port).cloned()
    }

    pub fn remember(&self, host_port: &str, fingerprint: &str) {
        let mut m = self.load();
        m.insert(host_port.to_string(), fingerprint.to_string());
        self.store(&m);
    }

    /// Forget a server's identity, so the next connection trusts whatever it
    /// presents. Returns whether there was one.
    pub fn forget(&self, host_port: &str) -> bool {
        let mut m = self.load();
        let had = m.remove(host_port).is_some();
        self.store(&m);
        had
    }
}

/// Trust-on-first-use: accepts the certificate recorded for this server, or
/// any certificate when none is (the caller records it once the hub answers).
/// The handshake signature is still verified, so the server must hold the
/// certificate's private key.
#[derive(Debug)]
struct Tofu {
    expected: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for Tofu {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fp = auth::fingerprint(end_entity.as_ref());
        *self.seen.lock().unwrap() = Some(fp.clone());
        match &self.expected {
            Some(want) if *want != fp => Err(rustls::Error::General("server identity changed".into())),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

async fn tcp(addr: &str) -> Result<TcpStream> {
    let s = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow!("connect timeout ({})", addr))??;
    s.set_nodelay(true).ok();
    Ok(s)
}

/// Open a hub connection: TLS if the server has it (plain for older servers
/// that never had it), then the login if it asks, then the first Sync.
/// `password` is only used if the server asks for one.
pub async fn connect(
    host: &str,
    port: u16,
    password: Option<&str>,
    known: &KnownHosts,
) -> std::result::Result<Connection, CollabError> {
    let addr = format!("{}:{}", host, port);
    let host_port = addr.clone();
    let expected = known.get(&host_port);

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let seen = Arc::new(Mutex::new(None));
    let verifier = Arc::new(Tofu { expected: expected.clone(), seen: seen.clone(), provider: provider.clone() });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| anyhow!("TLS setup: {}", e))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let name = ServerName::try_from(host.trim_start_matches('[').trim_end_matches(']').to_string())
        .map_err(|_| anyhow!("bad host name {}", host))?;

    let stream = tcp(&addr).await?;
    let tls = tokio::time::timeout(Duration::from_secs(4), connector.connect(name, stream)).await;
    let (io, fingerprint): (BoxIo, Option<String>) = match tls {
        Ok(Ok(s)) => (Box::new(s), seen.lock().unwrap().clone()),
        other => {
            let got = seen.lock().unwrap().clone();
            if let (Some(want), Some(got)) = (&expected, &got) {
                if want != got {
                    return Err(CollabError::IdentityChanged { host: host_port, expected: want.clone(), got: got.clone() });
                }
            }
            if expected.is_some() {
                return Err(CollabError::TlsMissing { host: host_port });
            }
            if let Ok(Err(e)) = &other {
                tracing::debug!("collab TLS to {} failed ({}); trying unencrypted", addr, e);
            }
            // An older server, without TLS: it answered the ClientHello with
            // its Sync line. Start again in plain text.
            (Box::new(tcp(&addr).await?), None)
        }
    };
    let encrypted = fingerprint.is_some();

    let (r, mut writer) = tokio::io::split(io);
    let mut lines = BufReader::new(r).lines();


    let mut ticket = String::new();
    let sync = match next_msg(&mut lines).await? {
        Some(m @ ServerMsg::Sync { .. }) => m,
        Some(ServerMsg::AuthFailed { reason }) => return Err(CollabError::LoginFailed(reason)),
        Some(ServerMsg::AuthRequired { salt, iterations, challenge }) => {
            if !encrypted && !is_loopback(host) {
                return Err(CollabError::Unencrypted);
            }
            let password = password.filter(|p| !p.is_empty()).ok_or(CollabError::PasswordRequired)?.to_string();
            if iterations == 0 || iterations > auth::MAX_ITERATIONS {
                return Err(CollabError::Other(anyhow!("server asked for {} key rounds", iterations)));
            }
            let salt = auth::unhex(&salt).ok_or(CollabError::NotHub)?;
            let challenge = auth::unhex(&challenge).ok_or(CollabError::NotHub)?;
            let key = tokio::task::spawn_blocking(move || auth::derive_key(&password, &salt, iterations))
                .await
                .map_err(|e| anyhow!("{}", e))?;
            let answer = auth::hex(&auth::proof(&key, &challenge));
            send(&mut writer, &ClientMsg::Auth { proof: answer }).await?;
            match next_msg(&mut lines).await? {
                Some(ServerMsg::AuthOk { ticket: t }) => ticket = t,
                Some(ServerMsg::AuthFailed { reason }) => return Err(CollabError::LoginFailed(reason)),
                _ => return Err(CollabError::NotHub),
            }
            match next_msg(&mut lines).await? {
                Some(m @ ServerMsg::Sync { .. }) => m,
                _ => return Err(CollabError::NotHub),
            }
        }
        _ => return Err(CollabError::NotHub),
    };

    // A real hub answered: from now on, this is its identity.
    if let Some(fp) = &fingerprint {
        if expected.is_none() {
            known.remember(&host_port, fp);
        }
    }

    Ok(Connection { lines, writer, sync, tls: encrypted, fingerprint, ticket })
}

/// The next handshake message (None: a line that isn't one).
async fn next_msg(
    lines: &mut Lines<BufReader<ReadHalf<BoxIo>>>,
) -> std::result::Result<Option<ServerMsg>, CollabError> {
    let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
        .await
        .map_err(|_| CollabError::Other(anyhow!("collab handshake timeout")))??
        .ok_or_else(|| CollabError::Other(anyhow!("collab connection closed during handshake")))?;
    Ok(serde_json::from_str::<ServerMsg>(&line).ok())
}

/// Write one message as a line.
pub async fn send<W: AsyncWrite + Unpin>(w: &mut W, msg: &ClientMsg) -> Result<()> {
    let mut line = serde_json::to_string(msg)?;
    line.push('\n');
    w.write_all(line.as_bytes()).await?;
    Ok(())
}

/// The known-hosts file for a program keeping its data in `dir`.
pub fn known_hosts_in(dir: &Path) -> KnownHosts {
    KnownHosts::new(Some(dir.join("known_hosts.json")))
}
