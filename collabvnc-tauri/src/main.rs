//! Tauri entry point for CollabVNC

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use collabvnc_tauri::chrome;
use collabvnc_tauri::commands::*;
use collabvnc_vnc::{SharedFramebuffer, TileQueue};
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

fn main() {
    let context = tauri::generate_context!();
    let mut builder = tauri::Builder::default();
    // A macOS app needs a real menu bar — and specifically an Edit menu. Without
    // one, Cmd+C / Cmd+V / Cmd+X / Cmd+A do nothing in text fields (chat, notes,
    // the connection form), because on macOS those shortcuts are menu items,
    // not something the web view handles itself. `os_default` is the standard
    // App / File / Edit / View / Window set with native items. It's selected with
    // `cfg!` rather than `#[cfg]` so this still type-checks on Windows, which
    // keeps its menu-less window.
    //
    // The remote canvas still receives Cmd shortcuts: the web view offers a key
    // equivalent to the page first, and the canvas key handler preventDefaults
    // everything it forwards, so the menu only acts when nothing on the page
    // claimed the key (i.e. in text fields).
    if cfg!(target_os = "macos") {
        builder = builder.menu(tauri::Menu::os_default(&context.package_info().name));
    }
    builder
        .setup(|app| {
            let state = AppState::new();
            if let Some(dir) = tauri::api::path::app_data_dir(&app.config()) {
                let _ = std::fs::create_dir_all(&dir);
                *state.data_dir.lock().unwrap() = Some(dir);
            }
            app.manage(state);
            if let Some(window) = app.get_window("main") {
                chrome::init(&window);
            }
            Ok(())
        })
        // Binary frame transport, one endpoint for all sessions:
        //   https://frame.localhost/poll?sid=N&last=M   (Windows)
        //   frame://localhost/poll?sid=N&last=M         (macOS/Linux)
        // Response: header + raw RGBA bytes — no JSON, no base64.
        .register_uri_scheme_protocol("frame", |app, request| {
            let uri = request.uri();
            let sid = query_u32(uri, "sid");
            let last = query_u32(uri, "last");

            let state: tauri::State<AppState> = app.state();
            // `/tiles` → drain the compressed-tile queue (browser-side decode).
            // Anything else → the raw-RGBA framebuffer region.
            let body = if uri.contains("/tiles") {
                state.tiles(sid).and_then(|q| build_tiles_response(&q))
            } else {
                state
                    .framebuffer(sid)
                    .and_then(|fb| build_frame_response(&fb, last))
            };

            match body {
                Some(body) => tauri::http::ResponseBuilder::new()
                    .status(200)
                    .mimetype("application/octet-stream")
                    .header("Access-Control-Allow-Origin", "*")
                    .header("Cache-Control", "no-store")
                    .body(body),
                None => tauri::http::ResponseBuilder::new()
                    .status(204)
                    .header("Access-Control-Allow-Origin", "*")
                    .body(Vec::new()),
            }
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
            collabvnc_tauri::audio_bridge::audio_open,
            collabvnc_tauri::audio_bridge::audio_send,
            collabvnc_tauri::audio_bridge::audio_close,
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
            term_open,
            term_input,
            term_resize,
            term_close,
        ])
        .run(context)
        .expect("error while running tauri application");
}
