//! Announces this server on the local network (mDNS / DNS-SD), so the apps
//! list it under Add without anyone typing an address. The service is
//! `_collabvnc._tcp`, on the VNC port, with TXT records:
//!
//!   c   the collab port
//!   fp  the TLS identity (SHA-256, hex), trusted like a pairing QR code's
//!   pw  1 when the server has a password
//!   v   the server's version
//!
//! Off with `--no-mdns`.

use std::sync::OnceLock;

use tracing::{info, warn};

pub const SERVICE: &str = "_collabvnc._tcp.local.";

/// The running announcer; kept for the life of the process.
static DAEMON: OnceLock<mdns_sd::ServiceDaemon> = OnceLock::new();

pub fn start(vnc_port: u16, collab_port: u16, fingerprint: Option<&str>, password: bool) {
    let name = sysinfo::System::host_name().unwrap_or_else(|| "collabvnc".into());
    let short = name.trim_end_matches(".local").trim_end_matches('.').to_string();
    // A host label: letters, digits and hyphens.
    let label: String = short
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect();
    let collab = collab_port.to_string();
    let fp = fingerprint.unwrap_or("").replace(':', "");
    let props = [
        ("c", collab.as_str()),
        ("fp", fp.as_str()),
        ("pw", if password { "1" } else { "0" }),
        ("v", env!("CARGO_PKG_VERSION")),
    ];
    let result = mdns_sd::ServiceDaemon::new().and_then(|d| {
        let svc = mdns_sd::ServiceInfo::new(SERVICE, &short, &format!("{label}.local."), "", vnc_port, &props[..])?
            .enable_addr_auto();
        d.register(svc)?;
        Ok(d)
    });
    match result {
        Ok(d) => {
            let _ = DAEMON.set(d);
            info!("Announced on the local network as \"{}\" (mDNS; --no-mdns turns it off)", short);
        }
        Err(e) => warn!("could not announce on the local network (mDNS): {}", e),
    }
}
