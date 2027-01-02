//! This computer's clipboard, on a thread of its own.

use crate::files::{self, Manifest};
use crate::history::{text_digest, Content, History};
use crate::os::{Os, Read, System};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tracing::{info, warn};

/// How often the clipboard is checked for a change.
const POLL: Duration = Duration::from_millis(400);
/// The biggest picture taken, in pixels (an 8K screen is 33 million).
const MAX_PIXELS: usize = 100_000_000;

pub enum Body {
    /// PNG.
    Picture(Vec<u8>),
    Files(Vec<PathBuf>),
}

/// A picture or files on the clipboard.
pub struct Clip {
    pub body: Arc<Body>,
    /// The peer it came from; 0: copied on this computer.
    pub origin: u64,
    /// That peer's name.
    pub from: String,
    /// Digests it's known by: as it was announced, and as it is here.
    digests: [OnceLock<String>; 2],
    manifest: OnceLock<Result<Manifest, String>>,
}

impl Clip {
    pub fn new(body: Arc<Body>, origin: u64, from: &str, digest: Option<String>) -> Self {
        let c = Clip { body, origin, from: from.to_string(), digests: Default::default(), manifest: OnceLock::new() };
        if let Some(d) = digest {
            let _ = c.digests[0].set(d);
        }
        c
    }

    /// What the files hold. Reads the disk the first time.
    pub(crate) fn manifest(&self) -> Result<&Manifest, String> {
        let Body::Files(paths) = &*self.body else { return Err("not files".into()) };
        let m = self.manifest.get_or_init(|| files::manifest(paths));
        if let Ok(m) = m {
            let _ = self.digests[1].set(m.digest.clone());
        }
        m.as_ref().map_err(|e| e.clone())
    }

    pub(crate) fn digest(&self) -> Option<&String> {
        self.digests[1].get().or(self.digests[0].get())
    }

    /// As far as it's known: two copies of files nobody looked into are taken
    /// for different.
    pub(crate) fn is(&self, digest: &str) -> bool {
        self.digests.iter().any(|d| d.get().is_some_and(|d| d == digest))
    }

    /// The same copy as another, as far as that's known without reading files.
    pub(crate) fn same(&self, other: &Clip) -> bool {
        Arc::ptr_eq(&self.body, &other.body)
            || other.digests.iter().any(|d| d.get().is_some_and(|d| self.is(d)))
            || matches!((&*self.body, &*other.body), (Body::Files(a), Body::Files(b)) if a == b)
    }

    /// Of the files, once they've been looked into.
    pub(crate) fn size(&self) -> Option<u64> {
        self.manifest.get()?.as_ref().ok().map(|m| m.size)
    }
}

/// What's on the clipboard now, beyond text.
#[derive(Clone, Default)]
pub struct State {
    /// None: text, or nothing we copy.
    pub clip: Option<Arc<Clip>>,
    /// Goes up with every copy made on this computer, text too, and not with
    /// what arrived from a peer.
    pub local: u64,
    /// The digest of a text that mustn't be kept in a history, the last time
    /// there was one.
    pub private: Option<String>,
}

enum Put {
    /// And who it's from.
    Text(String, String),
    /// An item of the history.
    Again(u64, oneshot::Sender<Result<(), String>>),
    Private(String),
    Clip(Arc<Clip>, oneshot::Sender<Result<(), String>>),
}

pub struct Engine {
    put: Sender<Put>,
    state: watch::Receiver<State>,
    staging: PathBuf,
    pub history: Arc<History>,
    /// Peers that take pictures: with none, a picture isn't even read.
    pub(crate) pictures: Arc<AtomicUsize>,
    next_peer: AtomicU64,
}

impl Engine {
    /// Start the clipboard thread. Returns the engine and a watch on the
    /// clipboard's text as it changes here; `relay`: also when it was set with
    /// [`Engine::set_text`], for the other viewers. Received files are kept
    /// in the folder `staging`.
    pub fn start(staging: &Path, relay: bool) -> (Arc<Engine>, watch::Receiver<String>) {
        #[cfg(debug_assertions)]
        if let Some(dir) = std::env::var_os("COLLABVNC_FAKE_CLIPBOARD") {
            return Self::start_with(staging, relay, move || Ok(crate::os::Fake(dir.into())));
        }
        Self::start_with(staging, relay, System::new)
    }

    pub(crate) fn start_with<O: Os>(
        staging: &Path,
        relay: bool,
        os: impl FnOnce() -> Result<O, String> + Send + 'static,
    ) -> (Arc<Engine>, watch::Receiver<String>) {
        let (text_tx, text_rx) = watch::channel(String::new());
        let (state_tx, state_rx) = watch::channel(State::default());
        let (put, rx) = std::sync::mpsc::channel();
        let pictures = Arc::new(AtomicUsize::new(0));
        let history = Arc::new(History::new());
        let engine = Arc::new(Engine {
            put,
            state: state_rx,
            staging: staging.to_path_buf(),
            history: history.clone(),
            pictures: pictures.clone(),
            next_peer: AtomicU64::new(1),
        });
        let staging = staging.to_path_buf();
        std::thread::spawn(move || {
            // The newest may still be on the clipboard from last time.
            files::prune(&staging, 1);
            match os() {
                Ok(os) => {
                    info!("clipboard sync started");
                    Thread { os, text_tx, state_tx, relay, pictures, history, seq: None, text: String::new(), key: None, tick: 0 }.run(rx)
                }
                Err(e) => warn!("clipboard unavailable: {}", e),
            }
        });
        (engine, text_rx)
    }

