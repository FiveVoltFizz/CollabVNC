//! OS input injection.
//!
//! Decoded RFB pointer/key events are forwarded to a dedicated thread that
//! drives `enigo` (cross-platform mouse/keyboard synthesis). A thread is used
//! because `enigo` calls are blocking and platform handles are not `Send`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use collabvnc_vnc::InputSink;
use enigo::{
    Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings,
};
use tracing::{error, warn};

use crate::clipboard::ClipboardBridge;
use crate::MonitorPos;

enum Cmd {
    Pointer { buttons: u8, x: u16, y: u16 },
    Key { down: bool, keysym: u32 },
}

/// [`InputSink`] backed by `enigo` (+ clipboard via the [`ClipboardBridge`]).
pub struct EnigoInput {
    tx: std::sync::mpsc::Sender<Cmd>,
    clip: Arc<ClipboardBridge>,
}

impl EnigoInput {
    pub fn spawn(clip: Arc<ClipboardBridge>, mon_pos: Arc<MonitorPos>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<Cmd>();
        std::thread::spawn(move || input_thread(rx, mon_pos));
        Self { tx, clip }
    }
}

impl InputSink for EnigoInput {
    fn pointer(&self, buttons: u8, x: u16, y: u16) {
        let _ = self.tx.send(Cmd::Pointer { buttons, x, y });
    }
    fn key(&self, down: bool, keysym: u32) {
        let _ = self.tx.send(Cmd::Key { down, keysym });
    }
    fn clipboard(&self, text: String) {
        self.clip.set(text);
    }
}

fn input_thread(rx: std::sync::mpsc::Receiver<Cmd>, mon_pos: Arc<MonitorPos>) {
    let mut enigo = match Enigo::new(&Settings::default()) {
        Ok(e) => e,
        Err(e) => {
            error!("input injection unavailable: {e}");
            return;
        }
    };

    // RFB sends an absolute button mask each event; derive press/release edges.
    let mut prev: u8 = 0;
    // Track held Ctrl/Alt so we can detect a Ctrl+Alt+Del chord (which can't be
    // synthesized as a real Secure Attention Sequence — see secure_attention).
    let mut ctrl_down = false;
    let mut alt_down = false;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Pointer { buttons, x, y } => {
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
                let _ = enigo.move_mouse(tx, ty, Coordinate::Abs);
                // Windows: primary single display (origin 0,0, not unified) →
                // enigo's primary-relative move. Everything else (offset monitors
                // or the whole virtual desktop) → absolute virtual-desktop
                // injection.
                #[cfg(not(target_os = "macos"))]
                {
                    let unified = mon_pos.unified.load(Ordering::Relaxed);
                    if ox == 0 && oy == 0 && !unified {
                        let _ = enigo.move_mouse(tx, ty, Coordinate::Abs);
                    } else {
                        move_mouse_virtual(tx, ty);
                    }
                }

                // If a button is being newly pressed, let the move settle first
                // so the click lands on the freshly-positioned target. Without
                // this, a touch tap can press before the OS has processed the
                // move (the target window hasn't seen the cursor yet), which
                // made taps require two presses to register.
                let pressing = (buttons & !prev) & 0x07 != 0;
                if pressing {
                    std::thread::sleep(std::time::Duration::from_millis(12));
                }

                for (bit, button) in [
                    (0x01u8, Button::Left),
                    (0x02, Button::Middle),
                    (0x04, Button::Right),
                ] {
                    let was = prev & bit != 0;
                    let now = buttons & bit != 0;
                    if now && !was {
                        let _ = enigo.button(button, Direction::Press);
                    } else if !now && was {
                        let _ = enigo.button(button, Direction::Release);
                    }
                }

                // Wheel: buttons 4/5 are momentary; act on the rising edge.
                if buttons & 0x08 != 0 && prev & 0x08 == 0 {
                    let _ = enigo.scroll(-1, Axis::Vertical); // wheel up
                }
                if buttons & 0x10 != 0 && prev & 0x10 == 0 {
                    let _ = enigo.scroll(1, Axis::Vertical); // wheel down
                }

                prev = buttons;
            }
            Cmd::Key { down, keysym } => {
                match keysym {
                    0xffe3 | 0xffe4 => ctrl_down = down, // Control_L / Control_R
                    0xffe9 | 0xffea => alt_down = down,  // Alt_L / Alt_R
                    _ => {}
                }
                // Ctrl+Alt+Del: a genuine Secure Attention Sequence cannot be
                // produced by synthetic key injection on Windows, so trigger it
                // explicitly via SendSAS when the Del completes the chord.
                if down && keysym == 0xffff && ctrl_down && alt_down {
                    secure_attention();
                    continue;
                }
                // Printable character with no Ctrl/Alt held → type it directly as
                // Unicode text. Synthesizing shifted symbols (parentheses, etc.)
                // via virtual-key presses is layout-dependent and was dropping
                // them; text() inserts the exact character regardless of layout.
                if !ctrl_down && !alt_down {
                    if let Some(c) = printable_char(keysym) {
                        if down {
                            let _ = enigo.text(&c.to_string());
                        }
                        continue; // the matching key-up is a no-op
                    }
                }
                if let Some(key) = map_keysym(keysym) {
                    let dir = if down {
                        Direction::Press
                    } else {
                        Direction::Release
                    };
                    let _ = enigo.key(key, dir);
                } else {
                    warn!("unmapped keysym {:#06x}", keysym);
                }
            }
        }
    }
}

/// Move the cursor to an absolute VIRTUAL-DESKTOP coordinate (covers every
/// monitor, including those left/above the primary with negative coordinates).
/// enigo's absolute move only addresses the primary monitor, so non-primary
/// monitors need this raw injection.
#[cfg(windows)]
fn move_mouse_virtual(x: i32, y: i32) {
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
        SendInput(1, &inp, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn move_mouse_virtual(_x: i32, _y: i32) {}

/// Generate a software Secure Attention Sequence (the real Ctrl+Alt+Del) on the
/// host. Plain key injection can't do this on Windows — the SAS is reserved by
/// the OS — so we call `SendSAS` from sas.dll. For this to work when the server
/// is NOT running as LocalSystem, the machine's group policy
/// `SoftwareSASGeneration` must permit software-generated SAS
/// (Computer Config → Admin Templates → Windows Components → Windows Logon
/// Options → "Disable or enable software Secure Attention Sequence" → enable for
/// "Services and Ease of Access applications"); otherwise the call is ignored.
#[cfg(windows)]
fn secure_attention() {
    #[link(name = "sas")]
    extern "system" {
        fn SendSAS(as_user: i32);
    }
    // SendSAS returns void and fails SILENTLY if the SoftwareSASGeneration
    // policy doesn't permit it, so log that we tried — if you see this line but
    // the secure screen doesn't appear, it's the Windows policy, not our code.
    tracing::info!(
        "Ctrl+Alt+Del chord received → calling SendSAS (needs SoftwareSASGeneration \
         policy = 'Services and Ease of Access applications', or run as LocalSystem)"
    );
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
