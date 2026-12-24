//! Full access on Windows: the server as a Windows service.
//!
//! A program started by the user can't see or control Windows' secure desktop
//! (the lock screen, the Ctrl+Alt+Del screen, UAC prompts), and Windows takes
//! a software Ctrl+Alt+Del only from a service. So with full access:
//!
//!   service   `collabvnc-server --service <args>`, run by the Service Control
//!             Manager as LocalSystem in session 0. It shows nothing itself: it
//!             starts the server below in whichever session owns the screen,
//!             starts it again if it stops or the session changes, and presses
//!             Ctrl+Alt+Del (`SendSAS`) when the server asks.
//!   server    `collabvnc-server <args>`, started by the service as LocalSystem
//!             in the console session. It follows the input desktop (Default ↔
//!             Winlogon) on its capture and input threads, so viewers see and
//!             use the lock screen and UAC prompts too.
//!
//! The service follows the tray's switch through files in the data folder:
//! `sharing-off` (or `sharing-paused`) there means no server runs. What it
//! writes itself, the server's log and `service-state.txt` (what it's doing,
//! for the tray to show), go to `%ProgramData%\CollabVNC`, out of the user's
//! reach.
//!
//! `--install-service <args>` and `--uninstall-service` (both need
//! administrator rights; the tray and the installer ask with UAC) add and
//! remove it. Installing copies this program to `%ProgramFiles%\CollabVNC`
//! and runs that copy: a program running as the system mustn't be one the
//! user (or anything running as the user) could replace. It also lets
//! services generate Ctrl+Alt+Del (the `SoftwareSASGeneration` policy).

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, SetHandleInformation, BOOL, ERROR_SERVICE_ALREADY_RUNNING,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, ERROR_SERVICE_NOT_ACTIVE, HANDLE,
    HANDLE_FLAG_INHERIT, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::SC_HANDLE;
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenEventW, OpenProcessToken, SetEvent, TerminateProcess,
    WaitForMultipleObjects, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, EVENT_MODIFY_STATE,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

/// The service's name, for `sc` and the Services console.
pub const NAME: &str = "CollabVNCServer";
const DISPLAY: &str = "CollabVNC Server";
const DESCRIPTION: &str = "Shares this computer's screen with CollabVNC, including the lock screen \
     and Ctrl+Alt+Del. Started and stopped from the CollabVNC Server icon in the notification area.";
