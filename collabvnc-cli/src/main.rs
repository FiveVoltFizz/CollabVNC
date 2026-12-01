//! `collabvnc`: use a CollabVNC server from the command line, from scripts,
//! and from AI agents (as an MCP server).
//!
//!   collabvnc run <host> [--shell S] [--cwd DIR] [--timeout SECS] -- <command...>
//!   collabvnc ls <host> [path]
//!   collabvnc get <host> <remote path> [local path]
//!   collabvnc put <host> <local path> <remote path>
//!   collabvnc chat <host> <message...>
//!   collabvnc screenshot <host> [-o shot.jpg]
//!   collabvnc info <host>
//!   collabvnc who <host>
//!   collabvnc forget <host>
//!   collabvnc mcp <host>
//!
//! `<host>` is `name`, `name:port` or `ip:port`, with the VNC port (5900 by
//! default); the collaboration channel is the next port up, or `--hub-port`.
//! A password comes from COLLABVNC_PASSWORD, or is asked for when the server
//! needs one (never in `mcp`, where standard input is the protocol).

mod hub;
mod mcp;
mod screen;

use anyhow::{anyhow, bail, Context, Result};
use collabvnc_core::collab_conn::{CollabError, KnownHosts};
use std::io::IsTerminal;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;

const USAGE: &str = "collabvnc: use a CollabVNC server from the command line

Usage:
  collabvnc run <host> [--shell S] [--cwd DIR] [--timeout SECS] -- <command...>
      Run a command on the host; its output streams here and its exit code is
      collabvnc's. Shell: powershell (Windows default), cmd, pwsh, sh (default
      elsewhere), bash, zsh. Needs a server with commands allowed.
  collabvnc ls <host> [path]                    List a folder on the host
  collabvnc get <host> <remote> [local]         Download a file
  collabvnc put <host> <local> <remote>         Upload a file
  collabvnc chat <host> <message...>            Say something in the chat
  collabvnc screenshot <host> [-o file.jpg]     Save a picture of the screen
  collabvnc info <host>                         What the server allows
  collabvnc who <host>                          Who has used its mouse or keyboard
                                                recently; exit code 0 if nobody,
                                                3 if someone has
  collabvnc forget <host>                       Forget the server's identity
                                                (after it was reinstalled)
  collabvnc mcp <host>                          Be an MCP server on stdin/stdout,
                                                for AI agents

<host> is name[:port] with the VNC port (default 5900).
Options: --hub-port N (default: VNC port + 1), --name NAME (shown to others).
Password: the COLLABVNC_PASSWORD environment variable, or typed when asked.

MCP, e.g. for Claude Code:
  claude mcp add collabvnc -e COLLABVNC_PASSWORD=... -- collabvnc mcp myhost
";

/// Which server, and how to reach it.
pub struct Target {
    host: String,
    vnc_port: u16,
    hub_port: u16,
    name: String,
    password: std::sync::Mutex<Option<String>>,
    can_ask: bool,
}

impl Target {
    fn label(&self) -> String {
        format!("{}:{}", self.host, self.vnc_port)
    }

    fn known(&self) -> KnownHosts {
        collabvnc_core::collab_conn::known_hosts_in(&config_dir())
    }

    fn password(&self) -> Option<String> {
        self.password.lock().unwrap().clone()
    }

    /// Ask for the password, once, if a person is there to type it.
    fn ask(&self) -> Result<bool> {
        if !self.can_ask || !std::io::stdin().is_terminal() {
            return Ok(false);
        }
        let p = rpassword::prompt_password(format!("Password for {}: ", self.label()))?;
        *self.password.lock().unwrap() = Some(p);
        Ok(true)
    }

    async fn hub(&self) -> Result<hub::Hub> {
        loop {
            let pw = self.password();
            match hub::Hub::connect(&self.host, self.hub_port, pw.as_deref(), &self.known(), &self.name).await {
                Ok(h) => return Ok(h),
                Err(CollabError::PasswordRequired) if pw.is_none() && self.ask()? => continue,
                Err(CollabError::PasswordRequired) => {
                    bail!("{} needs a password: set COLLABVNC_PASSWORD", self.label())
                }
                Err(CollabError::NotHub) => bail!(
                    "nothing at {}:{} is a CollabVNC server's collaboration channel (a plain VNC \
                     server, or a different --hub-port?)",
                    self.host,
                    self.hub_port
                ),
                Err(e) => return Err(anyhow!("{}:{}: {}", self.host, self.hub_port, e)),
            }
        }
    }

