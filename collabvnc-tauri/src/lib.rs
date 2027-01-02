//! CollabVNC Tauri backend
//!
//! This module provides the Tauri backend for the CollabVNC application: the
//! same app on desktop and on Android.

pub mod audio_bridge;
pub mod chrome;
pub mod clipboard;
pub mod collab;
pub mod commands;
pub mod types;

pub use commands::AppState;

use crate::commands::*;
use collabvnc_vnc::{SharedFramebuffer, TileQueue};
use tauri::http::Response;
use tauri::Manager;

/// Binary frame header, little-endian, 20 bytes:
/// u32 frame_number | u16 x | u16 y | u16 w | u16 h |
/// u16 fb_width | u16 fb_height | u16 flags (bit0 = full frame) | u16 reserved
fn build_frame_response(fb: &SharedFramebuffer, last: u32) -> Option<Vec<u8>> {
    let mut st = fb.state.lock().unwrap();

    if st.frame_number == 0 {
        return None;
    }
    let cur = st.frame_number as u32;
    if cur == last {
        return None; // nothing new
    }

    // Send the full frame when the client is out of sync (first fetch,
    // reconnect, or missed consume); otherwise just the dirty region.
    let full = last == 0 || (st.last_consumed as u32) != last || st.dirty.is_none();
    let (x, y, w, h) = if full {
        (0u16, 0u16, st.width, st.height)
    } else {
        let d = st.dirty.unwrap();
        let x = d.x.min(st.width);
        let y = d.y.min(st.height);
        let w = d.w.min(st.width - x);
        let h = d.h.min(st.height - y);
        (x, y, w, h)
    };

    if w == 0 || h == 0 {
        return None;
    }

    let stride = st.width as usize * 4;
    let row_bytes = w as usize * 4;
    let mut body = Vec::with_capacity(20 + row_bytes * h as usize);
    body.extend_from_slice(&cur.to_le_bytes());
    body.extend_from_slice(&x.to_le_bytes());
    body.extend_from_slice(&y.to_le_bytes());
    body.extend_from_slice(&w.to_le_bytes());
    body.extend_from_slice(&h.to_le_bytes());
    body.extend_from_slice(&st.width.to_le_bytes());
    body.extend_from_slice(&st.height.to_le_bytes());
    body.extend_from_slice(&(full as u16).to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());

    for row in y as usize..(y as usize + h as usize) {
        let start = row * stride + x as usize * 4;
        let end = start + row_bytes;
        if end <= st.pixels.len() {
            body.extend_from_slice(&st.pixels[start..end]);
        } else {
            body.extend_from_slice(&vec![0u8; row_bytes]);
        }
    }

    st.last_consumed = st.frame_number;
    st.dirty = None;
    Some(body)
}

