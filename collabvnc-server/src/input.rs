//! OS input injection.
//!
//! Decoded RFB pointer/key events are forwarded to a dedicated thread that
//! drives `enigo` (cross-platform mouse/keyboard synthesis). A thread is used
//! because `enigo` calls are blocking and platform handles are not `Send`.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use collabvnc_vnc::InputSink;
use enigo::{
    Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings,
};
use tracing::{error, info, warn};

use collabvnc_clip::Engine as Clipboard;
use crate::MonitorPos;

enum Cmd {
    Pointer { client: u64, buttons: u8, x: u16, y: u16 },
    Key { client: u64, down: bool, keysym: u32 },
    Gone { client: u64 },
}

/// The left / middle / right bits of an RFB button mask.
const BUTTONS: u8 = 0x07;

/// How long a press waits after the cursor jumps somewhere new: a touch tap
/// moves and presses at once, and pressing before the OS has delivered the
/// move to the window under it made taps need two presses. A press after the
/// cursor has been still that long (any ordinary click) doesn't wait.
const SETTLE: Duration = Duration::from_millis(12);

/// Says in the log when injected input stops reaching the host, why, and when
/// it gets through again. Windows drops injected input without a word while
/// the lock screen or a UAC prompt is up, or while the window in front runs as
/// administrator, so from a viewer the session just turns view-only.
struct Health {
    /// When injections started failing, and how many have since.
    failing: Option<(Instant, u64)>,
    last_warn: Option<Instant>,
    /// What [`blocker`] last said, and when it was last asked.
    blocked: Option<String>,
    last_probe: Option<Instant>,
}

impl Health {
    fn new() -> Self {
        Self { failing: None, last_warn: None, blocked: None, last_probe: None }
    }

    /// Record the outcome of one injection.
    fn check<E: Display>(&mut self, what: &str, r: Result<(), E>) {
        match r {
            Ok(()) => {
                if let Some((since, n)) = self.failing.take() {
                    info!(
                        "input reaching the host again, after {n} refused events over {:.0?}",
                        since.elapsed()
                    );
                    self.last_warn = None;
                }
            }
            Err(e) => {
                let (_, n) = self.failing.get_or_insert((Instant::now(), 0));
                *n += 1;
                if self.last_warn.map_or(true, |t| t.elapsed() > Duration::from_secs(30)) {
                    self.last_warn = Some(Instant::now());
                    let why = blocker().unwrap_or_else(|| "no lock screen, UAC prompt or administrator window found".into());
                    warn!("{what} not delivered ({e}): {why}");
                }
            }
        }
    }

    /// While input is arriving, look every few seconds for something that
    /// would swallow it even when Windows reports it delivered, and log when
    /// that starts and stops.
    fn probe(&mut self) {
        if self.last_probe.map_or(false, |t| t.elapsed() < Duration::from_secs(5)) {
            return;
        }
        self.last_probe = Some(Instant::now());
        let now = blocker();
        if now != self.blocked {
            match &now {
                Some(why) => warn!("viewers' input is blocked: {why}"),
                None => info!("viewers' input is no longer blocked"),
            }
            self.blocked = now;
        }
    }
}

/// Milliseconds since the first call, for the stuck-thread check.
fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// [`InputSink`] backed by `enigo` (+ clipboard via the [`Clipboard`]).
pub struct EnigoInput {
    tx: std::sync::mpsc::Sender<Cmd>,
    clip: Arc<Clipboard>,
    /// When the input thread started on the event it's handling ([`now_ms`]),
    /// or 0 while it waits for one.
    busy: Arc<AtomicU64>,
    last_stuck_warn: Mutex<Option<Instant>>,
}

