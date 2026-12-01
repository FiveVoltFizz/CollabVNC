//! A connection to a server's collaboration channel, for the CLI and the MCP
//! server: run commands, use files and chat, with replies matched to requests.

use anyhow::{anyhow, bail, Result};
use base64::Engine;
use collabvnc_core::collab_conn::{self, CollabError, KnownHosts};
use collabvnc_core::collab_wire::{ClientMsg, CollabChatMsg, FileEntry, InUser, ServerMsg};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

/// What the server offers (its `Features` message).
#[derive(Clone, Copy, Default, Debug)]
pub struct Features {
    pub login: bool,
    pub commands: bool,
    pub file_transfer: bool,
}

pub struct Hub {
    tx: mpsc::UnboundedSender<ClientMsg>,
    /// Request id → where its replies go.
    waiters: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<ServerMsg>>>>,
    pub chat: Arc<Mutex<Vec<CollabChatMsg>>>,
    /// None until the server says (older servers never do).
    pub features: Arc<Mutex<Option<Features>>>,
    pub tls: bool,
    pub fingerprint: Option<String>,
    /// The latest `InUse`: who's using the computer, and the window in
    /// seconds.
    in_use: Arc<Mutex<Option<(Vec<InUser>, u64)>>>,
    open: Arc<AtomicBool>,
    next_id: AtomicU64,
    name: String,
}

/// The output of a finished command.
pub struct Finished {
    pub code: Option<i32>,
    pub error: Option<String>,
}

