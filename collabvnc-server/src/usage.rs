//! Who's using the computer: everyone who has used its mouse or keyboard in
//! the last few minutes (`--in-use-minutes`), so the others know before they
//! take over, and agents and scripts can ask first.
//!
//! - CollabVNC clients say when their person uses the shared screen
//!   (`ClientMsg::Activity`, every few seconds at most while they do).
//! - AI agents are recorded when they use an input tool.
//! - Someone at the computer itself is seen through the OS's last-input time,
//!   minus the input this server injected: `GetLastInputInfo` on Windows,
//!   CoreGraphics on macOS, the X11 screen-saver extension on Linux (an X11
//!   session; under Wayland only input to X11 programs shows).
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
    /// When the last input at the computer itself was, as last seen (macOS,
    /// Linux).
    #[allow(dead_code)]
    local_seen: Mutex<Option<Instant>>,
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
            local_seen: Mutex::new(None),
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
        // Under the full-access service USERNAME is the computer's account.
        let who = crate::win::service::local_user_name().unwrap_or_else(|| "someone".into());
        self.touch("local".into(), &who, "local", None, Instant::now() - ago);
    }

    /// Look for input at the computer itself since the last look (macOS,
    /// Linux): the OS says how long ago the last input was.
    #[cfg(not(windows))]
    fn poll_local(&self) {
        let Some(ago) = idle::since_last_input() else { return };
        if ago > self.window {
            return;
        }
        let Some(at) = Instant::now().checked_sub(ago) else { return };
        {
            let mut seen = self.local_seen.lock().unwrap();
            if seen.is_some_and(|s| at <= s + Duration::from_millis(50)) {
                return; // nothing new
            }
            *seen = Some(at);
        }
        // Input within half a second of our own injection is ours.
        let inj = LAST_INJECTED_MS.load(Ordering::Relaxed);
        if inj > 0 {
            let injected_at = start() + Duration::from_millis(inj - 1);
            let gap = if at > injected_at { at - injected_at } else { injected_at - at };
            if gap < Duration::from_millis(500) {
                return;
            }
        }
        let who = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_else(|_| "someone".into());
        self.touch("local".into(), &who, "local", None, at);
    }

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

/// How long since the last input at the computer itself, macOS.
#[cfg(target_os = "macos")]
pub(crate) mod idle {
    use std::time::Duration;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
    }
    /// kCGEventSourceStateHIDSystemState: what the keyboard, mouse and
    /// trackpad did.
    const HID_SYSTEM_STATE: i32 = 1;
    /// kCGAnyInputEventType.
    const ANY_INPUT: u32 = !0;

    pub fn since_last_input() -> Option<Duration> {
        since(ANY_INPUT)
    }

    /// How long since the last key press, click or scroll, at the computer or
    /// from a viewer: input that nearly always changes the screen. Moving the
    /// pointer alone doesn't count (the cursor isn't part of the capture).
    pub fn since_last_action() -> Option<Duration> {
        // kCGEventLeftMouseDown, RightMouseDown, KeyDown, ScrollWheel,
        // OtherMouseDown.
        [1, 3, 10, 22, 25].into_iter().filter_map(since).min()
    }

    fn since(event_type: u32) -> Option<Duration> {
        // SAFETY: a plain query with no pointers.
        let secs = unsafe { CGEventSourceSecondsSinceLastEventType(HID_SYSTEM_STATE, event_type) };
        (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs))
    }
}

/// How long since the last input at the computer itself, Linux and the other
/// Unixes: the X11 screen-saver extension, over one connection kept open.
#[cfg(all(unix, not(target_os = "macos")))]
mod idle {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;
    use x11rb::connection::{Connection, RequestConnection};
    use x11rb::protocol::screensaver::{self, ConnectionExt as _};
    use x11rb::rust_connection::RustConnection;

    enum State {
        Untried,
        Ready(RustConnection, u32),
    }
    static X: Mutex<State> = Mutex::new(State::Untried);
    static SAID: AtomicBool = AtomicBool::new(false);

    fn connect() -> Result<(RustConnection, u32), String> {
        let (conn, screen) = x11rb::connect(None).map_err(|e| format!("no X11 display: {e}"))?;
        conn.extension_information(screensaver::X11_EXTENSION_NAME)
            .map_err(|e| e.to_string())?
            .ok_or("the X server has no screen-saver extension")?;
        let root = conn.setup().roots.get(screen).ok_or("no X11 screen")?.root;
        Ok((conn, root))
    }

    pub fn since_last_input() -> Option<Duration> {
        let mut x = X.lock().unwrap();
        if let State::Untried = *x {
            match connect() {
                Ok((c, root)) => *x = State::Ready(c, root),
                Err(e) => {
                    if !SAID.swap(true, Ordering::Relaxed) {
                        tracing::info!(
                            "who's using it: can't see input at this computer itself ({e}); \
                             viewers and agents are still tracked"
                        );
                    }
                    return None;
                }
            }
        }
        let State::Ready(conn, root) = &*x else { return None };
        let ms = conn.screensaver_query_info(*root).ok().and_then(|c| c.reply().ok()).map(|i| i.ms_since_user_input);
        match ms {
            Some(ms) => Some(Duration::from_millis(ms as u64)),
            None => {
                // The X server went away (a log-out?): connect again next time.
                *x = State::Untried;
                None
            }
        }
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
