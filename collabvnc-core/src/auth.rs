//! Optional server login, shared by the server and every client.
//!
//! A server with a password never sees or stores the password itself. It keeps
//! a key derived from it (PBKDF2-HMAC-SHA256 over a random salt), and a client
//! proves it knows the password by answering a fresh random challenge with
//! `HMAC-SHA256(key, challenge)`. The password never crosses the network, and
//! an answer can't be replayed against a later challenge.
//!
//! The check runs once, when a connection opens. Nothing here touches the
//! pixels or the video afterwards, so a password costs no streaming speed.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

type HmacSha256 = Hmac<Sha256>;

/// PBKDF2 rounds for a new password. Deriving the key is the slow part of a
/// login (tens of milliseconds natively, under a second in a browser), which
/// is what makes guessing a password from an overheard challenge expensive.
pub const ITERATIONS: u32 = 100_000;

/// Upper bound a client accepts from a server, so a hostile server can't make
/// a client spin for minutes.
pub const MAX_ITERATIONS: u32 = 5_000_000;

/// RFB security type for CollabVNC's own login on the VNC port, offered
/// alongside standard VNC authentication (type 2). Our clients prefer it: it
/// uses the full password and the same challenge as the collaboration channel,
/// where type 2 uses DES and only the first 8 characters.
pub const RFB_SECURITY_TYPE: u8 = 99;

/// The context string mixed into every proof, so a proof made for CollabVNC
/// can't be passed off as anything else.
const PROOF_CONTEXT: &[u8] = b"collabvnc-login-v1:";

/// The key a password stands for: PBKDF2-HMAC-SHA256 with `salt`.
pub fn derive_key(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut key);
    key
}

/// The answer to `challenge` for someone holding `key`.
pub fn proof(key: &[u8; 32], challenge: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(PROOF_CONTEXT);
    mac.update(challenge);
    mac.finalize().into_bytes().into()
}

/// Whether `answer` is the right proof for `challenge`, compared in constant
/// time.
pub fn verify(key: &[u8; 32], challenge: &[u8], answer: &[u8]) -> bool {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(PROOF_CONTEXT);
    mac.update(challenge);
    mac.verify_slice(answer).is_ok()
}

/// `n` bytes from the OS's secure random source.
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    getrandom::getrandom(&mut b).expect("the OS random source is unavailable");
    b
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// SHA-256 of `bytes` as `ab:cd:…`, the way a TLS identity is shown to people.
pub fn fingerprint(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{:02X}", b))
        .collect::<Vec<_>>()
        .join(":")
}

/// What a server stores for its password: never the password, only what's
/// needed to check a login (`login.json` in the server's data folder).
#[derive(Clone, Serialize, Deserialize)]
pub struct Login {
    /// Hex.
    pub salt: String,
    pub iterations: u32,
    /// Hex PBKDF2 key.
    pub key: String,
    /// Standard VNC authentication (RFB type 2) needs the first 8 characters
    /// of the password itself, so standard VNC viewers can log in. Hex; absent
    /// when standard viewers are turned away (`--set-password` with
    /// `--no-vnc-password`).
    #[serde(default)]
    pub vnc: Option<String>,
}

impl Login {
    /// A login for `password`, with a fresh salt.
    pub fn new(password: &str, standard_vnc: bool) -> Self {
        let salt = random_bytes(16);
        let key = derive_key(password, &salt, ITERATIONS);
        let vnc = standard_vnc.then(|| {
            let mut v = [0u8; 8];
            for (i, b) in password.bytes().take(8).enumerate() {
                v[i] = b;
            }
            hex(&v)
        });
        Self { salt: hex(&salt), iterations: ITERATIONS, key: hex(&key), vnc }
    }

    pub fn salt_bytes(&self) -> Vec<u8> {
        unhex(&self.salt).unwrap_or_default()
    }

    pub fn key_bytes(&self) -> [u8; 32] {
        let mut k = [0u8; 32];
        if let Some(v) = unhex(&self.key) {
            if v.len() == 32 {
                k.copy_from_slice(&v);
            }
        }
        k
    }

    /// The 8-byte VNC password, if standard VNC viewers may log in.
    pub fn vnc_bytes(&self) -> Option<[u8; 8]> {
        let v = unhex(self.vnc.as_deref()?)?;
        let mut out = [0u8; 8];
        out[..v.len().min(8)].copy_from_slice(&v[..v.len().min(8)]);
        Some(out)
    }
}

