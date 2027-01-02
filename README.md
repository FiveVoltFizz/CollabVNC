# CollabVNC

Remote desktop for several people at once. Everyone connected sees the same
screen, can take control, and works together with chat, notes, a shared
whiteboard and file transfer. AI agents can join the same session through a
built-in MCP endpoint.

CollabVNC is a server that shares a Windows or macOS computer, a desktop app
for Windows and macOS, and a browser client that needs no install.

![Version](https://img.shields.io/badge/version-alpha%200.0.9-333333)
![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)

> **Alpha.** Expect rough edges. The installers aren't code-signed yet.

## Features

**Screen sharing**
- Hardware H.264 video: GPU capture and encoding on Windows (NVENC, AMD,
  Intel) and macOS (ScreenCaptureKit and VideoToolbox), up to 120 fps.
- One picture setting for everyone, from sharpest to smoothest.
- The host's sound, on its own stream, played only for viewers who turn it on.
- Multi-monitor hosts: hold Ctrl+Alt+Shift for a map of the whole desktop and
  jump between displays.
- Standard VNC viewers can connect too.

**Working together**
- Live cursors for everyone, each in their own colour.
- Chat, sticky notes, and a whiteboard drawn over the screen.
- Clipboard sync between viewers and the host: text everywhere, and pictures,
  files and folders (up to 100 MB at a time) with the desktop app, which also
  keeps a clipboard history. Turn that off in Settings → Modules.
- File transfer, in a two-pane window in the desktop app.
- A terminal on the host for logged-in viewers, when the server allows it.
- Shows who has been using the computer recently, when you join or when
  someone starts.

**Clients**
- Desktop app: workspaces of connections, shown as live tiles.
- Android app (in testing): the desktop app arranged for a phone, with touch
  gestures, a trackpad mode, and the system keyboard plus the keys it lacks.
- Browser client at `http://<host>:8080`, including phones and tablets with
  touch input and an on-screen keyboard.
- Latching Shift, Ctrl and Alt, for key combinations one key at a time.
- Six themes, or your own as a TOML file ([THEMES.md](THEMES.md)).

**Hosting**
- A menu bar (macOS) or notification area (Windows) icon to switch sharing on
  and off.
- Servers announce themselves on the local network, so the apps list them
  under Add. **Connect a phone…** in the icon's menu shows a QR code that adds
  the server to the phone app and trusts its identity in one step.
- On Windows, optional full access: the lock screen, sign-in, Ctrl+Alt+Del and
  UAC prompts.
- The `collabvnc` command-line tool runs commands, transfers files and takes
  screenshots from scripts.

## Install

Installers for Windows and macOS, and the Android app, are on the
[releases page](https://github.com/FiveVoltFizz/CollabVNC/releases). Each one
can install the desktop app, the server, or both, with optional password, AI
agent and command settings. As they aren't signed yet, Windows and macOS warn
before opening them; [installer/README.md](installer/README.md) explains what
to do.

## Quick start

On the computer to share, start the server from its icon, or from a terminal:

```bash
collabvnc-server --set-password   # optional, recommended
collabvnc-server
```

Then connect from the desktop app to `<host>:5900`, or open
`http://<host>:8080` in a browser.

| Port | Used for |
|---|---|
| 5900 | Screen (VNC) |
| 5901 | Collaboration: chat, notes, files, commands (TLS) |
| 5902 | H.264 video |
| 5903 | Sound |
| 8080 | Browser client and MCP endpoint |
| 8081 | Browser client's WebSocket |

The server can also sit in front of an existing VNC server
(`--upstream host:port`). All options are in [SERVER.md](SERVER.md).

## AI agents (MCP)

The server is also an MCP server for AI agents such as Claude. An agent
connects straight to the computer and works in the same session as the people
watching: its pointer is shown with its name, and it can ask them questions in
the chat before acting.

It's off by default. Turn it on with `--mcp`, or in a client under
**Settings → Modules → AI agents (MCP)**. Agents use the server's password, if
it has one:

```bash
claude mcp add --transport http collabvnc http://myhost:8080/mcp \
  --header "Authorization: Bearer <password>"
```

What agents can do:

| Area | Tools |
|---|---|
| Commands | `run_command` (needs a password and `--allow-commands`) |
| Files | `read_file`, `write_file`, `list_directory`, `files` |
| Screen and input | `screenshot`, `zoom`, `click`, `type_text`, `key`, `drag`, `scroll`, `wait_for_screen` |
| Windows and controls | `list_windows`, `window`, `find_elements`, `use_element` (by name, from the accessibility tree) |
| System | `system`, `processes`, `services`, `registry` (Windows) |
| Clipboard | `set_clipboard`, `get_clipboard` |
| People | `who_is_using`, `ask_user`, `read_chat`, `send_chat`, `session` |
| Several steps at once | `batch` |

Every command is logged and announced to the session. The endpoint refuses
requests from web pages, and it costs nothing while no agent is using it.
`collabvnc mcp myhost` serves the core tools over stdio instead. Details are
in [SERVER.md](SERVER.md#ai-agents---mcp).

## Security

Everything here is optional and off by default.

- **Password:** asked once per connection on every port (PBKDF2 and
  challenge-response). Wrong guesses are rate-limited.
- **Encryption:** the collaboration channel uses TLS, trusted on first use
  like SSH. The screen, video and sound streams aren't encrypted, to keep them
  fast, so use a trusted network or a VPN.
- **Commands and terminals:** only with `--allow-commands` and a password.
  Each one is written to `audit.log`.

## Building from source

Requires Rust 1.92 or later. The desktop app also needs the Tauri 2 CLI.

```bash
cargo build --release -p collabvnc-server -p collabvnc-tray -p collabvnc-cli

cargo install tauri-cli --version "^2"
cd collabvnc-tauri && cargo tauri build

cargo test
```

Linux hosts work with software video (`--features video`). See
[MACOS.md](MACOS.md) for Mac builds and permissions, and
[installer/README.md](installer/README.md) for building the installers.

| Directory | Contents |
|---|---|
| `collabvnc-server` | The server: capture, encoding, collaboration hub, browser client, MCP |
| `collabvnc-tauri`, `dist` | The desktop app (Tauri) and its frontend |
| `collabvnc-tray` | The server's menu bar and notification area icon |
| `collabvnc-cli` | The `collabvnc` command-line tool |
| `collabvnc-core`, `collabvnc-vnc`, `collabvnc-relay` | Shared protocol, auth, and VNC code |
| `installer` | Windows (NSIS) and macOS (pkg) installers |

## Roadmap

- HTTPS for the browser client
- Code-signed installers
- Window and accessibility tools for agents on macOS and Linux hosts
- A native mobile app

## License

Dual-licensed under MIT or Apache-2.0, at your option.
