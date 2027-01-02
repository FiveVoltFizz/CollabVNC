//! Files on their way through: what a copy holds, and putting one together
//! again on the other side.

use crate::{MAX_BYTES, MAX_ENTRIES, TOO_BIG};
use collabvnc_core::collab_wire::ClipEntry;
use sha2::{Digest, Sha256};
use std::fs::{File, Metadata, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Everything in a copy, folders before what's in them.
pub struct Manifest {
    pub entries: Vec<ClipEntry>,
    /// Where each entry is on this computer.
    pub sources: Vec<PathBuf>,
    pub size: u64,
    pub digest: String,
}

/// List what `paths` hold. The error is an offer's `problem`.
pub fn manifest(paths: &[PathBuf]) -> Result<Manifest, String> {
    let mut m = Manifest { entries: Vec::new(), sources: Vec::new(), size: 0, digest: String::new() };
    for p in paths {
        let name = p.file_name().ok_or("a whole drive can't be copied this way")?.to_string_lossy().into_owned();
        // Follows a link: the person copied what it stands for.
        let md = std::fs::metadata(p).map_err(|e| format!("can't read {}: {}", name, e))?;
        add(&mut m, p, name, &md)?;
    }
    if m.entries.is_empty() {
        return Err("there's nothing in it to copy".into());
    }
    let mut h = Sha256::new();
    for e in &m.entries {
        h.update(format!("{}\0{}\0{}\0{}\n", e.path, e.dir, e.size, e.modified.unwrap_or(0)));
    }
    m.digest = collabvnc_core::auth::hex(&h.finalize());
    Ok(m)
}

fn add(m: &mut Manifest, p: &Path, path: String, md: &Metadata) -> Result<(), String> {
    let dir = md.is_dir();
    if !dir && !md.is_file() {
        return Ok(()); // a socket, a device
    }
    let size = if dir { 0 } else { md.len() };
    m.size = m.size.saturating_add(size);
    if m.size > MAX_BYTES || m.entries.len() >= MAX_ENTRIES {
        return Err(TOO_BIG.into());
    }
    #[cfg(unix)]
    let exec = !dir && std::os::unix::fs::PermissionsExt::mode(&md.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let exec = false;
    // A folder's own date changes as it's filled; it says nothing.
    let modified = (!dir)
        .then(|| md.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_millis() as i64))
        .flatten();
    m.entries.push(ClipEntry { path: path.clone(), dir, size, modified, exec });
    m.sources.push(p.to_path_buf());
    if dir {
        let cant = |e: std::io::Error| format!("can't read {}: {}", path, e);
        let mut inside: Vec<_> = std::fs::read_dir(p).map_err(cant)?.collect::<Result<_, _>>().map_err(cant)?;
        inside.sort_by_key(|e| e.file_name());
        for e in inside {
            // Links inside a folder are left out: they can lead anywhere,
            // and round in circles.
            let md = e.metadata().map_err(cant)?;
            if !md.file_type().is_symlink() {
                add(m, &e.path(), format!("{}/{}", path, e.file_name().to_string_lossy()), &md)?;
            }
        }
    }
    Ok(())
}

/// Turn a path the other side sent into one below our folder, or refuse it.
/// Nothing in it may lead elsewhere, whatever the system makes of it.
pub fn safe_path(path: &str) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for (i, part) in path.split('/').enumerate() {
        if i >= 64 || part.is_empty() || part == "." || part == ".." || part.contains('\0') {
            return Err(format!("refused the file name {:?}", path));
        }
        out.push(if cfg!(windows) { windows_name(part) } else { part.to_string() });
    }
    Ok(out)
}

/// A name Windows takes, as close to `name` as can be. Names from a Mac can
/// hold what Windows gives a meaning: separators, drives and streams (`:`),
/// devices (`CON`).
pub fn windows_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    // Windows drops dots and spaces at the end, which would make two names one.
    let kept = s.trim_end_matches(['.', ' ']).len();
    let dropped = s.len() - kept;
    s.truncate(kept);
    s.push_str(&"_".repeat(dropped));
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |d: &str| {
        stem.strip_prefix(d)
            .is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| "0123456789¹²³".contains(c)))
    };
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) || numbered("COM") || numbered("LPT") {
        s.insert(0, '_');
    }
    s
}

/// Puts a copy together in a folder of its own, from the files' bytes end to
/// end. The folder goes again unless it's finished.
pub struct Assembly {
    dir: PathBuf,
    entries: Vec<ClipEntry>,
    next: usize,
    open: Option<(File, u64, ClipEntry)>,
    /// What to put on the clipboard: the items themselves, not what's in them.
    tops: Vec<PathBuf>,
    keep: bool,
}

