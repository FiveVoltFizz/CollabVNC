//! macOS: a menu-bar-only app (no Dock icon) on AppKit's run loop. Dialogs go
//! through `osascript`, which keeps this free of window code.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

use crate::ctl::Ctl;

const AGENT: &str = "com.collabvnc.server-tray";

pub fn run(ctl: Ctl) -> Result<()> {
    let mtm = MainThreadMarker::new().context("not on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    crate::app::start(ctl)?;
    // Once a second, on the main queue (where the menu lives).
    std::thread::spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        dispatch2::DispatchQueue::main().exec_async(crate::app::tick);
    });
    app.run();
    Ok(())
}

pub fn quit() {
    // AppKit's terminate doesn't return, and the server is already stopped.
    std::process::exit(0);
}

fn osascript(script: &str) -> Option<String> {
    let out = Command::new("osascript").arg("-e").arg(script).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string())
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Ask for a new password, twice. None if cancelled.
pub fn ask_password() -> Option<String> {
    let ask = |prompt: &str| {
        osascript(&format!(
            "text returned of (display dialog {} default answer \"\" with hidden answer \
             with title \"CollabVNC Server\" buttons {{\"Cancel\", \"OK\"}} default button \"OK\")",
            quoted(prompt)
        ))
    };
    loop {
        let a = ask("This server is set up to require a password. Choose it now: everyone connecting is asked for it, once per connection.")?;
        if a.is_empty() {
            continue;
        }
        let b = ask("Type the password again.")?;
        if a == b {
            return Some(a);
        }
        alert("The passwords are different", "Try again.");
    }
}

pub fn alert(title: &str, message: &str) {
    osascript(&format!(
        "display alert {} message {} as warning buttons {{\"OK\"}} default button \"OK\"",
        quoted(title),
        quoted(message)
    ));
}

pub fn notify(title: &str, message: &str) {
    osascript(&format!("display notification {} with title {}", quoted(message), quoted(title)));
}

pub fn copy_text(s: &str) {
    use std::io::Write;
    if let Ok(mut c) = Command::new("pbcopy").stdin(std::process::Stdio::piped()).spawn() {
        if let Some(i) = c.stdin.as_mut() {
            let _ = i.write_all(s.as_bytes());
        }
        let _ = c.wait();
    }
}

pub fn open_url(url: &str) {
    let _ = Command::new("open").arg(url).status();
}

pub fn open_file(p: &Path) {
    // Console follows the log as it grows.
    let _ = Command::new("open").arg("-a").arg("Console").arg(p).status();
}

// ---- Permissions ----
//
// macOS gives the server's Screen Recording and Accessibility to this app,
// which started it, so this app's own answer is the server's.

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const std::ffi::c_void) -> u8;
    static kAXTrustedCheckOptionPrompt: *const std::ffi::c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: *const std::ffi::c_void;
    static kCFTypeDictionaryKeyCallBacks: std::ffi::c_void;
    static kCFTypeDictionaryValueCallBacks: std::ffi::c_void;
    fn CFDictionaryCreate(
        allocator: *const std::ffi::c_void,
        keys: *const *const std::ffi::c_void,
        values: *const *const std::ffi::c_void,
        count: isize,
        key_callbacks: *const std::ffi::c_void,
        value_callbacks: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
    fn CFRelease(cf: *const std::ffi::c_void);
}

/// What the server can't do yet: "Screen Recording", "Accessibility".
pub fn missing_permissions() -> Vec<&'static str> {
    let mut m = Vec::new();
    if !unsafe { CGPreflightScreenCaptureAccess() } {
        m.push("Screen Recording");
    }
    if unsafe { AXIsProcessTrusted() } == 0 {
        m.push("Accessibility");
    }
    m
}

/// Ask for `what`: macOS's own prompt, which also lists this app in
/// System Settings, then that page of System Settings to switch it on.
pub fn request_permission(what: &str) {
    let pane = if what == "Screen Recording" {
        unsafe { CGRequestScreenCaptureAccess() };
        "Privacy_ScreenCapture"
    } else {
        unsafe {
            let keys = [kAXTrustedCheckOptionPrompt];
            let values = [kCFBooleanTrue];
            let opts = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            AXIsProcessTrustedWithOptions(opts);
            if !opts.is_null() {
                CFRelease(opts);
            }
        }
        "Privacy_Accessibility"
    };
    open_url(&format!("x-apple.systempreferences:com.apple.preference.security?{pane}"));
}

pub fn host_name() -> Option<String> {
    let out = Command::new("scutil").args(["--get", "LocalHostName"]).output().ok()?;
    let n = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!n.is_empty()).then(|| format!("{n}.local"))
}

fn agent_plist() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join("Library/LaunchAgents").join(format!("{AGENT}.plist")))
}

/// "Open at sign-in": a launch agent that starts this app.
pub fn login_item() -> bool {
    agent_plist().is_some_and(|p| p.exists())
}

pub fn set_login_item(on: bool, ctl: &Ctl) -> Result<()> {
    let plist = agent_plist().context("no home folder")?;
    if !on {
        if plist.exists() {
            std::fs::remove_file(&plist)?;
        }
        return Ok(());
    }
    let me = std::env::current_exe()?;
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let mut args = format!("        <string>{}</string>\n", esc(&me.to_string_lossy()));
    // Arguments only when it was started with some (an installed copy reads
    // the installer's options itself).
    if std::env::args().len() > 1 {
        for a in &ctl.args {
            args.push_str(&format!("        <string>{}</string>\n", esc(a)));
        }
    }
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n    <key>Label</key>\n    <string>{AGENT}</string>\n\
    <key>ProgramArguments</key>\n    <array>\n{args}    </array>\n\
    <key>RunAtLoad</key>\n    <true/>\n    <key>ProcessType</key>\n    <string>Interactive</string>\n\
</dict>\n</plist>\n"
    );
    std::fs::create_dir_all(plist.parent().unwrap())?;
    std::fs::write(&plist, body)?;
    Ok(())
}
