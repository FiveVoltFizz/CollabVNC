//! What an AI agent can ask about the host's desktop beyond its pixels: the
//! open windows (and bringing one to the front), and the controls inside one
//! from the accessibility tree. Windows only for now; elsewhere every call
//! says so. Nothing here runs unless an agent asks, so none of it touches
//! capture or the streams.

/// One top-level window. `rect` is x, y, width, height on the virtual desktop.
pub struct WinInfo {
    pub id: i64,
    pub title: String,
    pub exe: String,
    pub rect: (i32, i32, i32, i32),
    pub minimized: bool,
    pub maximized: bool,
    pub foreground: bool,
}

/// One control from the accessibility tree. `rect` as in [`WinInfo`].
pub struct Element {
    pub role: &'static str,
    pub name: String,
    pub value: String,
    pub auto_id: String,
    pub rect: (i32, i32, i32, i32),
    pub enabled: bool,
    pub focused: bool,
}

pub use imp::{elements, list_windows, window_action};

#[cfg(windows)]
mod imp {
    use super::{Element, WinInfo};
    use anyhow::{anyhow, Context, Result};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
    use windows_sys::Win32::System::Threading::{
        AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_MENU,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        IsZoomed, PeekMessageW, PostMessageW, SetForegroundWindow, ShowWindow, GWL_EXSTYLE, GW_OWNER, MSG,
        PM_NOREMOVE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WM_CLOSE, WS_EX_TOOLWINDOW,
    };

