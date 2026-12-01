//! `collabvnc mcp <host>`: a Model Context Protocol server on stdin/stdout,
//! so an AI agent (Claude Code, Claude Desktop, or any MCP client) can use a
//! CollabVNC server: run commands, read and write files, chat with the
//! people watching, and see and control the screen.
//!
//! Commands are the fast, exact way to do most things; the screen tools are
//! for programs with no command line, and for checking what people see.

use crate::hub::Hub;
use crate::screen::Screen;
use crate::Target;
use collabvnc_vnc::agent::{self, text};
use anyhow::{anyhow, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Mutex};

struct State {
    target: Target,
    hub: Mutex<Option<Arc<Hub>>>,
    screen: Mutex<Option<Arc<Screen>>>,
}

impl State {
    async fn hub(&self) -> Result<Arc<Hub>> {
        let mut h = self.hub.lock().await;
        if let Some(hub) = h.as_ref().filter(|h| h.is_open()) {
            return Ok(hub.clone());
        }
        let hub = Arc::new(self.target.hub().await?);
        *h = Some(hub.clone());
        Ok(hub)
    }

    async fn screen(&self) -> Result<Arc<Screen>> {
        let mut s = self.screen.lock().await;
        if let Some(sc) = s.as_ref().filter(|s| s.is_running()) {
            return Ok(sc.clone());
        }
        let sc = Arc::new(self.target.screen().await?);
        *s = Some(sc.clone());
        Ok(sc)
    }
}

pub async fn serve(target: Target) -> Result<()> {
    let state = Arc::new(State { target, hub: Mutex::new(None), screen: Mutex::new(None) });
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(v) = out_rx.recv().await {
            let mut line = v.to_string();
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else { continue }; // a notification
        let reply = |result: std::result::Result<Value, (i64, String)>| match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, m)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": m } }),
        };
        match method.as_str() {
            "initialize" => {
                let version = params
                    .get("protocolVersion")
                    .and_then(|v| v.as_str())
                    .unwrap_or("2025-06-18")
                    .to_string();
                let _ = out_tx.send(reply(Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "collabvnc", "version": collabvnc_core::version::label() },
                    "instructions": agent::INSTRUCTIONS,
                }))));
            }
            "ping" => {
                let _ = out_tx.send(reply(Ok(json!({}))));
            }
            "tools/list" => {
                let _ = out_tx.send(reply(Ok(json!({ "tools": agent::tools() }))));
            }
            "tools/call" => {
                let state = state.clone();
                let out = out_tx.clone();
                tokio::spawn(async move {
                    let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                    let args = params.get("arguments").cloned().unwrap_or(json!({}));
                    let result = match call(&state, &name, &args).await {
                        Ok(content) => json!({ "content": content, "isError": false }),
                        Err(e) => json!({ "content": [text(format!("{:#}", e))], "isError": true }),
                    };
                    let _ = out.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                });
            }
            _ => {
                let _ = out_tx.send(reply(Err((-32601, format!("no method {}", method)))));
            }
        }
    }
    drop(out_tx);
    let _ = writer.await;
    Ok(())
}

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}
fn f(a: &Value, k: &str) -> Result<f64> {
    a.get(k).and_then(|v| v.as_f64()).ok_or_else(|| anyhow!("{} is required", k))
}
fn i(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(|v| v.as_i64())
}

async fn shot(screen: &Screen) -> Result<Vec<Value>> {
    let sh = screen.screenshot().await?;
    Ok(vec![
        json!({
            "type": "image",
            "data": base64::engine::general_purpose::STANDARD.encode(&sh.jpeg),
            "mimeType": "image/jpeg"
        }),
        text(format!(
            "Screenshot {}x{} (the screen is {}x{}). Coordinates are pixels of this image.",
            sh.width, sh.height, sh.screen_w, sh.screen_h
        )),
    ])
}

async fn after(screen: &Screen, a: &Value, done: &str) -> Result<Vec<Value>> {
    if a.get("screenshot_after").and_then(|v| v.as_bool()) == Some(false) {
        return Ok(vec![text(done)]);
    }
    // Let the screen react first.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut v = vec![text(done)];
    v.extend(shot(screen).await?);
    Ok(v)
}

