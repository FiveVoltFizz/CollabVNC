//! Commands and terminals on the host, for viewers allowed to use them.
//!
//! Two kinds, both owned by the collaboration connection that started them
//! and stopped when it closes:
//!   * a command: run once, its output streamed back, then its exit code
//!     (what scripts, the `collabvnc` CLI and AI agents use);
//!   * a terminal: an interactive shell in a real pseudo-terminal (ConPTY on
//!     Windows), for the terminal panel in the clients.
//!
//! They run as the user the server runs as, with that user's rights.

use base64::Engine;
use collabvnc_core::collab_wire::ServerMsg;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tracing::warn;

/// Output one command may send before it's stopped, so a runaway command
/// can't fill the server's memory.
const MAX_OUTPUT: usize = 32 * 1024 * 1024;

type Tx = mpsc::UnboundedSender<String>;

fn send(tx: &Tx, msg: &ServerMsg) {
    let _ = tx.send(crate::to_line(msg));
}

/// The commands and terminals of one connection.
#[derive(Default)]
pub struct Jobs {
    commands: HashMap<String, AbortHandle>,
    terms: HashMap<String, Term>,
}

struct Term {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

impl Jobs {
    /// Run `command`; output and the exit follow on `tx`.
    pub fn start_command(
        &mut self,
        tx: &Tx,
        req_id: String,
        command: String,
        shell: Option<String>,
        cwd: Option<String>,
        timeout: Option<u64>,
    ) {
        self.commands.retain(|_, h| !h.is_finished());
        if self.commands.contains_key(&req_id) {
            send(tx, &ServerMsg::ExecExit { req_id, code: None, error: Some("that id is already running".into()) });
            return;
        }
        let tx2 = tx.clone();
        let id = req_id.clone();
        let task = tokio::spawn(async move {
            let (code, error) = run(&tx2, &id, &command, shell.as_deref(), cwd.as_deref(), timeout).await;
            send(&tx2, &ServerMsg::ExecExit { req_id: id, code, error });
        });
        self.commands.insert(req_id, task.abort_handle());
    }

    pub fn cancel_command(&mut self, tx: &Tx, req_id: &str) {
        if let Some(h) = self.commands.remove(req_id) {
            if !h.is_finished() {
                // Dropping the task drops the child, which kills it.
                h.abort();
                send(tx, &ServerMsg::ExecExit { req_id: req_id.into(), code: None, error: Some("cancelled".into()) });
            }
        }
    }

    pub fn open_terminal(&mut self, tx: &Tx, term_id: String, cols: u16, rows: u16, shell: Option<String>) -> Result<(), String> {
        if self.terms.contains_key(&term_id) {
            return Err("that terminal is already open".into());
        }
        let pair = native_pty_system()
            .openpty(size(cols, rows))
            .map_err(|e| format!("cannot open a terminal: {e}"))?;
        let child = pair
            .slave
            .spawn_command(terminal_command(shell.as_deref())?)
            .map_err(|e| format!("cannot start the shell: {e}"))?;
        drop(pair.slave);
        let killer = child.clone_killer();
        let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer = pair.master.take_writer().map_err(|e| e.to_string())?;

        // Output: a thread, since the terminal's reads block.
        let tx_out = tx.clone();
        let id = term_id.clone();
        std::thread::Builder::new()
            .name("collabvnc-term-out".into())
            .spawn(move || pump_terminal(reader, &tx_out, &id))
            .map_err(|e| e.to_string())?;
        // Its exit: another thread waits for the shell.
        let tx_exit = tx.clone();
        let id = term_id.clone();
        let mut child = child;
        std::thread::Builder::new()
            .name("collabvnc-term-wait".into())
            .spawn(move || {
                let (code, error) = match child.wait() {
                    Ok(s) => (Some(s.exit_code() as i32), None),
                    Err(e) => (None, Some(e.to_string())),
                };
                send(&tx_exit, &ServerMsg::TermExit { term_id: id, code, error });
            })
            .map_err(|e| e.to_string())?;

        self.terms.insert(term_id, Term { master: pair.master, writer, killer });
        Ok(())
    }

    pub fn terminal_input(&mut self, term_id: &str, data: &str) {
        if let Some(t) = self.terms.get_mut(term_id) {
            if let Err(e) = t.writer.write_all(data.as_bytes()).and_then(|_| t.writer.flush()) {
                warn!("terminal {} input: {}", term_id, e);
            }
        }
    }

