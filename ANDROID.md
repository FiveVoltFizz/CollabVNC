# CollabVNC for Android: plan

A native Android app with the desktop app's look and every feature, built for
touch and for speed. This is the plan; nothing here is built yet.

## Goals

- **Same look.** The same themes, components and wordmark as the desktop app,
  laid out for a phone: one connection at a time, controls in reach of a thumb.
- **Every feature.** Screen, video, sound, chat, notes, whiteboard, files,
  terminal, clipboard, multi-monitor map, workspaces, modules, MCP switch,
  "who's using it", password login and trust-on-first-use TLS.
- **Fast.** Hardware H.264 decode, 60 fps on a mid-range phone, input that
  feels immediate, and no battery drain while idle.
- **Easy.** Connecting the first time takes a QR scan, not typing an IP.

## Progress

Work happens on the `feature/android` branch.

| Phase | State |
|---|---|
| 0. Tauri 2 | Done. The desktop app builds and bundles on Tauri 2 (macOS checked; Windows not yet). |
| 1. First Android build | Done: `gen/android` is generated and committed, and debug and release APKs build (Android 10 and up, arm64, about 20 MB). Not yet run on a phone, so the video and latency measurements are still to do. |
| 2. Phone layout | Done (`dist/phone.css`, `dist/phone.js`): bottom bar, More sheet, chat as a sheet, back gesture, phone tour. |
| 3. Input | Done: touch and trackpad modes, pinch, two-finger scroll and right-click, three-finger desktop switch, system keyboard with an extra-keys row. Checked in a browser, not yet on a phone. |
| 4. Files, clipboard, sound | Done in code: send from the phone's picker, downloads to Download, clipboard through Tauri's plugin. Notifications are left out, as the desktop app has none. Needs a device. |
| 5. Pairing | Done: the server's `/pair` page and the tray's **Connect a phone…**, QR scanning and `collabvnc://` links in the app, mDNS discovery on both apps. Passwords stay in the app's private storage, as on the desktop; Keystore with fingerprint unlock is left for later. |
| 6. Staying connected | Pause in the background and reconnect by themselves: done. So are the foreground service that keeps connected desktops running in the background (with a "Connected to 2 desktops" notification) and the multicast lock that discovery needs, held while the app is on screen. The picture setting is the host's, so the phone doesn't change it. |
| 7. Release | The Android job is in `release.yml`; the Play listing comes after testing. |

## The approach: Tauri 2, sharing the desktop app

| Option | Look | Features | Speed | Work |
|---|---|---|---|---|
| **Tauri 2 (recommended)**: the desktop app's Rust core and `dist/` frontend, on Android | Same, for free | Nearly all reused | Hardware decode via WebCodecs; native fallback if needed | Medium: a Tauri 1 → 2 move, then a mobile layout |
| Native Kotlin + Rust core (UniFFI) | Rebuilt by hand, drifts over time | Every screen rewritten | Best (MediaCodec straight to a SurfaceView) | Large, and two UIs to keep in step |
| The browser client as a PWA | Close | No TLS collab channel, no background, weak file access | Good | Small, but a dead end |

Tauri 2 wins because almost everything already exists:

- **Rust backend reused as is:** the RFB client (`collabvnc-vnc`), the TLS
  collaboration channel with known hosts (`collabvnc-core`, on `ring`, which
  builds for Android), file transfer, terminals, workspaces.
- **Frontend reused:** `dist/app.js`, `styles.css`, themes and `modules.js`.
- **Video:** Android's WebView is Chromium, so the existing WebCodecs path
  (hardware H.264) works.
- **Touch:** the browser client (`web.js`) already handles touch, pinch, and
  an on-screen keyboard. That code moves into the app.

The risk is video in a WebView. Phase 1 measures it first; if it falls short,
a small native plugin decodes with MediaCodec onto a surface under the
WebView, and the rest stays the same.

## Phases

Each phase ends in a build someone can install and use.

