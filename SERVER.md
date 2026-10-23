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

- **capture.rs** — `scrap` (DXGI on Windows) grabs BGRA frames on a dedicated
  thread and diffs them into a shared `Surface` 64×64 tile at a time. Only
  changed tiles get re-stamped with an increasing sequence number.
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

## Video pipeline (H.264 + WebCodecs) — experimental, feature-gated

For ULTRA-low-latency full-motion, the host can stream the focused session as
H.264 and the webview decodes it with WebCodecs (`VideoDecoder`, hardware-
accelerated in WebView2) instead of the frame:// path. This is **opt-in at build
time** and additive — without it everything works exactly as before.

Build & run:

```powershell
# Needs nasm + a C toolchain (OpenH264 `source` build).
cargo run --release --features video --bin collabvnc-server
# flags: --video-listen 0.0.0.0:5902  --video-fps 30  --no-video
```

How it flows: a dedicated thread reads the shared `Surface`, converts RGBA→I420,
H.264-encodes (OpenH264; periodic + on-connect keyframes) and broadcasts Annex-B
access units over a **WebSocket** on the video port (default 5902 = VNC port + 2).
The webview opens `ws://<host>:5902` for the expanded session, configures a
`VideoDecoder` (`avc1.42E033`), and renders decoded frames to the canvas. If
WebCodecs/WS/codec is unavailable it silently falls back to frame://. Input and
collab still travel over RFB — video is display-only, focused-session-only.

**Status: written but NOT build-verified here (no Rust/OpenH264 toolchain).**
Likely first-build friction points to check on Windows:
- OpenH264 `source` build (`nasm`, C toolchain on PATH).
- `EncoderConfig`/keyframe tuning — currently using `Encoder::new()` defaults +
  `force_intra_frame()`; bitrate/level may need tuning for your resolution.
- The codec string (`avc1.42E033` = Constrained Baseline L5.1) vs what OpenH264
  actually emits; the webview verifies via `isConfigSupported` and falls back.
- BT.601 studio-range color in the RGBA→I420 conversion (watch for washed-out or
  shifted colors; switch coefficients/range if needed).

## Clipboard sharing (copy/paste between client and server)

Uses RFB's built-in cut-text messages plus `arboard` on both ends:

- **Desktop client ↔ server** — native OS clipboard both sides. The Tauri
  backend polls the local clipboard → `ClientCutText`; the server's `EnigoInput`
  sets the host clipboard. The host polls its clipboard → `ServerCutText`; the
  backend sets the local clipboard. All in Rust, no webview involvement.
- **Browser client ↔ server** — server side via `arboard`; the page sends a
  `{"t":"clip"}` message on `paste` (reliable, no prompt) and writes incoming
  clipboard via `navigator.clipboard.writeText` (best-effort; browser
  permissions can block remote→local).

Echo loops are avoided because setting the clipboard updates each side's
"last seen" value, so the poller doesn't re-broadcast it.

Known rough edges: local→remote *paste* relies on the synced clipboard arriving
before the forwarded Ctrl+V keystroke (a classic VNC race — usually fine, can
occasionally need a second paste). With multiple desktop sessions, the local
clipboard syncs to all connected hosts. Unverified here (no toolchain).

## Browser web client (no install)

`collabvnc-server` serves a browser client directly — anyone can connect by
opening the host's web port, no desktop app needed (the project's "via web
browser" goal).

```
http://<host>:8080            # the web client page
ws://<host>:8081              # pixel/input stream (auto-dialed by the page)
# flags: --web-port 8080  --web-ws-port 8081  --no-web
```

A browser can't speak raw TCP RFB, so the server exposes pixels + input over
WebSocket instead:
- **HTTP** (`web.rs`): a tiny static server ships `web/index.html` + `web/web.js`
  (embedded via `include_str!`), injecting the WS port.
- **WebSocket**: server→browser **binary** = the same kind-based tile batch
  (`encode_web_update`: fill/JPEG/zlib/rgb24/desktop) the desktop client's
  browser-decode path already uses; browser→server **text JSON** = pointer/key
  input → `InputSink`. Push model (server sends on change), snapshot-then-encode
  so the capture lock isn't held during encoding.
