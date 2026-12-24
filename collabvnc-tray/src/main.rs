//! The CollabVNC Server icon: in the menu bar on macOS, in the notification
//! area on Windows. It starts the server, switches sharing on and off, and on
//! Windows turns full access (the lock screen and Ctrl+Alt+Del, through a
//! service) on and off.
//!
//!   collabvnc-tray [server arguments…]
//!
//! Arguments go to the server as they are. Without `--data-dir` it uses the
//! installers' folder. See `ctl.rs` for what it keeps there.

// No console window on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod ctl;
mod icon;

#[cfg(any(target_os = "macos", windows))]
mod app;
#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod os;
#[cfg(windows)]
#[path = "win.rs"]
mod os;
#[cfg(windows)]
use os as win;

#[cfg(any(target_os = "macos", windows))]
fn main() {
    let ctl = match ctl::Ctl::new() {
        Ok(c) => c,
        // Already running: the icon is there already.
        Err(e) if e.to_string() == "already running" => return,
        Err(e) => {
            os::alert("CollabVNC Server can't start", &format!("{e:#}"));
            std::process::exit(1);
        }
    };
    if let Err(e) = os::run(ctl) {
        os::alert("CollabVNC Server stopped", &format!("{e:#}"));
        std::process::exit(1);
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn main() {
    eprintln!("The CollabVNC Server icon is for macOS and Windows; run collabvnc-server directly here.");
    std::process::exit(2);
}
