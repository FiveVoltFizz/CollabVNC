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

## The icon: menu bar (macOS) and notification area (Windows)

`collabvnc-tray` puts CollabVNC Server's icon in the macOS menu bar or the
Windows notification area, and runs the server for you. The installers open it
from **Start → CollabVNC Server** and **Applications → CollabVNC Server →
CollabVNC Server**. Its menu:

- **Share this computer**: switches sharing on and off. The choice is kept, so
  after a restart it's as you left it.
- What the server is doing (sharing, starting, or why it stopped), and the
  address viewers connect to.
- **Open the web client**, and **Copy the AI agent address** (MCP's address,
  and whether agents need the password).
- **Full access (lock screen, Ctrl+Alt+Del)** on Windows (below).
- **Open at sign-in**, **Show the log**, and **Quit**, which stops sharing.

The icon shows the state: on macOS, rings with dots while sharing and faint
rings while not; on Windows, a green dot while sharing and an amber one while
starting or stopped by a problem.

Arguments to `collabvnc-tray` go to the server as they are; without
`--data-dir` it uses the installers' folder. The server's output goes to
`server.log` there. If the icon is closed or killed, the server stops with it.

```bash
cargo run --release -p collabvnc-tray -- --mcp     # builds the icon; it runs the server next to it
```

### Full access on Windows: the lock screen and Ctrl+Alt+Del

A program you start can't see or use Windows' secure desktop: the lock screen,
the sign-in screen, the Ctrl+Alt+Del screen and UAC prompts. Windows also takes
a software Ctrl+Alt+Del only from a service. **Full access**, in the icon's menu
or as an installer option, runs the server as a Windows service. Windows asks for
administrator permission (UAC) to turn it on or off.

- The service (`CollabVNCServer`, running as the system) starts the server in
  whichever session has the screen, starts it again if it stops, and presses
  Ctrl+Alt+Del when a viewer asks. The server follows the screen between the
  normal desktop and the secure one, so viewers can unlock the computer, sign
  in after a restart and answer UAC prompts.
- The server then runs **with full rights on the computer**, and so do
  commands, terminals and file transfer where they're allowed. Set a password.
- The service runs its own copy of the server, in `%ProgramFiles%\CollabVNC`,
  so no program you could replace runs with full rights. Its log and state are
  in `%ProgramData%\CollabVNC`. The data folder (password, chat, notes) stays
  where it was.
- The switch in the menu still works: sharing off means the service runs no
  server.
- Turning it on lets services generate Ctrl+Alt+Del (the
  `SoftwareSASGeneration` policy). Turning it off leaves that setting as it is.

From a command line, as administrator:

```powershell
collabvnc-server --install-service --data-dir "$env:LOCALAPPDATA\CollabVNC\Server" [server options]
collabvnc-server --uninstall-service
```

Without full access, the Ctrl+Alt+Del button does nothing on Windows, and the
server can't control the lock screen or UAC prompts. On a Mac host the button
is **Force Quit** (⌘⌥Esc), the nearest Mac equivalent.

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
everyone in the session. Without a password nobody can use them, people or
agents: anyone who can reach the computer could run programs on it.

### The clipboard: text, pictures and files

Text copied on this computer goes to everyone viewing it, and text they copy
comes here. With the desktop app, so do pictures, files and folders, up to
100 MB and 5,000 files at a time:

- They go over the encrypted collaboration channel. Only the name and size are
  announced; the app fetches the contents while that session is open and its
  window is in front.
- Files need file transfer, so `--no-file-transfer` stops them both ways.
  Pictures still go, as text does. `--view-only` takes nothing from viewers.
- Files that arrive are kept in `clipboard` in the data folder, where they're
  pasted from. The last three copies stay; older ones are deleted.
- A viewer on this same computer, or through an SSH tunnel to it, gets text
  only: the server takes it for the same clipboard.
- Links inside a copied folder are left out.

