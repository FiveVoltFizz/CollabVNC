//! What an MCP agent can do with the host computer itself, beyond its screen:
//! the system (what it is, how busy, power), processes (list, start, open,
//! stop), files (beyond read and write: info, copy, move, delete, search,
//! replace), services, and the registry (Windows).
//!
//! None of it costs anything until an agent calls one of these tools: no
//! threads, timers or caches, nothing read ahead, nothing kept between calls.
//! Each call runs on a blocking thread, at below-normal priority on Windows
//! (see mcp.rs), so it never takes CPU from the capture or the stream.
//!
//! What changes the computer needs what run_command needs (--allow-commands),
//! and the file tools need file access (on unless --no-file-transfer): an
//! agent gets nothing here that run_command doesn't already give it, only in
//! a form that is quicker, exact, and the same on every system.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What this server lets agents do.
#[derive(Clone, Copy)]
pub struct Allow {
    pub commands: bool,
    pub files: bool,
}

/// A tool's answer and, when it changed something, what it did (for the
/// audit log and the people watching).
pub struct Done {
    pub text: String,
    pub did: Option<String>,
}

impl Done {
    fn read(text: impl Into<String>) -> Self {
        Self { text: text.into(), did: None }
    }
    fn did(text: impl Into<String>, did: impl Into<String>) -> Self {
        Self { text: text.into(), did: Some(did.into()) }
    }
}

/// This module's tools.
pub const NAMES: [&str; 5] = ["system", "processes", "files", "services", "registry"];

fn need_commands(allow: Allow, what: &str) -> Result<()> {
    if allow.commands {
        return Ok(());
    }
    Err(anyhow!(
        "{} changes the computer, which needs commands allowed on this server: its owner can start it \
         with --allow-commands (the installer's \"Allow commands\" option)",
        what
    ))
}

fn need_files(allow: Allow) -> Result<()> {
    if allow.files {
        Ok(())
    } else {
        Err(anyhow!("file access is off on this server (--no-file-transfer)"))
    }
}

fn arg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}

fn req<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    arg(a, k).ok_or_else(|| anyhow!("{} is required", k))
}

fn int(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

fn flag(a: &Value, k: &str) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn schema(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

/// The tools, for `tools/list`.
pub fn tools() -> Vec<Value> {
    vec![
        json!({
            "name": "system",
            "description": "The computer itself, without the screen. action info (the default): its name, operating system, uptime, CPU, memory, disks, network addresses, and what this server uses. env: environment variables (name: part of a name to filter by). lock, sleep, sign_out, restart, shutdown (delay_seconds, default 30, for restart and shutdown) and cancel (a pending restart or shutdown) need commands allowed; they end everyone's view for a while.",
            "inputSchema": schema(json!({
                "action": { "type": "string", "enum": ["info", "env", "lock", "sleep", "sign_out", "restart", "shutdown", "cancel"] },
                "name": { "type": "string" },
                "delay_seconds": { "type": "integer" }
            }), &[])
        }),
        json!({
            "name": "processes",
            "description": "Programs running on the computer. action list (the default): the busiest first (sort: cpu, memory or name), with their windows; query filters by name or command line. start: run a program (program: a name like notepad or a path; args; cwd) and wait for its window (wait_seconds, default 5). open: open a file, folder or web address (target) in its usual program. kill: stop a process (pid) or every process with a name (name). start, open and kill need commands allowed.",
            "inputSchema": schema(json!({
                "action": { "type": "string", "enum": ["list", "start", "open", "kill"] },
                "query": { "type": "string" },
                "sort": { "type": "string", "enum": ["cpu", "memory", "name"] },
                "limit": { "type": "integer", "description": "list: at most this many (default 25)." },
                "program": { "type": "string" },
                "args": { "type": "array", "items": { "type": "string" } },
                "cwd": { "type": "string" },
                "target": { "type": "string" },
                "wait_seconds": { "type": "number" },
                "pid": { "type": "integer" },
                "name": { "type": "string" }
            }), &[])
        }),
        json!({
            "name": "files",
            "description": "Files and folders, beyond read_file and write_file. Relative paths are from the user's home folder. action info: size, dates, attributes (path). copy, move: from, to (into to if it is a folder; overwrite to replace). delete: path, to the Recycle Bin on Windows (permanent: true deletes for good; needed elsewhere). mkdir: path, with any missing parents. search: under root (default: home), files whose name matches name (part of it, or a pattern like *.log) and/or that contain text (contains), at most limit (default 50). replace: in a text file, old with new, exactly once (all: true for every time).",
            "inputSchema": schema(json!({
                "action": { "type": "string", "enum": ["info", "copy", "move", "delete", "mkdir", "search", "replace"] },
                "path": { "type": "string" },
                "from": { "type": "string" },
                "to": { "type": "string" },
                "overwrite": { "type": "boolean" },
                "permanent": { "type": "boolean" },
                "root": { "type": "string" },
                "name": { "type": "string" },
                "contains": { "type": "string" },
                "limit": { "type": "integer" },
                "hidden": { "type": "boolean", "description": "search: also look in hidden folders (.git, ...)." },
                "old": { "type": "string" },
                "new": { "type": "string" },
                "all": { "type": "boolean" }
            }), &["action"])
        }),
        json!({
            "name": "services",
            "description": "Background services. action list (the default; query, state: running or stopped), status (name), start, stop, restart (name; these need commands allowed, and usually the server running as administrator or root). Windows and Linux (systemd).",
            "inputSchema": schema(json!({
                "action": { "type": "string", "enum": ["list", "status", "start", "stop", "restart"] },
                "name": { "type": "string", "description": "The service's name or display name." },
                "query": { "type": "string" },
                "state": { "type": "string", "enum": ["running", "stopped", "all"] }
            }), &[])
        }),
        json!({
            "name": "registry",
            "description": "The Windows registry. key is like HKCU\\Software\\Foo (HKLM, HKCU, HKCR, HKU, HKCC; the 64-bit view). action get: one value (name), or every value of the key. list: its subkeys and values. set: name (empty for the default value), value, type (string, the default; expand_string, multi_string, dword, qword, or binary as hex); makes the key if needed. delete: the value name, or with no name and whole_key: true, the key and everything under it. set and delete need commands allowed.",
            "inputSchema": schema(json!({
                "action": { "type": "string", "enum": ["get", "list", "set", "delete"] },
                "key": { "type": "string" },
                "name": { "type": "string" },
                "value": {},
                "type": { "type": "string", "enum": ["string", "expand_string", "multi_string", "dword", "qword", "binary"] },
                "whole_key": { "type": "boolean" }
            }), &["action", "key"])
        }),
    ]
}

/// Run one of this module's tools. It blocks: call it on a blocking thread.
pub fn call(name: &str, a: &Value, allow: Allow) -> Result<Done> {
    let action = arg(a, "action").unwrap_or("").to_ascii_lowercase();
    match name {
        "system" => system(&action, a, allow),
        "processes" => processes(&action, a, allow),
        "files" => {
            need_files(allow)?;
            files(&action, a)
        }
        "services" => services(&action, a, allow),
        "registry" => registry(&action, a, allow),
        other => bail!("no tool called {}", other),
    }
}

// ------------------------------------------------------------------ shared

fn size(b: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{} bytes", b)
    } else {
        format!("{:.1} {}", v, UNITS[u])
    }
}

fn span(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60);
    if d > 0 {
        format!("{} d {} h", d, h)
    } else if h > 0 {
        format!("{} h {} min", h, m)
    } else {
        format!("{} min", m.max(1))
    }
}

/// A time as "2026-12-02 17:44:05 UTC".
fn when(t: SystemTime) -> String {
    let secs = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC", y, m, d, rem / 3600, rem / 60 % 60, rem % 60)
}

fn user_name() -> String {
    std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_else(|_| "?".into())
}

/// A path from an agent: relative ones are from the user's home folder.
fn full(p: &str) -> PathBuf {
    let p = Path::new(p.trim());
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        crate::home_dir().join(p)
    }
}

#[cfg(windows)]
fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Run `f` on a thread of its own with COM set up for the shell (a
/// single-threaded apartment), as ShellExecuteEx and SHFileOperation want.
#[cfg(windows)]
fn on_shell_thread<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        // SAFETY: paired with CoUninitialize on this thread when it worked.
        let inited = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let r = f();
        if inited {
            unsafe { CoUninitialize() };
        }
        r
    })
    .join()
    .map_err(|_| anyhow!("the shell call failed"))?
}