impl EnigoInput {
    pub fn spawn(clip: Arc<Clipboard>, mon_pos: Arc<MonitorPos>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<Cmd>();
        let busy = Arc::new(AtomicU64::new(0));
        let thread_busy = busy.clone();
        std::thread::spawn(move || loop {
            // A panic in here would otherwise end the thread quietly, and every
            // viewer after it would be view-only until the server restarted.
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                input_thread(&rx, &mon_pos, &thread_busy)
            }));
            thread_busy.store(0, Ordering::Relaxed);
            match run {
                Ok(()) => break,
                Err(_) => error!("the input thread panicked (see above); restarting it"),
            }
        });
        Self { tx, clip, busy, last_stuck_warn: Mutex::new(None) }
    }

    fn send(&self, cmd: Cmd) {
        let since = self.busy.load(Ordering::Relaxed);
        if since != 0 {
            let stuck = now_ms().saturating_sub(since);
            if stuck > 3000 {
                let mut last = self.last_stuck_warn.lock().unwrap();
                if last.map_or(true, |t| t.elapsed() > Duration::from_secs(30)) {
                    *last = Some(Instant::now());
                    warn!(
                        "the input thread has been stuck in one injection for {:.1}s; \
                         no input reaches the host until it returns",
                        stuck as f64 / 1000.0
                    );
                }
            }
        }
        if self.tx.send(cmd).is_err() {
            let mut last = self.last_stuck_warn.lock().unwrap();
            if last.map_or(true, |t| t.elapsed() > Duration::from_secs(30)) {
                *last = Some(Instant::now());
                error!("the input thread has stopped; viewers' input is being dropped");
            }
        }
    }
}

impl InputSink for EnigoInput {
    fn pointer(&self, client: u64, buttons: u8, x: u16, y: u16) {
        self.send(Cmd::Pointer { client, buttons, x, y });
    }
    fn key(&self, client: u64, down: bool, keysym: u32) {
        self.send(Cmd::Key { client, down, keysym });
    }
    fn clipboard(&self, text: String) {
        self.clip.set_text(text, "a viewer");
    }
    fn client_gone(&self, client: u64) {
        self.send(Cmd::Gone { client });
    }
}

