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
cargo install tauri-cli --version "^1.5" --locked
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

`.github/workflows/build-macos.yml` builds the universal `.app` and `.dmg` on a
GitHub-hosted Apple silicon runner, checks that the executable really contains
both `arm64` and `x86_64`, and uploads the result as a build artifact. Trigger
it from **Actions → Build macOS client → Run workflow**, or by pushing a `v*`
tag. This needs the project in a GitHub repository.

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

**The H.264 stream has to be enabled on the server.** It's an optional build
feature, and without it every client — Mac or Windows — falls back to JPEG tiles
and raw pixel uploads, which aren't hardware-decoded:

```bash
cargo run --bin collabvnc-server --release --features video
```

JPEG tiles still decode through ImageIO and composite on the GPU; they're just
more CPU-heavy than the H.264 path. The `video` feature builds OpenH264 from
source, so it needs a C++ compiler on the server machine.

### The server side is entirely software — nothing on a Mac host is accelerated

Worth being explicit, because the heading above only covers the client. A Mac
*host* does every pixel operation on the CPU:

| Stage | What runs | Hardware? |
|---|---|---|
| Capture | `CGDisplayStream` (Quartz) hands back an IOSurface, which `scrap` immediately maps into CPU memory | GPU surface, copied out to CPU |
| RGBA → I420 | a scalar per-pixel loop in `video.rs` | no — CPU, not even SIMD |
| H.264 encode | OpenH264, Cisco's software encoder | **no** |
| JPEG tiles | the `jpeg-encoder` crate | no |

Note also that `CGDisplayStream` is deprecated as of macOS 14 in favour of
ScreenCaptureKit. It still works, but it is on borrowed time.

**Metal is not the relevant API for this.** On Apple platforms Metal is the GPU
graphics and compute API — it draws and composites. Video encode and decode run
on VideoToolbox, which drives a dedicated media engine on Apple silicon, wholly
separate from the GPU's shader cores. So "use Metal for encode" isn't a thing to
turn on; the work is to adopt VideoToolbox.

Doing that would mean, on macOS: capture with ScreenCaptureKit, keep the frame
as a `CVPixelBuffer` backed by its IOSurface, and hand it straight to a
VideoToolbox `VTCompressionSession`. That skips the readback to CPU *and* the
colour conversion entirely — the two most expensive things the server does per
frame — instead of merely swapping one encoder for another. It is a substantial
piece of work and has not been started.

## Running the server on macOS

`collabvnc-server` compiles and runs on macOS — every Windows-only function in
it has a non-Windows counterpart, and `windows-sys` is target-gated — but a Mac
host has three things to know about.

```bash
cargo run --bin collabvnc-server --release
```

### macOS will silently refuse to capture or inject until you grant permission

Both of these are asked for on first run, and if they're denied the server
starts normally and simply never works — a black screen, or input that goes
nowhere, with nothing in the log:

- **Screen Recording** — System Settings → Privacy & Security → Screen Recording
- **Accessibility** — System Settings → Privacy & Security → Accessibility
  (needed to inject mouse and keyboard events)

Launching from a terminal grants the permission to the *terminal app*, so if you
later run the binary another way you'll be asked again.

### Capture the displays one at a time, not "entire desktop"

Per-display geometry is read through a Windows API (`EnumDisplayDevicesW`), with
an empty fallback elsewhere. On macOS that has one consequence that matters:
**`--monitor all`, which is the default, composites every display at 0,0 so they
overlap.** On a multi-display Mac, pick a display explicitly:

```bash
cargo run --bin collabvnc-server --release -- --monitor 0
```

A single-display Mac is unaffected — the default works. The desktop map also
falls back to treating the framebuffer as the whole desktop, which still shows
where a zoomed view sits.

Implementing this with `CGGetActiveDisplayList` / `CGDisplayBounds` would give a
Mac host the same multi-monitor support Windows has; it hasn't been done.

### Ctrl+Alt+Del

The host-side secure-attention handling is Windows-only, which is inherent — a
Mac host has no equivalent sequence to send.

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
| Fullscreen | ✓ | ✓ | ✓ |
| H.264 hardware decode | ✓ | ✓ (VideoToolbox) | — (tiles only) |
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
- The **server could not be cross-checked** the same way. `scrap`, the capture
  crate, picks its backend in a build script that tests the *host* rather than
  the target (`cfg!(windows)`), so cross-compiling from Windows wrongly selects
  the DXGI backend and fails. Built natively on a Mac the same test picks Quartz
  and it compiles — but that is reasoning, not a compile I ran. The server's own
  source was checked by hand: every `#[cfg(windows)]` item has a
  `#[cfg(not(windows))]` counterpart.
- The keyboard, trackpad, desktop-map and on-screen-keyboard logic was tested in
  Chromium with the platform reported as macOS, including key events shaped the
  way WebKit delivers them.

**Not yet verified on a real Mac.** Check these on the first run:

1. **⌘ shortcuts on the remote view reach the host** — e.g. ⌘C in a host app.
   The web view should hand them to the page before the Edit menu sees them; if
   ⌘C copies locally instead, that assumption is wrong.
2. **⌘C / ⌘V work in the chat box**, through the Edit menu.
3. **The Local Network prompt appears** and LAN connections succeed after
   allowing it.
4. **With the server built `--features video`,** the debug drawer shows
   `hardware decode`.
5. **Trackpad scroll speed and pinch sensitivity feel right.** The tuning
   constants are `WHEEL_TRACKPAD_STEP` and `wheelZoomFactor` in `dist/app.js`.