// ------------------------------------------------------------------ system

fn system(action: &str, a: &Value, allow: Allow) -> Result<Done> {
    match action {
        "" | "info" => system_info().map(Done::read),
        "env" => {
            let q = arg(a, "name").map(str::to_lowercase);
            let mut vars: Vec<(String, String)> = std::env::vars()
                .filter(|(k, _)| q.as_ref().is_none_or(|q| k.to_lowercase().contains(q.as_str())))
                .collect();
            vars.sort_by_key(|(k, _)| k.to_lowercase());
            if vars.is_empty() {
                return Ok(Done::read("No environment variable matches."));
            }
            let mut t = String::from("The server's environment (programs it starts get the same):\n");
            for (k, v) in vars {
                let _ = writeln!(t, "{}={}", k, crate::clip(&v, 400));
            }
            Ok(Done::read(t))
        }
        "lock" | "sleep" | "sign_out" | "restart" | "shutdown" | "cancel" => {
            need_commands(allow, action)?;
            let delay = int(a, "delay_seconds").unwrap_or(30).clamp(0, 86_400) as u64;
            power(action, delay)
        }
        other => bail!("unknown action {:?}: info, env, lock, sleep, sign_out, restart, shutdown or cancel", other),
    }
}

fn system_info() -> Result<String> {
    use sysinfo::{
        get_current_pid, CpuRefreshKind, Disks, MemoryRefreshKind, Networks, ProcessRefreshKind, ProcessesToUpdate,
        RefreshKind, System, MINIMUM_CPU_UPDATE_INTERVAL,
    };
    let me = get_current_pid().ok();
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::nothing().with_cpu_usage().with_frequency())
            .with_memory(MemoryRefreshKind::everything()),
    );
    let own = ProcessRefreshKind::nothing().with_cpu().with_memory();
    if let Some(p) = me {
        sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[p]), true, own);
    }
    // CPU use is the difference between two readings.
    std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
    sys.refresh_cpu_usage();
    if let Some(p) = me {
        sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[p]), true, own);
    }
    let cpus = sys.cpus().len().max(1);
    let mut t = String::new();
    let _ = writeln!(t, "computer: {} (user {})", System::host_name().unwrap_or_else(|| "?".into()), user_name());
    let _ = writeln!(
        t,
        "system: {} (kernel {}), {}",
        System::long_os_version().unwrap_or_else(|| std::env::consts::OS.into()),
        System::kernel_version().unwrap_or_else(|| "?".into()),
        System::cpu_arch()
    );
    let _ = writeln!(t, "up for: {}", span(System::uptime()));
    let brand = sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default();
    let _ = writeln!(
        t,
        "cpu: {}{} cores ({} threads), {:.0}% in use",
        if brand.is_empty() { String::new() } else { format!("{}, ", brand) },
        System::physical_core_count().map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
        cpus,
        sys.global_cpu_usage()
    );
    let (used, total) = (sys.used_memory(), sys.total_memory());
    let _ = writeln!(
        t,
        "memory: {} of {} in use ({:.0}%), {} available",
        size(used),
        size(total),
        used as f64 * 100.0 / total.max(1) as f64,
        size(sys.available_memory())
    );
    if sys.total_swap() > 0 {
        let _ = writeln!(t, "swap: {} of {} in use", size(sys.used_swap()), size(sys.total_swap()));
    }
    {
        let disks = Disks::new_with_refreshed_list();
        let mut seen = HashSet::new();
        for d in disks.iter().filter(|d| d.total_space() > 0) {
            if !seen.insert(d.mount_point().to_path_buf()) {
                continue;
            }
            let _ = writeln!(
                t,
                "disk {}: {} free of {} ({}{})",
                d.mount_point().display(),
                size(d.available_space()),
                size(d.total_space()),
                d.file_system().to_string_lossy(),
                if d.is_removable() { ", removable" } else { "" }
            );
        }
    }
    {
        let nets = Networks::new_with_refreshed_list();
        let mut lines: Vec<String> = nets
            .iter()
            .filter_map(|(name, n)| {
                let ips: Vec<String> = n
                    .ip_networks()
                    .iter()
                    .filter(|ip| !ip.addr.is_loopback())
                    .map(|ip| format!("{}/{}", ip.addr, ip.prefix))
                    .collect();
                (!ips.is_empty()).then(|| format!("network {}: {}", name, ips.join(", ")))
            })
            .collect();
        lines.sort();
        for l in lines {
            let _ = writeln!(t, "{}", l);
        }
    }
    if let Some(p) = me.and_then(|p| sys.process(p)) {
        let _ = writeln!(
            t,
            "this server: process {}, {} of memory, {:.1}% of the CPU",
            p.pid(),
            size(p.memory()),
            p.cpu_usage() / cpus as f32
        );
    }
    Ok(t)
}

/// Lock, sleep, sign out, restart, shut down, or cancel a pending restart.
/// Anything that would cut this reply off happens a moment after it.
fn power(action: &str, delay: u64) -> Result<Done> {
    let later = |f: Box<dyn FnOnce() + Send>| {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            f();
        });
    };
    let at = if delay == 0 { "now".to_string() } else { format!("in {} s", delay) };
    #[cfg(windows)]
    {
        use std::process::Command;
        let shutdown = |args: &[&str]| -> Result<()> {
            let out = Command::new("shutdown.exe").args(args).output().context("running shutdown.exe")?;
            if out.status.success() {
                Ok(())
            } else {
                bail!("shutdown.exe: {}", String::from_utf8_lossy(&out.stderr).trim())
            }
        };
        let d = delay.to_string();
        match action {
            "lock" => {
                // SAFETY: no arguments.
                if unsafe { windows_sys::Win32::System::Shutdown::LockWorkStation() } == 0 {
                    bail!("Windows wouldn't lock: {}", std::io::Error::last_os_error());
                }
                Ok(Done::did(
                    "locked: the screen shows the sign-in screen until someone signs in again (mouse and keyboard from here won't reach it)",
                    "locked the computer",
                ))
            }
            "sleep" => {
                later(Box::new(|| unsafe {
                    windows_sys::Win32::System::Power::SetSuspendState(0, 0, 0);
                }));
                Ok(Done::did("going to sleep in 2 s: everyone's view stops until it wakes", "put the computer to sleep"))
            }
            "sign_out" => {
                later(Box::new(|| {
                    let _ = Command::new("shutdown.exe").arg("/l").status();
                }));
                Ok(Done::did("signing out in 2 s: programs close (unsaved work may be lost)", "signed out"))
            }
            "restart" => {
                shutdown(&["/r", "/t", &d, "/c", "Restart asked for by an AI agent through CollabVNC"])?;
                Ok(Done::did(format!("restarting {} (cancel undoes it until then)", at), format!("restart {}", at)))
            }
            "shutdown" => {
                shutdown(&["/s", "/t", &d, "/c", "Shutdown asked for by an AI agent through CollabVNC"])?;
                Ok(Done::did(format!("shutting down {} (cancel undoes it until then)", at), format!("shutdown {}", at)))
            }
            "cancel" => {
                shutdown(&["/a"]).map_err(|_| anyhow!("there was no restart or shutdown to cancel"))?;
                Ok(Done::did("cancelled the pending restart or shutdown", "cancelled a restart or shutdown"))
            }
            _ => unreachable!(),
        }
    }
    #[cfg(not(windows))]
    {
        let mac = cfg!(target_os = "macos");
        let cmd = match (action, mac) {
            ("lock", true) => "pmset displaysleepnow".to_string(),
            ("lock", false) => "loginctl lock-session".to_string(),
            ("sleep", true) => "pmset sleepnow".to_string(),
            ("sleep", false) => "systemctl suspend".to_string(),
            ("sign_out", true) => "osascript -e 'tell application \"System Events\" to log out'".to_string(),
            ("sign_out", false) => "loginctl terminate-user \"$USER\"".to_string(),
            ("restart", true) => format!("sleep {}; osascript -e 'tell application \"System Events\" to restart'", delay),
            ("restart", false) => format!("shutdown -r +{}", delay.div_ceil(60)),
            ("shutdown", true) => format!("sleep {}; osascript -e 'tell application \"System Events\" to shut down'", delay),
            ("shutdown", false) => format!("shutdown -h +{}", delay.div_ceil(60)),
            ("cancel", false) => "shutdown -c".to_string(),
            ("cancel", true) => bail!("on a Mac a pending restart can't be cancelled from here"),
            _ => unreachable!(),
        };
        let run = move || {
            let _ = std::process::Command::new("sh").arg("-c").arg(&cmd).status();
        };
        if matches!(action, "lock" | "cancel") || (!mac && matches!(action, "restart" | "shutdown")) {
            run();
        } else {
            later(Box::new(run));
        }
        Ok(Done::did(format!("{}: {}", action.replace('_', " "), at), format!("{} {}", action.replace('_', " "), at)))
    }
}

