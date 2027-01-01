//! What the icon controls: the server, started and stopped as sharing is
//! switched on and off.
//!
//! Normally the server is this program's child, run as the signed-in user.
//! With full access on Windows a service runs it instead (see the server's
//! `win/service.rs`): then the switch is a file in the data folder that the
//! service watches, and the service writes what it's doing next to it.
//!
//! Files in the data folder:
//!   tray-sharing.txt    "on" or "off": the switch, kept between runs
//!   sharing-off         (full access) no server while it's there
//!   sharing-paused      (full access) the same, until the icon is opened again
//!   server.log          the server's output
//!   tray.lock           held while an icon runs, so there's only one
//!
//! With full access the service writes `service-state.txt` (what it's doing)
//! and `server.log` to `%ProgramData%\CollabVNC` instead.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// What the server is doing, for the menu and the icon.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Status {
    Starting,
    Sharing,
    Off,
    /// It isn't running, and should be: why.
    Problem(String),
    /// Waiting on something that isn't a problem yet (a UAC prompt, the
    /// service, a session).
    Waiting(String),
}

pub struct Ctl {
    pub server: PathBuf,
    pub args: Vec<String>,
    pub data: PathBuf,
    pub web_port: u16,
    /// The folder the installer's option files are in (macOS), if this is an
    /// installed copy.
    pub options_dir: Option<PathBuf>,
    /// The server, when it's this program's child, and when it started.
    child: Option<(Child, Instant)>,
    /// Why the last child stopped, if it stopped by itself.
    problem: Option<String>,
    /// Children that stopped soon after starting, in a row.
    quick_exits: u32,
    retry_at: Option<Instant>,
    want: bool,
    /// Windows: the full-access service is installed.
    pub service: bool,
    /// Windows: a UAC-elevated install or uninstall still running.
    #[cfg(windows)]
    pending: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    /// Windows: when the service was last looked for, and how many looks in a
    /// row disagreed with `service`.
    #[cfg(windows)]
    looked: (Instant, u32),
    _lock: File,
}

const EXE: &str = if cfg!(windows) { "collabvnc-server.exe" } else { "collabvnc-server" };

/// Where the installers keep the server's data.
fn default_data_dir() -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        base.join("CollabVNC").join("Server")
    } else {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        home.join("Library/Application Support/CollabVNC/Server")
    }
}

/// Where the full-access service writes its state and the server's log.
fn service_dir() -> PathBuf {
    std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\ProgramData")).join("CollabVNC")
}

/// The server: next to this program, or (in the macOS app bundle
/// `CollabVNC Server.app/Contents/MacOS/`) in the folder holding the bundle.
fn find_server() -> Result<PathBuf> {
    let me = std::env::current_exe().context("can't find this program")?;
    let dir = me.parent().context("this program has no folder")?;
    let mut tried = vec![dir.join(EXE)];
    if let Some(outside) = dir.ancestors().nth(3) {
        tried.push(outside.join(EXE));
    }
    for p in &tried {
        if p.is_file() {
            return Ok(p.clone());
        }
    }
    bail!("can't find {EXE} next to this program")
}

fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(String::as_str)
}

impl Ctl {
    pub fn new() -> Result<Ctl> {
        let server = find_server()?;
        let mut args: Vec<String> = std::env::args().skip(1).collect();
        // macOS: the installer's options are files next to the server (the
        // same ones `Start CollabVNC Server.command` reads).
        let installed = server.with_file_name("Start CollabVNC Server.command").exists();
        let options_dir = (cfg!(target_os = "macos") && installed).then(|| server.parent().unwrap().to_path_buf());
        if let Some(dir) = &options_dir {
            if args.is_empty() {
                if dir.join(".mcp").exists() {
                    args.push("--mcp".into());
                }
                if dir.join(".allow-commands").exists() {
                    args.push("--allow-commands".into());
                }
                if !dir.join(".audio").exists() {
                    args.push("--no-audio".into());
                }
            }
        }
        let data = match flag_value(&args, "--data-dir") {
            Some(d) => PathBuf::from(d),
            None => {
                let d = default_data_dir();
                args.splice(0..0, ["--data-dir".to_string(), d.to_string_lossy().into_owned()]);
                d
            }
        };
        std::fs::create_dir_all(&data).with_context(|| format!("can't make {}", data.display()))?;
        let lock = File::create(data.join("tray.lock"))?;
        if lock.try_lock().is_err() {
            bail!("already running");
        }
        let web_port = flag_value(&args, "--web-port").and_then(|p| p.parse().ok()).unwrap_or(8080);
        let want = std::fs::read_to_string(data.join("tray-sharing.txt")).map(|s| s.trim() != "off").unwrap_or(true);
        // Quitting paused a service-run server until the icon came back.
        let _ = std::fs::remove_file(data.join("sharing-paused"));
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut ctl = Ctl {
            server,
            args,
            data,
            web_port,
            options_dir,
            child: None,
            problem: None,
            quick_exits: 0,
            retry_at: None,
            want,
            service: false,
            #[cfg(windows)]
            pending: None,
            #[cfg(windows)]
            looked: (Instant::now(), 0),
            _lock: lock,
        };
        #[cfg(windows)]
        {
            ctl.service = crate::win::service_installed();
        }
        Ok(ctl)
    }