/// The server sets it to ask the service for Ctrl+Alt+Del.
const SAS_EVENT: &str = "Global\\CollabVNC-SAS";
/// Set in the service's environment, so the server it starts inherits it.
const CHILD_ENV: &str = "COLLABVNC_UNDER_SERVICE";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Quote one argument for a Windows command line.
pub fn quote(a: &str) -> String {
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

fn command_line(exe: &std::path::Path, args: &[String]) -> String {
    let mut s = quote(&exe.to_string_lossy());
    for a in args {
        s.push(' ');
        s.push_str(&quote(a));
    }
    s
}

/// Where the service's copy of the server lives (administrators only).
fn program_dir() -> PathBuf {
    std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Program Files")).join("CollabVNC")
}

/// Where the service writes its state and the server's log (readable by all,
/// written by the system). The tray reads them from here too.
fn state_dir() -> PathBuf {
    std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\ProgramData")).join("CollabVNC")
}

/// The data folder in a server argument list (the service needs one: its own
/// would be under the system profile).
fn data_dir(args: &[String]) -> Option<PathBuf> {
    args.iter().position(|a| a == "--data-dir").and_then(|i| args.get(i + 1)).map(PathBuf::from)
}

// ---------------------------------------------------------------------------
// In the server the service started
// ---------------------------------------------------------------------------

/// Whether this server was started by the service (and so runs as
/// LocalSystem and should follow the secure desktop).
pub fn under_service() -> bool {
    static UNDER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *UNDER.get_or_init(|| std::env::var(CHILD_ENV).as_deref() == Ok("1"))
}

/// Ask the service for Ctrl+Alt+Del. False when there's no service to ask.
pub fn request_sas() -> bool {
    let name = wide(SAS_EVENT);
    unsafe {
        let ev = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if ev == 0 {
            return false;
        }
        let ok = SetEvent(ev) != 0;
        CloseHandle(ev);
        ok
    }
}

thread_local! {
    /// This thread's desktop when it last followed the input desktop, and
    /// when it last looked.
    static DESK: std::cell::Cell<(isize, Option<Instant>)> = const { std::cell::Cell::new((0, None)) };
}

/// Put this thread on the desktop that has the screen and keyboard now
/// (Default, or Winlogon for the lock screen, Ctrl+Alt+Del and UAC). Only
/// under the service: elsewhere Windows doesn't allow it. With `throttle`,
/// looks at most every 200 ms. True if the thread moved.
pub fn follow_input_desktop(throttle: bool) -> bool {
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
        UOI_NAME,
    };
    if !under_service() {
        return false;
    }
    let (current, looked) = DESK.with(|d| d.get());
    if throttle && looked.is_some_and(|t| t.elapsed() < Duration::from_millis(200)) {
        return false;
    }
    unsafe {
        // GENERIC_ALL: reading the screen, and sending input to it.
        let desk = OpenInputDesktop(0, 0, 0x1000_0000 as DESKTOP_ACCESS_FLAGS);
        if desk == 0 {
            DESK.with(|d| d.set((current, Some(Instant::now()))));
            return false;
        }
        let name_of = |h: isize| -> String {
            let mut name = [0u16; 64];
            let mut needed = 0u32;
            if GetUserObjectInformationW(h as HANDLE, UOI_NAME, name.as_mut_ptr().cast(), 128, &mut needed) == 0 {
                return String::new();
            }
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            String::from_utf16_lossy(&name[..len])
        };
        if current != 0 && name_of(current) == name_of(desk) {
            CloseDesktop(desk);
            DESK.with(|d| d.set((current, Some(Instant::now()))));
            return false;
        }
        if SetThreadDesktop(desk) == 0 {
            CloseDesktop(desk);
            DESK.with(|d| d.set((current, Some(Instant::now()))));
            return false;
        }
        if current != 0 {
            CloseDesktop(current);
        }
        DESK.with(|d| d.set((desk, Some(Instant::now()))));
        tracing::info!("now on the \"{}\" desktop", name_of(desk));
        true
    }
}

// ---------------------------------------------------------------------------
// Installing and removing
// ---------------------------------------------------------------------------

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { CloseServiceHandle(self.0) };
        }
    }
}

fn last_error() -> std::io::Error {
    std::io::Error::last_os_error()
}

/// The name of the person at the computer: under the service the
/// environment's USERNAME is the computer's own account ("PC$"), so ask
/// Windows who is signed in to the console session.
pub fn local_user_name() -> Option<String> {
    if !under_service() {
        return std::env::var("USERNAME").ok();
    }
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSUserName,
    };
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        if session == u32::MAX {
            return None;
        }
        let mut buf: *mut u16 = std::ptr::null_mut();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(0, session, WTSUserName, &mut buf, &mut bytes) == 0 || buf.is_null() {
            return None;
        }
        let len = (0..bytes as usize / 2).take_while(|&i| *buf.add(i) != 0).count();
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(buf, len));
        WTSFreeMemory(buf as *mut _);
        (!name.is_empty()).then_some(name)
    }
}