// ------------------------------------------------------------------ processes

fn processes(action: &str, a: &Value, allow: Allow) -> Result<Done> {
    match action {
        "" | "list" => process_list(a).map(Done::read),
        "kill" => {
            need_commands(allow, "kill")?;
            kill(a)
        }
        "start" => {
            need_commands(allow, "start")?;
            let program = req(a, "program")?;
            let args: Vec<String> = match a.get("args") {
                Some(Value::Array(v)) => v.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect(),
                Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
                _ => vec![],
            };
            launch(program, &args, arg(a, "cwd"), wait_secs(a), false)
        }
        "open" => {
            need_commands(allow, "open")?;
            let target = req(a, "target")?;
            launch(target, &[], None, wait_secs(a), true)
        }
        other => bail!("unknown action {:?}: list, start, open or kill", other),
    }
}

fn wait_secs(a: &Value) -> f64 {
    a.get("wait_seconds").and_then(|v| v.as_f64()).unwrap_or(5.0).clamp(0.0, 60.0)
}

fn process_list(a: &Value) -> Result<String> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind, MINIMUM_CPU_UPDATE_INTERVAL};
    let mut sys = System::new();
    let first = ProcessRefreshKind::nothing()
        .with_cpu()
        .with_memory()
        .with_exe(UpdateKind::OnlyIfNotSet)
        .with_cmd(UpdateKind::OnlyIfNotSet)
        .without_tasks();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, first);
    std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_cpu().with_memory().without_tasks());
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f32;
    let mut windows: HashMap<u32, Vec<String>> = HashMap::new();
    if let Ok(wins) = crate::desktop::list_windows() {
        for w in wins {
            windows.entry(w.pid).or_default().push(format!("[{}] \"{}\"", w.id, crate::clip(&w.title, 80)));
        }
    }
    let q = arg(a, "query").map(str::to_lowercase);
    struct Row {
        pid: u32,
        name: String,
        cpu: f32,
        mem: u64,
        cmd: String,
    }
    let total = sys.processes().len();
    let mut rows: Vec<Row> = sys
        .processes()
        .values()
        .map(|p| Row {
            pid: p.pid().as_u32(),
            name: p.name().to_string_lossy().into_owned(),
            cpu: p.cpu_usage() / cpus,
            mem: p.memory(),
            cmd: p.cmd().iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join(" "),
        })
        .filter(|r| {
            q.as_ref().is_none_or(|q| {
                r.name.to_lowercase().contains(q.as_str()) || r.cmd.to_lowercase().contains(q.as_str()) || r.pid.to_string() == *q
            })
        })
        .collect();
    match arg(a, "sort").unwrap_or("cpu") {
        "memory" => rows.sort_by(|x, y| y.mem.cmp(&x.mem)),
        "name" => rows.sort_by_key(|r| r.name.to_lowercase()),
        _ => rows.sort_by(|x, y| y.cpu.total_cmp(&x.cpu).then(y.mem.cmp(&x.mem))),
    }
    let limit = int(a, "limit").unwrap_or(25).clamp(1, 1000) as usize;
    let mut t = format!(
        "{} processes{}; cpu is % of the whole computer.\n",
        total,
        match &q {
            Some(q) => format!(", {} matching {:?}", rows.len(), q),
            None => String::new(),
        }
    );
    for r in rows.iter().take(limit) {
        let _ = write!(t, "{:>7}  {}  {:.1}% cpu  {}", r.pid, r.name, r.cpu, size(r.mem));
        if let Some(w) = windows.get(&r.pid) {
            let _ = write!(t, "  window {}", w.join(", "));
        }
        t.push('\n');
        if q.is_some() && !r.cmd.is_empty() {
            let _ = writeln!(t, "         {}", crate::clip(&r.cmd, 240));
        }
    }
    if rows.len() > limit {
        let _ = writeln!(t, "... {} more (limit, or query to narrow it)", rows.len() - limit);
    }
    Ok(t)
}

/// Names never stopped: Windows itself, and this server.
const KEEP_RUNNING: [&str; 9] =
    ["system", "smss", "csrss", "wininit", "winlogon", "services", "lsass", "fontdrvhost", "collabvnc-server"];

fn kill(a: &Value) -> Result<Done> {
    use sysinfo::{get_current_pid, Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
    let me = get_current_pid().ok();
    let base = |n: &str| n.to_lowercase().trim_end_matches(".exe").to_string();
    let targets: Vec<&sysinfo::Process> = match (int(a, "pid"), arg(a, "name")) {
        (Some(pid), _) => vec![sys
            .process(Pid::from_u32(pid as u32))
            .ok_or_else(|| anyhow!("there's no process {} (processes lists them)", pid))?],
        (None, Some(name)) => {
            let want = base(name);
            let v: Vec<_> = sys.processes().values().filter(|p| base(&p.name().to_string_lossy()) == want).collect();
            if v.is_empty() {
                bail!("no process is called {:?} (processes with query lists similar ones)", name);
            }
            v
        }
        (None, None) => bail!("say which: pid, or name (e.g. notepad.exe) to stop every process with that name"),
    };
    let (mut stopped, mut failed) = (Vec::new(), Vec::new());
    for p in targets {
        let label = format!("{} ({})", p.name().to_string_lossy(), p.pid());
        if Some(p.pid()) == me || KEEP_RUNNING.contains(&base(&p.name().to_string_lossy()).as_str()) {
            failed.push(format!("{}: not stopped, the computer or this server needs it", label));
        } else if p.kill() {
            stopped.push(label);
        } else {
            failed.push(format!("{}: not allowed (it may run as administrator or another user)", label));
        }
    }
    let mut t = String::new();
    if !stopped.is_empty() {
        let _ = writeln!(t, "stopped {}", stopped.join(", "));
    }
    for f in &failed {
        let _ = writeln!(t, "{}", f);
    }
    if stopped.is_empty() {
        bail!("{}", t.trim());
    }
    let did = format!("stopped {}", stopped.join(", "));
    Ok(Done::did(t, did))
}

/// Start a program, or open a file, folder or address in its usual program,
/// and wait for a new window.
fn launch(what: &str, args: &[String], cwd: Option<&str>, wait: f64, open: bool) -> Result<Done> {
    let before: HashSet<i64> = crate::desktop::list_windows().map(|w| w.into_iter().map(|w| w.id).collect()).unwrap_or_default();
    let cwd = cwd.map(full);
    let pid = start(what, args, cwd.as_deref(), open)?;
    let verb = if open { "opened" } else { "started" };
    let mut t = match pid {
        Some(p) => format!("{} {} (process {})", verb, what, p),
        None => format!("{} {}", verb, what),
    };
    if wait > 0.0 && cfg!(windows) {
        let started = Instant::now();
        let until = started + Duration::from_secs_f64(wait);
        let mut found = None;
        while found.is_none() {
            std::thread::sleep(Duration::from_millis(150));
            if let Ok(wins) = crate::desktop::list_windows() {
                let new: Vec<_> = wins.into_iter().filter(|w| !before.contains(&w.id)).collect();
                // Its own window. Another new one (a console host's, or one a
                // program hands the work to) only late in the wait, or when
                // there's no process to match.
                let late = pid.is_none() || started.elapsed().as_secs_f64() >= wait * 0.6;
                let other = if late && !new.is_empty() { Some(0) } else { None };
                found = new.iter().position(|w| Some(w.pid) == pid).or(other).map(|i| {
                    let w = &new[i];
                    format!("; its window [{}] \"{}\" ({}){}", w.id, crate::clip(&w.title, 120), w.exe, if w.foreground { " is in front" } else { "" })
                });
            }
            if Instant::now() >= until {
                break;
            }
        }
        t.push_str(&found.unwrap_or_else(|| {
            format!("; no new window within {:.0} s (it may still be starting, run without one, or have opened in a window already open)", wait)
        }));
    }
    let did = format!("{} {}", verb, crate::clip(what, 200));
    Ok(Done::did(t, did))
}

#[cfg(windows)]
fn start(what: &str, args: &[String], cwd: Option<&Path>, _open: bool) -> Result<Option<u32>> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::GetProcessId;
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let params = args
        .iter()
        .map(|a| if a.is_empty() || a.contains([' ', '\t', '"']) { format!("\"{}\"", a.replace('"', "\\\"")) } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ");
    let (file, dir) = (what.to_string(), cwd.map(Path::to_path_buf));
    on_shell_thread(move || {
        let (wfile, wparams, wverb) = (wide(&file), wide(&params), wide("open"));
        let wdir = dir.as_ref().map(wide);
        // SAFETY: every pointer is to a buffer that outlives the call.
        unsafe {
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC;
            info.lpVerb = wverb.as_ptr();
            info.lpFile = wfile.as_ptr();
            info.lpParameters = if params.is_empty() { std::ptr::null() } else { wparams.as_ptr() };
            info.lpDirectory = wdir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr());
            info.nShow = SW_SHOWNORMAL;
            if ShellExecuteExW(&mut info) == 0 {
                let e = std::io::Error::from_raw_os_error(GetLastError() as i32);
                bail!("Windows couldn't start {:?}: {}", file, e);
            }
            if info.hProcess == 0 {
                return Ok(None); // handed to a program already running
            }
            let pid = GetProcessId(info.hProcess);
            CloseHandle(info.hProcess);
            Ok((pid != 0).then_some(pid))
        }
    })
}

