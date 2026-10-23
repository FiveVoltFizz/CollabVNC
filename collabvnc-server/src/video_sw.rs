//! Software H.264 encoding with OpenH264 (feature `video`; not used on macOS,
//! which encodes in hardware — see `macos::encode`).
//!
//! A dedicated thread reads the shared [`Surface`], converts RGBA → I420 on the
//! CPU, and encodes with OpenH264. Access units go to the [`VideoSink`], which
//! serves them to viewers (`video.rs`).
//!
//! Every stage here is software. A hardware path on Windows would be Media
//! Foundation's H.264 encoder MFT; it isn't implemented.
//!
//! OpenH264's `source` feature compiles the bundled Cisco encoder and needs
//! `nasm` (and a C toolchain) on the build machine.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use collabvnc_vnc::Surface;
use openh264::encoder::{Encoder, FrameType};
use openh264::formats::YUVSource;
use tracing::{error, warn};

use crate::video::{VideoChunk, VideoSink};

/// Tightly-packed I420 buffer that implements OpenH264's [`YUVSource`].
/// Dimensions are always even (H.264 4:2:0 requires it), cropping 1px if needed.
struct I420 {
    w: usize,
    h: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl I420 {
    fn new(w: usize, h: usize) -> Self {
        let cw = w / 2;
        let ch = h / 2;
        Self {
            w,
            h,
            y: vec![0; w * h],
            u: vec![0; cw * ch],
            v: vec![0; cw * ch],
        }
    }

    /// Convert an RGBA frame (row stride `src_w * 4`) to I420 using BT.601
    /// studio-range coefficients, cropping to even dimensions.
    fn from_rgba(&mut self, rgba: &[u8], src_w: usize, src_h: usize) {
        let w = src_w & !1;
        let h = src_h & !1;
        if self.w != w || self.h != h {
            *self = I420::new(w, h);
        }
        let cw = w / 2;
        let stride = src_w * 4;

        for j in 0..h {
            let row = j * stride;
            for i in 0..w {
                let p = row + i * 4;
                let r = rgba[p] as i32;
                let g = rgba[p + 1] as i32;
                let b = rgba[p + 2] as i32;
                let y = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235);
                self.y[j * w + i] = y as u8;
            }
        }

        for j in (0..h).step_by(2) {
            for i in (0..w).step_by(2) {
                // Average the 2x2 block for chroma.
                let mut rs = 0i32;
                let mut gs = 0i32;
                let mut bs = 0i32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let p = (j + dy) * stride + (i + dx) * 4;
                        rs += rgba[p] as i32;
                        gs += rgba[p + 1] as i32;
                        bs += rgba[p + 2] as i32;
                    }
                }
                let (r, g, b) = (rs / 4, gs / 4, bs / 4);
                let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240);
                let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240);
                let ci = (j / 2) * cw + (i / 2);
                self.u[ci] = u as u8;
                self.v[ci] = v as u8;
            }
        }
    }
}

impl YUVSource for I420 {
    fn dimensions(&self) -> (usize, usize) {
        (self.w, self.h)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.w, self.w / 2, self.w / 2)
    }
    fn y(&self) -> &[u8] {
        &self.y
    }
    fn u(&self) -> &[u8] {
        &self.u
    }
    fn v(&self) -> &[u8] {
        &self.v
    }
}

/// Start the software encoder thread, feeding `sink`.
pub fn spawn(surface: Arc<Mutex<Surface>>, sink: VideoSink, fps: u32) {
    std::thread::spawn(move || {
        if let Err(e) = encode_loop(surface, sink, fps) {
            error!("video encoder stopped: {:#}", e);
        }
    });
}

fn encode_loop(surface: Arc<Mutex<Surface>>, sink: VideoSink, fps: u32) -> Result<()> {
    let interval = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
    let keyint = fps.max(1) as u64 * 2; // periodic keyframe every ~2s

    let mut encoder = Encoder::new().context("OpenH264 encoder init failed")?;
    let mut i420 = I420::new(2, 2);
    let mut last_seq = 0u64;
    let mut frames = 0u64;

    loop {
        let start = Instant::now();
        // Nobody watching: don't spend a core encoding frames no one receives.
        if !sink.has_viewers() {
            std::thread::sleep(interval);
            continue;
        }
        let want_key = sink.take_key_request() || frames % keyint == 0;

        // Convert under the lock (a few ms); skip if nothing changed and no
        // keyframe is due. Holding the lock avoids a full-frame clone.
        let encoded = {
            let s = surface.lock().unwrap();
            let (w, h) = (s.width as usize, s.height as usize);
            let seq = s.seq();
            if w < 2 || h < 2 || (seq == last_seq && !want_key) {
                None
            } else {
                last_seq = seq;
                i420.from_rgba(&s.rgba, w, h);
                drop(s);
                if want_key {
                    encoder.force_intra_frame();
                }
                match encoder.encode(&i420) {
                    Ok(bs) => {
                        let data = bs.to_vec();
                        if data.is_empty() {
                            None
                        } else {
                            let keyframe =
                                matches!(bs.frame_type(), FrameType::IDR | FrameType::I);
                            Some(VideoChunk {
                                keyframe,
                                codec: None, // default (Constrained Baseline) applies
                                data: Arc::new(data),
                            })
                        }
                    }
                    Err(e) => {
                        warn!("h264 encode error: {}", e);
                        None
                    }
                }
            }
        };

        if let Some(chunk) = encoded {
            sink.send(chunk);
            frames += 1;
        }

        let elapsed = start.elapsed();
        if elapsed < interval {
            std::thread::sleep(interval - elapsed);
        }
    }
}
