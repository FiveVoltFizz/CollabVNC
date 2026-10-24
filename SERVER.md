# collabvnc-server — self-contained VNC server

`collabvnc-server` captures and serves this machine's screen directly. No
external VNC server (TightVNC/x11vnc) is required.

## Run

```powershell
cargo run --release --bin collabvnc-server          # capture :5900, collab hub :5901 — USE --release
cargo run --release --bin collabvnc-server -- --quality 90   # higher fidelity, more bandwidth
cargo run --release --bin collabvnc-server -- --lossless     # zlib only: sharp text, slower video
cargo run --release --bin collabvnc-server -- --fps 60 --view-only
cargo run --release --bin collabvnc-server -- --raw          # Raw encoding (debug only)
cargo run --release --bin collabvnc-server -- --upstream 127.0.0.1:5900   # proxy mode
```

Always run `--release`: debug builds are ~10–50× slower for pixel/codec work.

The client connects on port 5900 unchanged. It auto-discovers the collab hub at
VNC port + 1 (`5901`). If you serve VNC on a non-default port, set the
connection's **Collab port** field to that port + 1.

## How it works

- **win/** (Windows) — the GPU pipeline below. Frames reach the shared
  `Surface` through a GPU readback, only while a VNC or browser-tile client is
  connected.
- **capture.rs** — `scrap` grabs BGRA frames on a dedicated thread (the
  fallback on Windows, the capture path on Linux). Either way, frames are
  diffed into a shared `Surface` 64×64 tile at a time; only changed tiles get
  re-stamped with an increasing sequence number.
- **collabvnc-vnc/vnc_server.rs** — the RFB 3.8 server. Each client tracks the
  last sequence it acknowledged, so every incremental update carries only the
  region that changed (correct for any number of simultaneous viewers).
  Encoding is snapshot-then-encode (the surface lock is never held during
  compression). Consecutive dirty tiles in a row are coalesced into one wide
  rectangle, then encoded as:
    - **Tight fill** for solid rectangles (lossless, tiny).
    - **Tight JPEG** (control byte `0x90`) for rich rectangles ≥ 256 px — the
      path to video-grade framerates. Quality via `--quality` (default 80).
    - **Tight zlib** (copy filter, independent stream per rect) for small
      rectangles or when `--lossless` is set.
  All of this is byte-for-byte what `vnc_protocol.rs` decodes (RGBX-LE).
- **vnc_protocol.rs** (client) — decodes fill / JPEG (`jpeg-decoder`) / zlib.
- **input.rs** — pointer/key events are injected via `enigo` on its own thread.

## Video pipeline (H.264 + WebCodecs)

The host streams the desktop as H.264, and the desktop client decodes it with
WebCodecs (`VideoDecoder`, hardware-accelerated) in place of the frame://
path. Input and collab still travel over RFB; video is display-only. If
WebCodecs, the WebSocket or the codec is unavailable the client silently stays
on frame://.

The stream is on a **WebSocket** on the video port (default 5902 = VNC port +
2): a config text frame with the codec string read from the stream's own SPS,
then `[1-byte keyframe flag][Annex-B access unit]` binary frames. Flags:
`--video-listen`, `--video-kbps` (default: from the size and frame rate,
2–50 Mbit/s), `--no-video`.

### Windows: GPU capture → hardware encode, built in

On by default, no build features needed. Nothing in the video path touches a
pixel on the CPU:

| Stage | What runs | Where |
|---|---|---|
| Capture | DXGI Desktop Duplication: each display's image as a D3D11 texture | GPU |
| Rotate + compose | a pixel shader turns each display upright and places it in one frame at its desktop position | GPU |
| BGRA → NV12 | D3D11 video processor, BT.709 limited range | GPU video engine |
| H.264 encode | Media Foundation: the GPU vendor's encoder (NVENC, AMD VCN, Intel Quick Sync) for the adapter that drives the displays; Microsoft's software encoder if none takes the stream | media engine |
| VNC and browser tiles | a staging-texture copy read back on its own thread, then the existing tile diff and JPEG/zlib | CPU, only while a VNC or browser-tile client is connected |

Media Foundation is the one API that reaches every vendor's hardware encoder,
so there's one implementation instead of three SDKs. Encoding is low-latency
(no B-frames, low-delay rate control where the encoder offers it), runs only
while a viewer is connected, and re-sends a keyframe when one joins a still
screen. The log names the encoder, e.g. `H.264 encoder: AMDh264Encoder
(hardware, reads GPU textures directly)`.

Check it:

```powershell
cargo run --release --bin collabvnc-server -- --hw-selftest
```

This runs the real pipeline for four seconds, writes `collabvnc-selftest.h264`
(play it with `ffplay` or VLC) and prints PASS with exit status 0 when a
hardware encoder is producing the stream.

Fallbacks:
- **GPU capture can't start** (displays on different GPUs, a Remote Desktop
  session, no D3D11 video support): the server logs why and captures with
  `scrap` on the CPU, as before. Force that with `--cpu-capture`. That path has
  no hardware encoder, so its video needs `--features video` (OpenH264, built
  from source: needs nasm and a C toolchain); without it clients use tiles.
- **A hardware encoder that misbehaves**: set `COLLABVNC_SOFTWARE_ENCODER=1` to
  use Microsoft's software encoder instead. It also skips the hardware path
  for testing.

Measured on an RX 6900 XT, entire desktop 4000×2560 (a 2560×1440 display and a
portrait 1440×2560 one): idle 1% of one core; streaming video at up to 60 fps
3–4%; with a browser tile viewer connected as well, about 57%, nearly all of it
the readback and tile diff.

### macOS

ScreenCaptureKit → Metal → VideoToolbox, all hardware; see MACOS.md.

### Elsewhere

Linux needs `--features video`: a thread reads the shared `Surface`, converts
RGBA→I420 and encodes with OpenH264 in software.

- JPEG (default) is fast and compact but slightly blurs sharp text. Raise
  `--quality` (e.g. 90) for crisper text, or use `--lossless` for pixel-perfect
  output at lower framerates. Flat UI regions always use lossless fill, so only
  busy/photographic areas are lossy. JPEG tiles keep full-resolution colour
  (4:4:4) at every quality, so coloured text and UI edges don't smear.

## Verify (on Windows — sandbox has no Rust toolchain)

1. `cargo build --release --bin collabvnc-server` — confirms `scrap`, `enigo`,
   `jpeg-encoder`, `jpeg-decoder` compile on your toolchain.
2. Run it, connect the client to `127.0.0.1:5900`. Expect a live desktop with
   good framerate; `fb update #N` lines in the server console confirm sends.
3. Verify chat/notes sync between two connected clients and that the presence
   bar shows "● shared session" (collab hub on 5901).
4. If the image is correct with `--raw` but wrong otherwise, the bug is in the
   Tight encoder (`encode_tile`); if wrong only for busy regions, suspect JPEG.

## Notes / known rough edges

- Display geometry: Windows reads it through `EnumDisplayDevicesW`, macOS
  through CoreGraphics (`macos/display.rs`). On Linux there's none, so
  entire-desktop capture composites every display at 0,0 (they overlap) and the
  desktop map degrades to "the framebuffer is the whole desktop".
- macOS has its own capture and video pipeline (`src/macos/`): ScreenCaptureKit
  → Metal → VideoToolbox, all hardware. See MACOS.md. Windows has its own too
  (`src/win/`), described above.
- The mouse cursor isn't part of the captured image on Windows (Desktop
  Duplication delivers it separately, as `scrap` did).
- The desktop client keeps its VNC connection streaming tiles while it shows
  video, so with a desktop client connected the readback and tile diff run
  too. Pausing tile updates during video is client-side work still to do.
- Microsoft's software encoder writes no colour description into the stream,
  so a decoder has to assume one; the frames are BT.709.
- Uppercase/symbol keys rely on the client sending the shifted keysym; complex
  layouts may need refinement in `map_keysym`.
- Cursor shape isn't sent (the client ignores the Cursor pseudo-encoding).
- Full-screen tiles are encode-bound; JPEG keeps them usable, and on Windows
  and macOS the H.264 stream is the fast path.