async fn call(st: &State, name: &str, a: &Value) -> Result<Vec<Value>> {
    match name {
        "run_command" => {
            let command = s(a, "command").ok_or_else(|| anyhow!("command is required"))?;
            let hub = st.hub().await?;
            if !hub.features().commands {
                return Err(anyhow!(
                    "this server doesn't allow commands. Its owner can turn them on: a server password \
                     and --allow-commands (the installer's \"Allow commands\" option)"
                ));
            }
            let (mut out, mut err) = (String::new(), String::new());
            let done = hub
                .run(
                    command,
                    s(a, "shell").map(str::to_string),
                    s(a, "cwd").map(str::to_string),
                    Some(i(a, "timeout_seconds").unwrap_or(120).max(1) as u64),
                    |stream, data| if stream == "stderr" { err.push_str(data) } else { out.push_str(data) },
                )
                .await?;
            let t = agent::command_report(done.code, done.error.as_deref(), &out, &err);
            Ok(vec![text(t)])
        }
        "list_directory" => {
            let (path, entries) = st.hub().await?.list_dir(s(a, "path").unwrap_or("")).await?;
            let mut t = format!("{}\n", path);
            for e in entries {
                if e.is_dir {
                    t.push_str(&format!("  {}/\n", e.name));
                } else {
                    t.push_str(&format!("  {}  ({} bytes)\n", e.name, e.size));
                }
            }
            Ok(vec![text(t)])
        }
        "read_file" => {
            let path = s(a, "path").ok_or_else(|| anyhow!("path is required"))?;
            let max = i(a, "max_bytes").unwrap_or(1_000_000).max(1) as u64;
            let data = st.hub().await?.read_file(path, max).await?;
            match String::from_utf8(data) {
                Ok(t) => Ok(vec![text(t)]),
                Err(e) => Ok(vec![text(format!(
                    "{} is {} bytes of binary data (not UTF-8 text); not shown.",
                    path,
                    e.as_bytes().len()
                ))]),
            }
        }
        "write_file" => {
            let path = s(a, "path").ok_or_else(|| anyhow!("path is required"))?;
            let content = s(a, "content").ok_or_else(|| anyhow!("content is required"))?;
            let name = path.rsplit(['/', '\\']).next().unwrap_or("file");
            let written = st.hub().await?.write_file(path, name, content.as_bytes()).await?;
            Ok(vec![text(format!("wrote {} bytes to {}", content.len(), written))])
        }
        "read_chat" => {
            let n = i(a, "count").unwrap_or(20).clamp(1, 500) as usize;
            let msgs = st.hub().await?.recent_chat(n);
            if msgs.is_empty() {
                return Ok(vec![text("No chat messages.")]);
            }
            let t: Vec<String> = msgs.iter().map(|m| format!("{}: {}", m.author, m.text)).collect();
            Ok(vec![text(t.join("\n"))])
        }
        "send_chat" => {
            let t = s(a, "text").ok_or_else(|| anyhow!("text is required"))?;
            st.hub().await?.send_chat(t)?;
            Ok(vec![text("sent")])
        }
        "screenshot" => shot(&*st.screen().await?).await,
        "click" => {
            let sc = st.screen().await?;
            let (x, y) = (f(a, "x")?, f(a, "y")?);
            let count = i(a, "count").unwrap_or(1).max(1) as u32;
            sc.click(x, y, s(a, "button").unwrap_or("left"), count).await?;
            after(&sc, a, &format!("clicked at ({}, {})", x, y)).await
        }
        "move_mouse" => {
            let sc = st.screen().await?;
            sc.move_to(f(a, "x")?, f(a, "y")?).await?;
            after(&sc, a, "moved").await
        }
        "drag" => {
            let sc = st.screen().await?;
            sc.drag(f(a, "x1")?, f(a, "y1")?, f(a, "x2")?, f(a, "y2")?, s(a, "button").unwrap_or("left")).await?;
            after(&sc, a, "dragged").await
        }
        "scroll" => {
            let sc = st.screen().await?;
            let (dx, dy) = (i(a, "dx").unwrap_or(0) as i32, i(a, "dy").unwrap_or(0) as i32);
            sc.scroll(f(a, "x")?, f(a, "y")?, dx, dy).await?;
            after(&sc, a, "scrolled").await
        }
        "type_text" => {
            let sc = st.screen().await?;
            let t = s(a, "text").ok_or_else(|| anyhow!("text is required"))?;
            sc.type_text(t).await?;
            after(&sc, a, "typed").await
        }
        "key" => {
            let sc = st.screen().await?;
            let k = s(a, "keys").ok_or_else(|| anyhow!("keys is required"))?;
            sc.key(k).await?;
            after(&sc, a, &format!("pressed {}", k)).await
        }
        "server_info" => {
            let hub = st.hub().await?;
            let f = hub.features();
            Ok(vec![text(format!(
                "host: {}\ncommands: {}\nfile transfer: {}\npassword required: {}\nencrypted channel: {}{}",
                st.target.label(),
                if f.commands { "allowed" } else { "off" },
                if f.file_transfer { "on" } else { "off" },
                if f.login { "yes" } else { "no" },
                if hub.tls { "yes (TLS)" } else { "no" },
                hub.fingerprint.as_deref().map(|fp| format!("\nidentity: {}", fp)).unwrap_or_default(),
            ))])
        }
        other => Err(anyhow!("no tool called {}", other)),
    }
}