    pub fn resize_terminal(&mut self, term_id: &str, cols: u16, rows: u16) {
        if let Some(t) = self.terms.get(term_id) {
            let _ = t.master.resize(size(cols, rows));
        }
    }

    pub fn close_terminal(&mut self, term_id: &str) {
        if let Some(mut t) = self.terms.remove(term_id) {
            let _ = t.killer.kill();
            // Dropping the master ends the output thread (ConPTY keeps its
            // reads open until then).
        }
    }

    /// The connection closed: stop everything it started.
    pub fn stop_all(&mut self) {
        for (_, h) in self.commands.drain() {
            h.abort();
        }
        for (_, mut t) in self.terms.drain() {
            let _ = t.killer.kill();
        }
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { rows: rows.clamp(2, 500), cols: cols.clamp(10, 1000), pixel_width: 0, pixel_height: 0 }
}

fn pump_terminal(mut reader: Box<dyn Read + Send>, tx: &Tx, term_id: &str) {
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.send(crate::to_line(&ServerMsg::TermOutput { term_id: term_id.into(), data: b64.encode(&buf[..n]) })).is_err() {
                    break; // the connection went
                }
            }
        }
    }
}

/// The interactive shell: PowerShell on Windows, the user's login shell
/// elsewhere.
fn terminal_command(shell: Option<&str>) -> Result<CommandBuilder, String> {
    let mut cmd = match shell.unwrap_or("") {
        "" if cfg!(windows) => CommandBuilder::new("powershell.exe"),
        "" => {
            let sh = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
            let mut c = CommandBuilder::new(sh);
            c.arg("-l");
            c
        }
        "powershell" => CommandBuilder::new(if cfg!(windows) { "powershell.exe" } else { "pwsh" }),
        "pwsh" => CommandBuilder::new("pwsh"),
        "cmd" if cfg!(windows) => CommandBuilder::new("cmd.exe"),
        s @ ("sh" | "bash" | "zsh") if !cfg!(windows) => {
            let mut c = CommandBuilder::new(s);
            c.arg("-l");
            c
        }
        other => return Err(format!("no shell called {other:?} here")),
    };
    cmd.cwd(home());
    cmd.env("TERM", "xterm-256color");
    Ok(cmd)
}

fn home() -> std::path::PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(Into::into)
        .unwrap_or_else(|| ".".into())
}

/// The process for a one-off command in `shell`.
fn command_for(shell: Option<&str>, command: &str) -> Result<std::process::Command, String> {
    let shell = shell.unwrap_or(if cfg!(windows) { "powershell" } else { "sh" });
    let cmd = match shell {
        "powershell" | "pwsh" => {
            let exe = if shell == "pwsh" || !cfg!(windows) { "pwsh" } else { "powershell.exe" };
            // The command travels base64-encoded inside the -Command text, so
            // there's no quoting to get wrong (-EncodedCommand would do that
            // too, but makes PowerShell write its errors as CLIXML). UTF-8
            // output, no progress bars, and a native command's exit code as
            // the exit code.
            let b64 = base64::engine::general_purpose::STANDARD.encode(command.as_bytes());
            let script = format!(
                "$ProgressPreference='SilentlyContinue'; [Console]::OutputEncoding=[Text.Encoding]::UTF8; \
                 & ([scriptblock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{b64}')))); $ok = $?; \
                 if ($LASTEXITCODE) {{ exit $LASTEXITCODE }} elseif (-not $ok) {{ exit 1 }}"
            );
            let mut c = std::process::Command::new(exe);
            c.args(["-NoLogo", "-NoProfile", "-NonInteractive"]);
            if cfg!(windows) {
                c.args(["-ExecutionPolicy", "Bypass"]);
            }
            c.arg("-Command").arg(script);
            c
        }
        #[cfg(windows)]
        "cmd" => {
            use std::os::windows::process::CommandExt;
            let mut c = std::process::Command::new("cmd.exe");
            // cmd parses its own command line: hand it over untouched.
            c.raw_arg(format!("/D /S /C \"{command}\""));
            c
        }
        #[cfg(not(windows))]
        "sh" | "bash" | "zsh" => {
            let mut c = std::process::Command::new(shell);
            c.arg("-c").arg(command);
            c
        }
        other => return Err(format!("no shell called {other:?} here")),
    };
    Ok(cmd)
}

