//! Tauri entry point for CollabVNC on desktop (the app itself is in lib.rs,
//! shared with Android).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    collabvnc_tauri_lib::run();
}