#[cfg(not(windows))]
fn start(what: &str, args: &[String], cwd: Option<&Path>, open: bool) -> Result<Option<u32>> {
    use std::process::{Command, Stdio};
    let mac = cfg!(target_os = "macos");
    let mut c = if open {
        let mut c = Command::new(if mac { "open" } else { "xdg-open" });
        c.arg(what);
        c
    } else if mac && !what.contains('/') {
        let mut c = Command::new("open");
        c.arg("-a").arg(what);
        if !args.is_empty() {
            c.arg("--args").args(args);
        }
        c
    } else {
        let mut c = Command::new(what);
        c.args(args);
        c
    };
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    let mut child = c.spawn().with_context(|| format!("couldn't start {:?}", what))?;
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = child.wait(); // reap it when it ends
    });
    Ok(Some(pid))
}

// ------------------------------------------------------------------ files

fn files(action: &str, a: &Value) -> Result<Done> {
    match action {
        "info" => file_info(&full(req(a, "path")?)).map(Done::read),
        "copy" | "move" => {
            let from = full(req(a, "from")?);
            let mut to = full(req(a, "to")?);
            if !from.exists() {
                bail!("{} doesn't exist", from.display());
            }
            if to.is_dir() {
                to = to.join(from.file_name().ok_or_else(|| anyhow!("{} has no name to copy", from.display()))?);
            }
            if to == from {
                bail!("from and to are the same");
            }
            if from.is_dir() && to.starts_with(&from) {
                bail!("a folder can't go inside itself");
            }
            let overwrite = flag(a, "overwrite");
            if to.exists() && !overwrite {
                bail!("{} already exists (overwrite: true replaces it)", to.display());
            }
            if let Some(dir) = to.parent() {
                std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
            }
            let mut n = (0u64, 0u64);
            if action == "move" {
                if to.is_dir() && overwrite {
                    std::fs::remove_dir_all(&to).with_context(|| to.display().to_string())?;
                }
                if std::fs::rename(&from, &to).is_err() {
                    // Another drive: copy, then remove.
                    copy_tree(&from, &to, overwrite, &mut n)?;
                    remove(&from)?;
                }
                let t = format!("moved {} to {}", from.display(), to.display());
                Ok(Done::did(t.clone(), t))
            } else {
                copy_tree(&from, &to, overwrite, &mut n)?;
                let t = format!("copied {} to {} ({} files, {})", from.display(), to.display(), n.0, size(n.1));
                Ok(Done::did(t, format!("copied {} to {}", from.display(), to.display())))
            }
        }
        "delete" => {
            let p = full(req(a, "path")?);
            if !p.exists() && std::fs::symlink_metadata(&p).is_err() {
                bail!("{} doesn't exist", p.display());
            }
            if p.parent().is_none() || p == crate::home_dir() {
                bail!("not deleting {}: that's a whole drive or the home folder", p.display());
            }
            let permanent = flag(a, "permanent");
            if permanent {
                remove(&p)?;
                let t = format!("deleted {} for good", p.display());
                Ok(Done::did(t.clone(), t))
            } else {
                recycle(&p)?;
                let t = format!("moved {} to the Recycle Bin", p.display());
                Ok(Done::did(t.clone(), t))
            }
        }
        "mkdir" => {
            let p = full(req(a, "path")?);
            std::fs::create_dir_all(&p).with_context(|| p.display().to_string())?;
            let t = format!("made {}", p.display());
            Ok(Done::did(t.clone(), t))
        }
        "search" => search(a).map(Done::read),
        "replace" => replace(a),
        other => bail!("unknown action {:?}: info, copy, move, delete, mkdir, search or replace", other),
    }
}

fn file_info(p: &Path) -> Result<String> {
    let md = std::fs::symlink_metadata(p).with_context(|| format!("{}", p.display()))?;
    let kind = if md.file_type().is_symlink() {
        "link"
    } else if md.is_dir() {
        "folder"
    } else {
        "file"
    };
    let mut t = format!("{}: {}", p.display(), kind);
    if md.is_file() {
        let _ = write!(t, ", {} ({} bytes)", size(md.len()), md.len());
    }
    if md.is_dir() {
        if let Ok(rd) = std::fs::read_dir(p) {
            let (mut dirs, mut files) = (0, 0);
            for e in rd.flatten() {
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    dirs += 1;
                } else {
                    files += 1;
                }
            }
            let _ = write!(t, ", {} files and {} folders in it", files, dirs);
        }
    }
    t.push('\n');
    if let Ok(m) = md.modified() {
        let _ = writeln!(t, "modified: {}", when(m));
    }
    if let Ok(c) = md.created() {
        let _ = writeln!(t, "created: {}", when(c));
    }
    let mut attrs = Vec::new();
    if md.permissions().readonly() {
        attrs.push("read-only");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let a = md.file_attributes();
        if a & 0x2 != 0 {
            attrs.push("hidden");
        }
        if a & 0x4 != 0 {
            attrs.push("system");
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = writeln!(t, "mode: {:o}", md.permissions().mode() & 0o7777);
    }
    if !attrs.is_empty() {
        let _ = writeln!(t, "attributes: {}", attrs.join(", "));
    }
    if md.file_type().is_symlink() {
        if let Ok(target) = std::fs::read_link(p) {
            let _ = writeln!(t, "points to: {}", target.display());
        }
    }
    Ok(t)
}

fn copy_tree(from: &Path, to: &Path, overwrite: bool, n: &mut (u64, u64)) -> Result<()> {
    let md = std::fs::metadata(from).with_context(|| from.display().to_string())?;
    if md.is_dir() {
        std::fs::create_dir_all(to).with_context(|| to.display().to_string())?;
        for e in std::fs::read_dir(from).with_context(|| from.display().to_string())? {
            let e = e?;
            copy_tree(&e.path(), &to.join(e.file_name()), overwrite, n)?;
        }
    } else {
        if to.exists() && !overwrite {
            bail!("{} already exists (overwrite: true replaces it)", to.display());
        }
        n.1 += std::fs::copy(from, to).with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
        n.0 += 1;
    }
    Ok(())
}

fn remove(p: &Path) -> Result<()> {
    let md = std::fs::symlink_metadata(p).with_context(|| p.display().to_string())?;
    if md.is_dir() {
        std::fs::remove_dir_all(p)
    } else {
        std::fs::remove_file(p)
    }
    .with_context(|| format!("deleting {}", p.display()))
}

