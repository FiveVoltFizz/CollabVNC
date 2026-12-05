//! What AI agents get, shared by the server's built-in MCP endpoint and the
//! `collabvnc mcp` CLI: the tool list, screenshots scaled to a size models
//! handle well, and key names.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

/// Screenshots are scaled down to fit this, about what vision models are
/// trained on; coordinates an agent gives are mapped back up.
pub const MAX_W: u32 = 1366;
pub const MAX_H: u32 = 768;

/// How an agent should use the tools, sent when it connects.
pub const INSTRUCTIONS: &str = "Tools for one computer shared with CollabVNC. People may be \
watching its screen and chatting. Prefer run_command (PowerShell on Windows, sh elsewhere) for \
anything a command can do: it is fast and exact. Use the screen tools (screenshot, click, \
type_text, key, scroll, drag) for programs with no command line, and to check what's on screen. \
Screen coordinates are pixels of the latest screenshot. Check read_chat when you start and now \
and then: the people watching may be telling you something.";

/// A JPEG of an RGBA/RGBX frame, scaled to fit MAX_W × MAX_H.
#[derive(Clone)]
pub struct Shot {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Screen pixels per screenshot pixel.
    pub scale: f64,
}

pub fn screenshot(rgba: &[u8], w: u32, h: u32) -> Result<Shot> {
    screenshot_of(rgba, w, h, (0, 0, w, h))
}

/// A JPEG of one rectangle (x, y, w, h) of a `w`-wide RGBA/RGBX frame,
/// scaled down to fit MAX_W × MAX_H (never up).
pub fn screenshot_of(rgba: &[u8], w: u32, h: u32, rect: (u32, u32, u32, u32)) -> Result<Shot> {
    let (rx, ry) = (rect.0.min(w), rect.1.min(h));
    let (rw, rh) = (rect.2.min(w - rx), rect.3.min(h - ry));
    if rw == 0 || rh == 0 {
        return Err(anyhow!("no picture yet"));
    }
    let (ow, oh, scale) = fit(rw, rh);
    let rgb = downscale_rect(rgba, w, (rx, ry, rw, rh), ow, oh);
    encode_shot(&rgb, ow, oh, scale)
}

/// The size a `rw` × `rh` picture is scaled to (fitting MAX_W × MAX_H, never
/// up), and the screen pixels per picture pixel.
pub fn fit(rw: u32, rh: u32) -> (u32, u32, f64) {
    let scale = (rw as f64 / MAX_W as f64).max(rh as f64 / MAX_H as f64).max(1.0);
    let (ow, oh) = (((rw as f64) / scale).round().max(1.0) as u32, ((rh as f64) / scale).round().max(1.0) as u32);
    (ow.min(rw), oh.min(rh), scale)
}

/// The JPEG of an `ow` × `oh` RGB picture.
pub fn encode_shot(rgb: &[u8], ow: u32, oh: u32, scale: f64) -> Result<Shot> {
    let mut jpeg = Vec::with_capacity(rgb.len() / 8);
    jpeg_encoder::Encoder::new(&mut jpeg, 80)
        .encode(rgb, ow as u16, oh as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| anyhow!("JPEG: {}", e))?;
    Ok(Shot { jpeg, width: ow, height: oh, scale })
}

/// Box-filter downscale of an `rw` × `rh` RGBX rectangle to `ow` × `oh` RGB
/// (never up), a band of rows at a time, so a caller can read the rows it
/// needs from a shared frame in short pieces rather than copying it all.
pub struct Downscaler {
    rw: u32,
    rh: u32,
    ow: u32,
    oh: u32,
    /// How many input columns each output column averages, left to right
    /// (together, every column once).
    colw: Vec<u32>,
}

impl Downscaler {
    pub fn new(rw: u32, rh: u32, ow: u32, oh: u32) -> Self {
        let (ow, oh) = (ow.clamp(1, rw.max(1)), oh.clamp(1, rh.max(1)));
        let colw = (0..ow).map(|ox| (ox + 1) * rw / ow - ox * rw / ow).collect();
        Self { rw, rh, ow, oh, colw }
    }

    /// The input rows output row `oy` averages.
    fn rows_of(&self, oy: u32) -> (u32, u32) {
        (oy * self.rh / self.oh, (oy + 1) * self.rh / self.oh)
    }