/// Run one command to completion. Returns its exit code, or why there is none.
pub(crate) async fn run(
    tx: &Tx,
    req_id: &str,
    command: &str,
    shell: Option<&str>,
    cwd: Option<&str>,
    timeout: Option<u64>,
) -> (Option<i32>, Option<String>) {
    let mut std_cmd = match command_for(shell, command) {
        Ok(c) => c,
        Err(e) => return (None, Some(e)),
    };
    std_cmd.current_dir(match cwd {
        Some(d) if !d.is_empty() => d.into(),
        _ => home(),
    });
    std_cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut cmd = tokio::process::Command::from(std_cmd);
    cmd.kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (None, Some(format!("cannot start it: {e}"))),
    };

    let total = Arc::new(AtomicUsize::new(0));
    let out = child.stdout.take().map(|r| tokio::spawn(pump(r, tx.clone(), req_id.to_string(), "stdout", total.clone())));
    let err = child.stderr.take().map(|r| tokio::spawn(pump(r, tx.clone(), req_id.to_string(), "stderr", total.clone())));

    let limit = async {
        match timeout {
            Some(s) if s > 0 => tokio::time::sleep(Duration::from_secs(s)).await,
            _ => std::future::pending().await,
        }
    };
    let flood = async {
        while total.load(Ordering::Relaxed) <= MAX_OUTPUT {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let result = tokio::select! {
        s = child.wait() => match s {
            Ok(s) => (s.code(), None),
            Err(e) => (None, Some(e.to_string())),
        },
        _ = limit => {
            let _ = child.kill().await;
            (None, Some(format!("stopped after {} s", timeout.unwrap_or(0))))
        }
        _ = flood => {
            let _ = child.kill().await;
            (None, Some(format!("stopped: more than {} MB of output", MAX_OUTPUT / (1024 * 1024))))
        }
    };
    // The rest of the output before the exit.
    for t in [out, err].into_iter().flatten() {
        let _ = tokio::time::timeout(Duration::from_secs(2), t).await;
    }
    result
}

async fn pump<R: tokio::io::AsyncRead + Unpin>(mut r: R, tx: Tx, req_id: String, stream: &'static str, total: Arc<AtomicUsize>) {
    let mut buf = vec![0u8; 16 * 1024];
    let mut carry: Vec<u8> = Vec::new();
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if total.fetch_add(n, Ordering::Relaxed) > MAX_OUTPUT {
            break;
        }
        carry.extend_from_slice(&buf[..n]);
        let text = take_utf8(&mut carry);
        if !text.is_empty() {
            send(&tx, &ServerMsg::ExecOutput { req_id: req_id.clone(), stream: stream.into(), data: text });
        }
    }
    if !carry.is_empty() {
        let text = String::from_utf8_lossy(&carry).into_owned();
        send(&tx, &ServerMsg::ExecOutput { req_id, stream: stream.into(), data: text });
    }
}

/// Take the decodable text from the front of `buf`, leaving a character cut
/// off at the end of a read for the next one.
fn take_utf8(buf: &mut Vec<u8>) -> String {
    let keep = match std::str::from_utf8(buf) {
        Ok(_) => 0,
        Err(e) if e.error_len().is_none() => buf.len() - e.valid_up_to(),
        Err(_) => 0,
    };
    let rest = buf.split_off(buf.len() - keep);
    let text = String::from_utf8_lossy(buf).into_owned();
    *buf = rest;
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_split_across_reads_waits_for_its_end() {
        let mut b = "aé".as_bytes()[..2].to_vec(); // "a" + first byte of "é"
        assert_eq!(take_utf8(&mut b), "a");
        assert_eq!(b.len(), 1);
        b.push("é".as_bytes()[1]);
        assert_eq!(take_utf8(&mut b), "é");
        assert!(b.is_empty());
    }

    #[tokio::test]
    async fn a_command_streams_its_output_and_exit_code() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cmd = if cfg!(windows) { "Write-Output hello; exit 3" } else { "echo hello; exit 3" };
        let (code, err) = run(&tx, "t", cmd, None, None, Some(60)).await;
        assert_eq!((code, err), (Some(3), None));
        drop(tx);
        let mut out = String::new();
        while let Some(line) = rx.recv().await {
            if let Ok(ServerMsg::ExecOutput { data, stream, .. }) = serde_json::from_str(&line) {
                if stream == "stdout" {
                    out.push_str(&data);
                }
            }
        }
        assert_eq!(out.trim(), "hello");
    }

    #[tokio::test]
    async fn a_command_past_its_time_limit_is_stopped() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let cmd = if cfg!(windows) { "Start-Sleep 30" } else { "sleep 30" };
        let (code, err) = run(&tx, "t", cmd, None, None, Some(1)).await;
        assert_eq!(code, None);
        assert!(err.unwrap().contains("stopped after 1 s"));
    }
}
