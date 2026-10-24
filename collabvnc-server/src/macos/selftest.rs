//! `--hw-selftest`: prove the hardware pipeline works on this Mac, end to end.
//!
//! Runs the real capture → (composite) → VideoToolbox path for a few seconds
//! into a local sink — exactly what a viewer would get — writes the H.264 it
//! produced to a file, and reports what actually ran. Exit status 0 means a
//! hardware encoder turned captured frames into a stream; anything else prints
//! the reason.

use std::io::Write;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use collabvnc_vnc::Surface;
use objc2_core_graphics::CGPreflightScreenCaptureAccess;
use tokio::sync::{broadcast, watch};

use super::{accessibility_trusted, display, encode, spawn_capture};
use crate::video::VideoSink;

const RUN_FOR: Duration = Duration::from_secs(4);
const OUTPUT: &str = "collabvnc-selftest.h264";

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "NO" }
}

/// Run the self-test and return the process exit status.
pub async fn run(monitor: usize, fps: u32, kbps: u32) -> i32 {
    println!("CollabVNC hardware pipeline self-test\n");

    let screen = CGPreflightScreenCaptureAccess();
    println!("  Screen Recording permission  {}", yes_no(screen));
    println!(
        "  Accessibility permission     {}  (only needed for remote input, not this test)",
        yes_no(accessibility_trusted())
    );

    let displays = display::displays();
    println!("\n  Displays:");
    for (i, d) in displays.iter().enumerate() {
        println!("    {}: {}x{} pt @{}x at {},{}", i, d.w, d.h, d.scale, d.x, d.y);
    }
    let (w, h) = match display::primary_dims(monitor) {
        Ok(v) => v,
        Err(e) => {
            println!("\nFAIL: {e:#}");
            return 1;
        }
    };
    let target = if monitor == display::UNIFIED {
        format!("the entire desktop ({} displays)", displays.len())
    } else {
        format!("display {}", monitor.min(displays.len().saturating_sub(1)))
    };
    println!("\n  Capturing {} at {}x{} for {}s…\n", target, w, h, RUN_FOR.as_secs());

    let surface = Arc::new(Mutex::new(Surface::new(w, h)));
    let (frame_tx, mut frame_rx) = watch::channel(0u64);
    let (sink, mut rx) = VideoSink::local();
    spawn_capture(
        surface,
        frame_tx,
        fps,
        Arc::new(AtomicUsize::new(monitor)),
        Arc::new(crate::MonitorPos::new()),
        Some(sink.clone()),
        kbps,
    );

    let mut file = match std::fs::File::create(OUTPUT) {
        Ok(f) => Some(f),
        Err(e) => {
            println!("  (can't write {OUTPUT}: {e}; continuing without it)");
            None
        }
    };
    let (mut frames, mut keyframes, mut bytes, mut captured) = (0u64, 0u64, 0usize, 0u64);
    let mut codec: Option<String> = None;

    // Ask for a keyframe twice a second: ScreenCaptureKit sends nothing while
    // the screen is still, and this exercises the static-screen keyframe path
    // that a viewer joining a still screen depends on.
    let mut ticker = tokio::time::interval(Duration::from_millis(500));
    let deadline = tokio::time::sleep(RUN_FOR);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            r = rx.recv() => match r {
                Ok(chunk) => {
                    frames += 1;
                    keyframes += chunk.keyframe as u64;
                    bytes += chunk.data.len();
                    if codec.is_none() {
                        codec = chunk.codec.as_deref().map(str::to_string);
                    }
                    if let Some(f) = file.as_mut() {
                        let _ = f.write_all(&chunk.data);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            r = frame_rx.changed() => {
                if r.is_err() { break; }
                captured += 1;
            }
            _ = ticker.tick() => sink.request_keyframe(),
            _ = &mut deadline => break,
        }
    }

    let info = encode::last_info();
    println!("  Captured frames that changed the screen  {}", captured);
    println!("  Encoded access units                     {} ({} keyframes, {} KiB)", frames, keyframes, bytes / 1024);
    match &info {
        Some(i) => {
            println!("  Encoder                                  {}", if i.hardware { "hardware (VideoToolbox media engine)" } else { "SOFTWARE" });
            println!("  Low-latency rate control                 {}", yes_no(i.low_latency));
            println!("  Profile                                  {}", i.profile);
            println!("  Bitrate                                  {} kbit/s", i.kbps);
        }
        None => println!("  Encoder                                  none was created"),
    }
    println!("  Codec string sent to clients             {}", codec.as_deref().unwrap_or("(none)"));
    if frames > 0 && file.is_some() {
        println!("\n  Wrote {OUTPUT} — play it with `ffplay {OUTPUT}` or open it in VLC.");
    }

    println!();
    let verdict = if !screen {
        Err("Screen Recording isn't granted. Allow it in System Settings → Privacy & Security \
             → Screen Recording for the app you ran this from, then run the test again.")
    } else if captured == 0 && frames == 0 {
        Err("no frames were captured — see the errors logged above.")
    } else if frames == 0 {
        Err("frames were captured but nothing was encoded — see the errors logged above.")
    } else if keyframes == 0 {
        Err("frames were encoded but none was a keyframe, so a viewer could never start.")
    } else if !info.as_ref().is_some_and(|i| i.hardware) {
        Err("video is encoding, but in software: no hardware encoder accepted this stream.")
    } else {
        Ok(())
    };
    match verdict {
        Ok(()) => {
            println!("PASS: captured frames are being encoded to H.264 in hardware.");
            0
        }
        Err(why) => {
            println!("FAIL: {why}");
            1
        }
    }
}