- **web.js**: decodes tiles with `createImageBitmap`/`DecompressionStream`,
  composites to a canvas, and forwards mouse/keyboard.

Scope note: this first version is a **single-session viewer + input** (the host's
own screen). **Chat + sticky notes over the same WebSocket are the next step**
(the collab Hub already exists; it needs a WS bridge + web UI). Unverified here
(no toolchain) — build with plain `cargo build`.

## Desktop map (hold Ctrl+Alt+Shift)

Both viewers — the browser client and the desktop (Tauri) client — overlay a map
of the host's **whole desktop** while Ctrl+Alt+Shift is held, with the part you're
currently looking at outlined inside it. It exists for the cases where a zoomed
view gives you no idea where you are: wide multi-monitor desktops, a portrait
display next to a landscape one, monitors staggered vertically so the desktop is
L-shaped. The Map button (web viewbar / desktop zoom controls) pins it open for
touch devices. Tapping a display on the map travels to it — zooming so that
display fills the viewer and centring it — and dragging pans once you're zoomed
in. Tapping the empty space around the displays returns to the whole desktop.
(A tap is the gesture that matters: the default view already fits the entire
desktop on screen, so there is nothing for a drag to pan until you've gone
somewhere.) Scrolling the wheel over the map — or pinching it on a touchscreen
— resizes the viewable area in place, anchored on the point under the cursor,
so you never have to close the map, reach for the zoom controls and reopen it.
Scrolling all the way out snaps back to the whole desktop.

The host reports the geometry the map needs:
- `ServerMsg::Monitors` gains `layout` (every display's rectangle on the virtual
  desktop) and `captured` (the rectangle the framebuffer covers). Both are
  `#[serde(default)]`, so old and new peers still interoperate.
- The web client gets the same fields on its `hello` message, plus a `mons` push
  whenever the capture target moves or resizes (i.e. on a display switch).
- Geometry comes from `capture::layout()` (`EnumDisplayDevicesW` +
  `EnumDisplaySettingsExW`). It's Windows-only today; elsewhere it's empty and
  the clients fall back to treating the framebuffer as the whole desktop, which
  still shows where a zoomed view sits.

`MonitorPos` carries the captured rectangle (origin + size). Input injection
already used the origin to land clicks on the right monitor; the size is added
for the map, published by the capture thread as the surface is resized.

## Browser-side decode (frame:// path)

To cut client-decode cost, the Tauri backend can **forward compressed tiles**
to the webview instead of decoding JPEG/zlib to raw RGBA itself. The webview
decodes with `createImageBitmap` (JPEG, off-thread/GPU) and `DecompressionStream`
(zlib), and composites onto the session canvas — removing the Rust JPEG decode
and the ~14 MB/frame raw hop.

This is **automatic** when connecting to a CollabVNC server and the webview
supports `createImageBitmap` + `DecompressionStream` (it does in WebView2).
`connect_vnc` reports `browser_decode: true`; the webview then polls
`frame://…/tiles` (a binary tile batch) instead of the raw framebuffer. General
TightVNC servers keep the in-Rust decoder (the JS decoder only understands our
server's Tight subset: fill / JPEG / independent-zlib copy). No build flag.

Caveat: in passthrough mode the Rust framebuffer isn't maintained, so there's no
mid-session fallback to the raw path — a tile-format bug would show as a broken
image (disable by returning `browser_decode:false` / not requesting it). Unverified
here (no toolchain).

## Encoding trade-offs

- JPEG (default) is fast and compact but slightly blurs sharp text. Raise
  `--quality` (e.g. 90) for crisper text, or use `--lossless` for pixel-perfect
  output at lower framerates. Flat UI regions always use lossless fill, so only
  busy/photographic areas are lossy.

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
  → Metal → VideoToolbox, all hardware. See MACOS.md.
- Uppercase/symbol keys rely on the client sending the shifted keysym; complex
  layouts may need refinement in `map_keysym`.
- Cursor shape isn't sent (the client ignores the Cursor pseudo-encoding).
- Full-screen video is encode-bound; JPEG keeps it usable but a SIMD JPEG
  (mozjpeg/turbojpeg) or hardware encode would be the next step if needed.
