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
    pub pid: u32,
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

/// What [`use_element`] did; `click` when the control can't be worked
/// without the mouse: its rectangle, to click its middle instead.
pub struct Used {
    pub text: String,
    pub click: Option<(i32, i32, i32, i32)>,
    /// The control's rectangle on the desktop, to show where the agent is.
    pub rect: (i32, i32, i32, i32),
}

pub use imp::{elements, list_windows, place_window, use_element, window_action};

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
                pid: {
                    let mut pid = 0u32;
                    unsafe { GetWindowThreadProcessId(h, &mut pid) };
                    pid
                },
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

    /// Move and/or resize a window: x, y, w, h of its visible frame on the
    /// desktop (None keeps that part).
    pub fn place_window(id: i64, x: Option<i32>, y: Option<i32>, w: Option<i32>, h: Option<i32>) -> Result<String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
        let hw = id as HWND;
        if unsafe { IsWindow(hw) } == 0 {
            return Err(anyhow!("there's no window {id} any more; list_windows again"));
        }
        unsafe {
            if IsZoomed(hw) != 0 || IsIconic(hw) != 0 {
                ShowWindow(hw, SW_RESTORE);
            }
        }
        // The frame sits inside the window's rectangle by its invisible
        // resize borders: place the rectangle so the frame lands right.
        let (fx, fy, fw, fh) = frame(hw);
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetWindowRect(hw, &mut r) };
        let (bl, bt) = (fx - r.left, fy - r.top);
        let (bw, bh) = ((r.right - r.left) - fw, (r.bottom - r.top) - fh);
        let (nx, ny) = (x.unwrap_or(fx), y.unwrap_or(fy));
        let (nw, nh) = (w.unwrap_or(fw).max(50), h.unwrap_or(fh).max(30));
        if unsafe { SetWindowPos(hw, 0, nx - bl, ny - bt, nw + bw, nh + bh, SWP_NOZORDER | SWP_NOACTIVATE) } == 0 {
            return Err(anyhow!("Windows wouldn't move \"{}\" (it may run as administrator)", title(hw)));
        }
        Ok(format!("moved \"{}\"", title(hw)))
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

    /// Choose `want` in a drop-down list that has no editable value: a
    /// classic one (Win32, WinForms) by its own messages, as if picked from
    /// the list; any other by opening it and selecting the item.
    unsafe fn pick_in_combo(
        uia: &windows::Win32::UI::Accessibility::IUIAutomation,
        e: &windows::Win32::UI::Accessibility::IUIAutomationElement,
        want: &str,
    ) -> Result<String> {
        use windows::Win32::System::Variant::VARIANT;
        use windows::Win32::UI::Accessibility::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetDlgCtrlID, GetParent, SendMessageW, CBN_SELCHANGE, CB_FINDSTRINGEXACT, CB_SETCURSEL, WM_COMMAND,
        };
        if let Ok(h) = e.CurrentNativeWindowHandle() {
            let h = h.0 as HWND;
            if h != 0 {
                let w: Vec<u16> = want.encode_utf16().chain(std::iter::once(0)).collect();
                let i = SendMessageW(h, CB_FINDSTRINGEXACT, usize::MAX, w.as_ptr() as isize);
                if i >= 0 {
                    SendMessageW(h, CB_SETCURSEL, i as usize, 0);
                    // Tell the program, as a pick from the list would.
                    let id = GetDlgCtrlID(h) as usize & 0xffff;
                    SendMessageW(GetParent(h), WM_COMMAND, id | ((CBN_SELCHANGE as usize) << 16), h);
                    return Ok(format!("chose {want:?}"));
                }
            }
        }
        let ec = e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId).ok();
        if let Some(p) = &ec {
            let _ = p.Expand();
            std::thread::sleep(Duration::from_millis(150));
        }
        let cond = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_ListItemControlTypeId.0))?;
        let items = e.FindAll(TreeScope_Descendants, &cond)?;
        let lower = want.to_lowercase();
        let mut names = Vec::new();
        for i in 0..items.Length()? {
            let Ok(item) = items.GetElement(i) else { continue };
            let name = item.CurrentName().map(|b| b.to_string()).unwrap_or_default();
            if name.trim().to_lowercase() == lower {
                if let Ok(s) = item.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                    s.Select()?;
                } else {
                    item.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?.Invoke()?;
                }
                if let Some(p) = &ec {
                    let _ = p.Collapse();
                }
                return Ok(format!("chose {want:?}"));
            }
            names.push(name);
        }
        if let Some(p) = &ec {
            let _ = p.Collapse();
        }
        if names.is_empty() {
            Err(anyhow!("couldn't find {want:?} in it; click it open and pick it from the screenshot"))
        } else {
            Err(anyhow!("it has no {want:?}; its choices: {}", names.join(", ")))
        }
    }

    /// Work a control without the mouse, through its accessibility
    /// patterns: press, set a value, toggle, select, expand, focus, read.
    pub fn use_element(
        window: Option<i64>,
        query: Option<&str>,
        role_want: Option<&str>,
        index: Option<usize>,
        action: &str,
        value: Option<&str>,
    ) -> Result<super::Used> {
        use super::Used;
        use windows::core::BSTR;
        use windows::Win32::Foundation::HWND as Hwnd;
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
        use windows::Win32::UI::Accessibility::*;

        let q = query.map(str::to_lowercase).filter(|q| !q.is_empty());
        if q.is_none() && role_want.is_none() {
            return Err(anyhow!("say which control: query (part of its name, value or id) and/or role"));
        }
        let h = match window {
            Some(id) => id as HWND,
            None => unsafe { GetForegroundWindow() },
        };
        if h == 0 || unsafe { IsWindow(h) } == 0 {
            return Err(anyhow!("no such window; list_windows for the ids"));
        }
        let wname = title(h);
        struct Cand {
            e: IUIAutomationElement,
            role: &'static str,
            name: String,
            rect: (i32, i32, i32, i32),
            exact: bool,
            offscreen: bool,
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .context("the accessibility service (UI Automation) isn't available")?;
            let root = uia.ElementFromHandle(Hwnd(h as *mut _)).context("reading the window's accessibility tree")?;
            let cache = uia.CreateCacheRequest()?;
            for p in [
                UIA_NamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_AutomationIdPropertyId,
                UIA_IsOffscreenPropertyId,
            ] {
                cache.AddProperty(p)?;
            }
            cache.AddPattern(UIA_ValuePatternId)?;
            let cond = uia.ControlViewCondition()?;
            let all = root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache).context("reading the window's controls")?;
            let mut cands = Vec::new();
            for i in 0..all.Length()? {
                let Ok(e) = all.GetElement(i) else { continue };
                let role = role(e.CachedControlType().map(|t| t.0).unwrap_or(0));
                if role_want.is_some_and(|r| !role.eq_ignore_ascii_case(r)) {
                    continue;
                }
                let name = e.CachedName().map(|b| b.to_string()).unwrap_or_default();
                let mut exact = false;
                if let Some(q) = &q {
                    let value = e
                        .GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        .ok()
                        .and_then(|v| v.CachedValue().ok())
                        .map(|b| b.to_string())
                        .unwrap_or_default()
                        .to_lowercase();
                    let id = e.CachedAutomationId().map(|b| b.to_string()).unwrap_or_default().to_lowercase();
                    let n = name.trim().to_lowercase();
                    exact = n == *q || n.trim_end_matches(['.', ':', '\u{2026}']) == q.as_str() || id == *q;
                    if !(n.contains(q.as_str()) || value.contains(q.as_str()) || id.contains(q.as_str())) {
                        continue;
                    }
                }
                let r = e.CachedBoundingRectangle().unwrap_or_default();
                let offscreen = e.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
                cands.push(Cand { e, role, name, rect: (r.left, r.top, r.right - r.left, r.bottom - r.top), exact, offscreen });
            }
            // Exact names first, then what's on screen; otherwise in tree order.
            cands.sort_by_key(|c| (!c.exact, c.offscreen));
            let pick = match index {
                Some(n) => n
                    .checked_sub(1)
                    .filter(|&i| i < cands.len())
                    .ok_or_else(|| anyhow!("index {} is out of range: {} controls match", n, cands.len()))?,
                None if cands.is_empty() => {
                    return Err(anyhow!("no control in \"{}\" matches; find_elements lists them", crate::clip(&wname, 80)))
                }
                None if cands.len() == 1 || (cands[0].exact && !cands[1].exact) => 0,
                None => {
                    let mut t = format!("{} controls match; pass index (1 = the first) or a fuller query:\n", cands.len());
                    for (i, c) in cands.iter().take(12).enumerate() {
                        t.push_str(&format!(
                            "  {}. {} \"{}\"{}\n",
                            i + 1,
                            c.role,
                            crate::clip(c.name.trim(), 60),
                            if c.offscreen { " (off screen)" } else { "" }
                        ));
                    }
                    return Err(anyhow!("{}", t.trim_end()));
                }
            };
            let c = &cands[pick];
            let e = &c.e;
            let label = format!("{} \"{}\"", c.role, crate::clip(c.name.trim(), 80));
            let done = |t: String| -> Result<Used> { Ok(Used { text: t, click: None, rect: c.rect }) };
            match action {
                "" | "invoke" | "press" | "click" => {
                    if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                        p.Invoke().with_context(|| format!("pressing {label}"))?;
                        return done(format!("pressed {label}"));
                    }
                    if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                        p.Toggle().with_context(|| format!("toggling {label}"))?;
                        let on = p.CurrentToggleState().map(|s| s == ToggleState_On).unwrap_or(false);
                        return done(format!("toggled {label}: now {}", if on { "on" } else { "off" }));
                    }
                    if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                        p.Select().with_context(|| format!("selecting {label}"))?;
                        return done(format!("selected {label}"));
                    }
                    if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
                        let collapsed =
                            p.CurrentExpandCollapseState().map(|s| s == ExpandCollapseState_Collapsed).unwrap_or(true);
                        if collapsed { p.Expand() } else { p.Collapse() }.with_context(|| format!("opening {label}"))?;
                        return done(format!("{} {label}", if collapsed { "expanded" } else { "collapsed" }));
                    }
                    if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
                        if p.DoDefaultAction().is_ok() {
                            return done(format!("did {label}'s default action"));
                        }
                    }
                    if c.offscreen || c.rect.2 <= 0 || c.rect.3 <= 0 {
                        return Err(anyhow!("{label} can't be pressed without the mouse, and it's off screen"));
                    }
                    Ok(Used {
                        text: format!("clicked {label} (it can only be pressed with the mouse)"),
                        click: Some(c.rect),
                        rect: c.rect,
                    })
                }
                "set_value" | "set" => {
                    let v = value.ok_or_else(|| anyhow!("value is required to set"))?;
                    if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
                        if p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false) {
                            return Err(anyhow!("{label} is read-only"));
                        }
                        p.SetValue(&BSTR::from(v)).with_context(|| format!("setting {label}"))?;
                        return done(format!("set {label} to {:?}", crate::clip(v, 80)));
                    }
                    if c.role == "ComboBox" {
                        return pick_in_combo(&uia, e, v).map(|t| Used { text: format!("{t} in {label}"), click: None, rect: c.rect });
                    }
                    if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
                        if p.SetValue(&windows::core::HSTRING::from(v)).is_ok() {
                            return done(format!("set {label} to {:?}", crate::clip(v, 80)));
                        }
                    }
                    Err(anyhow!("{label} doesn't take a value; focus it (action focus) and use type_text"))
                }
                "toggle" => {
                    let p = e
                        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        .map_err(|_| anyhow!("{label} isn't something to toggle"))?;
                    p.Toggle()?;
                    let on = p.CurrentToggleState().map(|s| s == ToggleState_On).unwrap_or(false);
                    done(format!("toggled {label}: now {}", if on { "on" } else { "off" }))
                }
                "select" => {
                    let p = e
                        .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                        .map_err(|_| anyhow!("{label} isn't something to select"))?;
                    p.Select()?;
                    done(format!("selected {label}"))
                }
                "expand" | "collapse" => {
                    let p = e
                        .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                        .map_err(|_| anyhow!("{label} doesn't open or close"))?;
                    if action == "expand" { p.Expand() } else { p.Collapse() }?;
                    done(format!("{}ed {label}", action))
                }
                "focus" => {
                    e.SetFocus().with_context(|| format!("focusing {label}"))?;
                    done(format!("{label} has the keyboard focus"))
                }
                "scroll_into_view" => {
                    let p = e
                        .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
                        .map_err(|_| anyhow!("{label} can't be scrolled to"))?;
                    p.ScrollIntoView()?;
                    done(format!("scrolled {label} into view"))
                }
                "read" => {
                    let mut t = format!("{label} in \"{}\"\n", crate::clip(&wname, 80));
                    if let Ok(v) =
                        e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).and_then(|p| p.CurrentValue())
                    {
                        t.push_str(&format!("value: {}\n", v));
                    }
                    if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                        let on = p.CurrentToggleState().map(|s| s == ToggleState_On).unwrap_or(false);
                        t.push_str(&format!("state: {}\n", if on { "on" } else { "off" }));
                    }
                    if let Ok(text) = e
                        .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                        .and_then(|p| p.DocumentRange())
                        .and_then(|r| r.GetText(200_000))
                    {
                        t.push_str(&format!("text:\n{}\n", text));
                    }
                    if let Ok(h) = e.CurrentHelpText() {
                        if !h.is_empty() {
                            t.push_str(&format!("help: {}\n", h));
                        }
                    }
                    done(t)
                }
                other => Err(anyhow!(
                    "unknown action {other:?}: invoke, set_value, toggle, select, expand, collapse, focus, scroll_into_view or read"
                )),
            }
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
    pub fn place_window(_: i64, _: Option<i32>, _: Option<i32>, _: Option<i32>, _: Option<i32>) -> Result<String> {
        Err(anyhow!("moving windows works {NOT_HERE}"))
    }
    pub fn use_element(
        _: Option<i64>,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<usize>,
        _: &str,
        _: Option<&str>,
    ) -> Result<super::Used> {
        Err(anyhow!("use_element works {NOT_HERE}"))
    }
}