#[cfg(windows)]
fn recycle(p: &Path) -> Result<()> {
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
    };
    let abs = std::path::absolute(p)?;
    on_shell_thread(move || {
        // A list of paths, each ending in a 0, the list in another.
        let mut from = wide(abs.as_os_str());
        from.push(0);
        // SAFETY: `from` outlives the call.
        unsafe {
            let mut op: SHFILEOPSTRUCTW = std::mem::zeroed();
            op.wFunc = FO_DELETE;
            op.pFrom = from.as_ptr();
            op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16;
            let r = SHFileOperationW(&mut op);
            if r != 0 || op.fAnyOperationsAborted != 0 {
                bail!("Windows couldn't move {} to the Recycle Bin (code {:#x}); permanent: true deletes it instead", abs.display(), r);
            }
        }
        Ok(())
    })
}

#[cfg(not(windows))]
fn recycle(p: &Path) -> Result<()> {
    bail!("there's no Recycle Bin to use here: permanent: true deletes {} for good", p.display())
}

/// `*` and `?` wildcards, on lower-cased names.
fn glob(pat: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while n < name.len() {
        if p < pat.len() && (pat[p] == b'?' || pat[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pat.len() && pat[p] == b'*' {
            star = Some(p);
            mark = n;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            n = mark;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

fn name_matches(pat: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    if pat.contains(['*', '?']) {
        glob(pat.as_bytes(), name.as_bytes())
    } else {
        name.contains(pat)
    }
}

/// Folders search skips: tool caches and the system's own.
const SKIP_DIRS: [&str; 5] = ["node_modules", "$recycle.bin", "system volume information", "__pycache__", "$windows.~bt"];

fn search(a: &Value) -> Result<String> {
    let root = arg(a, "root").map(full).unwrap_or_else(crate::home_dir);
    let pat = arg(a, "name").map(str::to_lowercase);
    let text = arg(a, "contains").map(str::to_lowercase);
    if pat.is_none() && text.is_none() {
        bail!("give name (part of a name, or a pattern like *.txt), contains (text in the file), or both");
    }
    if !root.is_dir() {
        bail!("{} isn't a folder", root.display());
    }
    let limit = int(a, "limit").unwrap_or(50).clamp(1, 2000) as usize;
    let hidden = flag(a, "hidden");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut queue = VecDeque::from([(root.clone(), 0u32)]);
    let (mut found, mut out, mut dirs, mut unreadable) = (0usize, String::new(), 0usize, 0usize);
    let mut timed_out = false;
    'walk: while let Some((dir, depth)) = queue.pop_front() {
        if Instant::now() > deadline {
            timed_out = true;
            break;
        }
        dirs += 1;
        let Ok(rd) = std::fs::read_dir(&dir) else {
            unreadable += 1;
            continue;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            if ft.is_dir() {
                let lower = name.to_lowercase();
                if (!hidden && name.starts_with('.')) || SKIP_DIRS.contains(&lower.as_str()) {
                    continue;
                }
                if text.is_none() && pat.as_ref().is_some_and(|p| name_matches(p, &name)) {
                    let _ = writeln!(out, "{}{}", path.display(), std::path::MAIN_SEPARATOR);
                    found += 1;
                    if found >= limit {
                        break 'walk;
                    }
                }
                if depth < 30 {
                    queue.push_back((path, depth + 1));
                }
                continue;
            }
            if pat.as_ref().is_some_and(|p| !name_matches(p, &name)) {
                continue;
            }
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            let hits = match &text {
                None => Vec::new(),
                Some(q) => {
                    if len > 5_000_000 {
                        continue;
                    }
                    let Ok(bytes) = std::fs::read(&path) else { continue };
                    if bytes[..bytes.len().min(8000)].contains(&0) {
                        continue; // binary
                    }
                    let s = String::from_utf8_lossy(&bytes);
                    let hits: Vec<String> = s
                        .lines()
                        .enumerate()
                        .filter(|(_, l)| l.to_lowercase().contains(q.as_str()))
                        .take(3)
                        .map(|(i, l)| format!("    line {}: {}", i + 1, crate::clip(l.trim(), 160)))
                        .collect();
                    if hits.is_empty() {
                        continue;
                    }
                    hits
                }
            };
            let _ = writeln!(out, "{}  ({})", path.display(), size(len));
            for h in hits {
                let _ = writeln!(out, "{}", h);
            }
            found += 1;
            if found >= limit {
                break 'walk;
            }
        }
    }
    let mut t = if found == 0 {
        format!("Nothing found under {} ({} folders searched).\n", root.display(), dirs)
    } else {
        format!("{} found under {}:\n{}", found, root.display(), out)
    };
    if found >= limit {
        let _ = writeln!(t, "(stopped at {}; limit for more, or narrow root)", limit);
    } else if timed_out {
        let _ = writeln!(t, "(stopped after 20 s, {} folders in; narrow root)", dirs);
    }
    if unreadable > 0 {
        let _ = writeln!(t, "({} folders couldn't be read)", unreadable);
    }
    Ok(t)
}

fn replace(a: &Value) -> Result<Done> {
    let p = full(req(a, "path")?);
    let old = a.get("old").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("old is required"))?;
    let new = a.get("new").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("new is required (empty to remove old)"))?;
    let text = std::fs::read_to_string(&p).with_context(|| format!("{} (replace works on text files)", p.display()))?;
    let (mut old, mut new) = (old.to_string(), new.to_string());
    let mut n = text.matches(old.as_str()).count();
    // The file has Windows line endings and the agent wrote plain newlines.
    if n == 0 && old.contains('\n') && !old.contains("\r\n") && text.contains("\r\n") {
        old = old.replace('\n', "\r\n");
        new = new.replace("\r\n", "\n").replace('\n', "\r\n");
        n = text.matches(old.as_str()).count();
    }
    if n == 0 {
        bail!("old isn't in {} (it must match exactly, spaces and line breaks too; read_file shows it)", p.display());
    }
    if n > 1 && !flag(a, "all") {
        bail!("old is in {} {} times: add more of the text around it to pick one, or all: true to replace every one", p.display(), n);
    }
    std::fs::write(&p, text.replace(old.as_str(), &new)).with_context(|| p.display().to_string())?;
    let t = format!("replaced {} {} in {}", n, if n == 1 { "place" } else { "places" }, p.display());
    Ok(Done::did(t.clone(), format!("edited {}", p.display())))
}

// ------------------------------------------------------------------ services

fn services(action: &str, a: &Value, allow: Allow) -> Result<Done> {
    match action {
        "" | "list" => {
            let q = arg(a, "query").map(str::to_lowercase);
            let state = arg(a, "state").unwrap_or("all");
            let mut list = svc::list()?;
            list.retain(|s| {
                q.as_ref().is_none_or(|q| s.name.to_lowercase().contains(q.as_str()) || s.display.to_lowercase().contains(q.as_str()))
                    && match state {
                        "running" => s.state == "running",
                        "stopped" => s.state == "stopped",
                        _ => true,
                    }
            });
            list.sort_by_key(|s| s.name.to_lowercase());
            if list.is_empty() {
                return Ok(Done::read("No service matches."));
            }
            let mut t = format!("{} services:\n", list.len());
            for s in list.iter().take(300) {
                let _ = write!(t, "{}  \"{}\"  {}", s.name, s.display, s.state);
                if s.pid != 0 {
                    let _ = write!(t, " (process {})", s.pid);
                }
                t.push('\n');
            }
            if list.len() > 300 {
                let _ = writeln!(t, "... {} more; query narrows it", list.len() - 300);
            }
            Ok(Done::read(t))
        }
        "status" => svc::status(req(a, "name")?).map(Done::read),
        "start" | "stop" | "restart" => {
            need_commands(allow, action)?;
            let name = req(a, "name")?;
            let t = svc::control(name, action)?;
            Ok(Done::did(t.clone(), format!("{} service {}", action, name)))
        }
        other => bail!("unknown action {:?}: list, status, start, stop or restart", other),
    }
}

struct Svc {
    name: String,
    display: String,
    state: &'static str,
    pid: u32,
}

#[cfg(windows)]
mod svc {
    use super::Svc;
    use anyhow::{anyhow, bail, Result};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_MORE_DATA};
    use windows_sys::Win32::Security::SC_HANDLE;
    use windows_sys::Win32::System::Services::*;

    struct Handle(SC_HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a handle this module opened.
            unsafe { CloseServiceHandle(self.0) };
        }
    }

    fn err(what: &str) -> anyhow::Error {
        // SAFETY: no arguments.
        let code = unsafe { GetLastError() };
        match code {
            5 => anyhow!("{}: not allowed (the server needs to run as administrator for that)", what),
            1060 => anyhow!("{}: there's no such service (services lists them)", what),
            1056 => anyhow!("{}: it's already running", what),
            1062 => anyhow!("{}: it isn't running", what),
            1058 => anyhow!("{}: it's disabled", what),
            c => anyhow!("{}: {}", what, std::io::Error::from_raw_os_error(c as i32)),
        }
    }

    fn manager() -> Result<Handle> {
        // SAFETY: null machine and database: this computer's.
        let h = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE) };
        if h == 0 {
            return Err(err("opening the service list"));
        }
        Ok(Handle(h))
    }

    fn state(s: u32) -> &'static str {
        match s {
            SERVICE_RUNNING => "running",
            SERVICE_STOPPED => "stopped",
            SERVICE_START_PENDING => "starting",
            SERVICE_STOP_PENDING => "stopping",
            SERVICE_PAUSED => "paused",
            _ => "changing",
        }
    }

    unsafe fn pwstr(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }

    pub fn list() -> Result<Vec<Svc>> {
        let scm = manager()?;
        let mut out = Vec::new();
        let mut resume = 0u32;
        // u64s, for the structures' alignment.
        let mut buf: Vec<u64> = vec![0; 32 * 1024];
        loop {
            let (mut needed, mut count) = (0u32, 0u32);
            // SAFETY: buf is as large as said; the results point into it.
            let ok = unsafe {
                EnumServicesStatusExW(
                    scm.0,
                    SC_ENUM_PROCESS_INFO,
                    SERVICE_WIN32,
                    SERVICE_STATE_ALL,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                    &mut needed,
                    &mut count,
                    &mut resume,
                    std::ptr::null(),
                )
            } != 0;
            let more = !ok && unsafe { GetLastError() } == ERROR_MORE_DATA;
            if !ok && !more {
                return Err(err("listing services"));
            }
            let items = buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW;
            for i in 0..count as usize {
                // SAFETY: count entries were written.
                let e = unsafe { &*items.add(i) };
                out.push(Svc {
                    name: unsafe { pwstr(e.lpServiceName) },
                    display: unsafe { pwstr(e.lpDisplayName) },
                    state: state(e.ServiceStatusProcess.dwCurrentState),
                    pid: e.ServiceStatusProcess.dwProcessId,
                });
            }
            if !more {
                return Ok(out);
            }
            if count == 0 {
                buf.resize((needed as usize).div_ceil(8) + 1024, 0);
            }
        }
    }

    /// Open a service by its name, or failing that its display name.
    fn open(scm: &Handle, name: &str, access: u32) -> Result<(Handle, String)> {
        let w = super::wide(name);
        // SAFETY: w is a 0-ended string.
        let h = unsafe { OpenServiceW(scm.0, w.as_ptr(), access) };
        if h != 0 {
            return Ok((Handle(h), name.to_string()));
        }
        let e = err(name);
        let want = name.to_lowercase();
        if let Some(s) = list()?.into_iter().find(|s| s.display.to_lowercase() == want) {
            let w = super::wide(&s.name);
            let h = unsafe { OpenServiceW(scm.0, w.as_ptr(), access) };
            if h != 0 {
                return Ok((Handle(h), s.name));
            }
            return Err(err(&s.name));
        }
        Err(e)
    }

    fn query(h: &Handle) -> Result<SERVICE_STATUS_PROCESS> {
        // SAFETY: the buffer is one SERVICE_STATUS_PROCESS.
        unsafe {
            let mut st: SERVICE_STATUS_PROCESS = std::mem::zeroed();
            let mut needed = 0;
            if QueryServiceStatusEx(
                h.0,
                SC_STATUS_PROCESS_INFO,
                (&mut st as *mut SERVICE_STATUS_PROCESS).cast(),
                std::mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            ) == 0
            {
                return Err(err("reading the service's state"));
            }
            Ok(st)
        }
    }

    pub fn status(name: &str) -> Result<String> {
        let scm = manager()?;
        let (h, name) = open(&scm, name, SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG)?;
        let st = query(&h)?;
        let mut t = format!("{}: {}", name, state(st.dwCurrentState));
        if st.dwProcessId != 0 {
            t.push_str(&format!(" (process {})", st.dwProcessId));
        }
        t.push('\n');
        // SAFETY: asked for the size first; the strings point into buf.
        unsafe {
            let mut needed = 0u32;
            QueryServiceConfigW(h.0, std::ptr::null_mut(), 0, &mut needed);
            let mut buf: Vec<u64> = vec![0; (needed as usize).div_ceil(8) + 1];
            let cfg = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
            if needed > 0 && QueryServiceConfigW(h.0, cfg, (buf.len() * 8) as u32, &mut needed) != 0 {
                let c = &*cfg;
                let start = match c.dwStartType {
                    SERVICE_AUTO_START => "automatic",
                    SERVICE_DEMAND_START => "manual",
                    SERVICE_DISABLED => "disabled",
                    SERVICE_BOOT_START | SERVICE_SYSTEM_START => "with Windows (driver)",
                    _ => "?",
                };
                t.push_str(&format!(
                    "name shown: {}\nstarts: {}\nruns: {}\nas: {}\n",
                    pwstr(c.lpDisplayName),
                    start,
                    pwstr(c.lpBinaryPathName),
                    pwstr(c.lpServiceStartName)
                ));
            }
        }
        Ok(t)
    }

    fn wait_for(h: &Handle, want: u32) -> Result<bool> {
        let until = Instant::now() + Duration::from_secs(30);
        while Instant::now() < until {
            if query(h)?.dwCurrentState == want {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Ok(false)
    }

    pub fn control(name: &str, action: &str) -> Result<String> {
        let scm = manager()?;
        let (h, name) = open(&scm, name, SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS)?;
        let stop = |h: &Handle| -> Result<()> {
            if query(h)?.dwCurrentState == SERVICE_STOPPED {
                return Ok(());
            }
            // SAFETY: st receives the status.
            let mut st: SERVICE_STATUS = unsafe { std::mem::zeroed() };
            if unsafe { ControlService(h.0, SERVICE_CONTROL_STOP, &mut st) } == 0 {
                return Err(err(&format!("stopping {}", name)));
            }
            if !wait_for(h, SERVICE_STOPPED)? {
                bail!("{} was asked to stop but is still {} after 30 s", name, state(query(h)?.dwCurrentState));
            }
            Ok(())
        };
        let start = |h: &Handle| -> Result<()> {
            // SAFETY: no arguments.
            if unsafe { StartServiceW(h.0, 0, std::ptr::null()) } == 0 {
                return Err(err(&format!("starting {}", name)));
            }
            if !wait_for(h, SERVICE_RUNNING)? {
                bail!("{} was started but is still {} after 30 s", name, state(query(h)?.dwCurrentState));
            }
            Ok(())
        };
        match action {
            "start" => start(&h)?,
            "stop" => stop(&h)?,
            _ => {
                stop(&h)?;
                start(&h)?;
            }
        }
        Ok(format!("{}: {}", name, state(query(&h)?.dwCurrentState)))
    }
}

#[cfg(not(windows))]
mod svc {
    use super::Svc;
    use anyhow::{bail, Context, Result};
    use std::process::Command;

    fn systemctl(args: &[&str]) -> Result<String> {
        if cfg!(target_os = "macos") {
            bail!("services works on Windows and Linux; on a Mac use run_command with launchctl");
        }
        let out = Command::new("systemctl").args(args).output().context("running systemctl (is this a systemd system?)")?;
        if !out.status.success() {
            bail!("systemctl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn list() -> Result<Vec<Svc>> {
        let out = systemctl(&["list-units", "--type=service", "--all", "--no-pager", "--plain", "--no-legend"])?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace();
                let unit = f.next()?;
                let (_load, active, sub) = (f.next()?, f.next()?, f.next()?);
                let desc: Vec<&str> = f.collect();
                Some(Svc {
                    name: unit.trim_end_matches(".service").to_string(),
                    display: desc.join(" "),
                    state: match (active, sub) {
                        ("active", "running") => "running",
                        ("active", _) => "running",
                        ("activating", _) => "starting",
                        ("deactivating", _) => "stopping",
                        _ => "stopped",
                    },
                    pid: 0,
                })
            })
            .collect())
    }

    pub fn status(name: &str) -> Result<String> {
        systemctl(&["show", name, "--no-pager", "-p", "Id,Description,ActiveState,SubState,MainPID,UnitFileState,ExecStart,User"])
    }

    pub fn control(name: &str, action: &str) -> Result<String> {
        systemctl(&[action, name])?;
        let state = systemctl(&["is-active", name]).unwrap_or_else(|_| "inactive".into());
        Ok(format!("{}: {}", name, state.trim()))
    }
}

