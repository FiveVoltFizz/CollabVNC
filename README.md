# CollabVNC - Collaborative Remote Desktop

A modern, sleek web-based remote desktop application with real-time collaboration features.

![CollabVNC](https://img.shields.io/badge/CollabVNC-alpha%200.0.7-333333)
![Rust](https://img.shields.io/badge/Rust-1.75+-orange)
![TypeScript](https://img.shields.io/badge/TypeScript-5.0+-blue)
![Tauri](https://img.shields.io/badge/Tauri-1.5+-red)

## ✨ Features

### 🎨 Modern UI Design
- **Themes**: Graphite (black and grey) by default, Nebula (the original blue-purple), Emerald (dark green), Abyss (deep-sea blue), Chalk (light), Scarlet (red), or your own as a TOML file (see THEMES.md)
- **Custom Title Bar**: The desktop app draws its own, in the theme's colours, with rounded window corners (Windows 11's native ones, and macOS's with the traffic lights kept)
- **Glassmorphism**: Frosted glass effects and backdrop blur
- **Smooth Animations**: Fluid transitions and micro-interactions
- **Responsive Layout**: Adapts to all screen sizes
- **Professional Design**: Clean typography and spacing

### 🖥️ Canvas Renderer
- **High Performance**: Hardware-accelerated HTML5 Canvas rendering
- **Smooth Scrolling**: Optimized for 60fps+ frame rates
- **Grid Background**: Subtle grid overlay for visual reference
- **Zoom Controls**: In-app zoom functionality
- **Multi-layer Rendering**: Separate layers for VNC and annotations

### 🎞️ Hardware Video Hosting
- **Windows**: GPU capture → shader compositing → the GPU's own H.264 encoder (NVENC, AMD, Intel) through Media Foundation
- **macOS**: ScreenCaptureKit → Metal → VideoToolbox
- **Zero-copy**: Frames stay on the GPU from capture to encode
- **Idles for Free**: Encoding runs only while someone watches; the CPU copy for tiles only while a tile viewer is connected
- **Self-test**: `collabvnc-server --hw-selftest` proves it on your hardware (see SERVER.md)
- **Picture Setting**: One slider from Sharpest (15 fps, crisp frames) to Fastest (up to 120 fps, lighter frames), shared by everyone viewing the host

### 🔊 Sound
- **The Host's Sound**: Hear what the host computer is playing, with a speaker button and volume on the view bar
- **Its Own Port**: A separate WebSocket (5903) that never shares anything with the picture, so video doesn't slow down
- **Only When Wanted**: Offered by the server (`--no-audio` to stop), off for each viewer until they click, and captured only while someone listens
- **Windows and macOS 13+ hosts**; every client plays it, the Mac app included (see SERVER.md)

### 🗺️ Desktop Map (hold Ctrl+Alt+Shift)
- **Whole-desktop Overlay**: See the host's full monitor arrangement at a glance
- **You Are Here**: Your current view outlined inside it, live
- **Odd Layouts**: Portrait beside landscape, staggered or L-shaped desktops
- **Tap to Travel**: Tap a display to zoom to it; drag to pan once you're in
- **Resize In Place**: Scroll or pinch on the map to size the viewable area without leaving it
- **Shared vs. Not**: Displays outside the shared region are marked

### ⌨️ Latching Modifiers (browser + desktop client)
- **Three States**: Shift/Ctrl/Alt tap once for the next key, tap again to hold, tap to clear
- **Press and Hold**: Holding a modifier locks it down immediately
- **Multi-key Hotkeys**: Ctrl+C then Ctrl+V, Ctrl+Shift+Esc, Ctrl+click — one finger at a time
- **One State, Two Surfaces**: The viewbar buttons and the on-screen keyboard stay in sync
- **Never Sticks**: Held modifiers are released on close, disconnect and reconnect

### 🎯 Collaboration Features
- **Real-time Cursors**: See other users' cursors in real-time
- **Live Chat**: Instant messaging with timestamps
- **Annotations**: Draw and collaborate with text, shapes, and freehand
- **Cursor Colors**: Distinct cursor colors for each user
- **User Tracking**: See who's connected to your session
- **Who's Using It**: Joining a computer someone has used in the last few
  minutes, or someone else starting to use it, shows who (`--in-use-minutes`)
- **Terminal**: A real shell on the host, in a panel, for logged-in viewers
  when the server allows commands

### 🤖 AI Agents (MCP)
- **Built into the server**: agents connect straight to the computer; see
  [AI Agents and MCP](#-ai-agents-and-mcp)

### 🔧 Modern Tooling
- **TypeScript**: Type-safe frontend development
- **Rust Backend**: High-performance native code
- **WebSocket Relay**: Real-time bidirectional communication
- **State Management**: Centralized app state
- **Event-driven**: Reactive UI updates

## 🚀 Quick Start

### Test installers

Windows and macOS installers for the client, the server or both are attached
to the [pre-releases](https://github.com/FiveVoltFizz/CollabVNC/releases). They
aren't code-signed yet: see [installer/README.md](installer/README.md) for what
to click past, and for how to build them yourself.

### Prerequisites

- Rust 1.75 or higher
- Node.js 18 or higher
- Tauri CLI: `cargo install tauri-cli`
- (Optional) A remote VNC server to connect to

### Installation

1. Clone the repository:
```bash
git clone https://github.com/example/collabvnc
cd collabvnc
```

2. Install dependencies:
```bash
# Install Node.js dependencies
cd frontend
npm install
cd ..
```

3. Run the development server:
```bash
cargo tauri dev
```

4. Connect to a VNC server:
```
Host: localhost
Port: 5900
Display: :0
```

## 🎨 Modern UI Features

### Color Palette

Colours come from themes, TOML files shared by the desktop and browser
clients. The default, Graphite, is near-black and grey with a soft white
accent; Nebula is the original blue-purple, Emerald a dark green, Abyss a
deep-sea blue, Chalk a light theme (Graphite inverted) and Scarlet a deep red.
See THEMES.md.

### Typography

- **Primary Font**: System sans-serif fonts
- **Monospace**: For technical data (session IDs, resolutions)
- **Font Sizes**: 0.75rem to 1.5rem for visual hierarchy

### Spacing & Layout

- **Consistent Spacing**: 4px, 8px, 16px, 24px, 32px
- **Border Radius**: 4px to 16px for modern look
- **Shadows**: Multi-layered shadows for depth

### Animations

- **Fast Transitions**: 150ms for interactive elements
- **Base Transitions**: 250ms for smooth changes
- **Slow Transitions**: 350ms for complex animations

## 🔧 Configuration

### Connection Settings

```typescript
{
  host: string;        // VNC server hostname or IP
  port: number;        // VNC server port (default: 5900)
  display: string;     // Display number (:0, :1, etc.)
  username?: string;   // Optional authentication
  password?: string;   // Optional authentication
  quality: 'low' | 'medium' | 'high';  // Color depth
}
```

### Tool Settings

```typescript
{
  current: 'cursor' | 'pan' | 'hand' | 'text' | 'rectangle' | 'line' | 'arrow' | 'freehand' | 'eraser';
  size: number;              // Stroke size (1-50px)
  color: string;             // Stroke color
  isDrawing: boolean;        // Drawing state
  startX: number;            // Start position
  startY: number;            // Start position
}
```

## 🎯 Keyboard Shortcuts

| Action | Shortcut | Tool |
|--------|----------|------|
| Cursor Tool | V | Cursor |
| Pan Tool | H | Pan |
| Hand Tool | G | Hand |
| Text Tool | T | Text |
| Rectangle | R | Rectangle |
| Line Tool | L | Line |
| Arrow Tool | A | Arrow |
| Freehand Tool | F | Freehand |
| Eraser Tool | E | Eraser |

## 📱 Responsive Design

The application adapts to different screen sizes:

- **Desktop**: Full sidebar with all features
- **Tablet**: Simplified toolbar with stacked layout
- **Mobile**: Collapsible sidebar, touch-optimized controls

## 🎨 Customization

### Theme Colors

Pick a theme under **Settings → Appearance** (the gear button, in both the
desktop client and the browser client), or write your own as a TOML file:

```toml
name = "Ocean"

[colors]
accent = "#38bdf8"
```

Colours you leave out come from the default theme. THEMES.md lists every
colour and where theme files go.

### Font Settings

Modify the font family in `styles.css`:

```css
body {
    font-family: 'Your Font', sans-serif;
}
```

## 🔌 API Reference

### Tauri Commands

#### `connect_vnc(config: ConnectionConfig) -> Result<SessionInfo>`
Connect to a VNC server and create a session.

#### `disconnect_vnc() -> Result<()>`
Disconnect from the VNC server.

#### `get_session_info(session_id: String) -> Result<SessionInfo>`
Retrieve session information.

#### `send_cursor_update(session_id: String, x: i16, y: i16) -> Result<()>`
Send cursor position to other clients.

#### `send_chat_message(session_id: String, message: String) -> Result<()>`
Send a chat message to other clients.

#### `send_annotation(session_id: String, annotation: Annotation) -> Result<()>`
Send an annotation to other clients.

#### `remove_annotation(session_id: String, annotation_id: String) -> Result<()>`
Remove an annotation from the session.

#### `get_all_sessions() -> Result<Vec<SessionInfo>>`
Retrieve all active sessions.

### TypeScript Events

The frontend emits these events:

- `error`: Error messages from the renderer
- `log`: Log messages from the renderer
- `connection`: Connection status changes

## 🏷️ Versioning

The current release is **Alpha 0.0.7** (git tag `v0.0.7-alpha`). The desktop
client shows its version beside the wordmark; the browser client shows the
host's in the collab panel; `collabvnc-server --version` prints it, and the
server logs it at startup.

The number lives in the root `Cargo.toml` (`[workspace.package] version`,
inherited by every crate) and in `collabvnc-tauri/tauri.conf.json`; the release
channel ("alpha") lives in `collabvnc-core/src/version.rs`. To release, bump
the number in both files, change the channel if moving to beta, and tag the
commit `v<version>-<channel>`; pushing the tag builds the Windows and macOS
installers and a draft pre-release (see [installer/README.md](installer/README.md)).
The number stays plain `MAJOR.MINOR.PATCH` because Windows version resources
only take numbers.

## 🛠️ Development

### Project Structure

```
collabvnc/
├── collabvnc-core/         # Core protocol and types
├── collabvnc-vnc/          # VNC client/server implementation
├── collabvnc-relay/        # WebSocket relay server
├── collabvnc-tauri/        # Tauri application (frontend)
│   └── src/
│       ├── index.html      # HTML structure
│       ├── styles.css      # Modern CSS styling
│       ├── app.ts          # TypeScript application logic
│       ├── commands.rs     # Tauri backend commands
│       ├── types.rs        # Type definitions
│       └── lib.rs          # Module exports
└── Cargo.toml             # Workspace manifest
```

### Building

```bash
# Development build
cargo tauri dev

# Release build
cargo tauri build
```

### Running Tests

```bash
# Run Rust tests
cargo test

# Run TypeScript tests
cd collabvnc-tauri/frontend
npm test
```

## 📊 Performance

- **Frame Rate**: 60fps+ rendering
- **WebSocket Latency**: < 50ms
- **Cursor Sync**: 30Hz throttling
- **Bundle Size**: ~10MB (compared to Electron's ~150MB)

## 🎯 Architecture

The application follows a clean, modular architecture:

1. **Frontend**: TypeScript + HTML5 Canvas + Tauri
2. **Backend**: Rust + Tauri + WebSocket Relay
3. **Protocol**: Custom binary protocol
4. **State Management**: Centralized AppState singleton
5. **Rendering**: Multi-layer Canvas for VNC + Annotations

## 🤖 AI Agents and MCP

The server is also an MCP server, off until it's turned on: with `--mcp`, or
live from a client's **Settings → Modules → AI agents (MCP)** by someone who
logged in with the host's password (the host remembers the switch). An AI
agent such as Claude connects straight to the computer it should work on,
with no VNC client in between, and runs commands, uses files and apps, and
works alongside the people watching the same screen.

```bash
# On the host: set a password (commands need one), then start with agents allowed
collabvnc-server --set-password
collabvnc-server --mcp --allow-commands

# On your machine: add it to Claude Code, with the server's password
claude mcp add --transport http collabvnc http://myhost:8080/mcp --header "Authorization: Bearer <password>"
```

Then ask for things like "set the Ethernet adapter's IP to 192.168.1.50" or
"open Device Manager and tell me which devices have warnings".

| The agent can | With |
|---|---|
| Run commands (PowerShell, cmd, sh) and get output and exit codes | `run_command` |
| Read, write and list files; copy, move, delete, search and edit them | `read_file`, `write_file`, `list_directory`, `files` |
| See what the computer is and how busy; lock, restart or shut it down | `system` |
| List programs, start one and get its window, open a file or web address, stop one | `processes` |
| Manage services, and the registry on Windows | `services`, `registry` |
| See the screen, one display at a time, and zoom in to full resolution | `screenshot`, `zoom` |
| Click, type, drag, scroll and press key combinations | `click`, `type_text`, `key`, `drag`, `scroll` |
| Find buttons, fields and menu items by name, from the accessibility tree, with the point to click | `find_elements` |
| Press buttons, fill fields, choose in drop-downs and read text by name, without the mouse | `use_element` |
| List, focus, move, resize, minimize, maximize and close windows | `list_windows`, `window` |
| Wait for a program or page to finish loading instead of guessing a delay | `wait_for_screen` |
| Paste long text exactly, and read what's copied | `set_clipboard`, `get_clipboard` |
| Do several steps in one call, with one screenshot at the end | `batch` |
| Check who is using the computer, and ask the people watching before acting | `who_is_using`, `ask_user`, `read_chat`, `send_chat` |
| See who's in the session, and leave sticky notes | `session` |

Controls are found by name from the accessibility tree rather than read
off pixels. On the lock screen, a UAC prompt or an administrator window, the
mouse and keyboard tools say input won't get through instead of clicking into
nothing. Screenshots mention who has used the computer recently, and
`ask_user` puts a question in the session chat and waits for the answer.

Agents log in the way people do: with the server's password if it has one
(`Authorization: Bearer <password>`), and with nothing if it doesn't.
Commands need a password and `--allow-commands`. Every command is written to an audit log and announced to everyone
in the session. The endpoint refuses requests from web pages. None of this
touches the pixel or video streams, and nothing of it runs until an agent
calls a tool, so streaming is just as fast with it on.

While an agent works, it shows with the people connected, with its own mark,
its pointer moves over the screen with its name on it, and its server's tile
in the desktop client's grid pulses in the agent colour.

The `collabvnc` command-line tool also runs commands and transfers files from
scripts, and can serve the core tools (commands, files, chat, screen, mouse and
keyboard) to an agent over stdio: `collabvnc mcp myhost`. [SERVER.md](SERVER.md)
has the details.

## 🔐 Security

All optional and off by default; the installers offer them. None of it touches
the pixel or video streams, so streaming is just as fast with it on.

- **Password**: asked once per connection, on every port (PBKDF2 key, challenge
  and response; standard VNC viewers use VNC authentication)
- **Encrypted collaboration channel**: TLS with a certificate the server makes,
  trusted on first use like SSH
- **Commands and terminals**: only with `--allow-commands`, only for logged-in
  viewers and MCP agents, every one written to an audit log

## 🤝 Contributing

Contributions are welcome! Please:

1. Fork the repository
2. Create a feature branch
3. Commit your changes
4. Submit a pull request

## 📄 License

MIT OR Apache-2.0

## 🙏 Acknowledgments

- [Tauri](https://tauri.app/) - Rust desktop framework
- [WebSocket](https://websocket.org/) - Real-time communication
- [HTML5 Canvas](https://developer.mozilla.org/en-US/docs/Web/API/Canvas_API) - Graphics rendering
- [VNC Protocol](https://en.wikipedia.org/wiki/Virtual_Network_Computing) - Remote desktop protocol

## 📞 Support

- Issues: [GitHub Issues](https://github.com/example/collabvnc/issues)
- Discussions: [GitHub Discussions](https://github.com/example/collabvnc/discussions)
- Documentation: [Wiki](https://github.com/example/collabvnc/wiki)

## 🎉 Roadmap

### Done

- [x] **Encryption**: TLS on the collaboration channel (chat, notes, files,
  commands), trusted on first use. The pixel and video streams stay
  unencrypted, so they stay fast
- [x] **Screen sharing**: `collabvnc-server` hosts its own screen, with
  hardware H.264 video on Windows and macOS
- [x] **File transfer**: in both clients and the CLI, as its own module (the Files button); in the desktop app it opens a two-pane window, this computer on the left and the host on the right
- [x] **Multi-session management**: workspaces of connections, shown as live
  tiles
- [x] **API for integrations**: the collaboration protocol, the `collabvnc`
  CLI, and MCP for AI agents
- [x] **Password login**: optional, asked once per connection on every port
- [x] **Commands and terminals** on the host, for logged-in viewers, with an
  audit log
- [x] **AI agents (MCP)** built into the server: commands, files, screen,
  windows, the accessibility tree, processes, services, the registry, power,
  waiting, and asking the people watching; shown in the session while they work
- [x] **Who's using it**: who has used the mouse or keyboard recently, shown
  when you join or when someone starts
- [x] **Browser client**: no install, and it works on phones and tablets
  (touch, on-screen keyboard)
- [x] **Clipboard sync** between viewers and the host
- [x] **Chat, notes and a shared whiteboard**
- [x] **Desktop map and display switching** for multi-monitor hosts
- [x] **Latching modifiers** for hotkeys one finger at a time
- [x] **Themes**, including your own
- [x] **Windows and macOS installers**: client, server or both

### Next

- [ ] Native mobile app (the browser client works on phones and tablets today)
- [ ] HTTPS for the browser client (its connection is plain HTTP today)
- [ ] Code-signed installers
- [ ] AI agent window and accessibility tools on macOS and Linux hosts
- [ ] The "who's using it" time window as an installer option
- [ ] Pause the desktop client's tiles while it shows video

---

Made with ❤️ using Rust, TypeScript, and Tauri