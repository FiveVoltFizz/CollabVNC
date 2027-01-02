//! The system clipboard itself.

use std::path::PathBuf;

/// What's on the clipboard. Only the most useful of what a program put there:
/// files before text (macOS adds their names as text), text before a picture
/// (office programs add a picture of copied text).
pub enum Read {
    Files(Vec<PathBuf>),
    Text(String),
    Picture { w: usize, h: usize, rgba: Vec<u8> },
    /// Empty, or something we don't copy.
    Nothing,
}

/// Another program has the clipboard open: try again.
pub struct Busy;

pub trait Os {
    /// A number that changes whenever the clipboard does; None where the
    /// system has none, and then the contents have to be compared.
    fn seq(&mut self) -> Option<u64>;
    fn read(&mut self, pictures: bool) -> Result<Read, Busy>;
    /// The program that copied it asks for it not to be kept (a password).
    fn private(&mut self) -> bool;
    fn set_text(&mut self, text: &str) -> Result<(), String>;
    fn set_files(&mut self, paths: &[PathBuf]) -> Result<(), String>;
    fn set_picture(&mut self, w: usize, h: usize, rgba: &[u8]) -> Result<(), String>;
}

pub struct System(arboard::Clipboard);

impl System {
    pub fn new() -> Result<Self, String> {
        arboard::Clipboard::new().map(System).map_err(|e| e.to_string())
    }
}

/// Ok(None): there's none of it there.
fn found<T>(r: Result<T, arboard::Error>) -> Result<Option<T>, Busy> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(arboard::Error::ClipboardOccupied) => Err(Busy),
        Err(_) => Ok(None),
    }
}

impl Os for System {
    fn seq(&mut self) -> Option<u64> {
        #[cfg(target_os = "macos")]
        return Some(objc2_app_kit::NSPasteboard::generalPasteboard().changeCount() as u64);
        #[cfg(windows)]
        return match unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() } {
            0 => None, // no access to this desktop's clipboard
            n => Some(n as u64),
        };
        #[cfg(not(any(target_os = "macos", windows)))]
        None
    }

    fn read(&mut self, pictures: bool) -> Result<Read, Busy> {
        if let Some(f) = found(self.0.get().file_list())? {
            if !f.is_empty() {
                return Ok(Read::Files(f));
            }
        }
        if let Some(t) = found(self.0.get_text())? {
            if !t.is_empty() {
                return Ok(Read::Text(t));
            }
        }
        if pictures {
            if let Some(i) = found(self.0.get_image())? {
                return Ok(Read::Picture { w: i.width, h: i.height, rgba: i.bytes.into_owned() });
            }
        }
        Ok(Read::Nothing)
    }

    fn private(&mut self) -> bool {
        // See nspasteboard.org.
        #[cfg(target_os = "macos")]
        return objc2_app_kit::NSPasteboard::generalPasteboard().types().is_some_and(|types| {
            types.iter().any(|t| {
                ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType", "com.agilebits.onepassword"]
                    .contains(&t.to_string().as_str())
            })
        });
        #[cfg(windows)]
        return [
            "ExcludeClipboardContentFromMonitorProcessing",
            "CanIncludeInClipboardHistory", // only ever there to say no
            "Clipboard Viewer Ignore",
        ]
        .iter()
        .any(|name| {
            use windows_sys::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
            let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
            unsafe { IsClipboardFormatAvailable(RegisterClipboardFormatW(wide.as_ptr())) != 0 }
        });
        // KDE's password managers' mark isn't reachable through arboard.
        #[cfg(not(any(target_os = "macos", windows)))]
        false
    }

    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.0.set_text(text).map_err(|e| e.to_string())
    }

    fn set_files(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        // On Windows, arboard adds files to what's there instead of replacing it.
        #[cfg(windows)]
        self.0.clear().map_err(|e| e.to_string())?;
        self.0.set().file_list(paths).map_err(|e| e.to_string())
    }

    fn set_picture(&mut self, w: usize, h: usize, rgba: &[u8]) -> Result<(), String> {
        self.0
            .set_image(arboard::ImageData { width: w, height: h, bytes: rgba.into() })
            .map_err(|e| e.to_string())
    }
}

/// A clipboard in a folder, for tests that run the real programs without
/// touching the clipboard of whoever runs them. Debug builds only:
/// `COLLABVNC_FAKE_CLIPBOARD=<folder>`. `clipboard.json` there holds
/// `{"seq": 1, "text": …}` or `{"seq": 1, "files": […]}`; what's put on it is
/// written back the same way (a picture as its size and raw bytes' length).
#[cfg(any(test, debug_assertions))]
pub struct Fake(pub PathBuf);

#[cfg(any(test, debug_assertions))]
impl Fake {
    fn load(&self) -> serde_json::Value {
        std::fs::read(self.0.join("clipboard.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn put(&mut self, mut v: serde_json::Value) -> Result<(), String> {
        v["seq"] = (self.load()["seq"].as_u64().unwrap_or(0) + 1).into();
        let tmp = self.0.join("clipboard.tmp");
        std::fs::write(&tmp, v.to_string()).map_err(|e| e.to_string())?;
        std::fs::rename(tmp, self.0.join("clipboard.json")).map_err(|e| e.to_string())
    }
}

#[cfg(any(test, debug_assertions))]
impl Os for Fake {
    fn seq(&mut self) -> Option<u64> {
        Some(self.load()["seq"].as_u64().unwrap_or(0))
    }

    fn read(&mut self, pictures: bool) -> Result<Read, Busy> {
        let v = self.load();
        if let Some(f) = v["files"].as_array() {
            return Ok(Read::Files(f.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect()));
        }
        if let Some(t) = v["text"].as_str() {
            return Ok(Read::Text(t.to_string()));
        }
        if let (true, Some(w), Some(h)) = (pictures, v["w"].as_u64(), v["h"].as_u64()) {
            let rgba = std::fs::read(self.0.join("picture.rgba")).unwrap_or_default();
            return Ok(Read::Picture { w: w as usize, h: h as usize, rgba });
        }
        Ok(Read::Nothing)
    }

    fn private(&mut self) -> bool {
        self.load()["private"].as_bool().unwrap_or(false)
    }

    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.put(serde_json::json!({ "text": text }))
    }

    fn set_files(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        self.put(serde_json::json!({ "files": paths }))
    }

    fn set_picture(&mut self, w: usize, h: usize, rgba: &[u8]) -> Result<(), String> {
        std::fs::write(self.0.join("picture.rgba"), rgba).map_err(|e| e.to_string())?;
        self.put(serde_json::json!({ "w": w, "h": h }))
    }
}