The server also remembers the last 100 things done with this clipboard, and
shows them to those viewers in the app's Clipboard tab: what was copied, sent or
received, by whom, and how big, never the contents. It's in memory only. Text a
password manager marks as private is copied but kept in no list.

Viewers turn all of it off for themselves in **Settings → Modules → Advanced
clipboard**; text is still copied.

### AI agents: `--mcp`

The server itself is an MCP server, at `http://<host>:8080/mcp` (the browser
client's port; MCP's Streamable HTTP transport). An agent connects straight to
it, with no CollabVNC client in between. It asks for what the rest of the
server asks for: on a server without a password, nothing; on one with a
password, that password, as `Authorization: Bearer <password>`. Wrong guesses
count towards the same lockout as the other ports. The password crosses the
network as it is (the endpoint is plain HTTP), so use it on a network you
trust or over a VPN. Earlier versions used a separate token
(`mcp-token.txt`); it's gone, and the server deletes the file.

It's off until turned on, two ways:

- **From a client:** **Settings → Modules → AI agents (MCP)**, under "On
  *this computer*", in the desktop app or the browser client. Anyone who got
  in can switch it: on a server with a password, people who logged in; on
  one without, anyone connected (agents need nothing there either). It
  changes for everyone
  connected, they're told who changed it, and the server remembers it in
  `<data-dir>/mcp-enabled.txt`.
- **`--mcp`:** the starting value, until someone switches it in Settings. After
  that the remembered switch wins; delete `mcp-enabled.txt` to go back to the
  flag.

With `--no-web` there is no endpoint, and the switch says the server can't
offer it.

For Claude Code:

```bash
# A server with a password:
claude mcp add --transport http collabvnc http://myhost:8080/mcp --header "Authorization: Bearer <password>"
# Without one:
claude mcp add --transport http collabvnc http://myhost:8080/mcp
```

The tools are:

- **Commands:** `run_command` (with `--allow-commands`).
- **Files:** `list_directory`, `read_file` (all of it, a range of lines, or
  base64 for any file), `write_file` (replace, append, or from base64), and
  `files`: info, copy, move, delete (to the Recycle Bin on Windows unless
  `permanent`), mkdir, search (by name pattern and/or text inside) and replace
  (exact text in a file, once or every time).
- **The computer itself, without the screen:** `system` (name, operating
  system, uptime, CPU, memory, disks, network addresses, this server's own use;
  environment variables; lock, sleep, sign out, restart, shut down, cancel),
  `processes` (list the busiest with their windows; start a program and get
  its window; open a file, folder or web address in its usual program; stop
  one), `services` (list, status, start, stop, restart; Windows and systemd),
  and `registry` (Windows: get, list, set, delete).
- **The session:** `session` (who's watching, which agents are working, the
  shared notes: list, add, delete).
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
  off a screenshot. `use_element` works a control by name with no mouse at
  all: presses buttons, menu items and links, sets a field's text, chooses in
  a drop-down, ticks boxes, selects, expands, focuses, or reads a control's
  value and all its text. It works while someone else uses the mouse. `window`
  also moves and resizes windows. Programs that run as administrator only
  share them with a server that does too.
- **Clipboard:** `get_clipboard`, and `set_clipboard`, which can also paste,
  which is faster and more exact than typing long text.
- **Several steps at once:** `batch` runs a list of tools in order, stops at
  the first that fails, and returns one screenshot at the end.
- **Settings:** `server_info`.

Mouse and keyboard tools refuse up front, saying why, when Windows would drop
the input (the lock screen, a UAC prompt, or an administrator window in
front). The screen tools keep the CPU copy of the frame up to date while an
agent uses them, and stop 10 seconds after it last does; the next one waits
for a fresh copy, a frame or two.

Screenshots are made so they don't slow the stream. The rows they need are
read a band at a time, each under the frame's lock for a fraction of a
millisecond, never as a copy of the whole frame. They are scaled at
below-normal priority, so the stream's encoders come first. A screenshot or
zoom of a part of the screen that hasn't changed since the last one returns
that picture without reading a pixel.

