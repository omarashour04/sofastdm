//! Looks for a newer version on the project's GitHub page and fetches its setup file.
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const FEED: &str = "https://api.github.com/repos/omarashour04/sofastdm/releases/latest";
const FILES: &str = "https://github.com/omarashour04/sofastdm/releases/download/";

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub version: String,
    pub url: String,
    sha256: String,
}

fn parts(v: &str) -> Option<Vec<u32>> {
    v.trim_start_matches('v').split('.').map(|n| n.parse().ok()).collect()
}

/// `feed` is only something else than `FEED` in tests, which then serve the files too.
pub async fn check(client: &reqwest::Client, feed: &str, now: &str) -> Result<Option<Update>, String> {
    let r = client.get(feed).header("user-agent", "sofastdm").header("accept", "application/vnd.github+json").timeout(Duration::from_secs(20)).send().await;
    let r = r.and_then(|r| r.error_for_status()).map_err(|e| e.without_url().to_string())?;
    let v: serde_json::Value = serde_json::from_slice(&r.bytes().await.map_err(|e| e.without_url().to_string())?).map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().unwrap_or("");
    if parts(tag).zip(parts(now)).is_none_or(|(new, old)| new <= old) {
        return Ok(None);
    }
    let asset = v["assets"].as_array().into_iter().flatten().find(|a| a["name"].as_str().is_some_and(|n| n.starts_with("sofastdm-Setup-") && n.ends_with(".exe")));
    Ok(asset.and_then(|a| {
        let url = a["browser_download_url"].as_str()?;
        let sha256 = a["digest"].as_str()?.strip_prefix("sha256:")?.to_ascii_lowercase();
        (feed != FEED || url.starts_with(FILES)).then(|| Update { version: tag.trim_start_matches('v').into(), url: url.into(), sha256 })
    }))
}

/// Downloads the setup file and checks that it is exactly the published one.
pub async fn fetch(client: &reqwest::Client, u: &Update, dir: &Path) -> Result<PathBuf, String> {
    let r = client.get(&u.url).header("user-agent", "sofastdm").timeout(Duration::from_secs(600)).send().await;
    let r = r.and_then(|r| r.error_for_status()).map_err(|e| format!("The update could not be downloaded: {}", e.without_url()))?;
    let b = r.bytes().await.map_err(|e| format!("The update could not be downloaded: {}", e.without_url()))?;
    let sum: String = Sha256::digest(&b).iter().map(|b| format!("{b:02x}")).collect();
    if sum != u.sha256 {
        return Err("The update arrived damaged, so it was not used. Try again later.".into());
    }
    let save = || {
        std::fs::create_dir_all(dir)?;
        let p = dir.join("sofastdm-Setup.exe");
        std::fs::write(&p, &b)?;
        Ok(p)
    };
    save().map_err(|e: std::io::Error| format!("The update could not be saved: {e}"))
}
