//! The server's optional login, its TLS identity, and the audit log.
//!
//! The login is off unless a password has been set (`--set-password`, or the
//! installer's "Require a password" option). It's stored in
//! `<data-dir>/login.json` as a derived key, never as the password (see
//! `collabvnc_core::auth`). With it on, every port asks for it once, when a
//! viewer connects: the VNC port, the browser client, the video stream and the
//! collaboration channel. Nothing is checked or encrypted per frame, so the
//! picture streams exactly as fast as without a password.
//!
//! The collaboration channel (chat, notes, files, commands) is also offered
//! over TLS, with a self-signed certificate made on first start and kept in
//! `<data-dir>/tls/`. Clients trust it on first use and warn if it changes.

use anyhow::{bail, Context, Result};
use collabvnc_core::auth::{self, Gate, Login};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{info, warn};

const LOGIN_FILE: &str = "login.json";

/// The password, as stored for checking logins.
pub fn load_login(data_dir: &Path) -> Result<Option<Login>> {
    let path = data_dir.join(LOGIN_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let l: Login = serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is damaged; set the password again", path.display()))?;
            if auth::unhex(&l.key).map(|k| k.len()) != Some(32) || l.iterations == 0 {
                bail!("{} is damaged; set the password again", path.display());
            }
            Ok(Some(l))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Turn the login on with `password` (replacing any earlier one).
/// `standard_vnc`: let standard VNC viewers in with its first 8 characters.
pub fn set_password(data_dir: &Path, password: &str, standard_vnc: bool) -> Result<PathBuf> {
    if password.chars().count() < 4 {
        bail!("the password must be at least 4 characters");
    }
    std::fs::create_dir_all(data_dir).with_context(|| format!("cannot create {}", data_dir.display()))?;
    let path = data_dir.join(LOGIN_FILE);
    let bytes = serde_json::to_vec_pretty(&Login::new(password, standard_vnc))?;
    write_private(&path, &bytes)?;
    Ok(path)
}

/// Turn the login off. Returns whether it was on.
pub fn clear_password(data_dir: &Path) -> Result<bool> {
    let path = data_dir.join(LOGIN_FILE);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot remove {}", path.display())),
    }
}

/// Write a file only this user can read (on Unix; a Windows profile folder
/// already is).
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path).with_context(|| format!("cannot write {}", path.display()))?;
    f.write_all(bytes)?;
    Ok(())
}

/// The password to set: `COLLABVNC_PASSWORD` if it's set (the installers use
/// that, so it never shows in a process list), otherwise typed in twice.
pub fn read_new_password() -> Result<String> {
    if let Ok(p) = std::env::var("COLLABVNC_PASSWORD") {
        if !p.is_empty() {
            return Ok(p);
        }
    }
    let a = rpassword::prompt_password("New password: ").context("cannot read the password")?;
    let b = rpassword::prompt_password("Type it again: ").context("cannot read the password")?;
    if a != b {
        bail!("the two passwords are different");
    }
    Ok(a)
}

/// Everything the ports need to know about logging in.
pub struct Security {
    pub gate: Arc<Gate>,
    /// Admits a logged-in client to the video stream (which has no challenge
    /// of its own). Random per server run; empty without a login.
    pub ticket: String,
    /// `--allow-commands`: commands and terminals on the host are allowed —
    /// through MCP (its token is its login) and, when the server has a
    /// password, for logged-in viewers (see [`Security::viewer_commands`]).
    pub commands: bool,
    pub tls: Option<tokio_rustls::TlsAcceptor>,
    pub fingerprint: Option<String>,
    audit: PathBuf,
}