Whatever changes the computer (starting, opening or stopping programs,
services, registry changes, power) needs `--allow-commands`, as `run_command`
does, and the file tools need file access (off with `--no-file-transfer`). An
agent gets nothing from them that `run_command` doesn't already give it, only
in a form that is quicker, exact and the same on every system. Each change is
written to the audit log and shown to the people watching.

MCP costs nothing until an agent calls it. Off, there is no endpoint at all.
On, it runs no thread or timer of its own while unused, and nothing it does
sits in the capture or stream paths: tools run on their own threads, the heavy
ones below normal priority. `python bench/mcp_bench.py --only idle` measures
it: the server with MCP off, on and unused, and on after an agent has gone
quiet.

While an agent is working (a tool call in the last minute), the clients show
it with the people connected, with its own mark and colour. In the desktop
client's grid, each server's tile has a pill with the number of people
connected and a pulsing agent mark while one works. Its border glows slowly in
the theme's `in-use` colour (a burnt orange or pale red) while someone besides
you has used its mouse or keyboard lately (see `--in-use-minutes` below;
just having it open doesn't count), and pulses between white and the theme's `agent` colour
while an agent works on it.

The people watching also see where an agent works: its pointer, in the agent
colour with its name, glides to each spot it moves to and ripples when it
presses a button. A control it works by name (`use_element`) is outlined for a
moment. The server sends these only as the agent acts.

The endpoint is plain HTTP and refuses requests from web pages, so use it on a
network you trust or over a VPN.

Each agent gets an MCP session (`Mcp-Session-Id`) when it connects, so with
several connected, each is named as itself in the chat, the audit log and
"who's using it".

`--mcp-trace <file>` appends a JSON line per tool call: the tool, its
arguments (long text cut short), how long it took, whether it failed and why,
and how much text and image came back. The benchmarks in [bench/](bench/)
read it.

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

It's installed with the server (on Windows, in the `bin` folder next to
it). It takes the password from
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

### Picture setting: sharper or smoother

One slider for the host, from sharpest to fastest. It's on the view bar
(the gauge button) in the desktop client and the browser client. Every viewer
shares the one encoder, so it's the host's setting: anyone connected can move
it, the picture changes for everyone, and everyone's slider follows. The
server keeps the last choice in `video-preset.txt` in its data folder.

| Step | Frame rate | H.264 bits per pixel per frame | Tile JPEG quality |
|---|---|---|---|
| Sharpest | 15 fps | 0.40 | 95 |
| Sharp | 30 fps | 0.20 | 90 |
| **Balanced** (default) | 60 fps | 0.10 | 80 |
| Smooth | 60 fps | 0.06 | 65 |
| Fastest | up to 120 fps | 0.04 | 50 |

Lower steps send fewer frames with more bits in each, so text and detail are
crisp. Higher steps send more frames with fewer bits, for motion and slower
networks. Balanced is exactly what the server did before the setting existed.
The display's refresh rate is the real ceiling: Fastest gives 120 fps only on
a 120 Hz display. Measured on a 60 Hz 1080p desktop with a full-screen
animation: Sharpest 15 fps at 66 KB a frame, Balanced 57 fps at 14 KB,
Fastest 60 fps at 10 KB.

A change restarts the capture and encoder at the new rate and bitrate (a
fraction of a second), with a fresh keyframe. Tile JPEG quality follows the
setting too, so the browser client and the grid previews get sharper or
lighter with it.

- `--video-preset <sharpest|sharp|balanced|smooth|fastest>`: the step to
  start with (otherwise the saved one, otherwise Balanced).
- `--fps <n>` caps every step; `--video-kbps <n>` fixes the bitrate whatever
  the step; `--quality` or `--lossless` keep tile quality where they put it.