### Phase 0: Tauri 2 for the desktop app (1–2 weeks)

Moving both apps to Tauri 2 keeps one codebase instead of two.

- Move `collabvnc-tauri` to Tauri 2: the allowlist becomes capabilities;
  shell, window, dialog and clipboard become plugins; the `frame://` protocol
  is re-registered (on Android it's served as `http://frame.localhost`).
- Check the custom title bar, rounded corners, the Mac icon (Assets.car) and
  the installers still work.
- Gate desktop-only code (`chrome.rs`, `arboard`, the Windows APIs) behind
  `cfg(desktop)`.
- **Done when:** the desktop app on Tauri 2 passes the current checks on
  Windows and macOS, and ships as the next alpha.

### Phase 1: first Android build and the video test (1 week)

- `cargo tauri android init`; package `com.collabvnc.app`, Android 7 (API 24)
  and up, arm64 plus x86_64 for the emulator.
- Allow plain `ws://` to hosts (network security config): the screen, video
  and sound streams are unencrypted, as on desktop.
- Connect, see the screen and tap to click, unstyled.
- **Measure on a mid-range phone (Pixel 6a class) and a low-end one:**
  frames per second and dropped frames for 1080p and 4K hosts, the delay
  from a tap to the screen changing, battery per hour, and memory.
- **Decision:** keep WebCodecs, or build the MediaCodec plugin (below).
  Target: 1080p60 with no dropped frames and under 80 ms from tap to screen on
  a local network.

### Phase 2: a phone layout (2 weeks)

The same design, rearranged. Desktop stays as it is; the phone layout applies
below about 700 px wide, so tablets in landscape get the desktop layout.

- **Home:** workspaces as tabs, connections as a list of live tiles with name,
  state and who's on it. A big **Add** button.
- **Session:** the screen full-bleed, edge to edge, in landscape or portrait. A
  slim bar along the bottom: keyboard, mouse mode, modifiers, map, and a
  **⋯** that opens a bottom sheet for chat, notes, files, terminal, sound,
  picture setting and settings.
- **Panels** become bottom sheets that drag to half or full height, so the
  screen stays visible behind them.
- **Toasts and prompts** (trust a new identity, password) as bottom sheets.
- Larger touch targets (48 dp), safe-area insets, the system back gesture
  closes the top sheet before it leaves the session.
- Light and dark follow the theme; the status and navigation bars take the
  theme's colours.
- Share the touch, keyboard and modifier code between the browser client and
  the app as one module in `dist/`, instead of two copies.

### Phase 3: input that feels native (2 weeks)

- **Two mouse modes**, switchable from the bar:
  - *Touch*: tap where you want to click, as on the browser client today.
  - *Trackpad*: drag to move a pointer, tap to click, for precise work on
    small text.
- **Gestures:** two-finger tap for right-click, two-finger drag to scroll,
  pinch to zoom the view, long press to drag, three-finger tap for the
  keyboard.
- **Keyboard:** the system keyboard typed straight through (handling
  Gboard's composition events), plus an extra-keys row: Esc, Tab, Ctrl, Alt,
  Win/Cmd, arrows, F-keys, Ctrl+Alt+Del. Latching modifiers as on desktop.
- **Hardware keyboards and mice** (Bluetooth, USB, Samsung DeX, Chromebooks):
  real keys, right-click, wheel, and pointer capture.
- **Stylus** (S Pen and others): pressure on the whiteboard, hover as pointer
  movement.
- Haptic feedback on clicks and long presses, if the user wants it.

### Phase 4: the rest of the features (2 weeks)

Most of this is the desktop code working; the work is in the Android edges.

- **Files:** picking and saving through Android's file picker (content URIs,
  which the Rust side can't open directly: a small plugin streams them).
  Downloads land in Downloads. **Share to CollabVNC** sends a photo or file
  from any app to the host.
- **Clipboard:** synced while the app is in front (Android limits background
  clipboard access).
- **Sound:** plays through the media stream, keeps playing with the screen
  off, with controls in the notification.
- **Terminal:** xterm.js with the extra-keys row; the phone keyboard types
  into it.
- **Chat and agent questions:** Android notifications for new messages and
  for an agent's `ask_user`, answerable from the notification.
- **Multi-monitor map:** a button and a two-finger long press instead of
  Ctrl+Alt+Shift.
- Workspaces, notes, whiteboard, modules, the MCP switch and "who's using it"
  come over unchanged.

### Phase 5: connecting made easy (1 week)

- **Pair with a QR code.** The server's icon gets **Connect a phone**,
  showing a QR code with the address, ports and the TLS fingerprint. Scanning
  it adds the connection and trusts the server in one step, so there's no
  "trust this identity?" prompt to judge.
- **Find servers on the network** with mDNS (the server announces itself),
  listed under **Add**.
- Passwords saved in Android's Keystore, unlocked with the fingerprint if the
  user wants.

### Phase 6: staying connected (1 week)

- Leaving the app pauses video and tiles straight away, which saves battery
  and data.
- A session with sound or a terminal running stays alive in a foreground
  service, with a notification to return to it or disconnect.
- Reconnect by itself after a network change (Wi-Fi to mobile data), without
  losing the session's place.
- Picture setting defaults to smoother on mobile data.

### Phase 7: release (1 week, then ongoing)

- Add an Android job to `release.yml`: a signed APK (arm64) attached to each
  pre-release, beside the Windows and macOS installers.
- Then Google Play: the internal testing track first, then open testing.
- Install guide in `installer/README.md`.

## Performance plan

| Area | Target | How |
|---|---|---|
| Video | 1080p60, 4K30 on mid-range | Hardware H.264 (WebCodecs, or MediaCodec if Phase 1 says so); draw frames straight to the canvas, never through JavaScript pixel arrays |
| Tap to screen | under 80 ms on a local network | Input sent on touch-down, not touch-up; no 300 ms tap delay; pointer moves coalesced to the display refresh |
| Scrolling the view | 60 fps | Zoom and pan as a GPU transform, not a redraw |
| Idle | no work | Nothing runs while the app is in the background, unless sound or a terminal is open |
| Start | under 1 s to the home screen | No work at start beyond loading saved workspaces |

A fallback in case a phone can't decode the host's full resolution (a 4K host
on a low-end phone): the server encodes one stream for everyone, so it can't
send a smaller one to just one viewer today. Options, decided after Phase 1:
use the picture setting, or let the server offer a second, smaller stream.

## The MediaCodec video plugin (only if Phase 1 needs it)

A Tauri plugin in Kotlin, about 300 lines: it opens the video WebSocket,
decodes with `MediaCodec` onto a `SurfaceView` placed under a transparent
part of the WebView, and reports the frame size so the page can line up
cursors, annotations and touches. The page keeps everything else.

## Decisions to make

1. **Minimum Android version:** Android 7 (Tauri 2's minimum), or Android 10
   for simpler file and clipboard handling, at the cost of older phones.
2. **Play Store from the start,** or signed APKs on GitHub first.
3. **Tablets:** desktop layout in landscape (proposed), or a tablet layout of
   its own.
4. **QR pairing and mDNS** (Phase 5) need small server changes: in this
   release or the next.

## Timeline

About 10–12 weeks for one developer, with a usable build at the end of every
phase. Phases 4 to 6 can partly run side by side.

| Weeks | Phase | Result |
|---|---|---|
| 1–2 | 0 | Desktop app on Tauri 2 |
| 3 | 1 | First Android build; video measured, approach confirmed |
| 4–5 | 2 | Phone layout |
| 6–7 | 3 | Touch, keyboard, stylus and mouse input |
| 8–9 | 4 | Files, sound, terminal, notifications |
| 10 | 5 | QR pairing and server discovery |
| 11 | 6 | Background and reconnecting |
| 12 | 7 | Signed APK on releases; Play testing track |