// ------------------------------------------------------------------ registry

fn registry(action: &str, a: &Value, allow: Allow) -> Result<Done> {
    let key = req(a, "key")?;
    match action {
        "get" => reg::get(key, arg(a, "name").or(a.get("name").and_then(|v| v.as_str()))).map(Done::read),
        "list" => reg::list(key).map(Done::read),
        "set" => {
            need_commands(allow, "setting a registry value")?;
            let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let value = a.get("value").ok_or_else(|| anyhow!("value is required"))?;
            let t = reg::set(key, name, value, arg(a, "type").unwrap_or("string"))?;
            Ok(Done::did(t.clone(), t))
        }
        "delete" => {
            need_commands(allow, "deleting from the registry")?;
            let t = match a.get("name").and_then(|v| v.as_str()) {
                Some(name) => reg::delete_value(key, name)?,
                None if flag(a, "whole_key") => reg::delete_key(key)?,
                None => bail!("give the value's name, or whole_key: true to delete the key and everything under it"),
            };
            Ok(Done::did(t.clone(), t))
        }
        other => bail!("unknown action {:?}: get, list, set or delete", other),
    }
}

#[cfg(not(windows))]
mod reg {
    use anyhow::{bail, Result};
    use serde_json::Value;
    const NO: &str = "the registry is Windows only";
    pub fn get(_: &str, _: Option<&str>) -> Result<String> {
        bail!(NO)
    }
    pub fn list(_: &str) -> Result<String> {
        bail!(NO)
    }
    pub fn set(_: &str, _: &str, _: &Value, _: &str) -> Result<String> {
        bail!(NO)
    }
    pub fn delete_value(_: &str, _: &str) -> Result<String> {
        bail!(NO)
    }
    pub fn delete_key(_: &str) -> Result<String> {
        bail!(NO)
    }
}

