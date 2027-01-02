//! Copies pictures and files between this clipboard and one other, over a
//! connection that carries `ClipMsg` both ways. Both ends run the same code.

use crate::engine::{Body, Clip, Engine};
use crate::files::{self, Assembly};
use crate::{MAX_BYTES, MAX_ENTRIES, TOO_BIG};
use base64::Engine as _;
use crate::history::MAX_LOG;
use collabvnc_core::collab_wire::{ClipAction, ClipEntry, ClipKind, ClipMsg};
use std::collections::VecDeque;
use std::io::Read;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::warn;

const CHUNK: usize = 64 * 1024;
/// Sent but not yet acknowledged, at most: the channel carries chat and
/// terminals too, and they shouldn't wait behind a copy.
const WINDOW: u64 = 2 * 1024 * 1024;
const ACK_EVERY: u64 = 256 * 1024;
/// Give up on a side that has stopped answering.
const STALL: Duration = Duration::from_secs(60);
/// A copy made just before leaving the window still comes along.
const GRACE: Duration = Duration::from_secs(5);
const STOP: u64 = u64::MAX;

/// What may go through, each way.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Policy {
    pub send_pictures: bool,
    pub send_files: bool,
    pub take_pictures: bool,
    pub take_files: bool,
    /// Ask the other side what's done with its clipboard.
    pub want_log: bool,
    /// Tell the other side, if it asks, what's done with this one.
    pub show_log: bool,
}

impl Policy {
    fn sends(&self, k: ClipKind) -> bool {
        match k {
            ClipKind::Picture => self.send_pictures,
            ClipKind::Files => self.send_files,
        }
    }
    fn takes(&self, k: ClipKind) -> bool {
        match k {
            ClipKind::Picture => self.take_pictures,
            ClipKind::Files => self.take_files,
        }
    }
}

/// For the person: how a copy is getting on.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Event {
    pub id: String,
    /// Arriving here, rather than going to the other side.
    pub incoming: bool,
    pub kind: ClipKind,
    pub name: String,
    pub count: u32,
    pub size: u64,
    pub moved: u64,
    /// "copying", "ready" (to paste), "failed", "too_big" or "stopped".
    pub phase: &'static str,
    pub error: Option<String>,
}

#[derive(Clone)]
struct About {
    id: String,
    kind: ClipKind,
    name: String,
    count: u32,
    size: u64,
    digest: String,
}

impl About {
    fn event(&self, incoming: bool, phase: &'static str, moved: u64, error: Option<String>) -> Event {
        Event {
            id: self.id.clone(),
            incoming,
            kind: self.kind,
            name: self.name.clone(),
            count: self.count,
            size: self.size,
            moved,
            phase,
            error,
        }
    }
}

/// Our copy, announced to the other side.
struct Outgoing {
    about: About,
    clip: Arc<Clip>,
    /// Being sent: how much has been acknowledged, or STOP.
    acked: Option<watch::Sender<u64>>,
}

/// Their copy, on its way here.
struct Incoming {
    about: About,
    into: Into,
    got: u64,
    acked: u64,
}

enum Into {
    /// Asked for; the manifest comes first.
    Waiting,
    Picture(Vec<u8>),
    Files(Assembly),
    /// All here, going on the clipboard.
    Setting,
}

struct Inner {
    policy: Policy,
    /// What the other side takes; None until it says Hello.
    theirs: Option<(bool, bool)>,
    /// The person is at this connection: copies go through by themselves.
    here: bool,
    left: Option<Instant>,
    /// Copied here while the person was elsewhere: announced when they're back.
    unsent: bool,
    seen_local: u64,
    seen_clip: Option<Arc<Clip>>,
    /// The last private text's digest the other side knows of.
    private: Option<String>,
    counted: bool,
    /// They want our log: what they've had of it.
    logged: Option<u64>,
    /// Their log, newest first, and when each arrived.
    their_log: VecDeque<(Instant, ClipAction)>,
    out: Option<Outgoing>,
    /// Announced by the other side while the person was elsewhere.
    pending: Option<About>,
    inc: Option<Incoming>,
}

type Out = Box<dyn Fn(ClipMsg) + Send + Sync>;
type Notify = Box<dyn Fn(Event) + Send + Sync>;

pub struct Peer {
    id: u64,
    /// The other side, for the history.
    name: String,
    engine: Arc<Engine>,
    me: Weak<Peer>,
    out: Out,
    notify: Notify,
    st: Mutex<Inner>,
}

