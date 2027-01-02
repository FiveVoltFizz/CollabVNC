//! Two computers in one process: a clipboard each (in a folder), joined by
//! the messages that would go over the network.

use crate::engine::{decode, encode};
use crate::files::{safe_path, windows_name, Assembly};
use crate::os::{Fake, Os};
use crate::*;
use collabvnc_core::collab_wire::{ClipEntry, ClipKind, ClipMsg};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

const ALL: Policy =
    Policy { send_pictures: true, send_files: true, take_pictures: true, take_files: true, want_log: true, show_log: true };

struct Side {
    dir: PathBuf,
    engine: Arc<Engine>,
    text: tokio::sync::watch::Receiver<String>,
    peer: Arc<Peer>,
    events: Arc<Mutex<Vec<Event>>>,
}

impl Side {
    fn new(policy: Policy, here: bool) -> (Side, UnboundedReceiver<ClipMsg>) {
        let dir = std::env::temp_dir().join(format!("collabvnc-clip-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.clone();
        let (engine, text) = Engine::start_with(&dir.join("staging"), false, move || Ok(Fake(d)));
        engine.history.keep(Keep { history: true, log: true });
        let (tx, rx) = unbounded_channel();
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        let peer = Peer::new(
            engine.clone(),
            "the other",
            policy,
            here,
            Box::new(move |m| drop(tx.send(m))),
            Box::new(move |e| ev.lock().unwrap().push(e)),
        );
        (Side { dir, engine, text, peer, events }, rx)
    }

    fn copy(&self, v: Value) {
        Fake(self.dir.clone()).put(v).unwrap();
    }

    fn clipboard(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.dir.join("clipboard.json")).unwrap_or_default()).unwrap_or_default()
    }

    async fn phase(&self, phase: &str) -> Event {
        for _ in 0..600 {
            if let Some(e) = self.events.lock().unwrap().iter().rev().find(|e| e.phase == phase) {
                return e.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no {:?} in {:?}", phase, self.events.lock().unwrap());
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.dir.join("src").join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn pasted(&self) -> Vec<PathBuf> {
        self.clipboard()["files"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().into()).collect()
    }

    fn staged(&self) -> usize {
        std::fs::read_dir(self.dir.join("staging")).map(|d| d.count()).unwrap_or(0)
    }
}

impl Drop for Side {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn carry(mut rx: UnboundedReceiver<ClipMsg>, to: &Side) -> Arc<Mutex<Vec<String>>> {
    let peer = to.peer.clone();
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            let wire = serde_json::to_string(&m).unwrap();
            l.lock().unwrap().push(wire.chars().take(60).collect());
            peer.handle(serde_json::from_str(&wire).unwrap());
        }
    });
    log
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(1000)).await;
}