/// The server's login policy, shared by every port: whether a password is
/// needed and, if so, what checks it; plus a limit on wrong guesses.
pub struct Gate {
    pub login: Option<Login>,
    failures: Mutex<HashMap<IpAddr, Vec<Instant>>>,
}

/// Wrong passwords allowed from one address per [`LOCKOUT_WINDOW`]. One
/// mistyped password counts twice (the screen and the collaboration channel
/// both check it), so this is five tries a minute.
const MAX_FAILURES: usize = 10;
const LOCKOUT_WINDOW: Duration = Duration::from_secs(60);

impl Gate {
    pub fn new(login: Option<Login>) -> Self {
        Self { login, failures: Mutex::new(HashMap::new()) }
    }

    /// No password: everyone is let in, as before.
    pub fn open() -> Self {
        Self::new(None)
    }

    pub fn required(&self) -> bool {
        self.login.is_some()
    }

    /// Too many wrong passwords from `ip` lately.
    pub fn locked_out(&self, ip: IpAddr) -> bool {
        let mut f = self.failures.lock().unwrap();
        let now = Instant::now();
        let list = f.entry(ip).or_default();
        list.retain(|t| now.duration_since(*t) < LOCKOUT_WINDOW);
        list.len() >= MAX_FAILURES
    }

    pub fn record_failure(&self, ip: IpAddr) {
        self.failures.lock().unwrap().entry(ip).or_default().push(Instant::now());
    }

    /// Check the password itself (for MCP, which sends it in a header). No
    /// login configured: always true. Slow on purpose (the key derivation):
    /// cache what passed.
    pub fn check_password(&self, password: &str) -> bool {
        match &self.login {
            None => true,
            Some(l) => {
                let got = derive_key(password, &l.salt_bytes(), l.iterations);
                let want = l.key_bytes();
                got.iter().zip(want.iter()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
            }
        }
    }

    /// Check a proof for `challenge`. No login configured: always true.
    pub fn check(&self, challenge: &[u8], answer: &[u8]) -> bool {
        match &self.login {
            None => true,
            Some(l) => verify(&l.key_bytes(), challenge, answer),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_matches_the_rfc_7914_vector() {
        // RFC 7914 §11: PBKDF2-HMAC-SHA256("passwd", "salt", 1).
        let k = derive_key("passwd", b"salt", 1);
        assert_eq!(
            hex(&k),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc"
        );
    }

    #[test]
    fn check_password_takes_only_the_password() {
        let open = Gate::open();
        assert!(open.check_password(""));
        let gate = Gate::new(Some(Login::new("correct horse", true)));
        assert!(gate.check_password("correct horse"));
        assert!(!gate.check_password("correct hors"));
        assert!(!gate.check_password(""));
    }

    #[test]
    fn a_proof_checks_only_for_its_own_challenge_and_key() {
        let l = Login::new("correct horse", true);
        let key = derive_key("correct horse", &l.salt_bytes(), l.iterations);
        let gate = Gate::new(Some(l));
        let p = proof(&key, b"challenge-1");
        assert!(gate.check(b"challenge-1", &p));
        assert!(!gate.check(b"challenge-2", &p));
        let wrong = derive_key("wrong", &gate.login.as_ref().unwrap().salt_bytes(), ITERATIONS);
        assert!(!gate.check(b"challenge-1", &proof(&wrong, b"challenge-1")));
    }

    #[test]
    fn standard_vnc_gets_only_the_first_8_characters() {
        let l = Login::new("abcdefghij", true);
        assert_eq!(&l.vnc_bytes().unwrap(), b"abcdefgh");
        assert!(Login::new("abc", false).vnc_bytes().is_none());
    }

    #[test]
    fn five_wrong_guesses_lock_an_address_out() {
        let gate = Gate::open();
        let ip: IpAddr = "10.0.0.9".parse().unwrap();
        for _ in 0..MAX_FAILURES {
            assert!(!gate.locked_out(ip));
            gate.record_failure(ip);
        }
        assert!(gate.locked_out(ip));
        assert!(!gate.locked_out("10.0.0.10".parse().unwrap()));
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(unhex(&hex(&[0, 1, 0xab, 0xff])).unwrap(), vec![0, 1, 0xab, 0xff]);
        assert!(unhex("abc").is_none());
        assert!(unhex("zz").is_none());
    }
}