fn input_thread(rx: &Receiver<Cmd>, mon_pos: &MonitorPos, busy: &AtomicU64) {
    // With full access, start on whichever desktop has the keyboard.
    #[cfg(windows)]
    crate::win::service::follow_input_desktop(false);
    let mut enigo = match Enigo::new(&Settings::default()) {
        Ok(e) => e,
        Err(e) => {
            error!("input injection unavailable: {e}");
            return;
        }
    };

    let mut buttons_down = Buttons::default();
    // Where the cursor was last put, and when it got there (see SETTLE).
    let mut last_pos: Option<(i32, i32)> = None;
    let mut moved_at = Instant::now();
    let mut health = Health::new();
    let mut keys = Keys::default();

    while let Ok(cmd) = rx.recv() {
        busy.store(now_ms(), Ordering::Relaxed);
        // With full access: follow the lock screen, Ctrl+Alt+Del and UAC.
        #[cfg(windows)]
        crate::win::service::follow_input_desktop(true);
        health.probe();
        let input = !matches!(cmd, Cmd::Gone { .. });
        handle(cmd, &mut enigo, mon_pos, &mut buttons_down, &mut last_pos, &mut moved_at, &mut health, &mut keys);
        if input {
            // For "who's using it": one atomic store.
            crate::usage::note_injected();
        }
        busy.store(0, Ordering::Relaxed);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle(
    cmd: Cmd,
    enigo: &mut Enigo,
    mon_pos: &MonitorPos,
    buttons_down: &mut Buttons,
    last_pos: &mut Option<(i32, i32)>,
    moved_at: &mut Instant,
    health: &mut Health,
    keys: &mut Keys,
) {
    {
        match cmd {
            Cmd::Pointer { client, buttons, x, y } => {
                // Offset by the captured monitor's virtual-desktop origin so
                // clicks land on the right monitor. enigo's Abs move only covers
                // the primary (origin 0,0); for offset monitors inject across the
                // whole virtual desktop.
                let ox = mon_pos.x.load(Ordering::Relaxed);
                let oy = mon_pos.y.load(Ordering::Relaxed);
                // Framebuffer pixels → desktop units: a Retina Mac is captured
                // at 2 pixels per point, and input is injected in points.
                let scale = mon_pos.scale();
                let tx = ox + (x as f64 / scale).round() as i32;
                let ty = oy + (y as f64 / scale).round() as i32;
                // macOS: enigo's absolute move posts a CGEvent at a point in the
                // global display space, which already spans every display —
                // negative coordinates included — so it's right for all of them.
                // (The virtual-desktop path below is Windows-only; elsewhere it
                // was a no-op, which left the mouse frozen on any non-primary
                // display and in entire-desktop mode.)
                #[cfg(target_os = "macos")]
                health.check("mouse move", enigo.move_mouse(tx, ty, Coordinate::Abs));
                // Windows: primary single display (origin 0,0, not unified) →
                // enigo's primary-relative move. Everything else (offset monitors
                // or the whole virtual desktop) → absolute virtual-desktop
                // injection.
                #[cfg(not(target_os = "macos"))]
                {
                    let unified = mon_pos.unified.load(Ordering::Relaxed);
                    if ox == 0 && oy == 0 && !unified {
                        health.check("mouse move", enigo.move_mouse(tx, ty, Coordinate::Abs));
                    } else {
                        health.check("mouse move", move_mouse_virtual(tx, ty));
                    }
                }

                if *last_pos != Some((tx, ty)) {
                    *last_pos = Some((tx, ty));
                    *moved_at = Instant::now();
                }

                let (press, release, wheel) = buttons_down.pointer(client, buttons);
                if press != 0 {
                    let since = moved_at.elapsed();
                    if since < SETTLE {
                        std::thread::sleep(SETTLE - since);
                    }
                }
                set_buttons(enigo, press, release, health);

                // Wheel: buttons 4/5 are momentary; act on the rising edge.
                if wheel & 0x08 != 0 {
                    health.check("scroll", enigo.scroll(-1, Axis::Vertical)); // wheel up
                }
                if wheel & 0x10 != 0 {
                    health.check("scroll", enigo.scroll(1, Axis::Vertical)); // wheel down
                }
            }
            Cmd::Gone { client } => {
                // A viewer that dropped mid-click, mid-drag or mid-chord would
                // otherwise leave its button or keys down on the host, turning
                // everyone's clicks and typing into Ctrl+click and Ctrl+key
                // until someone happened to press and release the same key.
                let release = buttons_down.gone(client);
                set_buttons(enigo, 0, release, health);
                for key in keys.gone(client) {
                    health.check("key", enigo.key(key, Direction::Release));
                }
            }
            Cmd::Key { client, down: true, keysym } => {
                let chord = keys.chord();
                // Ctrl+Alt+Del: a genuine Secure Attention Sequence cannot be
                // produced by synthetic key injection on Windows, so trigger it
                // explicitly via SendSAS when the Del completes the chord.
                if keysym == 0xffff && chord.ctrl && chord.alt {
                    secure_attention();
                    release_replaced(enigo, keys, health, client, keysym, Held::Typed);
                    return;
                }
                // Printable character with no Ctrl/Alt/Win held → type it
                // directly as Unicode text. Synthesizing shifted symbols
                // (parentheses, etc.) via virtual-key presses is layout-dependent
                // and was dropping them; text() inserts the exact character
                // regardless of layout, and leaves nothing held down.
                if !chord.any() {
                    if let Some(c) = printable_char(keysym) {
                        release_replaced(enigo, keys, health, client, keysym, Held::Typed);
                        health.check("typing", enigo.text(&c.to_string()));
                        return;
                    }
                }
                if let Some(key) = map_keysym(keysym) {
                    release_replaced(enigo, keys, health, client, keysym, Held::Pressed(key));
                    health.check("key", enigo.key(key, Direction::Press));
                } else {
                    warn!("unmapped keysym {:#06x}", keysym);
                }
            }
            Cmd::Key { client, down: false, keysym } => {
                // Undo exactly what the key-down did. Deciding afresh here went
                // wrong whenever a modifier changed in between: Ctrl down, C
                // down (pressed as a key), Ctrl up, C up (now "printable", so
                // ignored) left C held down on the host.
                let key = match keys.up(client, keysym) {
                    Some(Held::Pressed(key)) => Some(key),
                    Some(Held::Typed) => None,
                    // A key-up with no key-down (from before a reconnect, say):
                    // releasing a non-printable key is harmless, and frees one
                    // that was left down.
                    None if printable_char(keysym).is_none() => map_keysym(keysym),
                    None => None,
                };
                if let Some(key) = key {
                    // Another viewer holding the same key keeps it down.
                    if !keys.holds(key) {
                        health.check("key", enigo.key(key, Direction::Release));
                    }
                }
            }
        }
    }
}

/// Record that `client`'s `keysym` is down and did `now`. A key-down for a
/// key already down is an auto-repeat; if the earlier one left a key pressed
/// and this one doesn't (Ctrl was let go meanwhile, so the repeat types text),
/// release that key now, since the key-up only undoes the newest.
fn release_replaced(
    enigo: &mut Enigo,
    keys: &mut Keys,
    health: &mut Health,
    client: u64,
    keysym: u32,
    now: Held,
) {
    if let Some(Held::Pressed(was)) = keys.down(client, keysym, now) {
        if now != Held::Pressed(was) && !keys.holds(was) {
            health.check("key", enigo.key(was, Direction::Release));
        }
    }
}

/// What a key-down did on the host, so its key-up can undo exactly that.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Held {
    /// Typed as text: nothing was left down.
    Typed,
    /// Pressed as a key, which stays down until released.
    Pressed(Key),
}

/// Which modifiers are held on the host, by any viewer.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Chord {
    ctrl: bool,
    alt: bool,
    meta: bool,
}