impl Peer {
    /// `here`: copy straight away (a host), rather than wait for
    /// [`Peer::set_here`] (an app, which may have several connections).
    /// Needs a tokio runtime.
    pub fn new(engine: Arc<Engine>, name: &str, policy: Policy, here: bool, out: Out, notify: Notify) -> Arc<Peer> {
        let mut state = engine.state();
        let (seen_local, seen_clip, private) = {
            let s = state.borrow_and_update();
            (s.local, s.clip.clone(), s.private.clone())
        };
        let mut log = engine.history.changes();
        let peer = Arc::new_cyclic(|me| Peer {
            id: engine.peer_id(),
            name: name.to_string(),
            engine,
            me: me.clone(),
            out,
            notify,
            st: Mutex::new(Inner {
                policy,
                theirs: None,
                here,
                left: None,
                unsent: false,
                seen_local,
                seen_clip,
                private,
                counted: false,
                logged: None,
                their_log: VecDeque::new(),
                out: None,
                pending: None,
                inc: None,
            }),
        });
        let me = peer.me.clone();
        tokio::spawn(async move {
            loop {
                let clipboard = tokio::select! {
                    r = state.changed() => if r.is_ok() { true } else { break },
                    r = log.changed() => if r.is_ok() { false } else { break },
                };
                let Some(p) = me.upgrade() else { break };
                if clipboard {
                    p.clipboard_changed();
                } else {
                    p.send_log();
                }
            }
        });
        peer
    }

