//! The host's screen over VNC, for `collabvnc mcp` and `collabvnc screenshot`:
//! screenshots scaled to a size models handle well, and mouse and keyboard
//! input in that screenshot's coordinates.

use anyhow::{anyhow, bail, Result};
use collabvnc_vnc::agent;
use collabvnc_vnc::vnc_client::VncClientConfig;
use collabvnc_vnc::{InputEvent, SharedFramebuffer, VncClient};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

pub struct Screen {
    client: VncClient,
    fb: Arc<SharedFramebuffer>,
    input: mpsc::UnboundedSender<InputEvent>,
    /// Screen pixels per screenshot pixel, from the last screenshot.
    scale: Mutex<f64>,
}

pub struct Shot {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub screen_w: u32,
    pub screen_h: u32,
}

impl Screen {
    pub async fn connect(host: &str, port: u16, password: Option<&str>) -> Result<Self> {
        let mut client = VncClient::new(VncClientConfig {
            host: host.to_string(),
            port,
            display: ":0".into(),
            username: None,
            password: password.map(str::to_string),
            frame_rate: 10,
        });
        tokio::time::timeout(Duration::from_secs(15), client.connect())
            .await
            .map_err(|_| anyhow!("VNC connect timeout ({}:{})", host, port))?
            .map_err(|e| anyhow!("VNC connect failed: {}", e))?;
        let (tx, rx) = mpsc::unbounded_channel();
        client.set_input_channel(rx);
        let fb = client.start().await.map_err(|e| anyhow!("VNC frame loop failed: {}", e))?;
        Ok(Self { client, fb, input: tx, scale: Mutex::new(1.0) })
    }

    pub fn is_running(&self) -> bool {
        self.client.is_running()
    }

    fn send(&self, e: InputEvent) -> Result<()> {
        self.input.send(e).map_err(|_| anyhow!("the VNC connection closed"))
    }

    /// A JPEG of the screen, scaled to fit. Waits for the first frame.
    pub async fn screenshot(&self) -> Result<Shot> {
        for _ in 0..100 {
            if self.fb.state.lock().unwrap().frame_number > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (w, h, pixels) = {
            let st = self.fb.state.lock().unwrap();
            if st.frame_number == 0 {
                bail!("no picture from the server yet");
            }
            (st.width as u32, st.height as u32, st.pixels.clone())
        };
        let s = agent::screenshot(&pixels, w, h)?;
        *self.scale.lock().unwrap() = s.scale;
        Ok(Shot { jpeg: s.jpeg, width: s.width, height: s.height, screen_w: w, screen_h: h })
    }

    /// Screenshot coordinates → screen coordinates.
    fn map(&self, x: f64, y: f64) -> (u16, u16) {
        let s = *self.scale.lock().unwrap();
        let st = self.fb.state.lock().unwrap();
        let cx = (x * s).round().clamp(0.0, st.width.saturating_sub(1) as f64);
        let cy = (y * s).round().clamp(0.0, st.height.saturating_sub(1) as f64);
        (cx as u16, cy as u16)
    }

    fn pointer(&self, buttons: u8, x: u16, y: u16) -> Result<()> {
        self.send(InputEvent::Pointer { buttons, x, y })
    }

    pub async fn move_to(&self, x: f64, y: f64) -> Result<()> {
        let (sx, sy) = self.map(x, y);
        self.pointer(0, sx, sy)
    }

    pub async fn click(&self, x: f64, y: f64, button: &str, count: u32) -> Result<()> {
        let bit = agent::button_bit(button)?;
        let (sx, sy) = self.map(x, y);
        self.pointer(0, sx, sy)?;
        tokio::time::sleep(Duration::from_millis(30)).await;
        for _ in 0..count.clamp(1, 3) {
            self.pointer(bit, sx, sy)?;
            tokio::time::sleep(Duration::from_millis(40)).await;
            self.pointer(0, sx, sy)?;
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        Ok(())
    }

    pub async fn drag(&self, x1: f64, y1: f64, x2: f64, y2: f64, button: &str) -> Result<()> {
        let bit = agent::button_bit(button)?;
        let (ax, ay) = self.map(x1, y1);
        let (bx, by) = self.map(x2, y2);
        self.pointer(0, ax, ay)?;
        tokio::time::sleep(Duration::from_millis(30)).await;
        self.pointer(bit, ax, ay)?;
        for i in 1..=12 {
            let t = i as f64 / 12.0;
            let x = ax as f64 + (bx as f64 - ax as f64) * t;
            let y = ay as f64 + (by as f64 - ay as f64) * t;
            self.pointer(bit, x.round() as u16, y.round() as u16)?;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        self.pointer(0, bx, by)
    }

    pub async fn scroll(&self, x: f64, y: f64, dx: i32, dy: i32) -> Result<()> {
        let (sx, sy) = self.map(x, y);
        self.pointer(0, sx, sy)?;
        // RFB wheel: bits 3/4 up/down, 5/6 left/right.
        for (bit, n) in [(if dy < 0 { 0x08 } else { 0x10 }, dy), (if dx < 0 { 0x20 } else { 0x40 }, dx)] {
            for _ in 0..n.unsigned_abs().min(50) {
                self.pointer(bit, sx, sy)?;
                self.pointer(0, sx, sy)?;
            }
        }
        Ok(())
    }

    pub async fn type_text(&self, text: &str) -> Result<()> {
        for c in text.chars() {
            let sym = agent::char_keysym(c);
            self.send(InputEvent::Key { down: true, keysym: sym })?;
            self.send(InputEvent::Key { down: false, keysym: sym })?;
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        Ok(())
    }

    pub async fn key(&self, combo: &str) -> Result<()> {
        let syms = agent::combo_keysyms(combo)?;
        for &s in &syms {
            self.send(InputEvent::Key { down: true, keysym: s })?;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        for &s in syms.iter().rev() {
            self.send(InputEvent::Key { down: false, keysym: s })?;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        Ok(())
    }
}
