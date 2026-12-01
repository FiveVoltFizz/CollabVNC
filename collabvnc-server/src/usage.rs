//! Who's using the computer: everyone who has used its mouse or keyboard in
//! the last few minutes (`--in-use-minutes`), so the others know before they
//! take over, and agents and scripts can ask first.
//!
//! - CollabVNC clients say when their person uses the shared screen
//!   (`ClientMsg::Activity`, every few seconds at most while they do).
//! - AI agents are recorded when they use an input tool.
//! - Someone at the computer itself is seen through the OS's last-input time
//!   (Windows), minus the input this server injected.
//! - Input from a viewer that doesn't say who it is (a standard VNC viewer)
//!   shows as "a VNC viewer".
//!
//! The input path pays one atomic store per event ([`note_injected`]);
//! everything else runs when a client reports, asks, or every two seconds.

use collabvnc_core::collab_wire::InUser;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long after a named viewer's or agent's last report input still
/// counts as theirs (clients report every 5 s while in use).
const CLAIM: Duration = Duration::from_secs(12);

fn start() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// When this server last injected input for anyone (ms after [`start`], 0:
/// never).
static LAST_INJECTED_MS: AtomicU64 = AtomicU64::new(0);
/// The OS tick count at that moment (Windows), to tell injected input from
/// input at the computer itself.
#[cfg(windows)]
static INJECTED_TICK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Called by the input thread after each event it injects.
pub fn note_injected() {
    LAST_INJECTED_MS.store(start().elapsed().as_millis() as u64 + 1, Ordering::Relaxed);
    #[cfg(windows)]
    INJECTED_TICK.store(unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() }, Ordering::Relaxed);
}

struct Entry {
    name: String,
    kind: &'static str,
    client_id: Option<u64>,
    last: Instant,
}

pub struct Usage {
    window: Duration,
    entries: Mutex<HashMap<String, Entry>>,
    /// The OS last-input tick last looked at (Windows).
    #[allow(dead_code)]
    local_tick: Mutex<u32>,
    /// What was last broadcast, to send only changes.
    last_sent: Mutex<Vec<(String, String, Option<u64>)>>,
}

impl Usage {
    /// `minutes` of 0 turns it off.
    pub fn new(minutes: u64) -> Self {
        start();
        Self {
            window: Duration::from_secs(minutes * 60),
            entries: Mutex::new(HashMap::new()),
            local_tick: Mutex::new(0),
            last_sent: Mutex::new(Vec::new()),
        }
    }

    pub fn enabled(&self) -> bool {
        !self.window.is_zero()
    }

    pub fn window_secs(&self) -> u64 {
        self.window.as_secs()
    }

    fn touch(&self, key: String, name: &str, kind: &'static str, client_id: Option<u64>, at: Instant) {
        if !self.enabled() {
            return;
        }
        let mut e = self.entries.lock().unwrap();
        let entry = e.entry(key).or_insert_with(|| Entry { name: name.to_string(), kind, client_id, last: at });
        entry.name = name.to_string();
        entry.last = entry.last.max(at);
    }

    /// A CollabVNC client's person used the screen.
    pub fn viewer(&self, cid: u64, name: &str) {
        self.touch(format!("cid:{cid}"), name, "viewer", Some(cid), Instant::now());
    }

    /// An AI agent used an input tool.
    pub fn agent(&self, name: &str) {
        self.touch(format!("agent:{name}"), name, "agent", None, Instant::now());
    }

    /// A client left: it isn't using anything any more.
    pub fn forget_viewer(&self, cid: u64) {
        self.entries.lock().unwrap().remove(&format!("cid:{cid}"));
    }

    /// Look for input at the computer itself since the last look.
    #[cfg(windows)]
    fn poll_local(&self) {
        use windows_sys::Win32::System::SystemInformation::GetTickCount;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if unsafe { GetLastInputInfo(&mut info) } == 0 {
            return;
        }
        {
            let mut seen = self.local_tick.lock().unwrap();
            if *seen == info.dwTime {
                return;
            }
            *seen = info.dwTime;
        }
        // Input within half a second of our own injection is ours.
        let injected = INJECTED_TICK.load(Ordering::Relaxed);
        if injected != 0 && (info.dwTime.wrapping_sub(injected) as i32) < 500 {
            return;
        }
        let ago = Duration::from_millis(unsafe { GetTickCount() }.wrapping_sub(info.dwTime) as u64);
        if ago > self.window {
            return;
        }
        let who = std::env::var("USERNAME").unwrap_or_else(|_| "someone".into());
        self.touch("local".into(), &who, "local", None, Instant::now() - ago);
    }

