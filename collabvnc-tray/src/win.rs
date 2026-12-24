//! Windows: the notification-area icon on a plain message loop, and the
//! system bits: UAC for full access, the Run key for "Open at sign-in",
//! message boxes.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use anyhow::{bail, Result};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, WAIT_OBJECT_0};
use windows_sys::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MessageBoxW, PostQuitMessage, SetTimer, TranslateMessage, IDOK, MB_ICONINFORMATION,
    MB_ICONWARNING, MB_OK, MB_OKCANCEL, MB_SETFOREGROUND, MSG, SW_HIDE, SW_SHOWNORMAL, WM_TIMER,
};

use crate::ctl::Ctl;

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "CollabVNC Server";
const SERVICE: &str = "CollabVNCServer";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn run(ctl: Ctl) -> Result<()> {
    crate::app::start(ctl)?;
    unsafe {
        SetTimer(std::ptr::null_mut(), 0, 1000, None);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.message == WM_TIMER && msg.hwnd.is_null() {
                crate::app::tick();
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

pub fn quit() {
    unsafe { PostQuitMessage(0) };
}

fn message_box(title: &str, text: &str, flags: u32) -> i32 {
    let (t, m) = (wide(title), wide(text));
    unsafe { MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), flags | MB_SETFOREGROUND) }
}

pub fn alert(title: &str, message: &str) {
    message_box(title, message, MB_OK | MB_ICONWARNING);
}

pub fn notify(title: &str, message: &str) {
    message_box(title, message, MB_OK | MB_ICONINFORMATION);
}

/// Explain full access before Windows asks for permission.
pub fn confirm_full_access() -> bool {
    message_box(
        "Full access",
        "Full access lets viewers use the lock screen, Ctrl+Alt+Del, the sign-in screen and \
         administrator (UAC) prompts. It runs the server as a Windows service, with full rights on \
         this computer: so do commands, terminals and file transfer, where they're allowed.\n\n\
         Windows will ask for permission next.",
        MB_OKCANCEL | MB_ICONINFORMATION,
    ) == IDOK
}

pub fn ask_password() -> Option<String> {
    None // the Windows installer sets it
}

pub fn copy_text(s: &str) {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    if let Ok(mut c) = std::process::Command::new("clip")
        .stdin(std::process::Stdio::piped())
        .creation_flags(0x0800_0000)
        .spawn()
    {
        if let Some(i) = c.stdin.as_mut() {
            let _ = i.write_all(s.as_bytes());
        }
        let _ = c.wait();
    }
}

fn shell_open(target: &str, params: Option<&str>) {
    let (verb, file) = (wide("open"), wide(target));
    let params = params.map(wide);
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn open_url(url: &str) {
    shell_open(url, None);
}

pub fn open_file(p: &Path) {
    shell_open("notepad.exe", Some(&quote(&p.to_string_lossy())));
}

/// Windows asks for nothing of the kind.
pub fn missing_permissions() -> Vec<&'static str> {
    Vec::new()
}

pub fn request_permission(_what: &str) {}

pub fn host_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

/// Quote one argument for a Windows command line.
fn quote(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

fn run_key_value() -> Option<String> {
    let (key, name) = (wide(RUN_KEY), wide(RUN_VALUE));
    let mut buf = vec![0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if r != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// "Open at sign-in": the Run key (the installer writes the same value).
pub fn login_item() -> bool {
    run_key_value().is_some()
}

pub fn set_login_item(on: bool, ctl: &Ctl) -> Result<()> {
    let (key, name) = (wide(RUN_KEY), wide(RUN_VALUE));
    let r = if on {
        let mut cmd = quote(&std::env::current_exe()?.to_string_lossy());
        for a in &ctl.args {
            cmd.push(' ');
            cmd.push_str(&quote(a));
        }
        let v = wide(&cmd);
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32)
        }
    } else {
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        if r == 2 { 0 } else { r } // ERROR_FILE_NOT_FOUND: already off
    };
    if r != 0 {
        bail!("the Run key couldn't be changed (error {r})");
    }
    Ok(())
}

/// Whether the full-access service is installed (anyone may ask).
pub fn service_installed() -> bool {
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS,
    };
    let name = wide(SERVICE);
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return false;
        }
        let svc = OpenServiceW(scm, name.as_ptr(), SERVICE_QUERY_STATUS);
        let there = !svc.is_null();
        if there {
            CloseServiceHandle(svc);
        }
        CloseServiceHandle(scm);
        there
    }
}

/// Run the server with `params` as administrator (Windows asks, with UAC),
/// on another thread; the result comes back on the channel. A cancelled
/// prompt comes back as an empty error.
pub fn run_elevated(server: PathBuf, params: Vec<String>) -> mpsc::Receiver<Result<(), String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
        let line = params.iter().map(|p| quote(p)).collect::<Vec<_>>().join(" ");
        let (verb, file, args) = (wide("runas"), wide(&server.to_string_lossy()), wide(&line));
        let result = unsafe {
            CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
            info.lpVerb = verb.as_ptr();
            info.lpFile = file.as_ptr();
            info.lpParameters = args.as_ptr();
            info.nShow = SW_HIDE;
            if ShellExecuteExW(&mut info) == 0 {
                let e = GetLastError();
                if e == 1223 {
                    Err(String::new()) // ERROR_CANCELLED: the person said no
                } else {
                    Err(format!("Windows didn't run it (error {e})"))
                }
            } else if info.hProcess.is_null() {
                Err("Windows didn't run it".into())
            } else {
                let mut code = 1u32;
                if WaitForSingleObject(info.hProcess, INFINITE) == WAIT_OBJECT_0 {
                    GetExitCodeProcess(info.hProcess, &mut code);
                }
                CloseHandle(info.hProcess);
                if code == 0 {
                    Ok(())
                } else {
                    Err(format!("full access couldn't be changed (exit code {code})"))
                }
            }
        };
        let _ = tx.send(result);
    });
    rx
}
