//! The app's own connection against a real server, over the encrypted
//! channel, each with a made-up clipboard in a folder (debug builds only).
//! Needs a server binary and a screen to share, so it isn't run by default:
//!
//!   cargo build -p collabvnc-server
//!   cargo test -p collabvnc-tauri --test clipboard -- --ignored --test-threads=1
//!
//! One at a time in a process: the made-up clipboard is set for all of it.
#![cfg(desktop)]

use collabvnc_core::collab_conn::KnownHosts;
use collabvnc_tauri_lib::collab::{clip_policy, CollabClient};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn copy(dir: &Path, mut v: Value) {
    v["seq"] = (clipboard(dir)["seq"].as_u64().unwrap_or(0) + 1).into();
    std::fs::write(dir.join("clipboard.tmp"), v.to_string()).unwrap();
    std::fs::rename(dir.join("clipboard.tmp"), dir.join("clipboard.json")).unwrap();
}

fn clipboard(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join("clipboard.json")).unwrap_or_default()).unwrap_or_default()
}

struct Server(std::process::Child, PathBuf);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

async fn run(extra: &[&str], port: u16) -> (Server, CollabClient, Arc<Mutex<Vec<Value>>>, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("collabvnc-clip-app-test-{}-{}", std::process::id(), port));
    let (here, host) = (root.join("here"), root.join("host"));
    std::fs::create_dir_all(&here).unwrap();
    std::fs::create_dir_all(&host).unwrap();
    std::env::set_var("COLLABVNC_FAKE_CLIPBOARD", &here);
    let bin = std::env::var("COLLABVNC_SERVER").map(PathBuf::from).unwrap_or_else(|_| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/collabvnc-server").with_extension(std::env::consts::EXE_EXTENSION)
    });
    let server = std::process::Command::new(bin)
        .args(["--listen", &format!("127.0.0.1:{}", port), "--collab", &format!("127.0.0.1:{}", port + 1)])
        .args(["--no-web", "--no-video", "--no-audio", "--no-mdns", "--data-dir"])
        .arg(root.join("data"))
        .args(extra)
        .env("COLLABVNC_FAKE_CLIPBOARD", &host)
        .stdout(std::fs::File::create(root.join("server.log")).unwrap())
        .stderr(std::fs::File::create(root.join("server.err")).unwrap())
        .spawn()
        .expect("build collabvnc-server first");
    let mut server = Server(server, root.clone());

    let events = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();
    let (engine, _text) = collabvnc_clip::Engine::start(&here.join("staging"), false);
    let mut tries = 0;
    let client = loop {
        let ev = ev.clone();
        let on_event = Arc::new(move |n: &str, v: Value| {
            if n == "clipboard-copy" {
                ev.lock().unwrap().push(v);
            }
        });
        match CollabClient::connect("127.0.0.1", port + 1, "Test", None, &KnownHosts::new(None), on_event, engine.clone(), true, "Host").await {
            Ok(c) => break c,
            Err(e) if tries > 100 || server.0.try_wait().unwrap().is_some() => panic!(
                "{}\n{}{}",
                e,
                std::fs::read_to_string(root.join("server.log")).unwrap(),
                std::fs::read_to_string(root.join("server.err")).unwrap()
            ),
            Err(_) => tries += 1,
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(client.tls, "the copies go over the encrypted channel");
    client.clip.set_here(true);
    tokio::time::sleep(Duration::from_millis(800)).await;
    (server, client, events, here, host)
}

async fn phase(events: &Mutex<Vec<Value>>, phase: &str) -> Value {
    for _ in 0..500 {
        if let Some(e) = events.lock().unwrap().iter().find(|e| e["phase"] == phase) {
            return e.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no {} in {:?}", phase, events.lock().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn between_the_app_and_a_server() {
    let (_server, client, events, here, host) = run(&[], 15931).await;
    let big: Vec<u8> = (0..40_000_000u32).map(|i| (i % 253) as u8).collect();
    for (from, to, incoming) in [(&here, &host, false), (&host, &here, true)] {
        events.lock().unwrap().clear();
        std::fs::create_dir_all(from.join("src/folder")).unwrap();
        std::fs::write(from.join("src/big.bin"), &big).unwrap();
        std::fs::write(from.join("src/folder/in.txt"), "inside").unwrap();
        let t = std::time::Instant::now();
        copy(from, json!({ "files": [from.join("src/big.bin"), from.join("src/folder")] }));
        let e = phase(&events, "ready").await;
        println!("40 MB in {:?}", t.elapsed());
        assert_eq!(e["incoming"], incoming);
        let got = clipboard(to)["files"].as_array().unwrap().clone();
        assert!(std::fs::read(got[0].as_str().unwrap()).unwrap() == big);
        assert_eq!(std::fs::read(Path::new(got[1].as_str().unwrap()).join("in.txt")).unwrap(), b"inside");
    }

    // A picture, host to here.
    events.lock().unwrap().clear();
    let rgba: Vec<u8> = (0..640 * 480).flat_map(|i| [i as u8, (i >> 8) as u8, 9, 255]).collect();
    std::fs::write(host.join("picture.rgba"), &rgba).unwrap();
    copy(&host, json!({ "w": 640, "h": 480 }));
    assert_eq!(phase(&events, "ready").await["kind"], "picture");
    assert!(std::fs::read(here.join("picture.rgba")).unwrap() == rgba);

    // What the host did with its clipboard, told over the same channel.
    let log: Vec<_> = client.clip.their_log().iter().map(|a| (a.what.clone(), a.kind.clone(), a.who.clone())).collect();
    let want = [("sent", "picture", "Test"), ("copied", "picture", ""), ("sent", "files", "Test"), ("copied", "files", ""), ("received", "files", "Test")];
    assert_eq!(log, want.map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())));

    // Switched off in Settings: nothing more, either way.
    events.lock().unwrap().clear();
    client.clip.set_policy(clip_policy(false));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let f = here.join("src/big.bin");
    copy(&here, json!({ "files": [f] }));
    copy(&host, json!({ "files": [host.join("src/big.bin")] }));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(events.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_server_without_file_transfer() {
    let (_server, _client, events, here, host) = run(&["--no-file-transfer"], 15941).await;
    std::fs::write(here.join("x.txt"), "x").unwrap();
    std::fs::write(host.join("y.txt"), "y").unwrap();
    copy(&here, json!({ "files": [here.join("x.txt")] }));
    copy(&host, json!({ "files": [host.join("y.txt")] }));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(events.lock().unwrap().is_empty());
    std::fs::write(here.join("picture.rgba"), vec![255u8; 4 * 4 * 4]).unwrap();
    copy(&here, json!({ "w": 4, "h": 4 }));
    phase(&events, "ready").await;
    assert_eq!(clipboard(&host)["w"], 4);
}