/// A registry path: its root's short name and the rest.
fn split_key(key: &str) -> Result<(&'static str, String)> {
    let k = key.trim().replace('/', "\\");
    let k = k.strip_prefix("Registry::").unwrap_or(&k).trim_matches('\\');
    let (root, rest) = k.split_once('\\').unwrap_or((k, ""));
    let root = root.trim_end_matches(':').to_ascii_uppercase();
    let short = match root.as_str() {
        "HKLM" | "HKEY_LOCAL_MACHINE" => "HKLM",
        "HKCU" | "HKEY_CURRENT_USER" => "HKCU",
        "HKCR" | "HKEY_CLASSES_ROOT" => "HKCR",
        "HKU" | "HKEY_USERS" => "HKU",
        "HKCC" | "HKEY_CURRENT_CONFIG" => "HKCC",
        _ => bail!("{:?} doesn't start with HKLM, HKCU, HKCR, HKU or HKCC", key),
    };
    Ok((short, rest.trim_matches('\\').to_string()))
}

#[cfg(windows)]
mod reg {
    use super::{split_key, wide};
    use anyhow::{anyhow, bail, Result};
    use serde_json::Value;
    use windows_sys::Win32::System::Registry::*;

    const ALL_ACCESS: u32 = 0xF003F;

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: a key this module opened.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn root(short: &str) -> HKEY {
        match short {
            "HKLM" => HKEY_LOCAL_MACHINE,
            "HKCU" => HKEY_CURRENT_USER,
            "HKCR" => HKEY_CLASSES_ROOT,
            "HKU" => HKEY_USERS,
            _ => HKEY_CURRENT_CONFIG,
        }
    }

    fn fail(code: u32, what: &str) -> anyhow::Error {
        match code {
            2 => anyhow!("{}: not found", what),
            5 => anyhow!("{}: not allowed (HKLM needs the server running as administrator)", what),
            c => anyhow!("{}: {}", what, std::io::Error::from_raw_os_error(c as i32)),
        }
    }

    fn open(key: &str, access: u32) -> Result<Key> {
        let (r, sub) = split_key(key)?;
        let w = wide(&sub);
        let mut h: HKEY = 0;
        // SAFETY: w is a 0-ended string; h receives the key.
        let rc = unsafe { RegOpenKeyExW(root(r), w.as_ptr(), 0, access | KEY_WOW64_64KEY, &mut h) };
        if rc != 0 {
            return Err(fail(rc, key));
        }
        Ok(Key(h))
    }