/// Install (or update) the service to run the server with `args`, let
/// services press Ctrl+Alt+Del, and start it.
pub fn install(args: &[String]) -> Result<()> {
    let me = std::env::current_exe().context("can't find this program")?;
    if data_dir(args).is_none() {
        bail!("--install-service needs --data-dir (the service runs as the system, which has its own profile)");
    }
    let (name, display) = (wide(NAME), wide(DISPLAY));
    unsafe {
        let scm = Sc(OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS));
        if scm.0 == 0 {
            bail!("can't open the service manager ({}); this needs administrator rights", last_error());
        }
        // Already installed: stop it first, so its copy of the program can be
        // replaced and it restarts with the new arguments.
        let old = Sc(OpenServiceW(scm.0, name.as_ptr(), SERVICE_ALL_ACCESS));
        if old.0 != 0 {
            stop(old.0);
        }
        drop(old);
        let dir = program_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("can't make {}", dir.display()))?;
        let exe = dir.join("collabvnc-server.exe");
        if exe != me {
            copy_retrying(&me, &exe)?;
        }
        let mut svc_args = vec!["--service".to_string()];
        svc_args.extend(args.iter().cloned());
        let bin = wide(&command_line(&exe, &svc_args));
        let mut svc = Sc(CreateServiceW(
            scm.0,
            name.as_ptr(),
            display.as_ptr(),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            bin.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(), // LocalSystem
            std::ptr::null(),
        ));
        if svc.0 == 0 {
            if GetLastError() != ERROR_SERVICE_EXISTS {
                bail!("can't create the service: {}", last_error());
            }
            svc = Sc(OpenServiceW(scm.0, name.as_ptr(), SERVICE_ALL_ACCESS));
            if svc.0 == 0 {
                bail!("can't open the service: {}", last_error());
            }
            if ChangeServiceConfigW(
                svc.0,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                bin.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                display.as_ptr(),
            ) == 0
            {
                bail!("can't update the service: {}", last_error());
            }
        }
        let mut desc = wide(DESCRIPTION);
        let d = SERVICE_DESCRIPTIONW { lpDescription: desc.as_mut_ptr() };
        ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_DESCRIPTION, &d as *const _ as *const c_void);
        // Restart it if it ever crashes: 5 s, then 30 s, then every minute.
        let mut actions = [
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5_000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 30_000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 60_000 },
        ];
        let fa = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            lpRebootMsg: std::ptr::null_mut(),
            lpCommand: std::ptr::null_mut(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_FAILURE_ACTIONS, &fa as *const _ as *const c_void);
        allow_software_sas();
        if StartServiceW(svc.0, 0, std::ptr::null()) == 0 && GetLastError() != ERROR_SERVICE_ALREADY_RUNNING {
            bail!("the service is installed but didn't start: {}", last_error());
        }
    }
    println!("Full access is on: the {DISPLAY} service is installed and running.");
    Ok(())
}

/// Stop and remove the service. Not an error if it isn't there.
pub fn uninstall() -> Result<()> {
    let name = wide(NAME);
    unsafe {
        let scm = Sc(OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT));
        if scm.0 == 0 {
            bail!("can't open the service manager: {}", last_error());
        }
        let svc = Sc(OpenServiceW(scm.0, name.as_ptr(), SERVICE_STOP | SERVICE_QUERY_STATUS | 0x0001_0000 /* DELETE */));
        if svc.0 == 0 {
            if GetLastError() == ERROR_SERVICE_DOES_NOT_EXIST {
                println!("Full access was already off.");
                return Ok(());
            }
            bail!("can't open the service ({}); this needs administrator rights", last_error());
        }
        stop(svc.0);
        if DeleteService(svc.0) == 0 {
            bail!("can't remove the service: {}", last_error());
        }
    }
    // Its copy of the program (it may take a moment to let go of it).
    let dir = program_dir();
    for _ in 0..20 {
        if std::fs::remove_file(dir.join("collabvnc-server.exe")).is_ok() || !dir.join("collabvnc-server.exe").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let _ = std::fs::remove_dir(&dir);
    println!("Full access is off: the {DISPLAY} service is removed.");
    Ok(())
}