    fn st(&self) -> MutexGuard<'_, Inner> {
        self.st.lock().unwrap()
    }

    /// Tell the other side what this one takes. The app says it on
    /// connecting; a host answers.
    pub fn hello(&self) {
        let p = self.st().policy;
        (self.out)(ClipMsg::Hello { pictures: p.take_pictures, files: p.take_files, log: p.want_log });
    }

    pub fn set_policy(&self, policy: Policy) {
        if self.st().policy == policy {
            return;
        }
        {
            let mut st = self.st();
            st.policy = policy;
            if !policy.want_log {
                st.their_log.clear();
            }
        }
        self.count_pictures();
        self.hello();
    }

    /// The person came to this connection, or went elsewhere.
    pub fn set_here(&self, here: bool) {
        let (offer, want) = {
            let mut st = self.st();
            if st.here == here {
                return;
            }
            st.here = here;
            if !here {
                st.left = Some(Instant::now());
                return;
            }
            (std::mem::take(&mut st.unsent), st.pending.take())
        };
        if offer {
            self.offer();
        } else if let Some(about) = want {
            self.want(about);
        }
    }

    /// Stop whatever is being copied, either way.
    pub fn cancel(&self) {
        self.drop_incoming("stopped", true);
        self.drop_outgoing("stopped", true);
    }

    /// What's been done with the other side's clipboard, newest first.
    pub fn their_log(&self) -> Vec<ClipAction> {
        self.st()
            .their_log
            .iter()
            .map(|(at, a)| ClipAction { ago_ms: a.ago_ms.saturating_add(at.elapsed().as_millis() as u64), ..a.clone() })
            .collect()
    }

    /// Send what they haven't had of our log.
    fn send_log(&self) {
        let items = {
            let mut st = self.st();
            let Some(had) = st.logged else { return };
            let (items, last) = self.engine.history.log_since(had);
            st.logged = Some(last);
            items
        };
        if !items.is_empty() {
            (self.out)(ClipMsg::Log { items });
        }
    }

    /// Tell the person, and keep it in the log once it's over.
    fn tell(&self, e: Event) {
        // What arrived is logged as it goes on the clipboard.
        if e.phase != "copying" && !(e.incoming && e.phase == "ready") {
            self.engine.history.log(ClipAction {
                ago_ms: 0,
                what: if e.phase == "ready" { "sent" } else { e.phase }.into(),
                who: self.name.clone(),
                incoming: e.incoming,
                kind: match e.kind {
                    ClipKind::Picture => "picture",
                    ClipKind::Files => "files",
                }
                .into(),
                name: if e.kind == ClipKind::Files { e.name.clone() } else { String::new() },
                count: e.count,
                size: e.size,
                error: e.error.clone(),
            });
        }
        (self.notify)(e);
    }

    /// Ask for pictures to be read only while someone would get them.
    fn count_pictures(&self) {
        let mut st = self.st();
        let want = st.policy.send_pictures && st.theirs.is_some_and(|t| t.0);
        if want != st.counted {
            st.counted = want;
            if want {
                self.engine.pictures.fetch_add(1, Ordering::Relaxed);
            } else {
                self.engine.pictures.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    // ---- This clipboard → theirs ----

    fn clipboard_changed(&self) {
        let state = self.engine.state().borrow().clone();
        let tell = {
            let mut st = self.st();
            let new = st.theirs.is_some() && state.private.is_some() && state.private != st.private;
            if new {
                st.private = state.private.clone();
            }
            state.private.clone().filter(|_| new)
        };
        if let Some(digest) = tell {
            (self.out)(ClipMsg::Private { digest });
        }
        let (by_person, here) = {
            let mut st = self.st();
            let same = match (&st.seen_clip, &state.clip) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if same && state.local == st.seen_local {
                return;
            }
            st.seen_clip = state.clip.clone();
            let by_person = state.local != st.seen_local;
            st.seen_local = state.local;
            st.unsent = false;
            if by_person {
                st.pending = None; // older than what's on the clipboard now
            }
            (by_person, st.here)
        };
        if by_person {
            // Something newer was copied here; don't put theirs over it.
            self.drop_incoming("stopped", true);
        }
        self.drop_outgoing("stopped", true);
        if state.clip.is_some_and(|c| c.origin != self.id) {
            if here {
                self.offer();
            } else {
                self.st().unsent = true;
            }
        }
    }

    /// Announce what's on the clipboard.
    fn offer(&self) {
        let Some(me) = self.me.upgrade() else { return };
        let Some(clip) = self.engine.state().borrow().clip.clone().filter(|c| c.origin != self.id) else { return };
        let kind = match &*clip.body {
            Body::Picture(_) => ClipKind::Picture,
            Body::Files(_) => ClipKind::Files,
        };
        {
            let st = self.st();
            let takes = match (kind, st.theirs) {
                (_, None) => false,
                (ClipKind::Picture, Some(t)) => t.0,
                (ClipKind::Files, Some(t)) => t.1,
            };
            if !takes || !st.policy.sends(kind) {
                return;
            }
        }
        tokio::spawn(async move {
            // Listing a folder reads the disk.
            let c = clip.clone();
            let listed = tokio::task::spawn_blocking(move || match &*c.body {
                Body::Picture(png) if png.len() as u64 > MAX_BYTES => Err(TOO_BIG.to_string()),
                Body::Picture(png) => Ok(png.len() as u64),
                Body::Files(_) => c.manifest().map(|m| m.size),
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            // Replaced meanwhile?
            if !me.engine.state().borrow().clip.as_ref().is_some_and(|c| Arc::ptr_eq(c, &clip)) {
                return;
            }
            let (name, count) = match &*clip.body {
                Body::Picture(_) => ("Picture".to_string(), 1),
                Body::Files(f) => (
                    f.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    f.len() as u32,
                ),
            };
            let about = About {
                id: uuid::Uuid::new_v4().to_string(),
                kind,
                name,
                count,
                size: *listed.as_ref().unwrap_or(&0),
                digest: clip.digest().cloned().unwrap_or_default(),
            };
            let problem = listed.err();
            if let Some(p) = &problem {
                let too_big = p == TOO_BIG;
                me.tell(about.event(false, if too_big { TOO_BIG } else { "failed" }, 0, (!too_big).then(|| p.clone())));
            } else {
                me.st().out = Some(Outgoing { about: about.clone(), clip, acked: None });
            }
            let About { id, kind, name, count, size, digest } = about;
            (me.out)(ClipMsg::Offer { id, kind, name, count, size, digest, problem });
        });
    }

    /// The other side asked for what we announced.
    fn send(&self, id: &str) {
        let Some(me) = self.me.upgrade() else { return };
        let (about, clip, acked) = {
            let mut st = self.st();
            match &mut st.out {
                Some(o) if o.about.id == id && o.acked.is_none() => {
                    let (tx, rx) = watch::channel(0);
                    o.acked = Some(tx);
                    (o.about.clone(), o.clip.clone(), rx)
                }
                Some(o) if o.about.id == id => return, // asked twice
                _ => {
                    drop(st);
                    (self.out)(ClipMsg::Cancel { id: id.to_string() });
                    return;
                }
            }
        };
        self.tell(about.event(false, "copying", 0, None));
        // On a thread of its own: it reads files, and waits for the other side.
        let rt = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || match me.send_all(&rt, &about, &clip, acked) {
            Ok(true) => (me.out)(ClipMsg::End { id: about.id, error: None }),
            Ok(false) => {} // stopped
            Err(e) => {
                warn!("clipboard: {}", e);
                let mine = me.take_outgoing(&about.id);
                (me.out)(ClipMsg::End { id: about.id.clone(), error: Some(e.clone()) });
                if mine {
                    me.tell(about.event(false, "failed", 0, Some(e)));
                }
            }
        });
    }

    /// Ok(false): told to stop.
    fn send_all(
        &self,
        rt: &tokio::runtime::Handle,
        about: &About,
        clip: &Clip,
        mut acked: watch::Receiver<u64>,
    ) -> Result<bool, String> {
        let id = &about.id;
        let b64 = base64::engine::general_purpose::STANDARD;
        let mut sent = 0u64;
        let mut chunk = |bytes: &[u8]| -> Result<bool, String> {
            let room = rt.block_on(async {
                tokio::time::timeout(STALL, acked.wait_for(|a| *a == STOP || sent.saturating_sub(*a) < WINDOW))
                    .await
                    .map(|r| r.map(|a| *a))
            });
            match room {
                Ok(Ok(STOP)) | Ok(Err(_)) => return Ok(false),
                Ok(Ok(_)) => {}
                Err(_) => return Err("the other side stopped answering".into()),
            }
            sent += bytes.len() as u64;
            (self.out)(ClipMsg::Data { id: id.clone(), data: b64.encode(bytes) });
            Ok(true)
        };
        match &*clip.body {
            Body::Picture(png) => {
                let e = ClipEntry { path: "picture.png".into(), dir: false, size: png.len() as u64, modified: None, exec: false };
                (self.out)(ClipMsg::Manifest { id: id.clone(), entries: vec![e] });
                for c in png.chunks(CHUNK) {
                    if !chunk(c)? {
                        return Ok(false);
                    }
                }
            }
            Body::Files(_) => {
                let m = clip.manifest()?;
                (self.out)(ClipMsg::Manifest { id: id.clone(), entries: m.entries.clone() });
                let mut buf = vec![0u8; CHUNK];
                for (e, from) in m.entries.iter().zip(&m.sources).filter(|(e, _)| !e.dir && e.size > 0) {
                    let cant = |err: std::io::Error| format!("can't read {}: {}", e.path, err);
                    let mut f = std::fs::File::open(from).map_err(cant)?;
                    let mut left = e.size;
                    while left > 0 {
                        let most = left.min(CHUNK as u64) as usize;
                        let n = f.read(&mut buf[..most]).map_err(cant)?;
                        if n == 0 {
                            return Err(format!("{} changed while it was being copied", e.path));
                        }
                        if !chunk(&buf[..n])? {
                            return Ok(false);
                        }
                        left -= n as u64;
                    }
                }
            }
        }
        Ok(true)
    }

    /// Forget the announced copy `id`; false when it's no longer that one.
    fn take_outgoing(&self, id: &str) -> bool {
        let mut st = self.st();
        let mine = st.out.as_ref().is_some_and(|o| o.about.id == id);
        if mine {
            st.out = None;
        }
        mine
    }

    fn drop_outgoing(&self, phase: &'static str, tell: bool) {
        let Some(o) = self.st().out.take() else { return };
        if let Some(a) = o.acked {
            a.send_replace(STOP);
            self.tell(o.about.event(false, phase, 0, None));
        }
        if tell {
            (self.out)(ClipMsg::Cancel { id: o.about.id });
        }
    }

    // ---- Theirs → this clipboard ----

    fn want(&self, about: About) {
        (self.out)(ClipMsg::Want { id: about.id.clone() });
        self.tell(about.event(true, "copying", 0, None));
        self.st().inc = Some(Incoming { about, into: Into::Waiting, got: 0, acked: 0 });
    }

    fn drop_incoming(&self, phase: &'static str, tell: bool) {
        let inc = {
            let mut st = self.st();
            // Once it's going on the clipboard there's nothing to stop.
            if matches!(st.inc, Some(Incoming { into: Into::Setting, .. })) {
                return;
            }
            st.inc.take()
        };
        let Some(Incoming { about, into, got, .. }) = inc else { return };
        drop(into); // clears out what had arrived, before anyone hears
        if tell {
            (self.out)(ClipMsg::Cancel { id: about.id.clone() });
        }
        self.tell(about.event(true, phase, got, None));
    }

    fn fail_incoming(&self, id: &str, why: String) {
        let inc = {
            let mut st = self.st();
            match &st.inc {
                Some(i) if i.about.id == id => st.inc.take(),
                _ => None,
            }
        };
        let Some(Incoming { about, into, got, .. }) = inc else { return };
        drop(into);
        warn!("clipboard: {}", why);
        (self.out)(ClipMsg::Done { id: id.to_string(), error: Some(why.clone()) });
        self.tell(about.event(true, "failed", got, Some(why)));
    }

    /// A message from the other side.
    pub fn handle(&self, msg: ClipMsg) {
        match msg {
            ClipMsg::Hello { pictures, files, log } => {
                {
                    let mut st = self.st();
                    st.theirs = Some((pictures, files));
                    st.logged = match st.logged {
                        _ if !log || !st.policy.show_log => None,
                        None => Some(0),
                        had => had,
                    };
                }
                self.count_pictures();
                self.send_log();
            }
            ClipMsg::Log { items } => {
                {
                    let mut st = self.st();
                    if !st.policy.want_log {
                        return;
                    }
                    for a in items.into_iter().take(MAX_LOG) {
                        let a = ClipAction {
                            what: shown(&a.what),
                            who: shown(&a.who),
                            kind: shown(&a.kind),
                            name: shown(&a.name),
                            error: a.error.as_deref().map(shown),
                            ..a
                        };
                        st.their_log.push_front((Instant::now(), a));
                    }
                    st.their_log.truncate(MAX_LOG);
                }
                self.engine.history.touch();
            }
            ClipMsg::Private { digest } => {
                let digest = shown(&digest);
                self.st().private = Some(digest.clone());
                self.engine.private(digest);
            }
            ClipMsg::Offer { id, kind, name, count, size, digest, problem } => {
                self.drop_incoming("stopped", false); // theirs is newer
                let about = About { id, kind, name: shown(&name), count, size, digest };
                let go = {
                    let mut st = self.st();
                    st.pending = None;
                    if !st.policy.takes(kind) {
                        return;
                    }
                    st.here || st.left.is_some_and(|t| t.elapsed() < GRACE)
                };
                let problem = problem.or((size > MAX_BYTES).then(|| TOO_BIG.to_string()));
                if let Some(p) = problem {
                    if go {
                        let too_big = p == TOO_BIG;
                        self.tell(about.event(true, if too_big { TOO_BIG } else { "failed" }, 0, (!too_big).then_some(p)));
                    }
                    return;
                }
                // Already here: it went round in a circle, through two
                // connections between the same computers.
                let same = !about.digest.is_empty()
                    && self.engine.state().borrow().clip.as_ref().is_some_and(|c| c.is(&about.digest));
                if same {
                    return;
                }
                if go {
                    self.want(about);
                } else {
                    self.st().pending = Some(about);
                }
            }
            ClipMsg::Want { id } => self.send(&id),
            ClipMsg::Manifest { id, entries } => {
                if let Err(e) = self.start_incoming(&id, entries) {
                    self.fail_incoming(&id, e);
                }
            }
            ClipMsg::Data { id, data } => {
                if let Err(e) = self.data(&id, &data) {
                    self.fail_incoming(&id, e);
                }
            }
            ClipMsg::End { id, error: Some(e) } => self.fail_incoming(&id, shown(&e)),
            ClipMsg::End { id, error: None } => {
                if let Err(e) = self.end(&id) {
                    self.fail_incoming(&id, e);
                }
            }
            ClipMsg::Ack { id, received } => {
                let ev = {
                    let st = self.st();
                    match &st.out {
                        Some(o) if o.about.id == id => {
                            let n = received.min(o.about.size);
                            if let Some(a) = &o.acked {
                                a.send_replace(n);
                            }
                            Some(o.about.event(false, "copying", n, None))
                        }
                        _ => None,
                    }
                };
                if let Some(ev) = ev {
                    self.tell(ev);
                }
            }
            ClipMsg::Done { id, error } => {
                let about = {
                    let mut st = self.st();
                    match &mut st.out {
                        Some(o) if o.about.id == id && o.acked.is_some() => {
                            if let Some(a) = o.acked.take() {
                                a.send_replace(STOP);
                            }
                            Some(o.about.clone())
                        }
                        _ => None,
                    }
                };
                if let Some(a) = about {
                    let phase = if error.is_some() { "failed" } else { "ready" };
                    self.tell(a.event(false, phase, a.size, error.map(|e| shown(&e))));
                }
            }
            ClipMsg::Cancel { id } => {
                let (out, inc) = {
                    let mut st = self.st();
                    if st.pending.as_ref().is_some_and(|p| p.id == id) {
                        st.pending = None;
                    }
                    (
                        st.out.as_ref().is_some_and(|o| o.about.id == id),
                        st.inc.as_ref().is_some_and(|i| i.about.id == id),
                    )
                };
                if out {
                    self.drop_outgoing("stopped", false);
                }
                if inc {
                    self.drop_incoming("stopped", false);
                }
            }
        }
    }

    fn start_incoming(&self, id: &str, entries: Vec<ClipEntry>) -> Result<(), String> {
        let mut st = self.st();
        let Some(inc) = st.inc.as_mut().filter(|i| i.about.id == id) else { return Ok(()) };
        if !matches!(inc.into, Into::Waiting) {
            return Err("the other side started over".into());
        }
        // What was announced is what's taken, not what comes after.
        let mut size = 0u64;
        for e in &entries {
            size = size.saturating_add(if e.dir { 0 } else { e.size });
        }
        if entries.is_empty() || entries.len() > MAX_ENTRIES || size != inc.about.size {
            return Err("the copy isn't what was announced".into());
        }
        inc.into = match inc.about.kind {
            ClipKind::Picture => Into::Picture(Vec::with_capacity(size as usize)),
            ClipKind::Files => Into::Files(Assembly::new(self.engine.staging(), entries)?),
        };
        Ok(())
    }

    fn data(&self, id: &str, data: &str) -> Result<(), String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| "the copy arrived damaged".to_string())?;
        let ev = {
            let mut st = self.st();
            let Some(inc) = st.inc.as_mut().filter(|i| i.about.id == id) else { return Ok(()) };
            inc.got += bytes.len() as u64;
            if inc.got > inc.about.size {
                return Err("more arrived than was announced".into());
            }
            match &mut inc.into {
                Into::Picture(v) => v.extend_from_slice(&bytes),
                Into::Files(a) => a.write(&bytes)?,
                Into::Waiting | Into::Setting => return Err("the copy arrived out of order".into()),
            }
            if inc.got - inc.acked < ACK_EVERY && inc.got < inc.about.size {
                return Ok(());
            }
            inc.acked = inc.got;
            inc.about.event(true, "copying", inc.got, None)
        };
        (self.out)(ClipMsg::Ack { id: id.to_string(), received: ev.moved });
        self.tell(ev);
        Ok(())
    }

    /// Everything's here: onto the clipboard with it.
    fn end(&self, id: &str) -> Result<(), String> {
        let Some(me) = self.me.upgrade() else { return Ok(()) };
        let (about, body) = {
            let mut st = self.st();
            let Some(inc) = st.inc.as_mut().filter(|i| i.about.id == id) else { return Ok(()) };
            if inc.got != inc.about.size {
                return Err("the copy ended early".into());
            }
            let body = match std::mem::replace(&mut inc.into, Into::Setting) {
                Into::Picture(v) => Body::Picture(v),
                Into::Files(a) => Body::Files(a.finish()?),
                Into::Waiting | Into::Setting => return Err("the copy arrived out of order".into()),
            };
            (inc.about.clone(), body)
        };
        tokio::spawn(async move {
            let clip = Arc::new(Clip::new(Arc::new(body), me.id, &me.name, Some(about.digest.clone())));
            match me.engine.set(clip).await {
                Ok(()) => {
                    {
                        let mut st = me.st();
                        if st.inc.as_ref().is_some_and(|i| i.about.id == about.id) {
                            st.inc = None;
                        }
                    }
                    (me.out)(ClipMsg::Done { id: about.id.clone(), error: None });
                    me.tell(about.event(true, "ready", about.size, None));
                    let staging = me.engine.staging().to_path_buf();
                    tokio::task::spawn_blocking(move || files::prune(&staging, 3));
                }
                Err(e) => me.fail_incoming(&about.id, format!("can't put it on the clipboard: {}", e)),
            }
        });
        Ok(())
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let st = self.st.get_mut().unwrap_or_else(|e| e.into_inner());
        if st.counted {
            self.engine.pictures.fetch_sub(1, Ordering::Relaxed);
        }
        if let Some(a) = st.out.take().and_then(|o| o.acked) {
            a.send_replace(STOP);
        }
    }
}

/// Text from the other side, fit for showing: one short line.
fn shown(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(200).collect()
}