    pub fn wants_sharing(&self) -> bool {
        self.want
    }

    pub fn log_path(&self) -> PathBuf {
        if self.service {
            service_dir().join("server.log")
        } else {
            self.data.join("server.log")
        }
    }

    /// macOS: the installer asked for a password and none is set yet.
    pub fn needs_password(&self) -> bool {
        self.options_dir.as_ref().is_some_and(|d| d.join(".require-password").exists())
            && !self.data.join("login.json").exists()
    }

    /// Set the server's password (`--set-password`, given through the
    /// environment rather than a terminal).
    pub fn set_password(&self, pw: &str) -> Result<()> {
        let out = Command::new(&self.server)
            .args(["--data-dir", &self.data.to_string_lossy(), "--set-password"])
            .env("COLLABVNC_PASSWORD", pw)
            .output()?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    /// Whether AI agents (MCP) may connect: as last switched in a client's
    /// Settings (`mcp-enabled.txt`), else `--mcp`.
    pub fn mcp_on(&self) -> bool {
        match std::fs::read_to_string(self.data.join("mcp-enabled.txt")) {
            Ok(s) => s.trim() == "on",
            Err(_) => self.args.iter().any(|a| a == "--mcp"),
        }
    }

    /// Whether the server has a password (which AI agents use too).
    pub fn has_password(&self) -> bool {
        self.data.join("login.json").exists()
    }

    /// Switch sharing on or off, and remember it.
    pub fn set_sharing(&mut self, on: bool) {
        self.want = on;
        let _ = std::fs::write(self.data.join("tray-sharing.txt"), if on { "on" } else { "off" });
        self.problem = None;
        self.quick_exits = 0;
        self.retry_at = None;
        if on {
            self.start();
        } else {
            self.stop();
        }
    }

    /// Start sharing (if it's switched on).
    pub fn start(&mut self) {
        if !self.want {
            return;
        }
        if self.service {
            let _ = std::fs::remove_file(self.data.join("sharing-off"));
            return;
        }
        if self.child.is_some() {
            return;
        }
        match self.spawn() {
            Ok(c) => self.child = Some((c, Instant::now())),
            Err(e) => self.problem = Some(format!("couldn't start: {e:#}")),
        }
    }

    fn spawn(&self) -> Result<Child> {
        let log = File::create(self.log_path()).context("can't write server.log")?;
        let mut cmd = Command::new(&self.server);
        // --exit-with-parent: the server stops when its standard input closes,
        // which happens however this program ends (even killed).
        cmd.args(&self.args)
            .arg("--exit-with-parent")
            .current_dir(&self.data)
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(log.try_clone()?)
            .stderr(log);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        Ok(cmd.spawn()?)
    }

    /// Start the server again (macOS: once a permission it lacked arrives,
    /// which a running process may not pick up).
    pub fn restart(&mut self) {
        if self.service {
            return;
        }
        self.kill_child();
        self.problem = None;
        self.start();
    }

    /// Stop sharing (the switch stays as it is).
    fn stop(&mut self) {
        if self.service {
            let _ = std::fs::write(self.data.join("sharing-off"), "");
        }
        self.kill_child();
    }

    fn kill_child(&mut self) {
        if let Some((mut c, _)) = self.child.take() {
            terminate(&mut c);
        }
    }

    /// Stop sharing until the icon runs again (Quit).
    pub fn quit(&mut self) {
        if self.service {
            let _ = std::fs::write(self.data.join("sharing-paused"), "");
        }
        self.kill_child();
    }

    /// Called every second: notice a server that stopped, and restart it if
    /// it had been running a while (a crash), not if it stops straight away
    /// (a port in use, missing permission: retrying won't help).
    pub fn tick(&mut self) {
        #[cfg(windows)]
        {
            self.check_pending();
            self.check_service();
        }
        if let Some((c, started)) = &mut self.child {
            if let Ok(Some(exit)) = c.try_wait() {
                let ran = started.elapsed();
                self.child = None;
                if ran > Duration::from_secs(30) {
                    self.quick_exits = 0;
                } else {
                    self.quick_exits += 1;
                }
                let why = last_log_line(&self.log_path()).unwrap_or_else(|| format!("it stopped ({exit})"));
                if self.quick_exits >= 3 {
                    self.problem = Some(why);
                    self.retry_at = None;
                } else {
                    self.problem = Some(why);
                    self.retry_at = Some(Instant::now() + Duration::from_secs(2 * (self.quick_exits as u64 + 1)));
                }
            }
        }
        if self.child.is_none() && !self.service && self.want && self.retry_at.is_some_and(|t| Instant::now() >= t) {
            self.retry_at = None;
            self.start();
        }
    }

    pub fn status(&self) -> Status {
        #[cfg(windows)]
        if self.pending.is_some() {
            return Status::Waiting("waiting for permission…".into());
        }
        if !self.want {
            return Status::Off;
        }
        if self.service {
            let s = std::fs::read_to_string(service_dir().join("service-state.txt")).unwrap_or_default();
            let s = s.trim();
            return match s {
                "sharing" => Status::Sharing,
                "off" => Status::Waiting("starting…".into()),
                "" => Status::Waiting("starting the service…".into()),
                s if s.starts_with("failed") || s.starts_with("restarting") => Status::Problem(s.to_string()),
                s => Status::Waiting(s.to_string()),
            };
        }
        match &self.child {
            Some((_, started)) if started.elapsed() < Duration::from_millis(1500) => Status::Starting,
            Some(_) => Status::Sharing,
            None => match &self.problem {
                Some(p) => Status::Problem(p.clone()),
                None => Status::Off,
            },
        }
    }

    // ---- Windows: full access ----

    /// Turn full access on (install the service) or off (remove it), each
    /// behind a UAC prompt. The result arrives in `tick`.
    #[cfg(windows)]
    pub fn set_full_access(&mut self, on: bool) {
        if self.pending.is_some() {
            return;
        }
        let params = if on {
            // The service takes over: stop our own server first (the ports).
            self.kill_child();
            let mut p = vec!["--install-service".to_string()];
            p.extend(self.args.iter().cloned());
            p
        } else {
            vec!["--uninstall-service".to_string()]
        };
        self.problem = None;
        self.pending = Some(crate::win::run_elevated(self.server.clone(), params));
    }

    /// The service can come and go without this icon: the installer, or a
    /// command. Without it, nothing shares this computer until this does, so
    /// take over; with it, get out of its way (the ports). Two looks have to
    /// agree, in case Windows was only busy.
    #[cfg(windows)]
    fn check_service(&mut self) {
        if self.pending.is_some() || self.looked.0.elapsed() < Duration::from_secs(3) {
            return;
        }
        let there = crate::win::service_installed();
        let differs = if there == self.service { 0 } else { self.looked.1 + 1 };
        self.looked = (Instant::now(), differs);
        if differs < 2 {
            return;
        }
        self.looked.1 = 0;
        self.service = there;
        self.problem = None;
        self.quick_exits = 0;
        self.retry_at = None;
        if there {
            self.kill_child();
        } else {
            self.start();
        }
    }

    #[cfg(windows)]
    fn check_pending(&mut self) {
        let Some(rx) = &self.pending else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.pending = None;
        self.service = crate::win::service_installed();
        // An empty error: the UAC prompt was cancelled, which isn't a problem.
        if let Err(e) = result {
            if !e.is_empty() {
                self.problem = Some(e);
            }
        }
        if self.service {
            // The service runs the server: follow the switch through the file.
            if self.want {
                let _ = std::fs::remove_file(self.data.join("sharing-off"));
            } else {
                let _ = std::fs::write(self.data.join("sharing-off"), "");
            }
        } else {
            self.start();
        }
    }
}

impl Drop for Ctl {
    fn drop(&mut self) {
        self.kill_child();
    }
}

/// Ask the server to stop (SIGTERM on macOS, so it closes its ports cleanly),
/// and make sure it has within two seconds.
fn terminate(c: &mut Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill").arg(c.id().to_string()).status();
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            if let Ok(Some(_)) = c.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = c.kill();
    let _ = c.wait();
}

/// The server's last error or warning, for the menu: why it stopped.
fn last_log_line(log: &Path) -> Option<String> {
    let text = std::fs::read_to_string(log).ok()?;
    let line = text
        .lines()
        .rev()
        .find(|l| l.contains("ERROR") || l.contains("Error:") || l.contains("WARN"))
        .or_else(|| text.lines().rev().find(|l| !l.trim().is_empty()))?;
    // Drop tracing's timestamp and level.
    let msg = line.split_once(": ").map(|(_, m)| m).unwrap_or(line).trim();
    let msg = msg.strip_prefix("Error: ").unwrap_or(msg);
    let mut s: String = msg.chars().take(70).collect();
    if msg.chars().count() > 70 {
        s.push('…');
    }
    Some(s)
}

/// This computer's address on the local network, for viewers to connect to.
/// (Connecting a UDP socket sends nothing; it only picks the route.)
pub fn local_address() -> Option<String> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("8.8.8.8:80").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then(|| ip.to_string())
}