    fn type_name(t: u32) -> &'static str {
        match t {
            REG_SZ => "string",
            REG_EXPAND_SZ => "expand_string",
            REG_MULTI_SZ => "multi_string",
            REG_DWORD => "dword",
            REG_QWORD => "qword",
            REG_BINARY => "binary",
            REG_NONE => "none",
            _ => "other",
        }
    }

    fn utf16(data: &[u8]) -> Vec<u16> {
        data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
    }

    fn show(t: u32, data: &[u8]) -> String {
        match t {
            REG_SZ | REG_EXPAND_SZ => {
                let w = utf16(data);
                let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
                format!("{:?}", String::from_utf16_lossy(&w[..end]))
            }
            REG_MULTI_SZ => {
                let w = utf16(data);
                let parts: Vec<String> =
                    w.split(|&c| c == 0).filter(|p| !p.is_empty()).map(|p| format!("{:?}", String::from_utf16_lossy(p))).collect();
                format!("[{}]", parts.join(", "))
            }
            REG_DWORD if data.len() >= 4 => {
                let v = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                format!("{} (0x{:x})", v, v)
            }
            REG_QWORD if data.len() >= 8 => {
                let v = u64::from_le_bytes(data[..8].try_into().unwrap());
                format!("{} (0x{:x})", v, v)
            }
            _ => {
                let hex: Vec<String> = data.iter().take(256).map(|b| format!("{:02x}", b)).collect();
                format!("{}{} ({} bytes)", hex.join(" "), if data.len() > 256 { " ..." } else { "" }, data.len())
            }
        }
    }

    fn values(k: &Key) -> Vec<(String, u32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut name = vec![0u16; 16384];
        let mut data = vec![0u8; 64 * 1024];
        let mut i = 0;
        loop {
            let (mut nlen, mut dlen, mut t) = (name.len() as u32, data.len() as u32, 0u32);
            // SAFETY: the buffers are as long as said.
            let rc = unsafe {
                RegEnumValueW(k.0, i, name.as_mut_ptr(), &mut nlen, std::ptr::null(), &mut t, data.as_mut_ptr(), &mut dlen)
            };
            match rc {
                0 => {
                    out.push((String::from_utf16_lossy(&name[..nlen as usize]), t, data[..dlen as usize].to_vec()));
                    i += 1;
                }
                234 => data.resize(dlen.max(data.len() as u32 * 2) as usize, 0), // more data: again, bigger
                _ => return out,                                                   // 259: no more
            }
        }
    }

    fn subkeys(k: &Key) -> Vec<String> {
        let mut out = Vec::new();
        let mut name = vec![0u16; 256];
        let mut i = 0;
        loop {
            let mut n = name.len() as u32;
            // SAFETY: the buffer is as long as said.
            let rc = unsafe {
                RegEnumKeyExW(k.0, i, name.as_mut_ptr(), &mut n, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
            };
            if rc != 0 {
                return out;
            }
            out.push(String::from_utf16_lossy(&name[..n as usize]));
            i += 1;
        }
    }

    fn line(name: &str, t: u32, data: &[u8]) -> String {
        format!("{} ({}): {}", if name.is_empty() { "(default)" } else { name }, type_name(t), show(t, data))
    }

    pub fn get(key: &str, name: Option<&str>) -> Result<String> {
        let k = open(key, KEY_READ)?;
        let vals = values(&k);
        match name {
            Some(n) => vals
                .iter()
                .find(|(vn, _, _)| vn.eq_ignore_ascii_case(n))
                .map(|(vn, t, d)| line(vn, *t, d))
                .ok_or_else(|| anyhow!("{} has no value {:?} (get without name lists them)", key, n)),
            None if vals.is_empty() => Ok(format!("{} has no values", key)),
            None => Ok(vals.iter().map(|(n, t, d)| line(n, *t, d)).collect::<Vec<_>>().join("\n")),
        }
    }

    pub fn list(key: &str) -> Result<String> {
        let k = open(key, KEY_READ)?;
        let subs = subkeys(&k);
        let vals = values(&k);
        let mut t = format!("{}: {} subkeys, {} values\n", key, subs.len(), vals.len());
        for s in subs.iter().take(500) {
            t.push_str(&format!("  {}\\\n", s));
        }
        if subs.len() > 500 {
            t.push_str(&format!("  ... {} more subkeys\n", subs.len() - 500));
        }
        for (n, ty, d) in &vals {
            t.push_str(&format!("  {}\n", line(n, *ty, d)));
        }
        Ok(t)
    }

    fn encode(value: &Value, ty: &str) -> Result<(u32, Vec<u8>)> {
        let text = || match value {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        let sz = |s: &str| s.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect::<Vec<u8>>();
        let number = || -> Result<u64> {
            match value {
                Value::Number(n) => n.as_u64().or_else(|| n.as_i64().map(|i| i as u64)).ok_or_else(|| anyhow!("{} isn't a whole number", n)),
                Value::String(s) => {
                    let s = s.trim();
                    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                        Some(h) => u64::from_str_radix(h, 16),
                        None => s.parse(),
                    }
                    .map_err(|_| anyhow!("{:?} isn't a number", s))
                }
                v => bail!("{} isn't a number", v),
            }
        };
        Ok(match ty {
            "string" => (REG_SZ, sz(&text())),
            "expand_string" => (REG_EXPAND_SZ, sz(&text())),
            "multi_string" => {
                let parts: Vec<String> = match value {
                    Value::Array(v) => v.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect(),
                    _ => text().lines().map(str::to_string).collect(),
                };
                let mut w: Vec<u16> = Vec::new();
                for p in parts {
                    w.extend(p.encode_utf16());
                    w.push(0);
                }
                w.push(0);
                (REG_MULTI_SZ, w.into_iter().flat_map(|c| c.to_le_bytes()).collect())
            }
            "dword" => {
                let n = number()?;
                let n = u32::try_from(n).or_else(|_| i32::try_from(n as i64).map(|i| i as u32)).map_err(|_| anyhow!("{} is too big for a dword (qword holds it)", n))?;
                (REG_DWORD, n.to_le_bytes().to_vec())
            }
            "qword" => (REG_QWORD, number()?.to_le_bytes().to_vec()),
            "binary" => {
                let hex: String = text().chars().filter(|c| c.is_ascii_hexdigit()).collect();
                if hex.len() % 2 != 0 {
                    bail!("binary needs whole bytes, as hex like \"01 ff 3a\"");
                }
                let bytes = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
                (REG_BINARY, bytes)
            }
            other => bail!("unknown type {:?}: string, expand_string, multi_string, dword, qword or binary", other),
        })
    }

    pub fn set(key: &str, name: &str, value: &Value, ty: &str) -> Result<String> {
        let (t, data) = encode(value, ty)?;
        let (r, sub) = split_key(key)?;
        if sub.is_empty() {
            bail!("name a key under {}", r);
        }
        let w = wide(&sub);
        let mut h: HKEY = 0;
        // SAFETY: w is 0-ended; h receives the key.
        let rc = unsafe {
            RegCreateKeyExW(
                root(r),
                w.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE | KEY_READ | KEY_WOW64_64KEY,
                std::ptr::null(),
                &mut h,
                std::ptr::null_mut(),
            )
        };
        if rc != 0 {
            return Err(fail(rc, key));
        }
        let k = Key(h);
        let wn = wide(name);
        // SAFETY: data is as long as said.
        let rc = unsafe { RegSetValueExW(k.0, wn.as_ptr(), 0, t, data.as_ptr(), data.len() as u32) };
        if rc != 0 {
            return Err(fail(rc, key));
        }
        Ok(format!("set {}\\{} = {}", key.trim_end_matches('\\'), if name.is_empty() { "(default)" } else { name }, show(t, &data)))
    }

    pub fn delete_value(key: &str, name: &str) -> Result<String> {
        let k = open(key, KEY_SET_VALUE)?;
        let w = wide(name);
        // SAFETY: w is 0-ended.
        let rc = unsafe { RegDeleteValueW(k.0, w.as_ptr()) };
        if rc != 0 {
            return Err(fail(rc, &format!("{} value {:?}", key, name)));
        }
        Ok(format!("deleted the value {:?} of {}", name, key))
    }

    pub fn delete_key(key: &str) -> Result<String> {
        let (r, sub) = split_key(key)?;
        // Never a root, or a key right under one (HKLM\SOFTWARE).
        let Some((parent, leaf)) = sub.rsplit_once('\\') else {
            bail!("not deleting {}: it's too near the top of the registry", key);
        };
        let k = open(&format!("{}\\{}", r, parent), ALL_ACCESS)?;
        let w = wide(leaf);
        // SAFETY: w is 0-ended.
        let rc = unsafe { RegDeleteTreeW(k.0, w.as_ptr()) };
        if rc != 0 {
            return Err(fail(rc, key));
        }
        // Gone with its tree on current Windows; this is for when it isn't.
        unsafe { RegDeleteKeyExW(k.0, w.as_ptr(), KEY_WOW64_64KEY, 0) };
        Ok(format!("deleted {} and everything under it", key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(name_matches("*.log", "Server.LOG"));
        assert!(name_matches("re?ort*", "report-2026.txt"));
        assert!(!name_matches("*.log", "server.txt"));
        assert!(name_matches("port", "Report.txt"));
        assert!(glob(b"*", b""));
        assert!(!glob(b"a*b", b"ac"));
    }

    #[test]
    fn dates() {
        assert_eq!(when(UNIX_EPOCH), "1970-01-01 00:00:00 UTC");
        assert_eq!(when(UNIX_EPOCH + Duration::from_secs(1_796_233_445)), "2026-12-02 17:44:05 UTC");
    }

    #[test]
    fn registry_paths() {
        assert_eq!(split_key("HKCU\\Software\\X").unwrap(), ("HKCU", "Software\\X".to_string()));
        assert_eq!(split_key("HKEY_LOCAL_MACHINE/SOFTWARE/").unwrap(), ("HKLM", "SOFTWARE".to_string()));
        assert_eq!(split_key("HKCU:\\Software").unwrap(), ("HKCU", "Software".to_string()));
        assert_eq!(split_key("Registry::HKEY_USERS\\.DEFAULT").unwrap(), ("HKU", ".DEFAULT".to_string()));
        assert!(split_key("Software\\X").is_err());
    }

    #[test]
    fn replace_keeps_windows_line_endings() {
        let dir = std::env::temp_dir().join(format!("collabvnc-host-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, "one\r\ntwo\r\nthree\r\ntwo\r\n").unwrap();
        let path = f.to_string_lossy().to_string();
        // Twice: refused without all.
        assert!(replace(&json!({ "path": path, "old": "two", "new": "2" })).is_err());
        replace(&json!({ "path": path, "old": "one\ntwo", "new": "1\n2" })).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "1\r\n2\r\nthree\r\ntwo\r\n");
        replace(&json!({ "path": path, "old": "two", "new": "2", "all": true })).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "1\r\n2\r\nthree\r\n2\r\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_finds_by_name_and_text() {
        let dir = std::env::temp_dir().join(format!("collabvnc-search-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub/.hidden")).unwrap();
        std::fs::write(dir.join("sub/notes.log"), "alpha\nthe Needle is here\n").unwrap();
        std::fs::write(dir.join("sub/.hidden/x.log"), "needle").unwrap();
        std::fs::write(dir.join("other.txt"), "needle").unwrap();
        let root = dir.to_string_lossy().to_string();
        let t = search(&json!({ "root": root, "name": "*.log", "contains": "needle" })).unwrap();
        assert!(t.contains("notes.log") && t.contains("line 2"), "{t}");
        assert!(!t.contains("x.log") && !t.contains("other.txt"), "{t}");
        let t = search(&json!({ "root": root, "contains": "needle", "hidden": true })).unwrap();
        assert!(t.contains("x.log") && t.contains("other.txt"), "{t}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tool_names_match() {
        let names: Vec<String> = tools().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
        assert_eq!(names, NAMES);
    }
}