impl Chord {
    /// A modifier is held that turns a character into a shortcut, so the
    /// character must be pressed as a key rather than typed as text.
    fn any(self) -> bool {
        self.ctrl || self.alt || self.meta
    }
}

/// The keys each client holds down, and what pressing each did. Like
/// [`Buttons`], it's per client: a viewer that leaves has its keys released,
/// and a key two viewers hold stays down until the last lets go.
#[derive(Default)]
struct Keys {
    held: HashMap<u64, HashMap<u32, Held>>,
}

impl Keys {
    /// `client` pressed `keysym`, which did `what`. Returns what that key's
    /// previous, unreleased press did (an auto-repeat).
    fn down(&mut self, client: u64, keysym: u32, what: Held) -> Option<Held> {
        self.held.entry(client).or_default().insert(keysym, what)
    }

    /// `client` let go of `keysym`. Returns what its press did, if it was
    /// down.
    fn up(&mut self, client: u64, keysym: u32) -> Option<Held> {
        let mine = self.held.get_mut(&client)?;
        let was = mine.remove(&keysym);
        if mine.is_empty() {
            self.held.remove(&client);
        }
        was
    }

    /// `client` has gone. Returns the keys to release: those it pressed that
    /// no other client holds, modifiers last.
    fn gone(&mut self, client: u64) -> Vec<Key> {
        let Some(mine) = self.held.remove(&client) else {
            return Vec::new();
        };
        let mut out: Vec<(bool, Key)> = Vec::new();
        for (sym, what) in mine {
            if let Held::Pressed(key) = what {
                if !self.holds(key) && !out.iter().any(|&(_, k)| k == key) {
                    out.push((is_modifier(sym), key));
                }
            }
        }
        out.sort_by_key(|&(m, _)| m);
        out.into_iter().map(|(_, k)| k).collect()
    }

    /// Whether any client holds `key` pressed.
    fn holds(&self, key: Key) -> bool {
        self.held
            .values()
            .any(|m| m.values().any(|&w| w == Held::Pressed(key)))
    }

    fn chord(&self) -> Chord {
        let mut c = Chord::default();
        for &sym in self.held.values().flat_map(|m| m.keys()) {
            match sym {
                0xffe3 | 0xffe4 => c.ctrl = true, // Control_L / Control_R
                0xffe9 | 0xffea => c.alt = true,  // Alt_L / Alt_R
                0xffe7 | 0xffe8 | 0xffeb | 0xffec => c.meta = true, // Meta / Super
                _ => {}
            }
        }
        c
    }
}

/// Shift, Ctrl, Caps Lock, Meta, Alt and Super, left and right.
fn is_modifier(keysym: u32) -> bool {
    (0xffe1..=0xffee).contains(&keysym)
}

/// Which mouse buttons each client holds, and so which the OS should. RFB
/// sends a client's whole button mask with every event; the presses and
/// releases come from comparing it with that client's previous one, never
/// another's, so viewers can't release each other's buttons. A button is down
/// on the host while any client holds it.
#[derive(Default)]
struct Buttons {
    masks: HashMap<u64, u8>,
    /// What the OS has been told is down (left / middle / right bits).
    held: u8,
}

impl Buttons {
    /// `client` now reports `mask`. Returns the buttons to press and release
    /// on the host, and the wheel bits that just went down.
    fn pointer(&mut self, client: u64, mask: u8) -> (u8, u8, u8) {
        let prev = self.masks.get(&client).copied().unwrap_or(0);
        let others = self.others(client);
        let press = mask & !prev & BUTTONS & !self.held;
        let release = prev & !mask & BUTTONS & !others & self.held;
        let wheel = mask & !prev & !BUTTONS;
        self.held = (self.held | press) & !release;
        if mask == 0 {
            self.masks.remove(&client);
        } else {
            self.masks.insert(client, mask);
        }
        (press, release, wheel)
    }