    /// Put text on the clipboard, for `from`.
    pub fn set_text(&self, text: String, from: &str) {
        let _ = self.put.send(Put::Text(text, from.to_string()));
    }

    /// Copy an item of the history again, as if it had been copied here just now.
    pub async fn copy_again(&self, id: u64) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        let _ = self.put.send(Put::Again(id, tx));
        rx.await.unwrap_or_else(|_| Err("the clipboard isn't available".into()))
    }

    /// The other side says a text is private.
    pub(crate) fn private(&self, digest: String) {
        let _ = self.put.send(Put::Private(digest));
    }

    /// Put a picture or files on the clipboard.
    pub(crate) async fn set(&self, clip: Arc<Clip>) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        let _ = self.put.send(Put::Clip(clip, tx));
        rx.await.unwrap_or_else(|_| Err("the clipboard isn't available".into()))
    }

    pub fn state(&self) -> watch::Receiver<State> {
        self.state.clone()
    }

    pub(crate) fn staging(&self) -> &Path {
        &self.staging
    }

    pub(crate) fn peer_id(&self) -> u64 {
        self.next_peer.fetch_add(1, Ordering::Relaxed)
    }
}

struct Thread<O> {
    os: O,
    text_tx: watch::Sender<String>,
    state_tx: watch::Sender<State>,
    relay: bool,
    pictures: Arc<AtomicUsize>,
    history: Arc<History>,
    seq: Option<u64>,
    /// The text last seen or set; empty once something else took its place.
    text: String,
    /// Without a sequence number: which files or picture was last seen.
    key: Option<String>,
    tick: u32,
}

