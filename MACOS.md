# CollabVNC for macOS

The macOS desktop client is the same app as the Windows one: a native Rust
binary built with Tauri 1.5, compiled by Apple's toolchain into a universal
Mach-O executable that runs natively on both Apple silicon and Intel Macs. It
shares its frontend with the Windows client, so the two can't drift apart, and
it's kept feature-for-feature with the browser client served by
`collabvnc-server`.

## Build

### On a Mac

Prerequisites, once:

```bash
xcode-select --install
```

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
```

```bash
cargo install tauri-cli --version "^2" --locked
```

Then, from `collabvnc-tauri/`:

```bash
cargo tauri build --target universal-apple-darwin
```

Output lands in the workspace `target/` directory:

- `target/universal-apple-darwin/release/bundle/macos/CollabVNC.app`
- `target/universal-apple-darwin/release/bundle/dmg/CollabVNC_0.1.0_universal.dmg`

For a faster Apple-silicon-only build, use `--target aarch64-apple-darwin`.
There's no need to pass a `target-cpu` flag: rustc's default for
`aarch64-apple-darwin` already enables the full Apple silicon baseline.

### Without a Mac

`.github/workflows/release.yml` builds the macOS installer (a universal `.pkg`
with the client, the server or both; see `installer/README.md`) on a
GitHub-hosted Apple silicon runner, checks that both programs really contain
`arm64` and `x86_64`, and uploads it as a build artifact. Trigger it from
**Actions → Release installers → Run workflow**, or push a `v*` tag to also
get a draft pre-release with the Windows and macOS installers attached.

### Signing and notarization

Unsigned builds work, but Gatekeeper blocks them on first launch. To produce a
signed, notarized build, set these repository secrets (the workflow passes them
straight to the Tauri bundler):

| Secret | Value |
|---|---|
| `APPLE_CERTIFICATE` | base64 of your Developer ID Application `.p12` |
| `APPLE_CERTIFICATE_PASSWORD` | the `.p12` password |
| `APPLE_SIGNING_IDENTITY` | e.g. `Developer ID Application: Your Name (TEAMID)` |
| `APPLE_ID` / `APPLE_PASSWORD` | Apple ID and an app-specific password, for notarization |
| `APPLE_TEAM_ID` | your 10-character team ID |

## First launch

**Unsigned builds:** right-click `CollabVNC.app` → **Open** → **Open**. Or clear
the quarantine flag once:

```bash
xattr -dr com.apple.quarantine /Applications/CollabVNC.app
```

**Local network access (macOS 15 and later):** the first time you connect to a
host on your LAN, macOS asks whether CollabVNC may find devices on your local
network. Allow it — if it's denied, connections to LAN addresses fail. You can
change it later in **System Settings → Privacy & Security → Local Network**. The
prompt text comes from `collabvnc-tauri/Info.plist`.

## Using it on a Mac

### Keyboard

The host is a Windows machine, so Mac keys are translated to what it expects:

| You press | The host receives | Why |
|---|---|---|
| ⌘ | Ctrl | ⌘C / ⌘V / ⌘Z copy, paste and undo on the host, as your hands expect |
| ⌃ | Ctrl | |
| ⌥ + a letter | Alt + that letter | ⌥F on a Mac types "ƒ"; the host needs Alt+F |
| ⌃⌥⇧ (hold) | nothing — local | peeks at the desktop map |

Two WebKit behaviors are handled for you:

- **Stuck keys after ⌘ shortcuts.** WebKit never reports the release of a key
  let go while ⌘ is held, so ⌘C would otherwise leave "c" held down on the host.
  The client releases those keys itself when ⌘ comes up.
- **⌘Tab mid-chord.** Switching apps sends the key releases to the other app;
  the client releases everything it's holding on the host when the window
  loses focus.

In the app's own text fields (chat, notes, the connection form), ⌘C / ⌘V / ⌘X /
⌘A work normally through the standard **Edit** menu.

There's no way to send the Windows key from a Mac keyboard; use the host's Start
button instead.

### Trackpad

- **Two-finger scroll** scrolls the host. Deltas are accumulated into scroll
  steps, so a trackpad swipe scrolls about as far as the equivalent mouse-wheel
  turn instead of racing off the page.
- **Pinch** zooms the local view, smoothly and centered on your fingers.
- In the **desktop map**, pinch or scroll to resize the viewable area, tap a
  display to jump to it, and drag to pan.

Horizontal scrolling isn't sent to the host: the host only supports vertical
wheel input today.

## Hardware acceleration

On a Mac, drawing and decoding run through Apple's GPU and media frameworks:

- **Compositing:** the view is drawn by WebKit and composited by Core Animation,
  which renders through Metal. Zoom and pan are GPU transforms. The remote
  framebuffer canvases are opaque, so the compositor skips blending them.
- **Video decode:** the H.264 stream is decoded by VideoToolbox — the media
  engine on Apple silicon. The client explicitly requests the hardware decoder
  and falls back to software only if none will take the stream. The debug
  drawer (⌃⇧D) logs which one is active: `H.264 video stream active (…,
  hardware decode)`.

**Both hosts stream H.264 encoded in hardware.** A Mac host uses VideoToolbox
(below); a Windows host uses the GPU's own encoder through Media Foundation
(see SERVER.md). Neither needs build features. Without a stream — a Windows
host that had to fall back to CPU capture, say — clients use JPEG tiles, which
decode through ImageIO and composite on the GPU but are more CPU-heavy.

### A Mac host: the video path never touches a pixel on the CPU

| Stage | What runs | Where |
|---|---|---|
| Capture | ScreenCaptureKit, one stream per display, delivering BGRA IOSurface-backed pixel buffers at the display's native resolution | GPU |
| Multi-display composite | Metal: each display blitted into one frame at its position on the desktop | GPU |
| BGRA → YUV, H.264 encode | VideoToolbox, low-latency rate control, Constrained High profile | media engine |
| AVCC → Annex-B | repacks the framing bytes around each NAL unit; the payload is untouched | CPU — bytes, not pixels |
| VNC and browser tiles | the same IOSurface, locked for reading, then the existing tile diff and JPEG/zlib | CPU, on its own thread |

**Where Metal fits.** Metal is Apple's GPU graphics and compute API; it has no
video encoder. Here it does the GPU pixel work between capture and encode —
compositing several displays into the single frame the clients expect. The
encode itself is VideoToolbox, the API for the dedicated media engine.

Details:

- **The tile path can't slow the video.** VNC and browser tiles need CPU pixels
  to diff and compress, so they read the captured IOSurface — on Apple silicon
  that's unified memory, not a copy. That diff costs 15–30 ms on a large
  composite, so it runs on its own thread, and the video path never waits for it.
- **Encoding only runs while someone is watching.** A static screen costs
  nothing: ScreenCaptureKit delivers a frame only when something changes. When
  a viewer joins a still screen, the last frame is re-encoded as a keyframe so
  the viewer isn't left waiting.
- **Bitrate** defaults to about 0.1 bit per pixel per frame, within 2–50 Mbit/s.
  Set it with `--video-kbps`.
- **Fallback.** If no hardware encoder accepts the stream, VideoToolbox's
  software encoder is used and the log says `SOFTWARE` plainly.
- **Size limit.** The hardware H.264 encoder has a maximum frame size. A very
  wide multi-display desktop can exceed it; the encoder then fails to start, the
  log says so, and clients fall back to tiles. Capture one display with
  `--monitor <n>` in that case.

## Running the server on macOS

Requires **macOS 12.3 or later** (ScreenCaptureKit). The hardware video stream
is always built in, so no features are needed:

```bash
cargo run --bin collabvnc-server --release
```

### Check the pipeline first

```bash
cargo run --bin collabvnc-server --release -- --hw-selftest
```

This runs the real capture → composite → VideoToolbox path for four seconds,
writes the H.264 it produced to `collabvnc-selftest.h264`, and reports which
encoder ran. `PASS` with exit status 0 means captured frames are being encoded
to H.264 in hardware; otherwise it says what failed. Add `--monitor <n>` to test
one display. Play the file with `ffplay collabvnc-selftest.h264` or in VLC to
check the picture.

### Permissions

macOS asks for two on first run, and drops what it isn't allowed to do without
returning an error. The server now checks both at startup and says in the log
which one is missing:

- **Screen Recording** — System Settings → Privacy & Security → Screen Recording
- **Accessibility** — System Settings → Privacy & Security → Accessibility
  (needed to inject mouse and keyboard events)

Launching from a terminal grants the permission to the *terminal app*, so if you
later run the binary another way you'll be asked again. Opened from
**CollabVNC Server.app** (the menu bar icon, see
[SERVER.md](SERVER.md#the-icon-menu-bar-macos-and-notification-area-windows)),
the permission goes to that app instead. Its signature names only its
identifier, so the permissions carry over when it's updated.

If CollabVNC Server is switched on in Screen Recording but macOS keeps
asking (a build from before 0.0.7 left an entry that no longer matches),
select it in the list, remove it with **−**, then allow it again when asked.
The menu bar icon starts sharing again by itself once Screen Recording is
allowed.

### Multiple displays

`--monitor all` (the default) captures the whole desktop laid out as it really
is: display positions come from CoreGraphics and the displays are composited
with Metal. The mouse works on every display.

Capture happens at full resolution: a Retina display is served at its native
pixels (a MacBook's "looks like 1800×1169" mode is 3600×2338), not scaled down
to its point size. With several displays the framebuffer uses the sharpest
one's scale, so a standard display beside a Retina one is scaled up rather than
the Retina one losing detail. The desktop map and input stay in points; input
divides by the scale, so clicks still land exactly.

Full resolution stops at about 4K: 3840×2160 pixels' worth, and no side
longer than 4096. That's roughly the most hardware H.264 takes at both ends,
the Mac's encoder and many PCs' decoders, and past it viewers would fall back
to the much slower tiles. A 5K display, or a Retina laptop beside an external
screen, is scaled down to fit by ScreenCaptureKit on the GPU, and the log says
so (`scaled down from @2x …`). A single Retina laptop screen fits at full
resolution.

Full resolution is four times the pixels of point size, so it needs more
bandwidth. To choose the scale yourself, set `COLLABVNC_SCALE` to the pixels
per point you want: `COLLABVNC_SCALE=1` for the old point-sized framebuffer
(fastest), or `COLLABVNC_SCALE=2` to keep a large Retina setup at full
resolution if every viewer's decoder copes with it.

### Performance

- **Video viewers cost the CPU almost nothing.** The H.264 stream goes from
  ScreenCaptureKit to the media engine without the CPU touching a pixel. The
  CPU copy and comparison the tile and VNC paths need only run while
  something reads them: a browser or VNC viewer, an agent's screen tools, or a
  desktop-client grid tile. A session the desktop client is showing as video
  pauses its tiles, and its connection stops counting after a second.
- **If a session is slow**, check the server log for the `capturing … px`
  line and any `hardware video encoder: … fall back to tiles` error, and the
  desktop client's debug log (Ctrl+Shift+D) for `H.264 video stream active`.
  If the PC's hardware decoder rejects the stream, the client retries with its
  software decoder and says so; `COLLABVNC_SCALE=1` is the quickest test of
  whether size is the problem.

### Desktops (Spaces)

When the host is a Mac, both viewers show a **‹ Desktop ›** control: in the
browser client's view bar, and in the desktop client's zoom bar. Each arrow
sends the host ⌃← or ⌃→, Mission Control's default shortcuts for the desktop
to the left or right, including full-screen apps. On a touch screen, the
browser client also switches desktops with a three-finger horizontal swipe,
like a Mac trackpad: swipe right for the desktop on the left.

The control is needed because a Mac viewer keeps ⌃← / ⌃→ and the trackpad
swipe for its own desktops. It's hidden for Windows and Linux hosts, which say
which OS they run in the collab hub's `monitors` message and the browser
client's `hello`. If you've changed or turned off these shortcuts in **System
Settings → Keyboard → Keyboard Shortcuts → Mission Control** on the host, the
arrows do whatever ⌃← / ⌃→ does there instead.

### Keys

There's no Insert key on a Mac host; an Insert from a client is ignored. Ctrl+
Alt+Del is Windows-only on the host side, and a Mac has no equivalent sequence.

## Feature parity

| Feature | Windows | macOS | Browser |
|---|:---:|:---:|:---:|
| Multi-session workspaces and grid | ✓ | ✓ | — (single session) |
| Chat, notes, whiteboard, file transfer | ✓ | ✓ | ✓ |
| Display selector | ✓ | ✓ | ✓ |
| Desktop map — peek, tap to travel, drag, scroll and pinch to resize | ✓ | ✓ | ✓ |
| Latching Ctrl / Alt / Shift | ✓ | ✓ | ✓ |
| On-screen keyboard | ✓ | ✓ | ✓ |
| Clipboard sync | ✓ | ✓ | ✓ |
| Pictures and files on the clipboard, and its history | ✓ | ✓ | text only |
| Fullscreen | ✓ | ✓ | ✓ |
| H.264 hardware decode | ✓ | ✓ (VideoToolbox) | — (tiles only) |
| Hosting: H.264 hardware encode | ✓ (Media Foundation) | ✓ (VideoToolbox) | n/a |
| Touchscreen gestures on the remote view (two-finger pan and pinch, trackpad mode) | — | n/a | ✓ |

The last row is the one real gap between the desktop clients and the browser
client. It doesn't apply to Macs, which have no touchscreens, but a touchscreen
Windows laptop running the desktop client only gets single-touch input on the
remote view.

## Verification status

Done on Windows, before a Mac build existed:

- The whole client **type-checks for `aarch64-apple-darwin` and
  `x86_64-apple-darwin`**, which compiles the macOS-only code in Tauri, wry and
  tao and the native menu bar. Native C and Objective-C build-script steps were
  stubbed, since that check doesn't link.
- The **server type-checks for both Apple architectures with zero warnings**,
  including ScreenCaptureKit, the Objective-C stream-output class, Metal and
  VideoToolbox. That check became possible once `scrap` was dropped on macOS:
  its build script tests the *host* rather than the target, so cross-checking
  from Windows used to pick its Windows backend and fail. Doing the check found
  `enigo::Key::Insert`, which doesn't exist on macOS — so **before this change
  the server never compiled on a Mac at all**.
- The **H.264 framing code** (AVCC → Annex-B, the codec string) is
  platform-independent and its tests were run, not just compiled.
- The server still builds, links and runs on Windows, capturing as before.

**Not yet verified on a real Mac.** Nothing on the macOS side has run yet.
Check these on the first run:

1. **`--hw-selftest` passes,** and the `.h264` file it writes plays correctly.
   If it fails, its report and the log say at which stage.
2. **A browser viewer gets video** from a Mac host — the debug log shows `H.264
   video stream active` rather than falling back to tiles.
3. **Entire-desktop mode on a multi-display Mac** looks right — displays in the
   right places — and the mouse lands correctly on each display.
4. **⌘ shortcuts on the remote view reach the host** in the desktop client,
   e.g. ⌘C in a host app. The web view should hand them to the page before the
   Edit menu sees them; if ⌘C copies locally instead, that assumption is wrong.
5. **⌘C / ⌘V work in the chat box**, through the Edit menu.
6. **The Local Network prompt appears** for the desktop client, and LAN
   connections succeed after allowing it.
7. **Trackpad scroll speed and pinch sensitivity feel right.** The tuning
   constants are `WHEEL_TRACKPAD_STEP` and `wheelZoomFactor` in `dist/app.js`.