    /// `client` has gone. Returns the buttons to release: those it held that
    /// no other client does.
    fn gone(&mut self, client: u64) -> u8 {
        let prev = self.masks.remove(&client).unwrap_or(0);
        let release = prev & BUTTONS & !self.others(client) & self.held;
        self.held &= !release;
        release
    }

    fn others(&self, client: u64) -> u8 {
        self.masks
            .iter()
            .filter(|(&c, _)| c != client)
            .fold(0, |acc, (_, &m)| acc | m)
            & BUTTONS
    }
}

/// Press the buttons in `press` and release those in `release` (RFB mask
/// bits) on the host.
fn set_buttons(enigo: &mut Enigo, press: u8, release: u8, health: &mut Health) {
    for (bit, button) in [(0x01u8, Button::Left), (0x02, Button::Middle), (0x04, Button::Right)] {
        let dir = if press & bit != 0 {
            Direction::Press
        } else if release & bit != 0 {
            Direction::Release
        } else {
            continue;
        };
        health.check("click", enigo.button(button, dir));
    }
}

/// Move the cursor to an absolute VIRTUAL-DESKTOP coordinate (covers every
/// monitor, including those left/above the primary with negative coordinates).
/// enigo's absolute move only addresses the primary monitor, so non-primary
/// monitors need this raw injection.
#[cfg(windows)]
fn move_mouse_virtual(x: i32, y: i32) -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2);
        // Normalize to the 0..65535 absolute range over the virtual desktop.
        let nx = ((x - vx) as i64 * 65535 / (vw - 1) as i64) as i32;
        let ny = ((y - vy) as i64 * 65535 / (vh - 1) as i64) as i32;
        let mut inp: INPUT = std::mem::zeroed();
        inp.r#type = INPUT_MOUSE;
        inp.Anonymous.mi = MOUSEINPUT {
            dx: nx,
            dy: ny,
            mouseData: 0,
            dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            time: 0,
            dwExtraInfo: 0,
        };
        if SendInput(1, &inp, std::mem::size_of::<INPUT>() as i32) == 1 {
            Ok(())
        } else {
            Err(format!("SendInput refused it: {}", std::io::Error::last_os_error()))
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn move_mouse_virtual(_x: i32, _y: i32) -> Result<(), String> {
    Ok(())
}

/// What's stopping injected input reaching the host right now, if anything
/// can be seen: a secure desktop (the lock screen, a UAC prompt, the
/// Ctrl+Alt+Del screen), or a window in front that runs as administrator,
/// which Windows won't let a program that doesn't inject into.
#[cfg(windows)]
pub(crate) fn blocker() -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_READOBJECTS, UOI_NAME,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    unsafe {
        // With full access the server follows the secure desktop, and runs as
        // the system, so neither it nor an administrator's window stops input.
        if crate::win::service::under_service() {
            return None;
        }
        let desk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desk == 0 {
            return Some(
                "the host is on a secure screen (locked, a UAC prompt, or Ctrl+Alt+Del), which \
                 takes no injected input; it's dismissed at the host, or with full access (the \
                 CollabVNC Server icon in the notification area)"
                    .into(),
            );
        }
        let mut name = [0u16; 64];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            desk as HANDLE,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            (name.len() * 2) as u32,
            &mut needed,
        );
        CloseDesktop(desk);
        if ok != 0 {
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let name = String::from_utf16_lossy(&name[..len]);
            if !name.eq_ignore_ascii_case("Default") {
                return Some(format!(
                    "the host is on the \"{name}\" desktop (locked, or a UAC prompt), which takes no \
                     injected input"
                ));
            }
        }

        let hwnd = GetForegroundWindow();
        if hwnd == 0 {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc == 0 {
            return Some(format!(
                "the window in front (process {pid}) can't be inspected, so it most likely runs as \
                 administrator; Windows refuses input into it unless the server runs as administrator too"
            ));
        }
        let mut path = [0u16; 512];
        let mut plen = path.len() as u32;
        let exe = if QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut plen) != 0 {
            let full = String::from_utf16_lossy(&path[..plen as usize]);
            full.rsplit('\\').next().unwrap_or(&full).to_string()
        } else {
            format!("process {pid}")
        };
        let mut token: HANDLE = 0;
        let elevated = if OpenProcessToken(proc, TOKEN_QUERY, &mut token) != 0 {
            let mut el = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut ret = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                (&mut el as *mut TOKEN_ELEVATION).cast(),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret,
            );
            CloseHandle(token);
            ok != 0 && el.TokenIsElevated != 0
        } else {
            // Our token can't read an elevated process's token.
            true
        };
        CloseHandle(proc);
        if elevated && !server_elevated() {
            return Some(format!(
                "the window in front ({exe}) runs as administrator, and Windows refuses input into it \
                 from a program that doesn't; switch to another window at the host, or run the server \
                 as administrator"
            ));
        }
        None
    }
}