impl Hub {
    pub async fn connect(
        host: &str,
        port: u16,
        password: Option<&str>,
        known: &KnownHosts,
        name: &str,
    ) -> std::result::Result<Self, CollabError> {
        let conn = collab_conn::connect(host, port, password, known).await?;
        let collab_conn::Connection { mut lines, mut writer, sync, tls, fingerprint, .. } = conn;

        let chat = Arc::new(Mutex::new(match sync {
            ServerMsg::Sync { chat, .. } => chat,
            _ => Vec::new(),
        }));
        let features = Arc::new(Mutex::new(None));
        let waiters: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<ServerMsg>>>> = Arc::default();
        let open = Arc::new(AtomicBool::new(true));
        let in_use: Arc<Mutex<Option<(Vec<InUser>, u64)>>> = Arc::default();

        let (tx, mut rx) = mpsc::unbounded_channel::<ClientMsg>();
        let open_w = open.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                let Ok(mut line) = serde_json::to_string(&msg) else { continue };
                line.push('\n');
                if writer.write_all(line.as_bytes()).await.is_err() || writer.flush().await.is_err() {
                    break;
                }
            }
            open_w.store(false, Ordering::Relaxed);
        });

        let (chat_r, feat_r, wait_r, open_r) = (chat.clone(), features.clone(), waiters.clone(), open.clone());
        let in_use_r = in_use.clone();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(msg) = serde_json::from_str::<ServerMsg>(&line) else { continue };
                let key = match &msg {
                    ServerMsg::ExecOutput { req_id, .. }
                    | ServerMsg::ExecExit { req_id, .. }
                    | ServerMsg::FileListResp { req_id, .. } => Some(req_id.clone()),
                    ServerMsg::FileInfo { transfer_id, .. }
                    | ServerMsg::FileChunk { transfer_id, .. }
                    | ServerMsg::FileComplete { transfer_id, .. } => Some(transfer_id.clone()),
                    _ => None,
                };
                match (&msg, key) {
                    (_, Some(k)) => {
                        if let Some(w) = wait_r.lock().unwrap().get(&k) {
                            let _ = w.send(msg);
                        }
                    }
                    (ServerMsg::Chat { msg: m }, _) => {
                        let mut c = chat_r.lock().unwrap();
                        if !c.iter().any(|x| x.id == m.id) {
                            c.push(m.clone());
                        }
                    }
                    (ServerMsg::Sync { chat, .. }, _) => *chat_r.lock().unwrap() = chat.clone(),
                    (ServerMsg::InUse { users, window_secs }, _) => {
                        *in_use_r.lock().unwrap() = Some((users.clone(), *window_secs));
                    }
                    (ServerMsg::Features { login, commands, file_transfer, .. }, _) => {
                        *feat_r.lock().unwrap() = Some(Features {
                            login: *login,
                            commands: *commands,
                            file_transfer: *file_transfer,
                        });
                    }
                    _ => {}
                }
            }
            open_r.store(false, Ordering::Relaxed);
            // Wake everyone still waiting.
            wait_r.lock().unwrap().clear();
        });

        let _ = tx.send(ClientMsg::Hello { name: name.to_string() });
        let hub = Self {
            tx,
            waiters,
            chat,
            features,
            tls,
            fingerprint,
            in_use,
            open,
            next_id: AtomicU64::new(1),
            name: name.to_string(),
        };
        // Features follows Sync and Monitors at once; give it a moment.
        for _ in 0..50 {
            if hub.features.lock().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(hub)
    }

    /// Who has used the computer's mouse or keyboard recently, and how recent
    /// counts (seconds). None from a server that doesn't track it.
    pub async fn who(&self) -> Result<Option<(Vec<InUser>, u64)>> {
        *self.in_use.lock().unwrap() = None;
        self.tx.send(ClientMsg::WhoIsUsing).map_err(|_| anyhow!("the connection closed"))?;
        for _ in 0..100 {
            if let Some(answer) = self.in_use.lock().unwrap().clone() {
                return Ok(Some(answer));
            }
            if !self.is_open() {
                bail!("the connection closed");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(None)
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    /// What the server offers. An older server, which doesn't say, offers
    /// files but no commands.
    pub fn features(&self) -> Features {
        self.features
            .lock()
            .unwrap()
            .unwrap_or(Features { login: false, commands: false, file_transfer: true })
    }

    fn id(&self, kind: &str) -> String {
        format!("{}-{}-{}", kind, std::process::id(), self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    fn wait_for(&self, id: &str) -> mpsc::UnboundedReceiver<ServerMsg> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.waiters.lock().unwrap().insert(id.to_string(), tx);
        rx
    }

    fn done(&self, id: &str) {
        self.waiters.lock().unwrap().remove(id);
    }

    fn send(&self, msg: ClientMsg) -> Result<()> {
        self.tx.send(msg).map_err(|_| anyhow!("the connection to the server closed"))
    }

    /// Run `command` on the host. `on_output(stream, text)` gets its output as
    /// it comes ("stdout" / "stderr").
    pub async fn run(
        &self,
        command: &str,
        shell: Option<String>,
        cwd: Option<String>,
        timeout_secs: Option<u64>,
        mut on_output: impl FnMut(&str, &str),
    ) -> Result<Finished> {
        let id = self.id("exec");
        let mut rx = self.wait_for(&id);
        self.send(ClientMsg::ExecStart {
            req_id: id.clone(),
            command: command.to_string(),
            shell,
            cwd,
            timeout_secs,
        })?;
        let result = loop {
            match rx.recv().await {
                Some(ServerMsg::ExecOutput { stream, data, .. }) => on_output(&stream, &data),
                Some(ServerMsg::ExecExit { code, error, .. }) => break Ok(Finished { code, error }),
                Some(_) => {}
                None => break Err(anyhow!("the connection to the server closed")),
            }
        };
        self.done(&id);
        result
    }

    pub async fn list_dir(&self, path: &str) -> Result<(String, Vec<FileEntry>)> {
        let id = self.id("ls");
        let mut rx = self.wait_for(&id);
        self.send(ClientMsg::FileListReq { req_id: id.clone(), path: path.to_string() })?;
        let r = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await;
        self.done(&id);
        match r {
            Ok(Some(ServerMsg::FileListResp { path, entries, error, .. })) => match error {
                Some(e) => bail!("{}", e),
                None => Ok((path, entries)),
            },
            Ok(_) => bail!("the connection to the server closed"),
            Err(_) => bail!("no answer from the server"),
        }
    }

    /// Download a host file, up to `max` bytes.
    pub async fn read_file(&self, path: &str, max: u64) -> Result<Vec<u8>> {
        let id = self.id("get");
        let mut rx = self.wait_for(&id);
        self.send(ClientMsg::FileGet { transfer_id: id.clone(), path: path.to_string() })?;
        let b64 = base64::engine::general_purpose::STANDARD;
        let mut data = Vec::new();
        let result = loop {
            match tokio::time::timeout(Duration::from_secs(60), rx.recv()).await {
                Ok(Some(ServerMsg::FileInfo { size, .. })) if size > max => {
                    let _ = self.send(ClientMsg::FileCancel { transfer_id: id.clone() });
                    break Err(anyhow!("{} is {} bytes, over the {} byte limit", path, size, max));
                }
                Ok(Some(ServerMsg::FileChunk { data: d, .. })) => {
                    data.extend(b64.decode(d.as_bytes()).map_err(|_| anyhow!("bad data from the server"))?);
                    if data.len() as u64 > max {
                        break Err(anyhow!("{} is over the {} byte limit", path, max));
                    }
                }
                Ok(Some(ServerMsg::FileComplete { ok, error, .. })) => {
                    break if ok { Ok(std::mem::take(&mut data)) } else { Err(anyhow!("{}", error.unwrap_or_default())) };
                }
                Ok(Some(_)) => {}
                Ok(None) => break Err(anyhow!("the connection to the server closed")),
                Err(_) => break Err(anyhow!("the server stopped sending")),
            }
        };
        self.done(&id);
        result
    }

    /// Upload `data` to `dest` on the host (a folder ending in a separator
    /// keeps `name`). Returns the path written.
    pub async fn write_file(&self, dest: &str, name: &str, data: &[u8]) -> Result<String> {
        let id = self.id("put");
        let mut rx = self.wait_for(&id);
        self.send(ClientMsg::FileSendBegin {
            transfer_id: id.clone(),
            dest_path: dest.to_string(),
            name: name.to_string(),
            size: data.len() as u64,
        })?;
        let b64 = base64::engine::general_purpose::STANDARD;
        for chunk in data.chunks(64 * 1024) {
            self.send(ClientMsg::FileSendChunk { transfer_id: id.clone(), data: b64.encode(chunk) })?;
        }
        self.send(ClientMsg::FileSendEnd { transfer_id: id.clone() })?;
        let result = loop {
            match tokio::time::timeout(Duration::from_secs(60), rx.recv()).await {
                Ok(Some(ServerMsg::FileComplete { ok, path, error, .. })) => {
                    break if ok { Ok(path) } else { Err(anyhow!("{}", error.unwrap_or_default())) };
                }
                Ok(Some(_)) => {}
                Ok(None) => break Err(anyhow!("the connection to the server closed")),
                Err(_) => break Err(anyhow!("no answer from the server")),
            }
        };
        self.done(&id);
        result
    }

    pub fn send_chat(&self, text: &str) -> Result<()> {
        self.send(ClientMsg::Chat {
            msg: CollabChatMsg { id: String::new(), author: self.name.clone(), text: text.to_string(), ts: 0 },
        })
    }

    pub fn recent_chat(&self, n: usize) -> Vec<CollabChatMsg> {
        let c = self.chat.lock().unwrap();
        c[c.len().saturating_sub(n)..].to_vec()
    }
}
