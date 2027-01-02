//! What has been on this clipboard, and what was done with it. In memory
//! only: it's gone when the program closes.
//!
//! Two lists. The **history** holds the contents, so they can be copied again;
//! only the app keeps one. The **log** says what happened (copied, sent,
//! received, by whom, how big) without any contents; the app and the host each
//! keep one, and the host shows its log to viewers who ask.
//!
//! What a password manager marks as not for clipboard histories is in neither.

use crate::engine::{picture_png, Body, Clip};
use collabvnc_core::collab_wire::ClipAction;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::watch;

const MAX_ITEMS: usize = 50;
const MAX_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_LOG: usize = 100;
/// Text shown in the list; the whole of it is copied.
const PREVIEW: usize = 400;

/// What's kept.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Keep {
    pub history: bool,
    pub log: bool,
}

pub(crate) enum Content {
    Text(String),
    Clip(Arc<Clip>),
}

struct Item {
    id: u64,
    at: Instant,
    /// Whose clipboard it came from; empty: copied here.
    from: String,
    content: Content,
    /// A small picture (PNG), and the real one's size.
    thumb: Option<(Vec<u8>, usize, usize)>,
}

impl Item {
    fn bytes(&self) -> usize {
        match &self.content {
            Content::Text(t) => t.len(),
            Content::Clip(c) => match &*c.body {
                Body::Picture(png) => png.len(),
                Body::Files(_) => 0,
            },
        }
    }
}

/// An item of the history, for showing.
#[derive(serde::Serialize, Debug)]
pub struct View {
    pub id: u64,
    pub ago_ms: u64,
    pub from: String,
    /// "text", "picture" or "files".
    pub kind: &'static str,
    /// The start of the text.
    pub text: String,
    /// How many characters the whole text has.
    pub chars: usize,
    pub names: Vec<String>,
    /// How many files and folders were copied.
    pub count: usize,
    pub size: Option<u64>,
    pub width: usize,
    pub height: usize,
    /// PNG.
    #[serde(skip)]
    pub thumb: Option<Vec<u8>>,
    /// The files aren't there any more, so it can't be copied again.
    pub gone: bool,
}

struct Logged {
    seq: u64,
    at: Instant,
    action: ClipAction,
    /// Of a text, in case it turns out to be private.
    digest: Option<String>,
}

#[derive(Default)]
struct Inner {
    keep: Keep,
    items: VecDeque<Item>,
    log: VecDeque<Logged>,
    next: u64,
    /// Digests of texts that mustn't be kept.
    private: VecDeque<String>,
}

pub struct History {
    inner: Mutex<Inner>,
    changed: watch::Sender<u64>,
}

pub(crate) fn text_digest(t: &str) -> String {
    collabvnc_core::auth::hex(&Sha256::digest(t.as_bytes()))
}

impl History {
    pub(crate) fn new() -> Self {
        History { inner: Mutex::default(), changed: watch::channel(0).0 }
    }