impl<O: Os> Thread<O> {
    fn run(mut self, rx: Receiver<Put>) {
        // Whatever's already there isn't sent.
        self.seq = self.os.seq();
        match self.os.read(self.seq.is_none()) {
            Ok(Read::Text(t)) => self.text = t,
            Ok(r) => self.key = key(&r),
            Err(_) => {}
        }
        loop {
            match rx.recv_timeout(POLL) {
                Ok(Put::Text(t, from)) => self.put_text(t, &from),
                Ok(Put::Again(id, done)) => {
                    let _ = done.send(self.again(id));
                }
                Ok(Put::Private(digest)) => self.private(digest),
                Ok(Put::Clip(clip, done)) => {
                    let _ = done.send(self.put_clip(clip));
                }
                Err(RecvTimeoutError::Timeout) => self.poll(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    /// Tell everyone else too, once.
    fn private(&mut self, digest: String) {
        if self.history.private(&digest) {
            self.state_tx.send_modify(|s| s.private = Some(digest));
        }
    }

    fn again(&mut self, id: u64) -> Result<(), String> {
        let (_, content) = self.history.get(id).ok_or("that isn't in the history any more")?;
        match content {
            Content::Text(t) => {
                self.os.set_text(&t)?;
                self.seq = self.os.seq();
                self.key = None;
                self.text = t.clone();
                self.history.raise(id);
                self.state_tx.send_modify(|s| {
                    s.clip = None;
                    s.local += 1;
                });
                let _ = self.text_tx.send(t);
            }
            Content::Clip(c) => {
                if let Body::Files(paths) = &*c.body {
                    if paths.iter().any(|p| !p.exists()) {
                        return Err("those files aren't there any more".into());
                    }
                }
                self.to_os(&c.body)?;
                self.history.raise(id);
                let clip = Clip::new(c.body.clone(), 0, "", c.digest().cloned());
                self.state_tx.send_modify(|s| {
                    s.clip = Some(Arc::new(clip));
                    s.local += 1;
                });
            }
        }
        self.history.touch();
        Ok(())
    }

    fn put_text(&mut self, t: String, from: &str) {
        if t == self.text {
            return;
        }
        if let Err(e) = self.os.set_text(&t) {
            warn!("can't set the clipboard: {}", e);
            return;
        }
        self.seq = self.os.seq();
        self.key = None;
        self.text = t.clone();
        self.state_tx.send_modify(|s| s.clip = None);
        self.history.add(from, Content::Text(t.clone()), None);
        if self.relay {
            let _ = self.text_tx.send(t);
        }
    }

    fn put_clip(&mut self, clip: Arc<Clip>) -> Result<(), String> {
        let pixels = self.to_os(&clip.body)?;
        self.state_tx.send_modify(|s| s.clip = Some(clip.clone()));
        let from = clip.from.clone();
        self.history.add(&from, Content::Clip(clip), pixels.as_ref().map(|(w, h, p)| (*w, *h, &p[..])));
        Ok(())
    }

    /// Returns a picture's pixels.
    fn to_os(&mut self, body: &Body) -> Result<Option<(usize, usize, Vec<u8>)>, String> {
        let pixels = match body {
            Body::Files(paths) => {
                self.os.set_files(paths)?;
                None
            }
            Body::Picture(png) => {
                let (w, h, rgba) = decode(png)?;
                self.os.set_picture(w, h, &rgba)?;
                Some((w, h, rgba))
            }
        };
        self.seq = self.os.seq();
        self.text.clear();
        if self.seq.is_none() {
            self.key = self.os.read(true).ok().and_then(|r| key(&r));
        }
        Ok(pixels)
    }

    fn poll(&mut self) {
        let seq = self.os.seq();
        if seq.is_some() && seq == self.seq {
            return;
        }
        // Without a sequence number a picture is read again and again, so
        // less often.
        self.tick = self.tick.wrapping_add(1);
        let pictures = self.pictures.load(Ordering::Relaxed) > 0 && (seq.is_some() || self.tick % 5 == 0);
        let Ok(read) = self.os.read(pictures) else { return }; // busy: next time
        self.seq = seq;
        if seq.is_none() {
            let k = key(&read);
            if k.is_some() && k == self.key {
                return;
            }
            if k.is_none() && !matches!(read, Read::Text(_)) {
                return; // nothing, or a picture we didn't ask for this time
            }
            self.key = k;
        }
        let private = self.os.private();
        let mut pixels = None;
        let clip = match read {
            Read::Text(t) => {
                if t == self.text {
                    return;
                }
                self.text = t.clone();
                // Said before the text goes, so nobody keeps it.
                if private {
                    self.private(text_digest(&t));
                }
                self.state_tx.send_modify(|s| {
                    s.clip = None;
                    s.local += 1;
                });
                self.history.add("", Content::Text(t.clone()), None);
                let _ = self.text_tx.send(t);
                return;
            }
            Read::Files(paths) => Some(Clip::new(Arc::new(Body::Files(paths)), 0, "", None)),
            Read::Picture { w, h, rgba } => {
                let digest = picture_digest(w, h, &rgba);
                match encode(w, h, &rgba) {
                    Ok(png) => {
                        pixels = Some((w, h, rgba));
                        Some(Clip::new(Arc::new(Body::Picture(png)), 0, "", Some(digest)))
                    }
                    Err(e) => {
                        warn!("the copied picture can't be sent: {}", e);
                        None
                    }
                }
            }
            Read::Nothing => None,
        };
        self.text.clear();
        let clip = clip.map(Arc::new);
        self.state_tx.send_modify(|s| {
            s.clip = clip.clone();
            s.local += 1;
        });
        if let Some(c) = clip.filter(|_| !private) {
            self.history.add("", Content::Clip(c), pixels.as_ref().map(|(w, h, p)| (*w, *h, &p[..])));
        }
    }
}

fn key(r: &Read) -> Option<String> {
    match r {
        Read::Files(f) => Some(format!("{:?}", f)),
        Read::Picture { w, h, rgba } => Some(picture_digest(*w, *h, rgba)),
        Read::Text(_) | Read::Nothing => None,
    }
}

fn picture_digest(w: usize, h: usize, rgba: &[u8]) -> String {
    let mut s = Sha256::new();
    s.update(format!("{}x{}\n", w, h));
    s.update(rgba);
    collabvnc_core::auth::hex(&s.finalize())
}

pub(crate) use encode as picture_png;

pub(crate) fn encode(w: usize, h: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 || w.checked_mul(h).map_or(true, |n| n > MAX_PIXELS || n * 4 != rgba.len()) {
        return Err(format!("its size isn't supported ({}x{})", w, h));
    }
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w as u32, h as u32);
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(png::Compression::Fast);
    let opaque = rgba.chunks_exact(4).all(|p| p[3] == 255);
    e.set_color(if opaque { png::ColorType::Rgb } else { png::ColorType::Rgba });
    let mut wr = e.write_header().map_err(|e| e.to_string())?;
    if opaque {
        let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        wr.write_image_data(&rgb)
    } else {
        wr.write_image_data(rgba)
    }
    .map_err(|e| e.to_string())?;
    wr.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// A PNG from the other side, as RGBA.
pub(crate) fn decode(data: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    let bad = |e: png::DecodingError| format!("the picture can't be read: {}", e);
    let mut d = png::Decoder::new(std::io::Cursor::new(data));
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info().map_err(bad)?;
    let (w, h) = (r.info().width as usize, r.info().height as usize);
    // Before anything is allocated: a small file can claim to be huge.
    if w.checked_mul(h).map_or(true, |n| n > MAX_PIXELS) {
        return Err(format!("the picture is too big ({}x{})", w, h));
    }
    let mut buf = vec![0; r.output_buffer_size().ok_or("the picture is too big")?];
    let info = r.next_frame(&mut buf).map_err(bad)?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Indexed => return Err("the picture can't be read".into()),
    };
    Ok((w, h, rgba))
}