    async fn screen(&self) -> Result<screen::Screen> {
        loop {
            let pw = self.password();
            match screen::Screen::connect(&self.host, self.vnc_port, pw.as_deref()).await {
                Ok(s) => return Ok(s),
                Err(e) if pw.is_none() && e.to_string().contains("needs a password") && self.ask()? => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

fn config_dir() -> PathBuf {
    if cfg!(windows) {
        if let Some(a) = std::env::var_os("APPDATA") {
            return PathBuf::from(a).join("CollabVNC").join("cli");
        }
    }
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".config").join("collabvnc"))
        .unwrap_or_else(|| PathBuf::from(".collabvnc"))
}

fn parse_host(s: &str) -> Result<(String, u16)> {
    // [v6]:port, v6, name:port, name
    if let Some(rest) = s.strip_prefix('[') {
        let (h, tail) = rest.split_once(']').ok_or_else(|| anyhow!("bad host {}", s))?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse().context("bad port")?,
            None => 5900,
        };
        return Ok((h.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Ok((h.to_string(), p.parse().with_context(|| format!("bad port in {}", s))?)),
        _ => Ok((s.to_string(), 5900)),
    }
}

struct Opts {
    positional: Vec<String>,
    rest: Vec<String>,
    shell: Option<String>,
    cwd: Option<String>,
    timeout: Option<u64>,
    out: Option<String>,
    hub_port: Option<u16>,
    name: Option<String>,
}

fn parse(args: Vec<String>) -> Result<Opts> {
    let mut o = Opts {
        positional: vec![],
        rest: vec![],
        shell: None,
        cwd: None,
        timeout: None,
        out: None,
        hub_port: None,
        name: None,
    };
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut val = |what: &str| it.next().ok_or_else(|| anyhow!("{} needs a value", what));
        match a.as_str() {
            "--" => {
                o.rest = it.collect();
                break;
            }
            "--shell" => o.shell = Some(val("--shell")?),
            "--cwd" => o.cwd = Some(val("--cwd")?),
            "--timeout" => o.timeout = Some(val("--timeout")?.parse().context("--timeout must be a number")?),
            "-o" | "--out" => o.out = Some(val("-o")?),
            "--hub-port" => o.hub_port = Some(val("--hub-port")?.parse().context("--hub-port must be a number")?),
            "--name" => o.name = Some(val("--name")?),
            "-h" | "--help" => {
                print!("{}", USAGE);
                std::process::exit(0);
            }
            s if s.starts_with("--") => bail!("unknown option {} (try --help)", s),
            _ => o.positional.push(a),
        }
    }
    Ok(o)
}

fn main() {
    let rt = tokio::runtime::Runtime::new().expect("tokio");
    let code = match rt.block_on(real_main()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("collabvnc: {:#}", e);
            1
        }
    };
    std::process::exit(code);
}

async fn real_main() -> Result<i32> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print!("{}", USAGE);
        return Ok(0);
    }
    if matches!(args[0].as_str(), "-V" | "--version") {
        println!("collabvnc {}", collabvnc_core::version::label());
        return Ok(0);
    }
    let cmd = args.remove(0);
    let o = parse(args)?;
    let host = o.positional.first().ok_or_else(|| anyhow!("{} needs a host (try --help)", cmd))?;
    let (host, vnc_port) = parse_host(host)?;
    let is_mcp = cmd == "mcp";
    if is_mcp {
        // stdout is the protocol: logs go to stderr.
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
            )
            .init();
    }
    let target = Target {
        hub_port: o.hub_port.unwrap_or(vnc_port.saturating_add(1)),
        host,
        vnc_port,
        name: o.name.clone().unwrap_or_else(|| if is_mcp { "AI agent".into() } else { "collabvnc CLI".into() }),
        password: std::sync::Mutex::new(std::env::var("COLLABVNC_PASSWORD").ok().filter(|p| !p.is_empty())),
        can_ask: !is_mcp,
    };
    let arg = |i: usize, what: &str| -> Result<String> {
        o.positional.get(i).cloned().ok_or_else(|| anyhow!("{} needs {} (try --help)", cmd, what))
    };

    match cmd.as_str() {
        "run" => {
            let command = if o.rest.is_empty() { o.positional[1..].join(" ") } else { o.rest.join(" ") };
            if command.trim().is_empty() {
                bail!("run needs a command: collabvnc run <host> -- <command>");
            }
            let hub = target.hub().await?;
            if !hub.features().commands {
                bail!(
                    "{} doesn't allow commands (it needs a server password and --allow-commands)",
                    target.label()
                );
            }
            let mut stdout = std::io::stdout();
            let mut stderr = std::io::stderr();
            let done = hub
                .run(&command, o.shell.clone(), o.cwd.clone(), o.timeout, |stream, data| {
                    use std::io::Write;
                    if stream == "stderr" {
                        let _ = stderr.write_all(data.as_bytes());
                        let _ = stderr.flush();
                    } else {
                        let _ = stdout.write_all(data.as_bytes());
                        let _ = stdout.flush();
                    }
                })
                .await?;
            if let Some(e) = &done.error {
                eprintln!("collabvnc: {}", e);
            }
            Ok(done.code.unwrap_or(if done.error.as_deref().unwrap_or("").starts_with("stopped after") { 124 } else { 1 }))
        }
        "ls" => {
            let hub = target.hub().await?;
            let (path, entries) = hub.list_dir(o.positional.get(1).map(String::as_str).unwrap_or("")).await?;
            println!("{}", path);
            for e in entries {
                if e.is_dir {
                    println!("  {}/", e.name);
                } else {
                    println!("  {:<40} {:>12}", e.name, e.size);
                }
            }
            Ok(0)
        }
        "get" => {
            let remote = arg(1, "a remote path")?;
            let local = match o.positional.get(2) {
                Some(l) => PathBuf::from(l),
                None => PathBuf::from(remote.rsplit(['/', '\\']).next().unwrap_or("download")),
            };
            let data = target.hub().await?.read_file(&remote, u64::MAX).await?;
            std::fs::write(&local, &data).with_context(|| format!("cannot write {}", local.display()))?;
            eprintln!("{} bytes -> {}", data.len(), local.display());
            Ok(0)
        }
        "put" => {
            let local = PathBuf::from(arg(1, "a local file")?);
            let remote = arg(2, "a remote path")?;
            let data = std::fs::read(&local).with_context(|| format!("cannot read {}", local.display()))?;
            let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "upload".into());
            let written = target.hub().await?.write_file(&remote, &name, &data).await?;
            eprintln!("{} bytes -> {}", data.len(), written);
            Ok(0)
        }
        "chat" => {
            let text = o.positional[1..].join(" ");
            if text.trim().is_empty() {
                bail!("chat needs a message");
            }
            let hub = target.hub().await?;
            hub.send_chat(&text)?;
            // Let it go out before the connection closes.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            Ok(0)
        }
        "screenshot" => {
            let screen = target.screen().await?;
            let shot = screen.screenshot().await?;
            let out = o.out.clone().unwrap_or_else(|| "screenshot.jpg".into());
            let mut f = tokio::fs::File::create(&out).await.with_context(|| format!("cannot write {}", out))?;
            f.write_all(&shot.jpeg).await?;
            eprintln!("{}x{} (screen {}x{}) -> {}", shot.width, shot.height, shot.screen_w, shot.screen_h, out);
            Ok(0)
        }
        "info" => {
            let hub = target.hub().await?;
            let f = hub.features();
            println!("server:            {}", target.label());
            println!("password required: {}", if f.login { "yes" } else { "no" });
            println!("encrypted channel: {}", if hub.tls { "yes (TLS)" } else { "no" });
            if let Some(fp) = &hub.fingerprint {
                println!("identity:          {}", fp);
            }
            println!("commands:          {}", if f.commands { "allowed" } else { "off" });
            println!("file transfer:     {}", if f.file_transfer { "on" } else { "off" });
            Ok(0)
        }
        "who" => {
            let hub = target.hub().await?;
            match hub.who().await? {
                None => bail!("{} doesn't say who's using it (an older server)", target.label()),
                Some((_, 0)) => {
                    println!("{} doesn't track who's using it (--in-use-minutes 0).", target.label());
                    Ok(0)
                }
                Some((users, window)) if users.is_empty() => {
                    println!("Nobody has used {} in the last {} min.", target.label(), window / 60);
                    Ok(0)
                }
                Some((users, window)) => {
                    println!("In use: mouse or keyboard in the last {} min, most recent first:", window / 60);
                    for u in users {
                        let who = match u.kind.as_str() {
                            "local" => format!("{} (at the computer itself)", u.name),
                            "agent" => format!("{} (AI agent)", u.name),
                            "vnc" => "a VNC viewer that doesn't give a name".to_string(),
                            _ => u.name.clone(),
                        };
                        let ago = match u.idle_secs {
                            0..=4 => "just now".to_string(),
                            s @ 5..=59 => format!("{} s ago", s),
                            s => format!("{} min ago", (s + 30) / 60),
                        };
                        println!("  {}  {}", who, ago);
                    }
                    Ok(3)
                }
            }
        }
        "forget" => {
            let key = format!("{}:{}", target.host, target.hub_port);
            if target.known().forget(&key) {
                println!("Forgot the identity of {}. The next connection trusts whatever it presents.", key);
            } else {
                println!("No identity was remembered for {}.", key);
            }
            Ok(0)
        }
        "mcp" => {
            mcp::serve(target).await?;
            Ok(0)
        }
        other => bail!("unknown command {} (try --help)", other),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hosts_parse_with_and_without_ports() {
        assert_eq!(super::parse_host("box").unwrap(), ("box".into(), 5900));
        assert_eq!(super::parse_host("10.0.0.2:5910").unwrap(), ("10.0.0.2".into(), 5910));
        assert_eq!(super::parse_host("[::1]:5900").unwrap(), ("::1".into(), 5900));
        assert_eq!(super::parse_host("fe80::1").unwrap(), ("fe80::1".into(), 5900));
    }
}
