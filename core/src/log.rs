//! A small text log of what the app did, for finding out what went wrong.
//! Links are written without their private parts: only the site, never the full address or cookies.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX: u64 = 1_000_000;
static DIR: OnceLock<PathBuf> = OnceLock::new();
static ONE: Mutex<()> = Mutex::new(());

/// Until this is called, nothing is written.
pub fn start(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let _ = DIR.set(dir);
}

pub fn dir() -> Option<&'static Path> {
    DIR.get().map(|p| p.as_path())
}

fn stamp() -> String {
    let t = unsafe {
        let mut t = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        t
    };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

pub fn line(text: impl AsRef<str>) {
    let Some(d) = dir() else { return };
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let p = d.join("sofastdm.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > MAX) {
        let _ = std::fs::rename(&p, d.join("sofastdm.old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{}  {}", stamp(), text.as_ref().replace(['\r', '\n'], " "));
    }
}

/// The newest lines, oldest first.
pub fn tail(lines: usize) -> String {
    let t = dir().and_then(|d| std::fs::read(d.join("sofastdm.log")).ok()).unwrap_or_default();
    let t = String::from_utf8_lossy(&t);
    let all: Vec<_> = t.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}