impl Security {
    pub fn load(data_dir: &Path, allow_commands: bool) -> Result<Self> {
        let login = load_login(data_dir)?;
        let required = login.is_some();
        let commands = allow_commands;
        if allow_commands && !required {
            warn!(
                "commands: viewers' clients can't use them without a server password (anyone who \
                 can reach this computer could run programs on it). Set one with --set-password. \
                 MCP agents can't either: they use the same password."
            );
        }
        let (tls, fingerprint) = match tls_acceptor(&data_dir.join("tls")) {
            Ok((a, fp)) => (Some(a), Some(fp)),
            Err(e) => {
                warn!("collaboration channel encryption unavailable: {:#}", e);
                (None, None)
            }
        };
        if tls.is_none() && required {
            warn!("with no encryption, only this computer can log in to the collaboration channel");
        }
        Ok(Self {
            gate: Arc::new(Gate::new(login)),
            ticket: if required { auth::hex(&auth::random_bytes(24)) } else { String::new() },
            commands,
            tls,
            fingerprint,
            audit: data_dir.join("audit.log"),
        })
    }

    pub fn required(&self) -> bool {
        self.gate.required()
    }

    /// Commands for viewers on the collaboration channel: allowed, and only
    /// with a password (so only people who logged in).
    pub fn viewer_commands(&self) -> bool {
        self.commands && self.required()
    }

    /// Whether `t` is this run's video ticket (always, without a login).
    pub fn ticket_ok(&self, t: &str) -> bool {
        !self.required()
            || (t.len() == self.ticket.len()
                && t.bytes().zip(self.ticket.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0)
    }

    /// Note in `<data-dir>/audit.log` (and the server's log) who ran what.
    pub fn audit(&self, who: &str, peer: &str, what: &str) {
        info!("{} ({}) {}", who, peer, what);
        let line = format!("{} {} ({}) {}\n", utc_now(), who, peer, what.replace('\n', " "));
        match std::fs::OpenOptions::new().create(true).append(true).open(&self.audit) {
            Ok(mut f) => {
                let _ = f.write_all(line.as_bytes());
            }
            Err(e) => warn!("cannot write {}: {}", self.audit.display(), e),
        }
    }
}

/// The TLS certificate for the collaboration channel: made on first start,
/// the same one after (clients remember it). Returns its fingerprint too.
fn tls_acceptor(dir: &Path) -> Result<(tokio_rustls::TlsAcceptor, String)> {
    let cert_path = dir.join("cert.der");
    let key_path = dir.join("key.der");
    let (cert, key) = match (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        (Ok(c), Ok(k)) => (c, k),
        _ => {
            std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
            let made = rcgen::generate_simple_self_signed(vec!["collabvnc".to_string()])
                .context("cannot make a TLS certificate")?;
            let c = made.cert.der().to_vec();
            let k = made.key_pair.serialize_der();
            std::fs::write(&cert_path, &c).with_context(|| format!("cannot write {}", cert_path.display()))?;
            write_private(&key_path, &k)?;
            info!("made a new TLS identity for the collaboration channel in {}", dir.display());
            (c, k)
        }
    };
    let fp = auth::fingerprint(&cert);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
        )
        .context("the TLS certificate in the data folder is damaged; delete the tls folder")?;
    Ok((tokio_rustls::TlsAcceptor::from(Arc::new(config)), fp))
}

/// `YYYY-MM-DD HH:MM:SSZ`, without a date library.
fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_password_round_trips_through_the_data_folder() {
        let dir = std::env::temp_dir().join(format!("collabvnc-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(super::load_login(&dir).unwrap().is_none());
        super::set_password(&dir, "hunter22", true).unwrap();
        let l = super::load_login(&dir).unwrap().unwrap();
        let key = collabvnc_core::auth::derive_key("hunter22", &l.salt_bytes(), l.iterations);
        assert_eq!(key, l.key_bytes());
        assert!(super::set_password(&dir, "abc", true).is_err());
        assert!(super::clear_password(&dir).unwrap());
        assert!(super::load_login(&dir).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn utc_dates_come_out_right() {
        assert!(super::utc_now().starts_with("20"));
        assert_eq!(super::utc_now().len(), 20);
    }
}
