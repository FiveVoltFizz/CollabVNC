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

## Password, AI agents and commands

All three are **off** unless you turn them on. The installers offer them as
options. None of them touches the pixel or video streams: a password is
checked once when a viewer connects, and nothing is encrypted or checked per
frame, so streaming is exactly as fast with them on.

### Password

```powershell
collabvnc-server --set-password          # type it twice (or set COLLABVNC_PASSWORD)
collabvnc-server --password-status
collabvnc-server --clear-password
```

Add `--data-dir` as when you run the server; the installed server uses
`%LOCALAPPDATA%\CollabVNC\Server` on Windows and
`~/Library/Application Support/CollabVNC/Server` on macOS. With a password set,
every port asks for it once per connection:

- **Desktop client:** put it in the connection's **Password** field.
- **Browser client:** a password box appears.
- **Standard VNC viewers:** use standard VNC authentication, which checks only
  the first 8 characters. Turn them away with `--set-password --no-standard-vnc`.

The server stores a key derived from the password (PBKDF2-SHA256, in
`login.json`), never the password itself. The only exception is the 8
characters standard VNC authentication needs. Clients answer a random
challenge, so the password never crosses the network. After 10 wrong answers
in a minute from one address (one mistyped password counts twice), that
address has to wait.

The **collaboration channel** (chat, notes, files, commands; port 5901) is
encrypted with TLS whenever the client supports it, using a certificate the
server makes on first start (`tls/` in the data folder). Clients trust it the
first time, like SSH, and warn if it ever changes. With a password set, only
encrypted clients (or this computer) can log in. The browser client's
connection isn't encrypted (plain `http://`), so use it on a network you trust.

### Commands and terminals: `--allow-commands`

Lets viewers who logged in with the password open a terminal on the host. That
is a **Terminal** tab in both clients, a real PowerShell or login shell in a
pseudo-terminal. It also lets AI agents and the CLI run commands. Everything
runs as the server's user, with that user's rights. Every command, and every
terminal opened, is written to `audit.log` in the data folder and announced to
everyone in the session. Without a password, people's clients can't use them;
only MCP agents can, with their token.

### AI agents: `--mcp`

The server itself is an MCP server, at `http://<host>:8080/mcp` (the browser
client's port; MCP's Streamable HTTP transport). An agent connects straight to
it, with no CollabVNC client in between. Every request needs the token in
`mcp-token.txt`; `--mcp-token` prints it, and `--mcp-new-token` replaces it.
For Claude Code:

```bash
claude mcp add --transport http collabvnc http://myhost:8080/mcp --header "Authorization: Bearer <token>"
```

The tools are:

- **Commands:** `run_command` (with `--allow-commands`).
- **Files:** `list_directory`, `read_file`, `write_file`.
- **Chat with the people watching:** `read_chat`, `send_chat`, and
  `ask_user`, which asks a question (with numbered choices if given) and
  waits for the first answer.
- **The screen:** `screenshot`, `click`, `move_mouse`, `drag`, `scroll`,
  `type_text`, `key`. Screenshots are scaled to about 1366×768, and coordinates
  are that image's pixels. `screenshot` takes a `display` to show one monitor
  in more detail, and `zoom` shows part of the screen at full resolution.
- **Waiting:** `wait_for_screen` waits until the screen stops changing (a
  program opening, a page loading) or until it changes (a dialog appearing),
  optionally in one region. A blinking text cursor doesn't count.
- **Windows and controls** (Windows hosts): `list_windows` lists the open
  windows with their position and display; `window` focuses, minimises,
  maximises, restores or closes one. `find_elements` reads a window's controls
  from the accessibility tree (buttons, fields, menu items, links) with their
  names, values and the point to click, so an agent doesn't have to read them
  off a screenshot. Programs that run as administrator only share them with a
  server that does too.
- **Clipboard:** `get_clipboard`, and `set_clipboard`, which can also paste,
  which is faster and more exact than typing long text.
- **Several steps at once:** `batch` runs a list of tools in order, stops at
  the first that fails, and returns one screenshot at the end.
- **Settings:** `server_info`.

Mouse and keyboard tools refuse up front, saying why, when Windows would drop
the input (the lock screen, a UAC prompt, or an administrator window in
front). The screen tools keep the CPU copy of the frame up to date while an
agent uses them, and stop a minute after it last does.

The endpoint is plain HTTP and refuses requests from web pages, so use it on a
network you trust or over a VPN.

### Who's using it: `--in-use-minutes`

Everyone who has used the computer's mouse or keyboard in the last 5 minutes
(`--in-use-minutes N` to change it, 0 to turn it off) counts as using it. A
viewer who joins while someone is gets a popup naming them, and everyone gets
one when someone else starts. The presence bar adds "in use by ...".

- **Viewers in CollabVNC's clients** say so while their person uses the
  screen, at most every 5 seconds, so they're named.
- **AI agents** count when they use a mouse or keyboard tool.
- **Someone at the computer itself** counts too, told apart from the input
  the server injects: through `GetLastInputInfo` on Windows, CoreGraphics on
  macOS, and the X11 screen-saver extension on Linux (in an X11 session;
  under Wayland only input to X11 programs shows). A viewer on the same
  computer doesn't see a popup about them.
- **A standard VNC viewer** doesn't say who it is: it shows as "a VNC viewer".

It costs one atomic store per input event; the rest runs when a client
reports or asks, and every two seconds.

To ask: `collabvnc who <host>` (exit code 0 if nobody, 3 if someone), the MCP
tool `who_is_using` (screenshots mention it too, so agents check before taking
over), or the collaboration protocol's `who_is_using` message.

### The `collabvnc` command-line tool

It's installed next to the server. It takes the password from
`COLLABVNC_PASSWORD`, or asks for it.

```bash
collabvnc run myhost -- Get-ChildItem D:\ -Recurse -Filter *invoice*   # exit code = the command's
collabvnc ls myhost C:\Users
collabvnc get myhost C:\path\report.pdf
collabvnc put myhost notes.txt C:\Users\me\Desktop\
collabvnc screenshot myhost -o shot.jpg
collabvnc info myhost
collabvnc mcp myhost        # the same MCP tools over stdin/stdout, through the client protocol
```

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