/// Whether this server runs as administrator (then elevated windows take its
/// input).
#[cfg(windows)]
fn server_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut token: HANDLE = 0;
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut el = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut el as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        );
        CloseHandle(token);
        ok != 0 && el.TokenIsElevated != 0
    })
}

#[cfg(not(windows))]
pub(crate) fn blocker() -> Option<String> {
    None
}

/// Generate a software Secure Attention Sequence (the real Ctrl+Alt+Del) on the
/// host. Plain key injection can't do this on Windows — the SAS is reserved by
/// the OS — and `SendSAS` works only from a service. With full access the
/// CollabVNC service presses it for us (see `win::service`); without, the
/// screen can't be shown.
#[cfg(windows)]
fn secure_attention() {
    if crate::win::service::request_sas() {
        tracing::info!("Ctrl+Alt+Del: asked the CollabVNC service to press it");
        return;
    }
    tracing::warn!(
        "Ctrl+Alt+Del needs full access (the CollabVNC Server icon in the notification area → Full \
         access); trying without it, which Windows usually ignores"
    );
    secure_attention_direct();
}

#[cfg(windows)]
fn secure_attention_direct() {
    #[link(name = "sas")]
    extern "system" {
        fn SendSAS(as_user: i32);
    }
    // Returns nothing, and does nothing unless this process may (see above).
    unsafe { SendSAS(1) }; // 1 = generate in the current (interactive) user's session
}

#[cfg(not(windows))]
fn secure_attention() {}

/// The character for a directly-typeable keysym (Latin-1 printable range).
fn printable_char(keysym: u32) -> Option<char> {
    if (0x20..=0x7e).contains(&keysym) || (0xa0..=0xff).contains(&keysym) {
        char::from_u32(keysym)
    } else {
        None
    }
}