    /// The input rows output rows `oy0..oy1` need: `y0..y1`.
    pub fn src_rows(&self, oy0: u32, oy1: u32) -> (u32, u32) {
        (self.rows_of(oy0).0, self.rows_of(oy1.max(oy0 + 1) - 1).1)
    }

    /// Output rows `oy0..oy1` into `out` (the whole `ow` × `oh` × 3 picture),
    /// from `src`: input rows `src_y0..` of the rectangle, `rw` pixels each,
    /// 4 bytes a pixel.
    pub fn rows(&self, src: &[u8], src_y0: u32, oy0: u32, oy1: u32, out: &mut [u8]) {
        let (ow, row_bytes) = (self.ow as usize, self.rw as usize * 4);
        // The rows an output row covers, added up byte by byte (a plain loop
        // the compiler turns into SIMD), then each output column's few
        // neighbouring pixels of that one sum.
        let mut vsum = vec![0u32; row_bytes];
        for oy in oy0..oy1.min(self.oh) {
            let (y0, y1) = self.rows_of(oy);
            let first = (y0 - src_y0) as usize * row_bytes;
            for (v, &b) in vsum.iter_mut().zip(&src[first..first + row_bytes]) {
                *v = b as u32;
            }
            for y in y0 + 1..y1 {
                let start = (y - src_y0) as usize * row_bytes;
                for (v, &b) in vsum.iter_mut().zip(&src[start..start + row_bytes]) {
                    *v += b as u32;
                }
            }
            let rows = y1 - y0;
            let line = &mut out[oy as usize * ow * 3..(oy as usize + 1) * ow * 3];
            let mut sums = &vsum[..];
            for (o, &n) in line.chunks_exact_mut(3).zip(&self.colw) {
                let (px, rest) = sums.split_at(n as usize * 4);
                let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                for p in px.chunks_exact(4) {
                    r += p[0];
                    g += p[1];
                    b += p[2];
                }
                let n = (n * rows).max(1);
                o[0] = (r / n) as u8;
                o[1] = (g / n) as u8;
                o[2] = (b / n) as u8;
                sums = rest;
            }
        }
    }
}

/// Box-filter RGBX → RGB downscale.
pub fn downscale(src: &[u8], w: u32, h: u32, ow: u32, oh: u32) -> Vec<u8> {
    downscale_rect(src, w, (0, 0, w, h), ow, oh)
}

/// Box-filter RGBX → RGB downscale of one rectangle of a `stride_w`-wide
/// frame (never up: `ow` and `oh` are capped at the rectangle's size).
pub fn downscale_rect(src: &[u8], stride_w: u32, rect: (u32, u32, u32, u32), ow: u32, oh: u32) -> Vec<u8> {
    let (rx, ry, w, h) = rect;
    let ds = Downscaler::new(w, h, ow, oh);
    let mut out = vec![0u8; (ds.ow * ds.oh * 3) as usize];
    if w == 0 || h == 0 {
        return out;
    }
    // The rectangle's rows, packed.
    let row_bytes = w as usize * 4;
    let mut rows = Vec::with_capacity(row_bytes * h as usize);
    for y in 0..h {
        let start = ((ry + y) as usize * stride_w as usize + rx as usize) * 4;
        rows.extend_from_slice(&src[start..start + row_bytes]);
    }
    ds.rows(&rows, 0, 0, ds.oh, &mut out);
    out
}

/// The keysym to type a character.
pub fn char_keysym(c: char) -> u32 {
    match c {
        '\n' => 0xff0d, // Return
        '\t' => 0xff09,
        '\u{8}' => 0xff08,
        c if (c as u32) < 0x100 => c as u32,
        c => 0x0100_0000 + c as u32,
    }
}

/// The keysyms of a combination like "ctrl+shift+esc", in press order.
pub fn combo_keysyms(combo: &str) -> Result<Vec<u32>> {
    combo
        .split('+')
        .map(|k| keysym(k.trim()).ok_or_else(|| anyhow!("unknown key {:?} in {:?}", k, combo)))
        .collect()
}

/// RFB button bit for "left", "middle" or "right".
pub fn button_bit(b: &str) -> Result<u8> {
    Ok(match b {
        "" | "left" => 0x01,
        "middle" => 0x02,
        "right" => 0x04,
        other => return Err(anyhow!("unknown button {:?} (left, right or middle)", other)),
    })
}