    pub(crate) fn touch(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    /// Changes whenever either list does.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// What to keep from now on; what's no longer kept is dropped.
    pub fn keep(&self, keep: Keep) {
        {
            let mut i = self.inner.lock().unwrap();
            i.keep = keep;
            if !keep.history {
                i.items.clear();
            }
            if !keep.log {
                i.log.clear();
            }
        }
        self.touch();
    }

    /// Forget one item, or (None) everything, the log too.
    pub fn forget(&self, id: Option<u64>) {
        {
            let mut i = self.inner.lock().unwrap();
            match id {
                Some(id) => i.items.retain(|x| x.id != id),
                None => {
                    i.items.clear();
                    i.log.clear();
                }
            }
        }
        self.touch();
    }

    pub(crate) fn is_private(&self, digest: &str) -> bool {
        self.inner.lock().unwrap().private.iter().any(|d| d == digest)
    }

    /// A text with this digest is private: it's taken out, and not added when
    /// it arrives later. False: that was known.
    pub(crate) fn private(&self, digest: &str) -> bool {
        {
            let mut i = self.inner.lock().unwrap();
            if i.private.iter().any(|d| d == digest) {
                return false;
            }
            i.private.push_back(digest.to_string());
            if i.private.len() > 32 {
                i.private.pop_front();
            }
            i.items.retain(|x| !matches!(&x.content, Content::Text(t) if text_digest(t) == digest));
            i.log.retain(|l| l.digest.as_deref() != Some(digest));
        }
        self.touch();
        true
    }

    /// Something came onto the clipboard, copied here (`from` empty) or sent
    /// by someone. `rgba`: a picture's pixels, to make a small one from.
    pub(crate) fn add(&self, from: &str, content: Content, rgba: Option<(usize, usize, &[u8])>) {
        let (digest, mut action) = match &content {
            Content::Text(t) => {
                let d = text_digest(t);
                if self.is_private(&d) {
                    return;
                }
                let a = ClipAction { kind: "text".into(), count: 1, size: t.chars().count() as u64, ..Default::default() };
                (Some(d), a)
            }
            Content::Clip(c) => (None, about(c)),
        };
        action.what = if from.is_empty() { "copied" } else { "received" }.into();
        action.who = from.to_string();
        action.incoming = !from.is_empty();
        let keep = self.inner.lock().unwrap().keep;
        // Made outside the lock: a big picture takes a moment.
        let thumb = rgba.filter(|_| keep.history).and_then(|(w, h, p)| Some((small(w, h, p)?, w, h)));
        if keep.history {
            let mut i = self.inner.lock().unwrap();
            // Copied again: it moves to the top instead of being there twice.
            i.items.retain(|x| match (&x.content, &content) {
                (Content::Text(a), Content::Text(b)) => a != b,
                (Content::Clip(a), Content::Clip(b)) => !a.same(b),
                _ => true,
            });
            i.next += 1;
            let id = i.next;
            i.items.push_front(Item { id, at: Instant::now(), from: from.to_string(), content, thumb });
            i.items.truncate(MAX_ITEMS);
            while i.items.len() > 1 && i.items.iter().map(Item::bytes).sum::<usize>() > MAX_BYTES {
                i.items.pop_back();
            }
        }
        self.log_with(action, digest);
    }

    pub(crate) fn log(&self, action: ClipAction) {
        self.log_with(action, None);
    }

    fn log_with(&self, action: ClipAction, digest: Option<String>) {
        {
            let mut i = self.inner.lock().unwrap();
            if i.keep.log {
                i.next += 1;
                let seq = i.next;
                i.log.push_front(Logged { seq, at: Instant::now(), action, digest });
                i.log.truncate(MAX_LOG);
            }
        }
        self.touch();
    }

    /// The log after `seq`, oldest first, and the last one's number.
    pub(crate) fn log_since(&self, seq: u64) -> (Vec<ClipAction>, u64) {
        let i = self.inner.lock().unwrap();
        let list = i.log.iter().rev().filter(|l| l.seq > seq).map(with_age).collect();
        (list, i.log.front().map_or(seq, |l| l.seq.max(seq)))
    }

    /// What was done with this clipboard, newest first.
    pub fn actions(&self) -> Vec<ClipAction> {
        self.inner.lock().unwrap().log.iter().map(with_age).collect()
    }

    pub(crate) fn get(&self, id: u64) -> Option<(String, Content)> {
        let i = self.inner.lock().unwrap();
        let x = i.items.iter().find(|x| x.id == id)?;
        let c = match &x.content {
            Content::Text(t) => Content::Text(t.clone()),
            Content::Clip(c) => Content::Clip(c.clone()),
        };
        Some((x.from.clone(), c))
    }

    /// Copied again from the list: to the top, as it is.
    pub(crate) fn raise(&self, id: u64) {
        let mut i = self.inner.lock().unwrap();
        if let Some(mut x) = i.items.iter().position(|x| x.id == id).and_then(|n| i.items.remove(n)) {
            x.at = Instant::now();
            i.items.push_front(x);
        }
    }

    /// The history, newest first. Looks whether copied files are still there.
    pub fn items(&self) -> Vec<View> {
        let mut out = Vec::new();
        let mut files = Vec::new();
        for x in &self.inner.lock().unwrap().items {
            let mut v = View {
                id: x.id,
                ago_ms: x.at.elapsed().as_millis() as u64,
                from: x.from.clone(),
                kind: "text",
                text: String::new(),
                chars: 0,
                names: Vec::new(),
                count: 1,
                size: None,
                width: 0,
                height: 0,
                thumb: None,
                gone: false,
            };
            match &x.content {
                Content::Text(t) => {
                    v.text = t.chars().take(PREVIEW).collect();
                    v.chars = t.chars().count();
                }
                Content::Clip(c) => match &*c.body {
                    Body::Picture(png) => {
                        v.kind = "picture";
                        v.size = Some(png.len() as u64);
                        if let Some((small, w, h)) = &x.thumb {
                            (v.width, v.height, v.thumb) = (*w, *h, Some(small.clone()));
                        }
                    }
                    Body::Files(paths) => {
                        v.kind = "files";
                        v.size = c.size();
                        v.count = paths.len();
                        v.names = paths.iter().take(20).map(|p| name(p)).collect();
                        files.push((out.len(), paths.clone()));
                    }
                },
            }
            out.push(v);
        }
        // Not while holding the lock: a network drive can take its time.
        for (n, paths) in files {
            out[n].gone = paths.iter().any(|p| !p.exists());
        }
        out
    }
}

fn with_age(l: &Logged) -> ClipAction {
    ClipAction { ago_ms: l.at.elapsed().as_millis() as u64, ..l.action.clone() }
}

fn name(p: &std::path::Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn about(c: &Clip) -> ClipAction {
    match &*c.body {
        Body::Picture(png) => ClipAction { kind: "picture".into(), count: 1, size: png.len() as u64, ..Default::default() },
        Body::Files(paths) => ClipAction {
            kind: "files".into(),
            name: paths.first().map(|p| name(p)).unwrap_or_default(),
            count: paths.len() as u32,
            size: c.size().unwrap_or(0),
            ..Default::default()
        },
    }
}

/// A picture small enough for a list, each pixel the average of what it covers.
fn small(w: usize, h: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || rgba.len() != w * h * 4 {
        return None;
    }
    let by = (w as f32 / 240.0).max(h as f32 / 150.0).max(1.0);
    let (tw, th) = (((w as f32 / by) as usize).max(1), ((h as f32 / by) as usize).max(1));
    let mut out = Vec::with_capacity(tw * th * 4);
    for y in 0..th {
        let (y0, y1) = (y * h / th, ((y + 1) * h / th).max(y * h / th + 1));
        for x in 0..tw {
            let (x0, x1) = (x * w / tw, ((x + 1) * w / tw).max(x * w / tw + 1));
            let mut sum = [0u32; 4];
            let mut n = 0;
            // A few samples each way are plenty at this size.
            for yy in (y0..y1).step_by(((y1 - y0) / 4).max(1)) {
                for xx in (x0..x1).step_by(((x1 - x0) / 4).max(1)) {
                    let p = (yy * w + xx) * 4;
                    for c in 0..4 {
                        sum[c] += rgba[p + c] as u32;
                    }
                    n += 1;
                }
            }
            out.extend(sum.map(|s| (s / n) as u8));
        }
    }
    picture_png(tw, th, &out).ok()
}