impl Assembly {
    pub fn new(staging: &Path, entries: Vec<ClipEntry>) -> Result<Self, String> {
        let dir = staging.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).map_err(|e| format!("can't make a folder for the copy: {}", e))?;
        let mut a = Assembly { dir, entries, next: 0, open: None, tops: Vec::new(), keep: false };
        a.advance()?;
        Ok(a)
    }

    /// Open the next file that has bytes coming, making the folders and
    /// empty files on the way.
    fn advance(&mut self) -> Result<(), String> {
        while self.open.is_none() {
            let Some(e) = self.entries.get(self.next).cloned() else { return Ok(()) };
            self.next += 1;
            let rel = safe_path(&e.path)?;
            let cant = |err: std::io::Error| format!("can't write {}: {}", e.path, err);
            let mut at = self.dir.join(&rel);
            if e.dir {
                std::fs::create_dir_all(&at).map_err(cant)?;
            } else {
                if let Some(p) = at.parent() {
                    std::fs::create_dir_all(p).map_err(cant)?;
                }
                let mut n = 1;
                let f = loop {
                    // Never over another: names can be the same here that
                    // weren't there (upper and lower case, say).
                    match OpenOptions::new().write(true).create_new(true).open(&at) {
                        Ok(f) => break f,
                        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => {
                            n += 1;
                            at = self.dir.join(&rel);
                            let stem = at.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                            let ext = at.extension().map(|x| format!(".{}", x.to_string_lossy())).unwrap_or_default();
                            at.set_file_name(format!("{} ({}){}", stem, n, ext));
                        }
                        Err(err) => return Err(cant(err)),
                    }
                };
                if e.size == 0 {
                    finish(f, &e);
                } else {
                    self.open = Some((f, e.size, e.clone()));
                }
            }
            let top = match rel.components().count() {
                1 => at,
                _ => self.dir.join(rel.components().next().expect("not empty")),
            };
            if !self.tops.contains(&top) {
                self.tops.push(top);
            }
        }
        Ok(())
    }

    pub fn write(&mut self, mut bytes: &[u8]) -> Result<(), String> {
        while !bytes.is_empty() {
            let Some((f, left, e)) = &mut self.open else { return Err("more arrived than was announced".into()) };
            let n = (*left).min(bytes.len() as u64) as usize;
            f.write_all(&bytes[..n]).map_err(|err| format!("can't write {}: {}", e.path, err))?;
            *left -= n as u64;
            bytes = &bytes[n..];
            if *left == 0 {
                if let Some((f, _, e)) = self.open.take() {
                    finish(f, &e);
                }
                self.advance()?;
            }
        }
        Ok(())
    }

    /// Everything's here: the items, to go on the clipboard.
    pub fn finish(mut self) -> Result<Vec<PathBuf>, String> {
        if self.open.is_some() || self.next < self.entries.len() {
            return Err("the copy ended early".into());
        }
        self.keep = true;
        Ok(std::mem::take(&mut self.tops))
    }
}

impl Drop for Assembly {
    fn drop(&mut self) {
        if !self.keep {
            self.open = None;
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// The date and the right to run, as they were. Neither is worth failing for.
fn finish(f: File, e: &ClipEntry) {
    #[cfg(unix)]
    if e.exec {
        if let Ok(md) = f.metadata() {
            use std::os::unix::fs::PermissionsExt;
            let mut p = md.permissions();
            p.set_mode(p.mode() | 0o100);
            let _ = f.set_permissions(p);
        }
    }
    if let Some(t) = e.modified.filter(|s| (0..253_402_300_800_000).contains(s)) {
        let _ = f.set_modified(UNIX_EPOCH + Duration::from_millis(t as u64));
    }
}

/// Clear out earlier copies, except the `keep` newest: one may still be on
/// the clipboard, or being pasted.
pub fn prune(staging: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(staging) else { return };
    let mut all: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        // Only folders we named.
        .filter(|e| uuid::Uuid::parse_str(&e.file_name().to_string_lossy()).is_ok())
        .filter_map(|e| Some((e.metadata().ok().filter(|m| m.is_dir())?.modified().ok()?, e.path())))
        .collect();
    all.sort();
    let n = all.len().saturating_sub(keep);
    for (_, p) in all.into_iter().take(n) {
        let _ = std::fs::remove_dir_all(p);
    }
}