/// X11 keysym for a key name or a single character.
pub fn keysym(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "ctrl" | "control" => 0xffe3,
        "shift" => 0xffe1,
        "alt" | "option" => 0xffe9,
        // Windows key / ⌘: Super_L, which the server maps to the OS key.
        "win" | "windows" | "super" | "cmd" | "command" | "meta" => 0xffeb,
        "enter" | "return" => 0xff0d,
        "tab" => 0xff09,
        "esc" | "escape" => 0xff1b,
        "backspace" => 0xff08,
        "delete" | "del" => 0xffff,
        "insert" => 0xff63,
        "home" => 0xff50,
        "end" => 0xff57,
        "pageup" | "page_up" => 0xff55,
        "pagedown" | "page_down" => 0xff56,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "space" => 0x20,
        "printscreen" | "print" => 0xff61,
        "capslock" => 0xffe5,
        _ => {
            if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
                if (1..=24).contains(&n) {
                    return Some(0xffbe + n - 1);
                }
            }
            let mut chars = name.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            let c = c.to_ascii_lowercase();
            if (c as u32) < 0x100 {
                c as u32
            } else {
                0x0100_0000 + c as u32
            }
        }
    })
}

fn schema(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

/// The MCP tools, for `tools/list`.
pub fn tools() -> Value {
    let after = json!({ "type": "boolean", "description": "Return a screenshot after it (default true)." });
    json!([
        {
            "name": "run_command",
            "description": "Run a command on the host and return its output and exit code. PowerShell on Windows, sh elsewhere, unless shell says otherwise. Runs as the user the server runs as; standard input is closed, so nothing interactive.",
            "inputSchema": schema(json!({
                "command": { "type": "string" },
                "shell": { "type": "string", "enum": ["powershell", "pwsh", "cmd", "sh", "bash", "zsh"] },
                "cwd": { "type": "string", "description": "Working folder (default: the user's home)." },
                "timeout_seconds": { "type": "integer", "description": "Stop it after this long (default 120)." }
            }), &["command"])
        },
        {
            "name": "list_directory",
            "description": "List a folder on the host (default: the user's home).",
            "inputSchema": schema(json!({ "path": { "type": "string" } }), &[])
        },
        {
            "name": "read_file",
            "description": "Read a file on the host. Text comes back as text; anything else as a size and a note.",
            "inputSchema": schema(json!({
                "path": { "type": "string" },
                "max_bytes": { "type": "integer", "description": "Refuse files larger than this (default 1000000)." }
            }), &["path"])
        },
        {
            "name": "write_file",
            "description": "Write text to a file on the host, replacing it if it exists. Folders are created.",
            "inputSchema": schema(json!({ "path": { "type": "string" }, "content": { "type": "string" } }), &["path", "content"])
        },
        {
            "name": "read_chat",
            "description": "The latest chat messages from the people sharing this computer.",
            "inputSchema": schema(json!({ "count": { "type": "integer", "description": "How many (default 20)." } }), &[])
        },
        {
            "name": "send_chat",
            "description": "Say something in the session's chat, for the people watching.",
            "inputSchema": schema(json!({ "text": { "type": "string" } }), &["text"])
        },
        {
            "name": "screenshot",
            "description": "See the host's screen. Coordinates for the other screen tools are pixels of this image.",
            "inputSchema": schema(json!({}), &[])
        },
        {
            "name": "click",
            "description": "Click at (x, y) in screenshot pixels.",
            "inputSchema": schema(json!({
                "x": { "type": "number" }, "y": { "type": "number" },
                "button": { "type": "string", "enum": ["left", "right", "middle"] },
                "count": { "type": "integer", "description": "2 for a double-click." },
                "screenshot_after": after
            }), &["x", "y"])
        },
        {
            "name": "move_mouse",
            "description": "Move the pointer to (x, y) in screenshot pixels, e.g. to hover.",
            "inputSchema": schema(json!({ "x": { "type": "number" }, "y": { "type": "number" }, "screenshot_after": after }), &["x", "y"])
        },
        {
            "name": "drag",
            "description": "Press at (x1, y1), move to (x2, y2), let go.",
            "inputSchema": schema(json!({
                "x1": { "type": "number" }, "y1": { "type": "number" },
                "x2": { "type": "number" }, "y2": { "type": "number" },
                "button": { "type": "string", "enum": ["left", "right", "middle"] },
                "screenshot_after": after
            }), &["x1", "y1", "x2", "y2"])
        },
        {
            "name": "scroll",
            "description": "Scroll at (x, y): dy notches down (negative: up), dx right (negative: left).",
            "inputSchema": schema(json!({
                "x": { "type": "number" }, "y": { "type": "number" },
                "dy": { "type": "integer" }, "dx": { "type": "integer" },
                "screenshot_after": after
            }), &["x", "y"])
        },
        {
            "name": "type_text",
            "description": "Type text into whatever has the keyboard focus. A newline presses Enter.",
            "inputSchema": schema(json!({ "text": { "type": "string" }, "screenshot_after": after }), &["text"])
        },
        {
            "name": "key",
            "description": "Press a key or a combination, e.g. \"enter\", \"ctrl+s\", \"alt+tab\", \"win+r\", \"cmd+space\", \"f5\".",
            "inputSchema": schema(json!({ "keys": { "type": "string" }, "screenshot_after": after }), &["keys"])
        },
        {
            "name": "server_info",
            "description": "What this server allows (commands, files, login) and its encryption.",
            "inputSchema": schema(json!({}), &[])
        }
    ])
}

/// How to use the extra tools of the server's own MCP endpoint, added to
/// [`INSTRUCTIONS`] there.
pub const SERVER_INSTRUCTIONS: &str = " To work in a program: list_windows and window (action \
focus) bring it to the front; find_elements gives its buttons, fields and menus by name with \
the coordinates to click, which is more reliable than reading them off a screenshot. After an \
action that takes time (opening a program or a dialog, loading a page), wait_for_screen waits \
until the screen stops changing instead of guessing a delay. zoom shows part of the screen at \
full resolution, to read small text; screenshot with display shows one monitor. For long text, \
set_clipboard with paste is faster and more exact than type_text. When you need a decision \
from the people watching, ask_user asks in the chat and waits for the answer. batch runs \
several steps in one call. Someone else may be using the computer: who_is_using says who has \
used its mouse or keyboard recently (screenshots mention it too); ask them before taking over. \
use_element presses buttons, fills fields, ticks boxes and reads text by name, without the mouse \
(so it works while someone else uses it); it is the most exact way to work a program. Without the \
screen at all: system (what the computer is and how busy; lock, restart), processes (list, start \
a program and get its window, open a file or address, stop one), files (info, copy, move, delete, \
search, replace text), services, registry (Windows), and session (who's here, shared notes).";

fn rect_props() -> Value {
    json!({
        "x": { "type": "number" }, "y": { "type": "number" },
        "width": { "type": "number" }, "height": { "type": "number" }
    })
}

/// The tools of the server's own MCP endpoint: [`tools`], with screenshot
/// taking a display, and the ones only the server can do (it is on the
/// computer: it reads the screen's change stamps, the window list, the
/// accessibility tree and the clipboard directly).
pub fn server_tools() -> Value {
    let after = json!({ "type": "boolean", "description": "Return a screenshot after it (default true)." });
    let mut list = match tools() {
        Value::Array(v) => v,
        _ => unreachable!(),
    };
    for t in list.iter_mut() {
        if t["name"] == "read_file" {
            t["description"] = json!(
                "Read a file on the host. Text comes back as text; start_line and line_count read part of it \
                 (numbered), even of a file over max_bytes; base64: true reads any file as base64."
            );
            t["inputSchema"] = schema(
                json!({
                    "path": { "type": "string" },
                    "max_bytes": { "type": "integer", "description": "Refuse files larger than this (default 1000000)." },
                    "start_line": { "type": "integer", "description": "First line to read (1 = the first)." },
                    "line_count": { "type": "integer", "description": "How many lines (default 200 when start_line is given)." },
                    "base64": { "type": "boolean" }
                }),
                &["path"],
            );
        }
        if t["name"] == "write_file" {
            t["description"] = json!(
                "Write a file on the host, replacing it (append: true adds to the end). Folders are made. \
                 base64: true writes content decoded from base64, for any kind of file."
            );
            t["inputSchema"] = schema(
                json!({
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "append": { "type": "boolean" },
                    "base64": { "type": "boolean" }
                }),
                &["path", "content"],
            );
        }
        if t["name"] == "screenshot" {
            t["description"] = json!(
                "See the host's screen: every display, or one (display: its number). Coordinates \
                 for the other screen tools are pixels of the latest screenshot."
            );
            t["inputSchema"] = schema(
                json!({ "display": { "type": "integer", "description": "One display, by number (1, 2, ...). Default: all of them." } }),
                &[],
            );
        }
    }
    list.extend([
        json!({
            "name": "zoom",
            "description": "Part of the screen at full resolution, to read small text or check detail. x, y, width, height are in pixels of the latest screenshot; the coordinates for clicking stay those of the screenshot.",
            "inputSchema": schema(rect_props(), &["x", "y", "width", "height"])
        }),
        json!({
            "name": "wait_for_screen",
            "description": "Wait until the screen stops changing (until: \"still\", the default), e.g. while a program opens or a page loads, or until it changes (until: \"change\"), e.g. for a dialog to appear. Optionally only inside x, y, width, height (screenshot pixels). A blinking text cursor doesn't count as a change.",
            "inputSchema": schema({
                let mut p = rect_props();
                p["until"] = json!({ "type": "string", "enum": ["still", "change"] });
                p["quiet_ms"] = json!({ "type": "integer", "description": "How long the screen must stay unchanged to count as still (default 700)." });
                p["timeout_seconds"] = json!({ "type": "number", "description": "Give up after this long (default 15, at most 120)." });
                p["screenshot_after"] = after.clone();
                p
            }, &[])
        }),
        json!({
            "name": "list_windows",
            "description": "The open windows, front to back: an id, the title, the program, and where each is in screenshot pixels. Windows only.",
            "inputSchema": schema(json!({}), &[])
        }),
        json!({
            "name": "window",
            "description": "Bring a window to the front (action: focus, the default), or minimize, maximize, restore or close it, or move it (x, y and/or width, height in screenshot pixels). Name it by id from list_windows, or by part of its title. Windows only.",
            "inputSchema": schema(json!({
                "id": { "type": "integer" },
                "title": { "type": "string", "description": "Part of the title, any case." },
                "action": { "type": "string", "enum": ["focus", "minimize", "maximize", "restore", "close", "move"] },
                "x": { "type": "number" }, "y": { "type": "number" },
                "width": { "type": "number" }, "height": { "type": "number" },
                "screenshot_after": after
            }), &[])
        }),
        json!({
            "name": "find_elements",
            "description": "The controls in a window (default: the one in front), from the accessibility tree: buttons, text fields, menu items, links, tabs, list items, with their names, values and the screenshot point to click. Filter by query (part of the name, value or id, any case) and role (e.g. Button, Edit, MenuItem, CheckBox, Hyperlink, TabItem, ListItem). Windows only.",
            "inputSchema": schema(json!({
                "query": { "type": "string" },
                "role": { "type": "string" },
                "window": { "type": "integer", "description": "A window id from list_windows." },
                "limit": { "type": "integer", "description": "At most this many (default 80)." }
            }), &[])
        }),
        json!({
            "name": "use_element",
            "description": "Work a control by name, without the mouse: the one find_elements would list for query (part of its name, value or id) and role, in window (default: the one in front). action invoke (the default: press a button, menu item or link; ticks a box, picks a list item or tab), set_value (type value into a field in one go, or choose it in a drop-down list), toggle, select, expand, collapse, focus, scroll_into_view, or read (its value and all its text, e.g. a document or a log). When several match it lists them: pick one with index. Windows only.",
            "inputSchema": schema(json!({
                "query": { "type": "string" },
                "role": { "type": "string" },
                "window": { "type": "integer", "description": "A window id from list_windows." },
                "index": { "type": "integer", "description": "Which match, 1 = the first, when several do." },
                "action": { "type": "string", "enum": ["invoke", "set_value", "toggle", "select", "expand", "collapse", "focus", "scroll_into_view", "read"] },
                "value": { "type": "string" },
                "screenshot_after": after
            }), &[])
        }),
        json!({
            "name": "session",
            "description": "This CollabVNC session: action info (the default: the people watching, agents working, how much chat and notes), notes (the shared sticky notes), add_note (text; color yellow, mint, sky, rose or violet; x, y in screenshot pixels to put it on the screen there), delete_note (id).",
            "inputSchema": schema(json!({
                "action": { "type": "string", "enum": ["info", "notes", "add_note", "delete_note"] },
                "text": { "type": "string" },
                "color": { "type": "string", "enum": ["yellow", "mint", "sky", "rose", "violet"] },
                "x": { "type": "number" }, "y": { "type": "number" },
                "id": { "type": "string" }
            }), &[])
        }),
        json!({
            "name": "get_clipboard",
            "description": "The text on the host's clipboard.",
            "inputSchema": schema(json!({}), &[])
        }),
        json!({
            "name": "set_clipboard",
            "description": "Put text on the host's clipboard; with paste, also paste it where the keyboard focus is (Ctrl+V, ⌘V on a Mac). Faster and more exact than type_text for anything long.",
            "inputSchema": schema(json!({
                "text": { "type": "string" },
                "paste": { "type": "boolean" },
                "screenshot_after": after
            }), &["text"])
        }),
        json!({
            "name": "ask_user",
            "description": "Ask the people watching a question in the session chat and wait for the first answer. Use it for decisions and anything only they know (which option, a confirmation before something risky).",
            "inputSchema": schema(json!({
                "question": { "type": "string" },
                "choices": { "type": "array", "items": { "type": "string" }, "description": "Answers to offer, shown numbered." },
                "timeout_seconds": { "type": "number", "description": "Give up after this long (default 300, at most 1800)." }
            }), &["question"])
        }),
        json!({
            "name": "who_is_using",
            "description": "Who has used this computer's mouse or keyboard recently (people watching, someone at the computer itself, other agents), so you can check with them before taking over.",
            "inputSchema": schema(json!({}), &[])
        }),
        json!({
            "name": "batch",
            "description": "Run several tools in order, stopping at the first that fails, with one screenshot at the end. Each step is {\"tool\": name, \"arguments\": {...}}. Saves a round trip per step, e.g. click a field, type, press Tab, type, press Enter.",
            "inputSchema": schema(json!({
                "steps": { "type": "array", "items": { "type": "object", "properties": {
                    "tool": { "type": "string" }, "arguments": { "type": "object" }
                }, "required": ["tool"] } },
                "screenshot_after": after
            }), &["steps"])
        }),
    ]);
    Value::Array(list)
}

/// A text content block, cut to a size agents cope with.
pub fn text(s: impl Into<String>) -> Value {
    const MAX_TEXT: usize = 100_000;
    let mut s: String = s.into();
    if s.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("\n... (cut off)");
    }
    json!({ "type": "text", "text": s })
}

