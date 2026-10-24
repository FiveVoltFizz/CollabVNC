//! `--hw-selftest`: prove the GPU pipeline works on this PC, end to end.
//!
//! Runs the real duplicate → compose → NV12 → Media Foundation path for a few
//! seconds into a local sink — exactly what a viewer would get — writes the
//! H.264 it produced to a file, and reports what actually ran. Exit status 0
//! means a hardware encoder turned captured frames into a stream; anything
//! else prints the reason.

use std::io::Write;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use collabvnc_vnc::{Surface, SurfaceViewer};
use tokio::sync::{broadcast, watch};

use super::{gpu, mfenc, spawn_capture};
use crate::capture::UNIFIED;
use crate::video::VideoSink;

const RUN_FOR: Duration = Duration::from_secs(4);
const OUTPUT: &str = "collabvnc-selftest.h264";

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "NO" }
}

/// Run the self-test and return the process exit status.
pub async fn run(monitor: usize, fps: u32, kbps: u32, rotate_cw: bool) -> i32 {
    println!("CollabVNC GPU pipeline self-test\n");

    let outputs = match gpu::outputs() {
        Ok(v) if !v.is_empty() => v,
        Ok(_) => {
            println!("FAIL: no displays found");
            return 1;
        }
        Err(e) => {
            println!("FAIL: {e:#}");
            return 1;
        }
    };
    println!("  Displays:");
    for (i, o) in outputs.iter().enumerate() {
        println!(
            "    {}: {}x{} at {},{}, rotated {}°, on {}",
            i,
            o.w,
            o.h,
            o.x,
            o.y,
            o.rotation_degrees(),
            o.adapter_name
        );
    }
    let target = if monitor == UNIFIED {
        format!("the entire desktop ({} displays)", outputs.len())
    } else {
        format!("display {}", monitor.min(outputs.len() - 1))
    };
    println!("\n  Capturing {} for {}s…\n", target, RUN_FOR.as_secs());

    let surface = Arc::new(Mutex::new(Surface::new(16, 16)));
    // Count as a tile viewer, so the readback runs and is tested too.
    let _viewer = SurfaceViewer::new(&surface);
    let (frame_tx, mut frame_rx) = watch::channel(0u64);
    let (sink, mut rx) = VideoSink::local();
    let started = {
        let (surface, sink) = (surface.clone(), sink.clone());
        tokio::task::spawn_blocking(move || {
            spawn_capture(
                surface,
                frame_tx,
                fps,
                Arc::new(AtomicUsize::new(monitor)),
                rotate_cw,
                Arc::new(crate::MonitorPos::new()),
                Some(sink),
                kbps,
            )
        })
        .await
    };
    match started {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            println!("FAIL: GPU capture couldn't start: {e:#}");
            println!("      The server falls back to CPU capture in this case.");
            return 1;
        }
        Err(e) => {
            println!("FAIL: {e}");
            return 1;
        }
    }

    let mut file = match std::fs::File::create(OUTPUT) {
        Ok(f) => Some(f),
        Err(e) => {
            println!("  (can't write {OUTPUT}: {e}; continuing without it)");
            None
        }
    };
    let (mut frames, mut keyframes, mut bytes, mut captured) = (0u64, 0u64, 0usize, 0u64);
    let mut codec: Option<String> = None;

    // Ask for a keyframe twice a second: a still screen produces no frames,
    // and this exercises the path a viewer joining a still screen relies on.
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

    let info = mfenc::last_info();
    let (sw, sh) = surface.lock().unwrap().dims();
    println!("  Frames read back for VNC / tiles          {} (surface {}x{})", captured, sw, sh);
    println!("  Encoded access units                     {} ({} keyframes, {} KiB)", frames, keyframes, bytes / 1024);
    match &info {
        Some(i) => {
            println!("  Encoder                                  {}", i.name);
            println!("  Hardware                                 {}", yes_no(i.hardware));
            println!("  Reads GPU textures directly              {}", yes_no(i.d3d));
            println!("  Low-latency mode                         {}", yes_no(i.low_latency));
            println!("  Rate control                             {}", i.rate_control);
            println!("  Profile                                  {}", i.profile);
            println!("  Size                                     {}x{}", i.width, i.height);
            println!("  Bitrate                                  {} kbit/s", i.kbps);
        }
        None => println!("  Encoder                                  none was created"),
    }
    println!("  Codec string sent to clients             {}", codec.as_deref().unwrap_or("(none)"));
    if frames > 0 && file.is_some() {
        println!("\n  Wrote {OUTPUT} — play it with `ffplay {OUTPUT}` or open it in VLC.");
    }

    println!();
    let verdict = if captured == 0 && frames == 0 {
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