/// Drain the compressed-tile queue into a binary batch for the webview decoder:
///   [u32 count] then per tile: [u8 kind][u16 x][u16 y][u16 w][u16 h][u32 len][data]
/// All little-endian. Returns None (→ 204) when nothing is pending.
fn build_tiles_response(queue: &TileQueue) -> Option<Vec<u8>> {
    let tiles = {
        let mut q = queue.lock().unwrap();
        if q.is_empty() {
            return None;
        }
        std::mem::take(&mut *q)
    };

    let mut out = Vec::with_capacity(4 + tiles.len() * 16);
    out.extend_from_slice(&(tiles.len() as u32).to_le_bytes());
    for t in &tiles {
        out.push(t.kind);
        out.extend_from_slice(&t.x.to_le_bytes());
        out.extend_from_slice(&t.y.to_le_bytes());
        out.extend_from_slice(&t.w.to_le_bytes());
        out.extend_from_slice(&t.h.to_le_bytes());
        out.extend_from_slice(&(t.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&t.data);
    }
    Some(out)
}

/// Parse a u32 query parameter from a URI string.
fn query_u32(uri: &str, key: &str) -> u32 {
    let pat = format!("{}=", key);
    uri.split(&['?', '&'][..])
        .find_map(|kv| kv.strip_prefix(pat.as_str()))
        .and_then(|v| v.split(&['&', '#'][..]).next().unwrap_or("").parse().ok())
        .unwrap_or(0)
}

/// The app, for desktop (`main.rs`) and for Android, where this is what the
/// Java side starts.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // On macOS Tauri gives the app the standard App / File / Edit / View /
    // Window menu by itself. It has to have one: without an Edit menu,
    // Cmd+C / Cmd+V / Cmd+X / Cmd+A do nothing in text fields (chat, notes,
    // the connection form), as on macOS those shortcuts are menu items. The
    // remote canvas still gets Cmd shortcuts: the page is offered a key first,
    // and the canvas preventDefaults everything it forwards.
    let builder = tauri::Builder::default();
    // Android: the clipboard, the camera for pairing QR codes, and
    // collabvnc:// links (a QR code scanned with the phone's own camera).
    #[cfg(mobile)]
    let builder = builder
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_barcode_scanner::init())
        .plugin(tauri_plugin_deep_link::init());
    builder
        .setup(|app| {
            crate::clipboard::attach(app.handle());
            let dir = app.path().app_data_dir().ok();
            if let Some(dir) = &dir {
                let _ = std::fs::create_dir_all(dir);
            }
            let state = AppState::new(dir);
            #[cfg(mobile)]
            if let Ok(dir) = app.path().download_dir() {
                let _ = std::fs::create_dir_all(&dir);
                let _ = crate::commands::PHONE_DOWNLOADS.set(dir);
            }
            // The Clipboard panel follows the history.
            #[cfg(desktop)]
            {
                let mut changes = state.clipboard.engine.history.changes();
                let app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    while changes.changed().await.is_ok() {
                        let _ = tauri::Emitter::emit(&app, "clipboard-history", ());
                        // Several at once, shown once.
                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    }
                });
            }
            app.manage(state);
            if let Some(window) = app.get_webview_window("main") {
                chrome::init(&window);
            }
            Ok(())
        })
        // Binary frame transport, one endpoint for all sessions:
        //   https://frame.localhost/poll?sid=N&last=M   (Windows)
        //   http://frame.localhost/poll?sid=N&last=M    (Android)
        //   frame://localhost/poll?sid=N&last=M         (macOS/Linux)
        // Response: header + raw RGBA bytes — no JSON, no base64.
        .register_uri_scheme_protocol("frame", |ctx, request| {
            let uri = request.uri().to_string();
            let sid = query_u32(&uri, "sid");
            let last = query_u32(&uri, "last");

            let state: tauri::State<AppState> = ctx.app_handle().state();
            // `/tiles` → drain the compressed-tile queue (browser-side decode).
            // Anything else → the raw-RGBA framebuffer region.
            let body = if uri.contains("/tiles") {
                state.tiles(sid).and_then(|q| build_tiles_response(&q))
            } else {
                state
                    .framebuffer(sid)
                    .and_then(|fb| build_frame_response(&fb, last))
            };

            let r = Response::builder()
                .header("Access-Control-Allow-Origin", "*")
                .header("Cache-Control", "no-store");
            match body {
                Some(body) => r.status(200).header("Content-Type", "application/octet-stream").body(body),
                None => r.status(204).body(Vec::new()),
            }
            .unwrap_or_else(|_| Response::new(Vec::new()))
        })
        .invoke_handler(tauri::generate_handler![
            app_version,
            account_name,
            list_themes,
            open_themes_dir,
            chrome::set_window_frame,
            connect_vnc,
            disconnect_vnc,
            poll_sessions,
            collab_status,
            send_input,
            send_key,
            who_is_using,
            set_tiles_paused,
            clip_here,
            clip_media,
            clip_stop,
            clip_history,
            clip_again,
            clip_forget,
            ping,
            list_workspaces,
            save_workspaces,
            list_notes,
            save_note,
            delete_note,
            list_monitors,
            select_monitor,
            video_settings,
            set_video_preset,
            mcp_state,
            set_mcp,
            ft_list_local,
            ft_upload_local,
            crate::audio_bridge::audio_open,
            crate::audio_bridge::audio_send,
            crate::audio_bridge::audio_close,
            list_chat,
            send_chat,
            list_strokes,
            add_stroke,
            clear_strokes,
            ft_list_remote,
            ft_download,
            ft_upload,
            ft_status,
            ft_cancel,
            forget_server_identity,
            pin_server_identity,
            discover_servers,
            term_open,
            term_input,
            term_resize,
            term_close,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