/// The result text of a finished command.
pub fn command_report(code: Option<i32>, error: Option<&str>, out: &str, err: &str) -> String {
    let mut t = match (code, error) {
        (Some(c), _) => format!("exit code {}\n", c),
        (None, Some(e)) => format!("no exit code: {}\n", e),
        (None, None) => "no exit code\n".to_string(),
    };
    if !out.is_empty() {
        t.push_str("--- stdout ---\n");
        t.push_str(out);
        if !out.ends_with('\n') {
            t.push('\n');
        }
    }
    if !err.is_empty() {
        t.push_str("--- stderr ---\n");
        t.push_str(err);
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_map_to_keysyms() {
        assert_eq!(keysym("ctrl"), Some(0xffe3));
        assert_eq!(keysym("F5"), Some(0xffc2));
        assert_eq!(keysym("C"), Some(b'c' as u32));
        assert_eq!(keysym("é"), Some(0xe9));
        assert_eq!(keysym("nonsense"), None);
        assert_eq!(combo_keysyms("ctrl+shift+esc").unwrap(), vec![0xffe3, 0xffe1, 0xff1b]);
    }

    #[test]
    fn downscaling_averages_blocks() {
        let src = [0, 0, 0, 0, 255, 255, 255, 0];
        assert_eq!(downscale(&src, 2, 1, 1, 1), vec![127, 127, 127]);
    }

    #[test]
    fn a_big_screen_is_scaled_to_fit() {
        let px = vec![0u8; 2732 * 1536 * 4];
        let s = screenshot(&px, 2732, 1536).unwrap();
        assert_eq!((s.width, s.height), (1366, 768));
        assert!((s.scale - 2.0).abs() < 1e-9);
    }

    #[test]
    fn a_rectangle_is_cut_out_before_scaling() {
        // 4x1: black, black, white, white. The right half alone is white.
        let mut px = vec![0u8; 4 * 4];
        for i in 8..16 {
            px[i] = 255;
        }
        assert_eq!(downscale_rect(&px, 4, (2, 0, 2, 1), 1, 1), vec![255, 255, 255]);
        let s = screenshot_of(&vec![0u8; 3000 * 1000 * 4], 3000, 1000, (1000, 0, 1000, 500)).unwrap();
        assert_eq!((s.width, s.height, s.scale), (1000, 500, 1.0));
        assert!(screenshot_of(&px, 4, 1, (9, 0, 2, 1)).is_err());
    }

    /// The box filter as it was: every output pixel averages its own box.
    fn reference(src: &[u8], stride_w: u32, rect: (u32, u32, u32, u32), ow: u32, oh: u32) -> Vec<u8> {
        let (rx, ry, w, h) = rect;
        let mut out = vec![0u8; (ow * oh * 3) as usize];
        for oy in 0..oh {
            let (y0, y1) = (oy * h / oh, ((oy + 1) * h / oh).max(oy * h / oh + 1).min(h));
            for ox in 0..ow {
                let (x0, x1) = (ox * w / ow, ((ox + 1) * w / ow).max(ox * w / ow + 1).min(w));
                let (mut sum, mut n) = ([0u32; 3], 0u32);
                for y in y0..y1 {
                    for x in x0..x1 {
                        let i = (((ry + y) * stride_w + rx + x) * 4) as usize;
                        for k in 0..3 {
                            sum[k] += src[i + k] as u32;
                        }
                        n += 1;
                    }
                }
                for k in 0..3 {
                    out[((oy * ow + ox) * 3) as usize + k] = (sum[k] / n.max(1)) as u8;
                }
            }
        }
        out
    }

    #[test]
    fn the_fast_downscale_matches_the_box_filter() {
        // Pseudo-random pixels, odd sizes, odd ratios.
        let (w, h) = (1001u32, 677u32);
        let mut seed = 12345u32;
        let px: Vec<u8> = (0..w * h * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (seed >> 16) as u8
            })
            .collect();
        for &(rect, ow, oh) in &[
            ((0, 0, w, h), 333, 226),
            ((17, 9, 640, 480), 213, 160),
            ((500, 300, 501, 377), 501, 377),
            ((3, 4, 99, 7), 50, 3),
        ] {
            assert_eq!(downscale_rect(&px, w, rect, ow, oh), reference(&px, w, rect, ow, oh), "{:?}", rect);
        }
    }

    /// cargo test --release -p collabvnc-vnc timing -- --ignored --nocapture
    #[test]
    #[ignore]
    fn timing_of_a_4k_screenshot() {
        let (w, h) = (4000u32, 2560u32);
        let px: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let (ow, oh, scale) = fit(w, h);
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let copy = px.clone();
            let t_copy = t.elapsed();
            let t = std::time::Instant::now();
            let ds = Downscaler::new(w, h, ow, oh);
            let mut rgb = vec![0u8; (ow * oh * 3) as usize];
            ds.rows(&copy, 0, 0, oh, &mut rgb);
            let t_scale = t.elapsed();
            let t = std::time::Instant::now();
            let shot = encode_shot(&rgb, ow, oh, scale).unwrap();
            let t_jpeg = t.elapsed();
            let t = std::time::Instant::now();
            let _ = reference(&copy, w, (0, 0, w, h), ow, oh);
            let t_ref = t.elapsed();
            println!(
                "copy {:?}  downscale {:?} (old {:?})  jpeg {:?} ({} KB)",
                t_copy, t_scale, t_ref, t_jpeg, shot.jpeg.len() / 1024
            );
        }
    }

    #[test]
    fn a_picture_made_in_bands_is_the_same() {
        let (w, h) = (300u32, 200u32);
        let px: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let (ow, oh) = (97, 61);
        let whole = downscale_rect(&px, w, (0, 0, w, h), ow, oh);
        let ds = Downscaler::new(w, h, ow, oh);
        let mut out = vec![0u8; (ow * oh * 3) as usize];
        let mut oy = 0;
        while oy < oh {
            let oy1 = (oy + 8).min(oh);
            let (y0, y1) = ds.src_rows(oy, oy1);
            let band = &px[(y0 * w * 4) as usize..(y1 * w * 4) as usize];
            ds.rows(band, y0, oy, oy1, &mut out);
            oy = oy1;
        }
        assert_eq!(out, whole);
    }

    #[test]
    fn the_server_lists_its_own_tools_too() {
        let names: Vec<String> = server_tools().as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
        for want in ["screenshot", "zoom", "wait_for_screen", "find_elements", "batch", "ask_user"] {
            assert!(names.iter().any(|n| n == want), "{want}");
        }
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "a tool is listed twice");
    }
}