/// Copy `from` to `to`, retrying for a few seconds while a just-stopped
/// server still has `to` open.
fn copy_retrying(from: &std::path::Path, to: &std::path::Path) -> Result<()> {
    let mut last = None;
    for _ in 0..20 {
        match std::fs::copy(from, to) {
            Ok(_) => return Ok(()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(last.unwrap()).with_context(|| format!("can't copy the server to {}", to.display()))
}

/// Ask a service to stop and wait up to 15 s for it to.
unsafe fn stop(svc: SC_HANDLE) {
    let mut st: SERVICE_STATUS = std::mem::zeroed();
    if ControlService(svc, SERVICE_CONTROL_STOP, &mut st) == 0 && GetLastError() == ERROR_SERVICE_NOT_ACTIVE {
        return;
    }
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until {
        if QueryServiceStatus(svc, &mut st) == 0 || st.dwCurrentState == SERVICE_STOPPED {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Windows generates Ctrl+Alt+Del for a service only when the
/// SoftwareSASGeneration policy allows services (1, or 3 with Ease of Access
/// apps). Adds services to whatever it allows now.
fn allow_software_sas() {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
    };
    let path = wide("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System");
    let value = wide("SoftwareSASGeneration");
    unsafe {
        let mut key: HKEY = 0;
        if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        ) != 0
        {
            eprintln!("Couldn't let services press Ctrl+Alt+Del (the SoftwareSASGeneration policy).");
            return;
        }
        let mut cur = 0u32;
        let mut size = 4u32;
        let mut kind = 0u32;
        if RegQueryValueExW(key, value.as_ptr(), std::ptr::null(), &mut kind, (&mut cur as *mut u32).cast(), &mut size) != 0
            || kind != REG_DWORD
        {
            cur = 0;
        }
        let want = cur | 1;
        if want != cur {
            RegSetValueExW(key, value.as_ptr(), 0, REG_DWORD, (&want as *const u32).cast(), 4);
        }
        RegCloseKey(key);
    }
}

// ---------------------------------------------------------------------------
// Running as the service
// ---------------------------------------------------------------------------

static STATUS: AtomicIsize = AtomicIsize::new(0);
/// Set (manual reset) when the service is asked to stop.
static STOP: AtomicIsize = AtomicIsize::new(0);

/// Run under the Service Control Manager (`--service`). Returns when the
/// service stops.
pub fn run() -> Result<()> {
    let mut name = wide(NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: std::ptr::null_mut(), lpServiceProc: None },
    ];
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        bail!(
            "--service is for the Service Control Manager ({}); to turn full access on, use the tray \
             icon or --install-service",
            last_error()
        );
    }
    Ok(())
}

fn set_state(state: SERVICE_STATUS_CURRENT_STATE, exit: u32) {
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWin32ExitCode: exit,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_RUNNING || state == SERVICE_STOPPED { 0 } else { 10_000 },
    };
    unsafe { SetServiceStatus(STATUS.load(Ordering::Relaxed) as SERVICE_STATUS_HANDLE, &st) };
}

unsafe extern "system" fn control(code: u32, _kind: u32, _data: *mut c_void, _ctx: *mut c_void) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            set_state(SERVICE_STOP_PENDING, 0);
            SetEvent(STOP.load(Ordering::Relaxed) as HANDLE);
            0
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => 120, // ERROR_CALL_NOT_IMPLEMENTED
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut windows_sys::core::PWSTR) {
    let name = wide(NAME);
    let h = RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control), std::ptr::null());
    if h == 0 {
        return;
    }
    STATUS.store(h as isize, Ordering::Relaxed);
    STOP.store(CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) as isize, Ordering::Relaxed);
    set_state(SERVICE_RUNNING, 0);
    // The service's own arguments come from its command line, after --service.
    let args: Vec<String> = std::env::args().skip_while(|a| a != "--service").skip(1).collect();
    let code = match supervise(&args) {
        Ok(()) => 0,
        Err(e) => {
            tracing::error!("service: {e:#}");
            1066 // ERROR_SERVICE_SPECIFIC_ERROR
        }
    };
    set_state(SERVICE_STOPPED, code);
}