    fn title(h: HWND) -> String {
        unsafe {
            let n = GetWindowTextLengthW(h);
            if n <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; n as usize + 1];
            let got = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
            String::from_utf16_lossy(&buf[..got.max(0) as usize])
        }
    }

    fn exe_of(h: HWND) -> String {
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, &mut pid);
            let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if p == 0 {
                return format!("process {pid}");
            }
            let mut path = [0u16; 512];
            let mut len = path.len() as u32;
            let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len) != 0;
            CloseHandle(p);
            if !ok {
                return format!("process {pid}");
            }
            let full = String::from_utf16_lossy(&path[..len as usize]);
            full.rsplit('\\').next().unwrap_or(&full).to_string()
        }
    }

    /// The window's visible frame (without the invisible resize borders).
    fn frame(h: HWND) -> (i32, i32, i32, i32) {
        unsafe {
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS as u32, (&mut r as *mut RECT).cast(), std::mem::size_of::<RECT>() as u32) != 0 {
                GetWindowRect(h, &mut r);
            }
            (r.left, r.top, r.right - r.left, r.bottom - r.top)
        }
    }

    /// A window someone would call a window: visible, titled, not a tool
    /// palette, not owned by another, and not a hidden ("cloaked") app frame.
    fn is_app_window(h: HWND) -> bool {
        unsafe {
            if IsWindowVisible(h) == 0 || GetWindowTextLengthW(h) == 0 || GetWindow(h, GW_OWNER) != 0 {
                return false;
            }
            if GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0 {
                return false;
            }
            let mut cloaked = 0u32;
            DwmGetWindowAttribute(h, DWMWA_CLOAKED as u32, (&mut cloaked as *mut u32).cast(), 4);
            cloaked == 0
        }
    }

    unsafe extern "system" fn collect(h: HWND, lp: LPARAM) -> i32 {
        let list = &mut *(lp as *mut Vec<HWND>);
        if is_app_window(h) {
            list.push(h);
        }
        1
    }

    /// Open windows, front to back.
    pub fn list_windows() -> Result<Vec<WinInfo>> {
        let mut hs: Vec<HWND> = Vec::new();
        unsafe { EnumWindows(Some(collect), &mut hs as *mut Vec<HWND> as LPARAM) };
        let fg = unsafe { GetForegroundWindow() };
        Ok(hs
            .into_iter()
            .map(|h| WinInfo {
                id: h as i64,
                title: title(h),
                exe: exe_of(h),
                rect: frame(h),
                minimized: unsafe { IsIconic(h) } != 0,
                maximized: unsafe { IsZoomed(h) } != 0,
                foreground: h == fg,
            })
            .collect())
    }

    fn alt_tap() {
        unsafe {
            let mut keys: [INPUT; 2] = std::mem::zeroed();
            for (i, k) in keys.iter_mut().enumerate() {
                k.r#type = INPUT_KEYBOARD;
                k.Anonymous.ki = KEYBDINPUT {
                    wVk: VK_MENU,
                    wScan: 0,
                    dwFlags: if i == 0 { 0 } else { KEYEVENTF_KEYUP },
                    time: 0,
                    dwExtraInfo: 0,
                };
            }
            SendInput(2, keys.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// Windows only lets the program the user is using take the foreground,
    /// so: join the input of the window in front first, and if that isn't
    /// enough, tap Alt (which lifts the lock) and try again.
    fn focus(h: HWND) -> bool {
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            // AttachThreadInput needs this thread to have a message queue.
            let mut msg: MSG = std::mem::zeroed();
            PeekMessageW(&mut msg, 0, 0, 0, PM_NOREMOVE);
            let fg = GetForegroundWindow();
            let me = GetCurrentThreadId();
            let theirs = if fg != 0 { GetWindowThreadProcessId(fg, std::ptr::null_mut()) } else { 0 };
            let attached = theirs != 0 && theirs != me && AttachThreadInput(me, theirs, 1) != 0;
            BringWindowToTop(h);
            SetForegroundWindow(h);
            if attached {
                AttachThreadInput(me, theirs, 0);
            }
            if GetForegroundWindow() == h {
                return true;
            }
            alt_tap();
            SetForegroundWindow(h);
            let until = Instant::now() + Duration::from_millis(300);
            while Instant::now() < until {
                if GetForegroundWindow() == h {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        }
    }

    pub fn window_action(id: i64, action: &str) -> Result<String> {
        let h = id as HWND;
        if unsafe { IsWindow(h) } == 0 {
            return Err(anyhow!("there's no window {id} any more; list_windows again"));
        }
        let name = title(h);
        unsafe {
            match action {
                "" | "focus" => {
                    if focus(h) {
                        Ok(format!("\"{name}\" is in front"))
                    } else {
                        Err(anyhow!("Windows wouldn't bring \"{name}\" to the front; click on it instead"))
                    }
                }
                "minimize" => {
                    ShowWindow(h, SW_MINIMIZE);
                    Ok(format!("minimized \"{name}\""))
                }
                "maximize" => {
                    ShowWindow(h, SW_MAXIMIZE);
                    focus(h);
                    Ok(format!("maximized \"{name}\""))
                }
                "restore" => {
                    ShowWindow(h, SW_RESTORE);
                    focus(h);
                    Ok(format!("restored \"{name}\""))
                }
                "close" => {
                    PostMessageW(h, WM_CLOSE, 0, 0);
                    Ok(format!("asked \"{name}\" to close (it may ask to save first)"))
                }
                other => Err(anyhow!("unknown action {other:?}: focus, minimize, maximize, restore or close")),
            }
        }
    }

    fn role(id: i32) -> &'static str {
        const NAMES: [&str; 41] = [
            "Button", "Calendar", "CheckBox", "ComboBox", "Edit", "Hyperlink", "Image", "ListItem", "List",
            "Menu", "MenuBar", "MenuItem", "ProgressBar", "RadioButton", "ScrollBar", "Slider", "Spinner",
            "StatusBar", "Tab", "TabItem", "Text", "ToolBar", "ToolTip", "Tree", "TreeItem", "Custom", "Group",
            "Thumb", "DataGrid", "DataItem", "Document", "SplitButton", "Window", "Pane", "Header",
            "HeaderItem", "Table", "TitleBar", "Separator", "SemanticZoom", "AppBar",
        ];
        id.checked_sub(50000).and_then(|i| NAMES.get(i as usize).copied()).unwrap_or("Other")
    }

    /// The controls of a window (the one in front by default), and its title.
    pub fn elements(window: Option<i64>) -> Result<(String, Vec<Element>)> {
        use windows::Win32::Foundation::HWND as Hwnd;
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
        use windows::Win32::UI::Accessibility::*;

        let h = match window {
            Some(id) => id as HWND,
            None => unsafe { GetForegroundWindow() },
        };
        if h == 0 || unsafe { IsWindow(h) } == 0 {
            return Err(anyhow!("no such window; list_windows for the ids"));
        }
        let name = title(h);
        unsafe {
            // Already initialised on this thread is fine; so is the other mode.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .context("the accessibility service (UI Automation) isn't available")?;
            let root = uia.ElementFromHandle(Hwnd(h as *mut _)).context("reading the window's accessibility tree")?;
            let cache = uia.CreateCacheRequest()?;
            for p in [
                UIA_NamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_AutomationIdPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_HasKeyboardFocusPropertyId,
            ] {
                cache.AddProperty(p)?;
            }
            cache.AddPattern(UIA_ValuePatternId)?;
            let cond = uia.ControlViewCondition()?;
            let all = root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache).context("reading the window's controls")?;
            let n = all.Length()?;
            let mut out = Vec::with_capacity(n.max(0) as usize);
            for i in 0..n {
                let Ok(e) = all.GetElement(i) else { continue };
                if e.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
                    continue;
                }
                let r = e.CachedBoundingRectangle().unwrap_or_default();
                if r.right <= r.left || r.bottom <= r.top {
                    continue;
                }
                let value = e
                    .GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok()
                    .and_then(|v| v.CachedValue().ok())
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                out.push(Element {
                    role: role(e.CachedControlType().map(|t| t.0).unwrap_or(0)),
                    name: e.CachedName().map(|b| b.to_string()).unwrap_or_default(),
                    value,
                    auto_id: e.CachedAutomationId().map(|b| b.to_string()).unwrap_or_default(),
                    rect: (r.left, r.top, r.right - r.left, r.bottom - r.top),
                    enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true),
                    focused: e.CachedHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false),
                });
            }
            Ok((name, out))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Element, WinInfo};
    use anyhow::{anyhow, Result};

    const NOT_HERE: &str = "only on a Windows host so far; use screenshot and click here";

    pub fn list_windows() -> Result<Vec<WinInfo>> {
        Err(anyhow!("listing windows works {NOT_HERE}"))
    }
    pub fn window_action(_id: i64, _action: &str) -> Result<String> {
        Err(anyhow!("window works {NOT_HERE}"))
    }
    pub fn elements(_window: Option<i64>) -> Result<(String, Vec<Element>)> {
        Err(anyhow!("find_elements works {NOT_HERE}"))
    }
}