/// An app and a host, connected, with the app's person at the connection.
async fn pair(app: Policy, host: Policy) -> (Side, Side) {
    let (a, arx) = Side::new(app, false);
    let (h, hrx) = Side::new(host, true);
    carry(arx, &h);
    carry(hrx, &a);
    a.peer.hello();
    h.peer.hello();
    a.peer.set_here(true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    (a, h)
}

#[tokio::test(flavor = "multi_thread")]
async fn files_and_folders_both_ways() {
    let (a, h) = pair(ALL, ALL).await;
    for (from, to) in [(&a, &h), (&h, &a)] {
        to.events.lock().unwrap().clear();
        from.events.lock().unwrap().clear();
        // Bigger than the window, so it only gets through if acks work.
        let big: Vec<u8> = (0..5_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let one = from.write("héllo wörld.bin", &big);
        from.write("folder/a.txt", b"a");
        from.write("folder/empty.txt", b"");
        from.write("folder/deep/b.txt", b"bee");
        std::fs::create_dir_all(from.dir.join("src/folder/nothing in it")).unwrap();
        from.copy(json!({ "files": [one, from.dir.join("src/folder")] }));

        let e = to.phase("ready").await;
        assert!(e.incoming && e.kind == ClipKind::Files && e.count == 2 && e.size == 5_000_004);
        assert!(!from.phase("ready").await.incoming);
        let got = to.pasted();
        assert_eq!(got.len(), 2, "the two items, not what's in them: {:?}", got);
        assert!(got.iter().all(|p| p.starts_with(to.dir.join("staging"))));
        assert_eq!(got[0].file_name().unwrap(), "héllo wörld.bin");
        assert!(std::fs::read(&got[0]).unwrap() == big);
        assert_eq!(std::fs::read(got[1].join("deep/b.txt")).unwrap(), b"bee");
        assert_eq!(std::fs::read(got[1].join("empty.txt")).unwrap(), b"");
        assert!(got[1].join("nothing in it").is_dir());
        let when = |p: &Path| {
            let t = std::fs::metadata(p).unwrap().modified().unwrap();
            t.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
        };
        assert_eq!(when(&one_of(from)), when(&got[0]), "the date comes along");
    }
    // It doesn't come back, or go round.
    settle().await;
    let n = a.events.lock().unwrap().iter().filter(|e| e.phase == "ready").count();
    assert_eq!(n, 1);
}

fn one_of(s: &Side) -> PathBuf {
    s.dir.join("src").join("héllo wörld.bin")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_arrives_as_it_was() {
    let (a, h) = pair(ALL, ALL).await;
    for alpha in [255u8, 90] {
        h.events.lock().unwrap().clear();
        let (w, ht) = (300usize, 200usize);
        let rgba: Vec<u8> = (0..w * ht).flat_map(|i| [(i % 256) as u8, (i / 256) as u8, 7, alpha]).collect();
        std::fs::write(a.dir.join("picture.rgba"), &rgba).unwrap();
        a.copy(json!({ "w": w, "h": ht }));
        assert_eq!(h.phase("ready").await.kind, ClipKind::Picture);
        assert_eq!(h.clipboard()["w"], 300);
        assert!(std::fs::read(h.dir.join("picture.rgba")).unwrap() == rgba);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn text_still_goes_its_own_way() {
    let (mut a, h) = pair(ALL, ALL).await;
    a.copy(json!({ "text": "hello" }));
    tokio::time::timeout(Duration::from_secs(3), a.text.changed()).await.unwrap().unwrap();
    assert_eq!(*a.text.borrow_and_update(), "hello");
    // Set from the other side: on the clipboard, and not sent back.
    a.engine.set_text("from there".into(), "the other");
    settle().await;
    assert_eq!(a.clipboard()["text"], "from there");
    assert!(!a.text.has_changed().unwrap());
    // Copying files doesn't send their names as text, and the same text
    // copied again afterwards counts as new.
    let f = a.write("x.txt", b"x");
    a.copy(json!({ "files": [f] }));
    h.phase("ready").await;
    assert!(!a.text.has_changed().unwrap());
    a.copy(json!({ "text": "from there" }));
    settle().await;
    assert!(a.text.has_changed().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn too_big_is_said_not_sent() {
    let (a, h) = pair(ALL, ALL).await;
    let p = a.write("huge.bin", b"");
    std::fs::File::options().write(true).open(&p).unwrap().set_len(MAX_BYTES + 1).unwrap();
    a.copy(json!({ "files": [p] }));
    assert_eq!(a.phase("too_big").await.name, "huge.bin");
    h.phase("too_big").await;
    assert_eq!(h.staged(), 0);
    assert!(h.clipboard().is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_takes_nothing_gets_nothing() {
    // File transfer off: pictures only. View only: nothing in, files out.
    let (a, h) = pair(ALL, Policy { send_files: false, take_files: false, ..ALL }).await;
    let f = a.write("x.txt", b"x");
    a.copy(json!({ "files": [f] }));
    let g = h.write("y.txt", b"y");
    h.copy(json!({ "files": [g] }));
    settle().await;
    assert!(a.events.lock().unwrap().is_empty() && h.events.lock().unwrap().is_empty());
    // And an app that doesn't mind the host's word still gets nowhere.
    h.peer.handle(ClipMsg::Offer {
        id: "i".into(), kind: ClipKind::Files, name: "n".into(), count: 1, size: 1, digest: String::new(), problem: None,
    });
    h.peer.handle(ClipMsg::Manifest { id: "i".into(), entries: vec![entry("n", 1)] });
    h.peer.handle(ClipMsg::Data { id: "i".into(), data: "AA==".into() });
    h.peer.handle(ClipMsg::End { id: "i".into(), error: None });
    settle().await;
    assert_eq!(h.staged(), 0);
    assert_eq!(h.pasted(), [g]);
}

#[tokio::test(flavor = "multi_thread")]
async fn waits_for_the_person() {
    let (a, h) = pair(ALL, ALL).await;
    a.peer.set_here(false);
    // Copied here while elsewhere: the host hears nothing until they're back.
    let f = a.write("x.txt", b"x");
    a.copy(json!({ "files": [f] }));
    settle().await;
    assert!(h.events.lock().unwrap().is_empty());
    a.peer.set_here(true);
    h.phase("ready").await;
    a.events.lock().unwrap().clear();

    // Copied there just after leaving: still comes along.
    a.peer.set_here(false);
    let g = h.write("y.txt", b"y");
    h.copy(json!({ "files": [g] }));
    a.phase("ready").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_copy_here_is_not_replaced() {
    let (a, arx) = Side::new(ALL, true);
    let (tx, mut seen) = unbounded_channel();
    forward(arx, tx);
    a.peer.handle(ClipMsg::Hello { pictures: true, files: true, log: false });
    a.peer.handle(offer("i", 4));
    a.peer.handle(ClipMsg::Manifest { id: "i".into(), entries: vec![entry("n", 4)] });
    a.peer.handle(ClipMsg::Data { id: "i".into(), data: "AAAA".into() }); // 3 of 4
    assert_eq!(a.staged(), 1);
    settle().await;
    a.copy(json!({ "text": "newer" }));
    a.phase("stopped").await;
    assert_eq!(a.staged(), 0, "the half copy is gone");
    a.peer.handle(ClipMsg::Data { id: "i".into(), data: "AA==".into() });
    a.peer.handle(ClipMsg::End { id: "i".into(), error: None });
    settle().await;
    assert_eq!(a.clipboard()["text"], "newer");
    let mut said = Vec::new();
    while let Ok(m) = seen.try_recv() {
        said.push(m);
    }
    assert!(said.iter().any(|m| matches!(m, ClipMsg::Cancel { id } if id == "i")));
}

fn forward(mut rx: UnboundedReceiver<ClipMsg>, tx: UnboundedSender<ClipMsg>) {
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            let _ = tx.send(m);
        }
    });
}

fn offer(id: &str, size: u64) -> ClipMsg {
    ClipMsg::Offer { id: id.into(), kind: ClipKind::Files, name: "n".into(), count: 1, size, digest: String::new(), problem: None }
}

fn entry(path: &str, size: u64) -> ClipEntry {
    ClipEntry { path: path.into(), dir: false, size, modified: None, exec: false }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lying_sender_is_refused() {
    for (entries, data) in [
        (vec![entry("../../evil", 3)], "AAAA"),
        (vec![entry("/etc/evil", 3)], "AAAA"),
        (vec![entry("a/../../evil", 3)], "AAAA"),
        (vec![entry("n", 4)], "AAAA"),                 // not the size announced
        (vec![entry("n", u64::MAX), entry("m", 4)], "AAAA"), // adds up round the corner
        (vec![entry("n", 3)], "AAAAAAAA"),             // more than announced
        (vec![entry("n", 3)], "AA=="),                 // less
        (vec![entry("n", 3)], "not base64!"),
        (vec![], ""),
    ] {
        let (a, _rx) = Side::new(ALL, true);
        a.peer.handle(offer("i", 3));
        a.peer.handle(ClipMsg::Manifest { id: "i".into(), entries: entries.clone() });
        a.peer.handle(ClipMsg::Data { id: "i".into(), data: data.into() });
        a.peer.handle(ClipMsg::End { id: "i".into(), error: None });
        a.phase("failed").await;
        assert_eq!(a.staged(), 0, "{:?}", entries);
        assert!(a.clipboard().is_null());
        assert!(!a.dir.join("evil").exists() && !a.dir.parent().unwrap().join("evil").exists());
    }
    // Never announced: nothing at all happens.
    let (a, _rx) = Side::new(ALL, true);
    a.peer.handle(ClipMsg::Manifest { id: "i".into(), entries: vec![entry("n", 3)] });
    a.peer.handle(ClipMsg::Data { id: "i".into(), data: "AAAA".into() });
    a.peer.handle(ClipMsg::End { id: "i".into(), error: None });
    settle().await;
    assert!(a.events.lock().unwrap().is_empty() && a.staged() == 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_circle_stops() {
    // Two apps on two computers, each connected to the other's host: what
    // one copies comes back by the other way, and isn't taken again.
    let (a, h) = pair(ALL, ALL).await;
    let f = a.write("x.txt", b"x");
    a.copy(json!({ "files": [f] }));
    h.phase("ready").await;
    let digest = {
        let s = h.engine.state();
        let c = s.borrow().clip.clone().unwrap();
        c.digest().cloned().unwrap()
    };
    a.events.lock().unwrap().clear();
    a.peer.handle(ClipMsg::Offer {
        id: "back".into(), kind: ClipKind::Files, name: "x.txt".into(), count: 1, size: 1, digest, problem: None,
    });
    settle().await;
    assert!(a.events.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_one_cleans_up_both() {
    let (a, arx) = Side::new(ALL, true);
    let (h, hrx) = Side::new(ALL, true);
    // The host's answers never arrive, so the copy stalls at the window.
    carry(arx, &h);
    let (tx, mut from_host) = unbounded_channel();
    forward(hrx, tx);
    a.peer.handle(ClipMsg::Hello { pictures: true, files: true, log: false });
    settle().await;
    let f = a.write("big.bin", &vec![1u8; 8_000_000]);
    a.copy(json!({ "files": [f] }));
    loop {
        if let ClipMsg::Want { id } = from_host.recv().await.unwrap() {
            a.peer.handle(ClipMsg::Want { id });
            break;
        }
    }
    settle().await;
    let got = h.events.lock().unwrap().last().unwrap().moved;
    assert!(got > 1_000_000 && got <= 2 * 1024 * 1024 + 64 * 1024, "kept to the window: {}", got);
    a.peer.cancel();
    h.phase("stopped").await;
    a.phase("stopped").await;
    assert_eq!(h.staged(), 0);
}

fn done(log: &[collabvnc_core::collab_wire::ClipAction]) -> Vec<String> {
    log.iter().map(|a| format!("{} {} {}", a.what, a.kind, a.who).trim().to_string()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn history_and_log() {
    let (mut a, h) = pair(ALL, ALL).await;
    a.copy(json!({ "text": "one" }));
    settle().await;
    a.text.borrow_and_update();
    let f = a.write("x.txt", b"xyz");
    a.copy(json!({ "files": [f] }));
    h.phase("ready").await;
    a.phase("ready").await;
    let rgba: Vec<u8> = (0..600 * 300).flat_map(|_| [200, 10, 10, 255]).collect();
    std::fs::write(h.dir.join("picture.rgba"), &rgba).unwrap();
    h.copy(json!({ "w": 600, "h": 300 }));
    for _ in 0..100 {
        if a.engine.history.items().len() == 3 && a.peer.their_log().len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let items = a.engine.history.items();
    assert_eq!(items.iter().map(|i| (i.kind, i.from.as_str())).collect::<Vec<_>>(),
        [("picture", "the other"), ("files", ""), ("text", "")]);
    assert_eq!((items[0].width, items[0].height), (600, 300));
    let small = decode(items[0].thumb.as_ref().unwrap()).unwrap();
    assert_eq!((small.0, small.1, &small.2[..4]), (240, 120, &[200, 10, 10, 255][..]));
    assert_eq!((items[1].names.clone(), items[1].size), (vec!["x.txt".to_string()], Some(3)));
    assert_eq!((items[2].text.as_str(), items[2].chars), ("one", 3));
    assert_eq!(done(&a.engine.history.actions()),
        ["received picture the other", "sent files the other", "copied files", "copied text"]);
    // The host's, as it told us.
    assert_eq!(done(&a.peer.their_log()), ["sent picture the other", "copied picture", "received files the other"]);

    // The text again: on the clipboard, sent on, and at the top, once.
    a.engine.copy_again(items[2].id).await.unwrap();
    assert_eq!(a.clipboard()["text"], "one");
    assert!(a.text.has_changed().unwrap());
    let now = a.engine.history.items();
    assert_eq!(now.iter().map(|i| i.kind).collect::<Vec<_>>(), ["text", "picture", "files"]);

    // The picture again goes to the host like a fresh copy would. (It's what
    // the host has now, so copy something else there first.)
    h.copy(json!({ "text": "other" }));
    settle().await;
    h.events.lock().unwrap().clear();
    a.engine.copy_again(items[0].id).await.unwrap();
    assert!(h.phase("ready").await.incoming);

    // Files that have gone can't be.
    std::fs::remove_file(a.dir.join("src/x.txt")).unwrap();
    assert!(a.engine.history.items().iter().any(|i| i.kind == "files" && i.gone));
    assert!(a.engine.copy_again(items[1].id).await.is_err());

    a.engine.history.forget(Some(items[0].id));
    assert!(!a.engine.history.items().iter().any(|i| i.kind == "picture"));
    a.engine.history.keep(Keep::default());
    a.copy(json!({ "text": "unseen" }));
    settle().await;
    assert!(a.engine.history.items().is_empty() && a.engine.history.actions().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn passwords_are_not_kept() {
    let (mut a, h) = pair(ALL, ALL).await;
    // It's copied all the same, but it's in nobody's history or log, here or
    // there, whichever of the text and the word about it arrives first.
    for (secret, text_first) in [("hunter2", false), ("correct horse", true)] {
        if text_first {
            h.engine.set_text(secret.into(), "a viewer");
            settle().await;
            assert_eq!(h.engine.history.items().len(), 1);
        }
        a.copy(json!({ "text": secret, "private": true }));
        settle().await;
        assert!(a.text.has_changed().unwrap());
        assert_eq!(*a.text.borrow_and_update(), secret);
        if !text_first {
            h.engine.set_text(secret.into(), "a viewer");
            settle().await;
        }
        assert_eq!(h.clipboard()["text"], secret);
        for s in [&a, &h] {
            assert!(s.engine.history.items().is_empty(), "{:?}", s.engine.history.items());
            assert!(s.engine.history.actions().is_empty());
        }
    }
}

#[test]
fn saved_again_is_a_new_copy() {
    // Same name and size, a moment later.
    let dir = std::env::temp_dir().join(format!("collabvnc-clip-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("x.txt");
    let digest = |text: &str, ms: u64| {
        std::fs::write(&f, text).unwrap();
        let t = std::time::UNIX_EPOCH + Duration::from_millis(ms);
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(t).unwrap();
        crate::files::manifest(&[f.clone()]).unwrap().digest
    };
    assert_ne!(digest("one", 1_700_000_000_100), digest("two", 1_700_000_000_350));
    assert_eq!(digest("two", 1_700_000_000_350), digest("two", 1_700_000_000_350));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn names() {
    for bad in ["", ".", "..", "a/..", "../a", "/a", "a//b", "a/", "a\0b", &"a/".repeat(80)] {
        assert!(safe_path(bad).is_err(), "{:?}", bad);
    }
    assert_eq!(safe_path("a/b c/d.txt").unwrap(), Path::new("a").join("b c").join("d.txt"));
    for (name, want) in [
        ("plain.txt", "plain.txt"),
        ("a:b", "a_b"),
        (r"..\..\evil", ".._.._evil"),
        ("C:", "C_"),
        ("what?.txt", "what_.txt"),
        ("dots...", "dots___"),
        ("CON", "_CON"),
        ("nul.tar.gz", "_nul.tar.gz"),
        ("com1", "_com1"),
        ("COM¹.txt", "_COM¹.txt"),
        ("common.txt", "common.txt"),
        ("conin$", "_conin$"),
    ] {
        assert_eq!(windows_name(name), want);
    }
}

#[test]
fn same_names_dont_overwrite() {
    let dir = std::env::temp_dir().join(format!("collabvnc-clip-test-{}", uuid::Uuid::new_v4()));
    let mut a = Assembly::new(&dir, vec![entry("x.txt", 1), entry("x.txt", 1)]).unwrap();
    a.write(b"12").unwrap();
    let tops = a.finish().unwrap();
    assert_eq!(tops.len(), 2);
    assert_eq!(std::fs::read(&tops[0]).unwrap(), b"1");
    assert_eq!(std::fs::read(&tops[1]).unwrap(), b"2");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pictures_that_lie_about_their_size() {
    assert!(encode(10, 10, &[0; 10]).is_err());
    let mut png = encode(2, 2, &[9; 16]).unwrap();
    assert_eq!(decode(&png).unwrap(), (2, 2, vec![9; 16]));
    // Claims 2^30 pixels a side.
    png[16] = 0x40;
    png[20] = 0x40;
    assert!(decode(&png).is_err());
    assert!(decode(b"nonsense").is_err());
}

/// The real clipboard of whoever runs it, which it replaces:
/// `cargo test -p collabvnc-clip -- --ignored`.
#[test]
#[ignore]
fn the_real_clipboard() {
    let mut os = crate::os::System::new().unwrap();
    let dir = std::env::temp_dir().join(format!("collabvnc-clip-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("a file.txt");
    std::fs::write(&f, "x").unwrap();
    let before = os.seq();
    os.set_files(&[f.clone()]).unwrap();
    assert_ne!(before, os.seq());
    match os.read(true).ok().unwrap() {
        crate::os::Read::Files(got) => assert_eq!(got[0].canonicalize().unwrap(), f.canonicalize().unwrap()),
        _ => panic!("no files"),
    }
    let rgba: Vec<u8> = (0..16 * 16).flat_map(|i| [i as u8, 40, 200, 255]).collect();
    os.set_picture(16, 16, &rgba).unwrap();
    match os.read(true).ok().unwrap() {
        crate::os::Read::Picture { w, h, rgba: got } => assert_eq!((w, h, got), (16, 16, rgba)),
        _ => panic!("no picture, or the files are still there"),
    }
    os.set_text("text again").unwrap();
    assert!(matches!(os.read(true).ok().unwrap(), crate::os::Read::Text(t) if t == "text again"));
    std::fs::remove_dir_all(dir).unwrap();
}
