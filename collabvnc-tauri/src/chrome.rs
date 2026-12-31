//! The window frame.
//!
//! The app draws its own themed title bar on Windows and macOS. On macOS the
//! system one is an overlay over the page (tauri.macos.conf.json), keeping the
//! traffic lights and the native rounded corners. On Windows the window has no
//! decorations at all (tauri.windows.conf.json), which would also cost it the
//! drop shadow and Windows 11's rounded corners; `init` asks the DWM for both
//! back, and `set_window_frame` colours its thin border to match the theme.

/// Restores the frame's shadow and rounded corners on an undecorated window,
/// and gives it sharp taskbar / title icons.
pub fn init(window: &tauri::WebviewWindow) {
    #[cfg(windows)]
    {
        imp::init(window);
        imp::set_icons(window);
        // Moving to a display with other scaling wants other icon sizes.
        let w = window.clone();
        window.on_window_event(move |e| {
            if let tauri::WindowEvent::ScaleFactorChanged { .. } = e {
                imp::set_icons(&w);
            }
        });
    }
    #[cfg(not(windows))]
    let _ = window;
}

/// Colours the window border (`#rrggbb`). Windows 11 only; elsewhere, and on
/// Windows 10, nothing happens.
#[tauri::command]
pub fn set_window_frame(window: tauri::WebviewWindow, color: String) -> Result<(), String> {
    let hex = color.strip_prefix('#').filter(|h| h.len() == 6);
    let rgb = hex
        .and_then(|h| u32::from_str_radix(h, 16).ok())
        .ok_or_else(|| format!("not a #rrggbb colour: {color}"))?;
    #[cfg(windows)]
    imp::set_border(&window, rgb);
    #[cfg(not(windows))]
    let _ = (window, rgb);
    Ok(())
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_BORDER_COLOR,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Controls::MARGINS;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON,
        SM_CXSMICON, WM_SETICON,
    };

    /// The app icon's resource id in the exe (tauri-build embeds icons/icon.ico
    /// under it).
    const APP_ICON_ID: u16 = 32512;

    /// The window's handle, if it's one we draw the title bar for.
    fn hwnd(window: &tauri::WebviewWindow) -> Option<isize> {
        if window.is_decorated().unwrap_or(true) {
            return None;
        }
        window.hwnd().ok().map(|h| h.0 as isize)
    }

    fn set_attribute<T>(hwnd: isize, attribute: i32, value: &T) {
        // Fails harmlessly where the attribute doesn't exist (Windows 10).
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute as u32,
                value as *const T as *const _,
                std::mem::size_of::<T>() as u32,
            );
        }
    }

    pub fn init(window: &tauri::WebviewWindow) {
        let Some(hwnd) = hwnd(window) else { return };
        // A one-pixel sliver of DWM frame is enough for the system to draw the
        // shadow (and, on Windows 11, round the corners); the page covers it.
        let margins = MARGINS { cxLeftWidth: 1, cxRightWidth: 1, cyTopHeight: 1, cyBottomHeight: 1 };
        unsafe {
            DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
        set_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND);
    }

    /// Tauri hands Windows one 256px image for the window's icon, which the
    /// taskbar and title shrink into a blur. Load the exe's own icon at the
    /// sizes this display wants instead, so Windows picks the matching image
    /// out of the .ico.
    pub fn set_icons(window: &tauri::WebviewWindow) {
        let Ok(hwnd) = window.hwnd().map(|h| h.0 as isize) else { return };
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let dpi = GetDpiForWindow(hwnd);
            for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
                let size = GetSystemMetricsForDpi(metric, dpi);
                let icon = LoadImageW(module, APP_ICON_ID as usize as *const u16, IMAGE_ICON, size, size, LR_DEFAULTCOLOR);
                if icon != 0 {
                    SendMessageW(hwnd, WM_SETICON, kind as usize, icon);
                }
            }
        }
    }

    pub fn set_border(window: &tauri::WebviewWindow, rgb: u32) {
        let Some(hwnd) = hwnd(window) else { return };
        // COLORREF is 0x00BBGGRR.
        let colorref = ((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff);
        set_attribute(hwnd, DWMWA_BORDER_COLOR, &colorref);
    }
}