    #[cfg(not(windows))]
    fn poll_local(&self) {}

    /// Everyone in use now, most recent first.
    pub fn snapshot(&self) -> Vec<InUser> {
        if !self.enabled() {
            return Vec::new();
        }
        self.poll_local();
        let now = Instant::now();
        let mut e = self.entries.lock().unwrap();
        e.retain(|_, v| now.duration_since(v.last) <= self.window);
        let mut out: Vec<InUser> = e
            .values()
            .map(|v| InUser {
                name: v.name.clone(),
                kind: v.kind.to_string(),
                client_id: v.client_id,
                idle_secs: now.duration_since(v.last).as_secs(),
            })
            .collect();
        // Injected input nobody who says who they are accounts for.
        let inj = LAST_INJECTED_MS.load(Ordering::Relaxed);
        if inj > 0 {
            let injected_at = start() + Duration::from_millis(inj - 1);
            let claimed = e
                .values()
                .any(|v| v.kind != "local" && v.last + CLAIM >= injected_at);
            if !claimed && now.duration_since(injected_at) <= self.window {
                out.push(InUser {
                    name: "a VNC viewer".into(),
                    kind: "vnc".into(),
                    client_id: None,
                    idle_secs: now.duration_since(injected_at).as_secs(),
                });
            }
        }
        out.sort_by_key(|u| u.idle_secs);
        out
    }

    /// The snapshot, if who's in it changed since the last one this returned.
    pub fn changed(&self) -> Option<Vec<InUser>> {
        let snap = self.snapshot();
        let sig: Vec<(String, String, Option<u64>)> =
            snap.iter().map(|u| (u.name.clone(), u.kind.clone(), u.client_id)).collect();
        let mut last = self.last_sent.lock().unwrap();
        let mut sorted = sig.clone();
        sorted.sort();
        if *last == sorted {
            return None;
        }
        *last = sorted;
        Some(snap)
    }
}

/// "Greg (1 min ago), an AI agent ..." for agents and logs.
pub fn describe(users: &[InUser]) -> String {
    users
        .iter()
        .map(|u| {
            let who = match u.kind.as_str() {
                "local" => format!("{} at the computer itself", u.name),
                "agent" => format!("{} (AI agent)", u.name),
                "vnc" => "someone in a VNC viewer that doesn't give a name".to_string(),
                _ => u.name.clone(),
            };
            format!("{}, {}", who, ago(u.idle_secs))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn ago(secs: u64) -> String {
    match secs {
        0..=4 => "just now".into(),
        5..=59 => format!("{} s ago", secs),
        _ => format!("{} min ago", (secs + 30) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_users_are_listed_and_old_ones_drop_out() {
        let u = Usage::new(5);
        u.viewer(3, "Ana");
        u.agent("Claude (AI)");
        // Leave out whoever is really at this computer while the test runs.
        let named = |u: &Usage| u.snapshot().into_iter().filter(|x| x.kind == "viewer" || x.kind == "agent").collect::<Vec<_>>();
        let snap = named(&u);
        assert_eq!(snap.len(), 2, "{snap:?}");
        assert!(snap.iter().any(|x| x.name == "Ana" && x.kind == "viewer" && x.client_id == Some(3)));
        u.forget_viewer(3);
        assert!(!named(&u).iter().any(|x| x.name == "Ana"));
        u.touch("x".into(), "Old", "viewer", None, Instant::now() - Duration::from_secs(301));
        assert!(!named(&u).iter().any(|x| x.name == "Old"));
    }

    #[test]
    fn off_tracks_nothing() {
        let u = Usage::new(0);
        u.viewer(1, "Ana");
        assert!(u.snapshot().is_empty());
    }
}