/// Map an X11 keysym to an `enigo` key.
fn map_keysym(keysym: u32) -> Option<Key> {
    // Latin-1 printable range maps 1:1 to Unicode codepoints.
    if (0x20..=0x7e).contains(&keysym) || (0xa0..=0xff).contains(&keysym) {
        return char::from_u32(keysym).map(Key::Unicode);
    }

    Some(match keysym {
        0xff08 => Key::Backspace,
        0xff09 => Key::Tab,
        0xff0d | 0xff8d => Key::Return, // Return / KP_Enter
        0xff1b => Key::Escape,
        0xffff => Key::Delete,
        // Macs have no Insert key, so enigo doesn't define one there; an Insert
        // from a client falls through to "unmapped" on a macOS host.
        #[cfg(not(target_os = "macos"))]
        0xff63 => Key::Insert,
        0xff50 => Key::Home,
        0xff57 => Key::End,
        0xff55 => Key::PageUp,
        0xff56 => Key::PageDown,
        0xff51 => Key::LeftArrow,
        0xff52 => Key::UpArrow,
        0xff53 => Key::RightArrow,
        0xff54 => Key::DownArrow,
        0xffe1 | 0xffe2 => Key::Shift,
        0xffe3 | 0xffe4 => Key::Control,
        0xffe9 | 0xffea => Key::Alt,
        0xffe5 => Key::CapsLock,
        0xffe7 | 0xffe8 | 0xffeb | 0xffec => Key::Meta,
        0xffbe => Key::F1,
        0xffbf => Key::F2,
        0xffc0 => Key::F3,
        0xffc1 => Key::F4,
        0xffc2 => Key::F5,
        0xffc3 => Key::F6,
        0xffc4 => Key::F7,
        0xffc5 => Key::F8,
        0xffc6 => Key::F9,
        0xffc7 => Key::F10,
        0xffc8 => Key::F11,
        0xffc9 => Key::F12,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{Buttons, Chord, Held, Keys};
    use enigo::Key;

    const LEFT: u8 = 0x01;
    const CTRL: u32 = 0xffe3;
    const RIGHT: u8 = 0x04;

    #[test]
    fn a_click_presses_then_releases() {
        let mut b = Buttons::default();
        assert_eq!(b.pointer(1, 0), (0, 0, 0)); // a move
        assert_eq!(b.pointer(1, LEFT), (LEFT, 0, 0));
        assert_eq!(b.pointer(1, LEFT), (0, 0, 0)); // a drag
        assert_eq!(b.pointer(1, 0), (0, LEFT, 0));
    }

    #[test]
    fn another_viewer_moving_keeps_a_button_down() {
        let mut b = Buttons::default();
        b.pointer(1, LEFT);
        // Viewer 2 moves with no buttons: viewer 1's drag carries on.
        assert_eq!(b.pointer(2, 0), (0, 0, 0));
        assert_eq!(b.pointer(1, 0), (0, LEFT, 0));
    }

    #[test]
    fn a_shared_button_is_released_by_the_last_holder() {
        let mut b = Buttons::default();
        assert_eq!(b.pointer(1, LEFT), (LEFT, 0, 0));
        assert_eq!(b.pointer(2, LEFT), (0, 0, 0)); // already down
        assert_eq!(b.pointer(1, 0), (0, 0, 0)); // viewer 2 still holds it
        assert_eq!(b.pointer(2, 0), (0, LEFT, 0));
    }

    #[test]
    fn a_viewer_leaving_releases_what_it_held() {
        let mut b = Buttons::default();
        b.pointer(1, LEFT | RIGHT);
        b.pointer(2, RIGHT);
        assert_eq!(b.gone(1), LEFT); // right is still viewer 2's
        assert_eq!(b.gone(2), RIGHT);
        assert_eq!(b.gone(3), 0);
        // Nothing left held: the next click presses again.
        assert_eq!(b.pointer(1, LEFT), (LEFT, 0, 0));
    }

    #[test]
    fn a_key_up_undoes_what_its_key_down_did() {
        let mut k = Keys::default();
        let c = Key::Unicode('c');
        k.down(1, CTRL, Held::Pressed(Key::Control));
        assert!(k.chord().ctrl);
        k.down(1, 0x63, Held::Pressed(c));
        // Ctrl comes up first: C is still pressed, and its key-up says so.
        assert_eq!(k.up(1, CTRL), Some(Held::Pressed(Key::Control)));
        assert!(!k.chord().ctrl);
        assert_eq!(k.up(1, 0x63), Some(Held::Pressed(c)));
        assert!(!k.holds(c));
        assert_eq!(k.up(1, 0x63), None);
    }

    #[test]
    fn a_viewer_leaving_releases_its_keys_modifiers_last() {
        let mut k = Keys::default();
        let a = Key::Unicode('a');
        k.down(1, CTRL, Held::Pressed(Key::Control));
        k.down(1, 0x61, Held::Pressed(a));
        k.down(1, 0x62, Held::Typed);
        assert_eq!(k.gone(1), vec![a, Key::Control]);
        assert_eq!(k.chord(), Chord::default());
        assert_eq!(k.gone(1), vec![]);
    }

    #[test]
    fn a_key_two_viewers_hold_stays_down_for_the_other() {
        let mut k = Keys::default();
        k.down(1, CTRL, Held::Pressed(Key::Control));
        k.down(2, CTRL, Held::Pressed(Key::Control));
        assert_eq!(k.gone(1), vec![]); // viewer 2 still holds Ctrl
        assert!(k.chord().ctrl);
        assert_eq!(k.up(2, CTRL), Some(Held::Pressed(Key::Control)));
        assert!(!k.holds(Key::Control));
    }

    #[test]
    fn an_auto_repeat_reports_the_press_it_replaces() {
        let mut k = Keys::default();
        let c = Key::Unicode('c');
        assert_eq!(k.down(1, 0x63, Held::Pressed(c)), None);
        assert_eq!(k.down(1, 0x63, Held::Typed), Some(Held::Pressed(c)));
        assert!(!k.holds(c));
    }

    #[test]
    fn the_wheel_acts_on_its_rising_edge() {
        let mut b = Buttons::default();
        assert_eq!(b.pointer(1, 0x08), (0, 0, 0x08));
        assert_eq!(b.pointer(1, 0x08), (0, 0, 0));
        assert_eq!(b.pointer(1, 0), (0, 0, 0));
        assert_eq!(b.pointer(1, 0x10), (0, 0, 0x10));
    }
}
