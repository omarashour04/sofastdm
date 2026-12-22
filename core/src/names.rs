//! File names: where they come from, making them safe, and which folder they belong in.
use percent_encoding::percent_decode_str;
use std::path::{Path, PathBuf};

/// Makes a server-supplied name safe: no paths, no reserved Windows names, sane length.
pub fn sanitize(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let s: String = last
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if r#"<>:"|?*"#.contains(c) { '_' } else { c })
        .collect();
    let s = s.trim().trim_end_matches(['.', ' ']).to_string();
    if s.is_empty() {
        return "download".into();
    }
    let (stem, ext) = split_ext(&s);
    let mut stem: String = stem.chars().take(150).collect();
    let ext: String = ext.chars().take(20).collect();
    let base = stem.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.ends_with(|c: char| c.is_ascii_digit()));
    if reserved {
        stem.insert(0, '_');
    }
    format!("{stem}{ext}")
}

/// Splits "a.tar.gz" into ("a", ".tar.gz") and "a.mp4" into ("a", ".mp4").
fn split_ext(s: &str) -> (&str, &str) {
    let Some(i) = s.rfind('.').filter(|&i| i > 0) else { return (s, "") };
    match s[..i].rfind('.') {
        Some(j) if j > 0 && s[j..i].eq_ignore_ascii_case(".tar") => s.split_at(j),
        _ => s.split_at(i),
    }
}

pub fn from_disposition(v: &str) -> Option<String> {
    let mut plain = None;
    for part in split_params(v) {
        let Some((k, val)) = part.split_once('=') else { continue };
        let val = val.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let mut it = val.trim_matches('"').splitn(3, '\'');
                if let (Some(cs), Some(_), Some(enc)) = (it.next(), it.next(), it.next()) {
                    let raw: Vec<u8> = percent_decode_str(enc).collect();
                    let name = if cs.eq_ignore_ascii_case("iso-8859-1") {
                        raw.iter().map(|&b| b as char).collect()
                    } else {
                        String::from_utf8_lossy(&raw).into_owned()
                    };
                    if !name.is_empty() {
                        return Some(name);
                    }
                }
            }
            "filename" => {
                let v = val.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(val);
                let v = v.replace("\\\"", "\"");
                if !v.is_empty() {
                    plain = Some(percent_decode_str(&v).decode_utf8().map(|c| c.into_owned()).unwrap_or(v));
                }
            }
            _ => {}
        }
    }
    plain
}

/// Splits on ';' but not inside quotes.
fn split_params(v: &str) -> Vec<&str> {
    let (mut out, mut start, mut q, mut esc) = (vec![], 0, false, false);
    for (i, c) in v.char_indices() {
        match c {
            _ if esc => esc = false,
            '\\' if q => esc = true,
            '"' => q = !q,
            ';' if !q => {
                out.push(&v[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&v[start..]);
    out
}

pub fn from_url(u: &url::Url) -> Option<String> {
    let seg = u.path_segments()?.rfind(|s| !s.is_empty())?;
    Some(percent_decode_str(seg).decode_utf8_lossy().into_owned())
}

pub fn category(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "m4v" | "mpg" | "mpeg" | "ts" | "3gp" => "Videos",
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "wma" | "opus" => "Music",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" | "heic" | "avif" | "psd" => "Images",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "csv" | "epub" | "odt" | "ods" | "rtf" | "md" => "Documents",
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" | "iso" | "img" => "Archives",
        "exe" | "msi" | "msix" | "apk" | "appx" | "bat" | "jar" | "dmg" | "deb" => "Programs",
        _ => "Other",
    }
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".fdpart");
    p.into()
}

/// Like `reserve`, for a download that fills a folder: the part is an empty folder.
pub fn reserve_folder(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let dest = reserve(dir, name)?;
    let part = part_path(&dest);
    std::fs::remove_file(&part)?;
    std::fs::create_dir(&part)?;
    Ok(dest)
}

/// Picks a free name in `dir` ("a (1).zip" if needed) and reserves it by creating the part file.
pub fn reserve(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let (stem, ext) = split_ext(name);
    for i in 0..10_000 {
        let p = dir.join(if i == 0 { name.to_string() } else { format!("{stem} ({i}){ext}") });
        if p.exists() {
            continue;
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(part_path(&p)) {
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_names() {
        assert_eq!(sanitize("../../Windows/evil.exe"), "evil.exe");
        assert_eq!(sanitize(r"C:\x\a.txt"), "a.txt");
        assert_eq!(sanitize("a:b?.txt"), "a_b_.txt");
        assert_eq!(sanitize("con.txt"), "_con.txt");
        assert_eq!(sanitize("NUL"), "_NUL");
        assert_eq!(sanitize(".."), "download");
        assert_eq!(sanitize("name. . "), "name");
        assert_eq!(sanitize("photo\u{202e}gpj.exe"), "photogpj.exe");
        assert!(sanitize(&("م".repeat(500) + ".mp4")).ends_with(".mp4"));
        assert!(sanitize(&"م".repeat(500)).chars().count() <= 150);
    }

    #[test]
    fn dispositions() {
        let d = |s| from_disposition(s);
        assert_eq!(d("attachment; filename=\"a; b.zip\"").unwrap(), "a; b.zip");
        assert_eq!(d("attachment; filename=x.zip; filename*=UTF-8''%D9%85.zip").unwrap(), "م.zip");
        assert_eq!(d("attachment; filename=plain.bin").unwrap(), "plain.bin");
        assert_eq!(d("inline"), None);
    }

    #[test]
    fn duplicate_names() {
        let d = std::env::temp_dir().join(format!("sofastdm-names-{}", std::process::id()));
        assert_eq!(reserve(&d, "a.tar.gz").unwrap(), d.join("a.tar.gz"));
        assert_eq!(reserve(&d, "a.tar.gz").unwrap(), d.join("a (1).tar.gz"));
        std::fs::remove_dir_all(d).unwrap();
    }
}