- Software OpenH264 (Linux, `--features video`) still uses `--video-fps`.

Protocol: the server sends `{"type":"video_settings","presets":[{"id","label","fps","hint"}...],"current":2}`
on the collaboration channel after `features`, and again, with `"by"`, when
someone changes it; a client sends `{"type":"set_video_preset","index":3}`.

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

## Audio stream (on offer by default; `--no-audio` to stop)

The server offers this computer's sound (whatever its speakers or headphones
are playing) on a WebSocket of its own, default port **5903**
(`--audio-listen`). It's off in every client: each viewer turns it on with the
speaker button on the view bar, in the desktop client and in the browser, and
nothing is captured until one does. `--no-audio` stops offering it: no port,
no speaker button.

```powershell
collabvnc-server                         # sound on offer: stereo, port 5903
collabvnc-server --audio-mono            # one channel: half the bandwidth
collabvnc-server --audio-listen 0.0.0.0:6003
collabvnc-server --no-audio              # don't offer this computer's sound
```

In the macOS installer, "Share this Mac's sound" is ticked; untick it to
start the server with `--no-audio`. (`--audio` is still accepted and changes
nothing.)

**It can't slow the picture down.** Audio has its own listener, its own
broadcast channel and its own capture thread ("audio-capture"), on the CPU.
It shares no lock, queue, thread or GPU work with VNC, the browser tiles or
the H.264 video, so a slow audio listener only loses old sound and a busy
video stream can't make audio stutter. Measured on a 1080p desktop with a
full-screen animation: video stayed at about 58 fps, with the same frame
timing (99th-percentile gap 22 ms), with and without a listener.

- **Only while someone listens:** with no listeners, nothing is captured and
  the output device isn't held. A listener who mutes stops the packets too.
- **Capture, Windows:** WASAPI loopback of the default output device, at its
  own sample rate (usually 48 kHz). It follows the default device when that
  changes. Surround sound is mixed down to stereo.
- **Capture, macOS 13 and later:** a ScreenCaptureKit stream of its own,
  audio only, separate from the screen streams, so the video's capture,
  compositing and encoding settings are untouched. It takes everything the
  Mac plays except the server's own sound, at 48 kHz. It uses the Screen
  Recording permission the screen capture already needs ("Screen & System
  Audio Recording" on macOS 15). On macOS 12 the server says sound needs 13
  and carries on without it.
- **Elsewhere:** not yet; the speaker stays hidden (and an explicit `--audio`
  says so).
- **Bandwidth:** 16-bit PCM: about 1.5 Mbit/s stereo at 48 kHz, 0.77 Mbit/s
  with `--audio-mono`, per listener, and nothing during silence. Fine on a LAN
  or Tailscale; a compressed codec (Opus) can come later behind the same
  `codec` field.
- **Who's listening:** everyone in the session is told when someone starts or
  stops listening, and it's written to `audit.log`.
- **Login:** with a server password, a listener needs the ticket its login
  gave it, as for video. Without one, anyone who can reach the port can
  listen; the server warns about that when it starts.
- **Not on the computer itself:** clients don't play a host's sound when the
  host is this same computer (`localhost`), where it would loop back into
  itself.

Clients learn the port from the collaboration channel's `features` message
(`audio_port`); a server with `--no-audio` leaves it out and the speaker
button stays hidden.

Wire protocol (per WebSocket connection):

1. With a server password, the client sends `{"type":"auth","ticket":"..."}` first.
2. Text: `{"type":"config","codec":"pcm_s16le","sampleRate":48000,"channels":2}`,
   once the format is known and again whenever it changes.
3. Binary: `[u64 capture time in µs, little-endian][interleaved 16-bit LE samples]`,
   20 ms per packet. Every packet stands alone, so a listener can join at any time.
4. The client may send `{"type":"pause"}` / `{"type":"resume"}`.

The players keep about 80 ms queued to smooth over network jitter, and drop
packets if they get more than 300 ms behind.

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