/// Keep a server running in the console session while sharing is on.
fn supervise(args: &[String]) -> Result<()> {
    use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    let data = data_dir(args).context("the service has no --data-dir")?;
    let _ = std::fs::create_dir_all(&data);
    let own = state_dir();
    let _ = std::fs::create_dir_all(&own);
    let state = |s: &str| {
        let _ = std::fs::write(own.join("service-state.txt"), s);
    };
    let exe = std::env::current_exe()?;
    std::env::set_var(CHILD_ENV, "1");
    std::env::set_var("NO_COLOR", "1");
    let name = wide(SAS_EVENT);
    let sas = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
    let stop_ev = STOP.load(Ordering::Relaxed) as HANDLE;

    let mut child: Option<(HANDLE, u32, Instant)> = None; // process, session, started
    let mut wait_until = Instant::now();
    let mut quick_exits = 0u32;
    loop {
        let off = data.join("sharing-off").exists() || data.join("sharing-paused").exists();
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        // Stop the server when sharing is turned off, or the screen moves to
        // another session (fast user switching).
        if let Some((proc, s, _)) = child {
            if off || s != session {
                unsafe {
                    TerminateProcess(proc, 0);
                    CloseHandle(proc);
                }
                child = None;
            }
        }
        if off {
            state("off");
        } else if child.is_none() && Instant::now() >= wait_until {
            if session == 0xFFFF_FFFF {
                state("waiting for a session");
            } else {
                match spawn(&exe, args, session, &data, &own) {
                    Ok(p) => {
                        child = Some((p, session, Instant::now()));
                        state("sharing");
                    }
                    Err(e) => {
                        state(&format!("failed: {e:#}"));
                        wait_until = Instant::now() + Duration::from_secs(10);
                    }
                }
            }
        }
        let mut handles = vec![stop_ev];
        if sas != 0 {
            handles.push(sas);
        }
        if let Some((p, _, _)) = child {
            handles.push(p);
        }
        let r = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, 1000) };
        if r == WAIT_OBJECT_0 {
            break;
        }
        if r < WAIT_OBJECT_0 + handles.len() as u32 {
            let h = handles[(r - WAIT_OBJECT_0) as usize];
            if h == sas && sas != 0 {
                send_sas();
            } else if let Some((p, _, started)) = child {
                if h == p {
                    // The server stopped by itself: start it again, waiting
                    // longer each time it keeps stopping straight away.
                    unsafe { CloseHandle(p) };
                    child = None;
                    quick_exits = if started.elapsed() < Duration::from_secs(20) { quick_exits + 1 } else { 0 };
                    let wait = Duration::from_secs(2u64.saturating_pow(quick_exits.min(5)));
                    wait_until = Instant::now() + wait;
                    state(&format!("restarting in {} s (see the log)", wait.as_secs()));
                }
            }
        }
    }
    if let Some((p, _, _)) = child {
        unsafe {
            TerminateProcess(p, 0);
            CloseHandle(p);
        }
    }
    state("off");
    Ok(())
}

/// Press Ctrl+Alt+Del (allowed from a service; see `allow_software_sas`).
fn send_sas() {
    #[link(name = "sas")]
    extern "system" {
        fn SendSAS(as_user: BOOL);
    }
    unsafe { SendSAS(0) };
}

/// Start the server as LocalSystem in `session`, on its interactive desktop,
/// in `data`, writing its log to `<own>/server.log`.
fn spawn(exe: &std::path::Path, args: &[String], session: u32, data: &std::path::Path, own: &std::path::Path) -> Result<HANDLE> {
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId,
        TOKEN_ALL_ACCESS,
    };
    use windows_sys::Win32::System::Threading::CreateProcessAsUserW;
    use std::os::windows::io::AsRawHandle;

    let log = std::fs::File::create(own.join("server.log")).context("can't write server.log")?;
    let log_h = log.as_raw_handle() as HANDLE;
    unsafe {
        let mut own: HANDLE = 0;
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own) == 0 {
            bail!("can't read the service's token: {}", last_error());
        }
        let mut token: HANDLE = 0;
        let ok = DuplicateTokenEx(own, TOKEN_ALL_ACCESS, std::ptr::null(), SecurityImpersonation, TokenPrimary, &mut token);
        CloseHandle(own);
        if ok == 0 {
            bail!("can't copy the service's token: {}", last_error());
        }
        if SetTokenInformation(token, TokenSessionId, (&session as *const u32).cast(), 4) == 0 {
            CloseHandle(token);
            bail!("can't move to session {session}: {}", last_error());
        }
        SetHandleInformation(log_h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        let mut desktop = wide("winsta0\\default");
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_mut_ptr();
        si.dwFlags = STARTF_USESTDHANDLES;
        si.hStdOutput = log_h;
        si.hStdError = log_h;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let mut cmd = wide(&command_line(exe, args));
        let cwd = wide(&data.to_string_lossy());
        let ok = CreateProcessAsUserW(
            token,
            std::ptr::null(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            std::ptr::null(),
            cwd.as_ptr(),
            &si,
            &mut pi,
        );
        CloseHandle(token);
        if ok == 0 {
            bail!("can't start the server: {}", last_error());
        }
        CloseHandle(pi.hThread);
        Ok(pi.hProcess)
    }
}
