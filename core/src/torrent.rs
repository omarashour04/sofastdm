//! Torrents: magnet links and .torrent files. The transfer itself is done by librqbit.
use crate::engine::{Ctl, Fail, Outcome};
use bytes::Bytes;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, Session, SessionOptions};
use std::num::NonZeroU32;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// A .torrent file only describes a download, so it is never large.
pub const MAX_FILE: u64 = 20_000_000;
const FIND: Duration = Duration::from_secs(180);

fn fail(why: &str) -> Fail {
    Fail::Torrent(why.into())
}

pub fn is_magnet(s: &str) -> bool {
    s.trim().get(..8).is_some_and(|p| p.eq_ignore_ascii_case("magnet:?"))
}

/// The name a magnet link gives, if any.
pub fn magnet_name(s: &str) -> Option<String> {
    url::Url::parse(s).ok()?.query_pairs().find(|(k, _)| k == "dn").map(|(_, v)| v.into_owned())
}

fn limit(kb: u64) -> Option<NonZeroU32> {
    // Data moves in blocks of 16 KB, so a lower limit would stop it altogether.
    NonZeroU32::new(kb.saturating_mul(1024).min(u32::MAX as u64) as u32).map(|n| n.max(NonZeroU32::new(32 * 1024).unwrap()))
}

#[derive(Default)]
pub struct Torrents(tokio::sync::Mutex<Option<Arc<Session>>>);

/// What a torrent contains, known before anything is downloaded.
pub struct Found {
    pub bytes: Bytes,
    pub name: String,
    pub total: u64,
    /// The only file, when there is just one.
    pub single: Option<PathBuf>,
    peers: Vec<std::net::SocketAddr>,
}

pub enum Source {
    Magnet(String),
    File(Bytes),
}

impl Torrents {
    /// Nothing connects to other people until the first torrent is added.
    async fn session(&self, down_kb: u64, up_kb: u64) -> Result<Arc<Session>, Fail> {
        let mut g = self.0.lock().await;
        let s = match &*g {
            Some(s) => s.clone(),
            None => {
                let o = SessionOptions {
                    dht: Some(DhtSessionConfig { persistence: None, ..Default::default() }),
                    client_name_and_version: Some(format!("sofastdm {}", env!("CARGO_PKG_VERSION"))),
                    ..Default::default()
                };
                let s = Session::new_with_opts(std::env::temp_dir(), o).await.map_err(|e| Fail::Torrent(format!("Torrents could not be started: {e:#}")))?;
                *g = Some(s.clone());
                s
            }
        };
        s.ratelimits.set_download_bps(limit(down_kb));
        s.ratelimits.set_upload_bps(limit(up_kb));
        Ok(s)
    }

    pub fn set_limits(&self, down_kb: u64, up_kb: u64) {
        if let Ok(g) = self.0.try_lock() {
            if let Some(s) = &*g {
                s.ratelimits.set_download_bps(limit(down_kb));
                s.ratelimits.set_upload_bps(limit(up_kb));
            }
        }
    }

    /// Finds out what is inside. For a magnet link that means asking someone who has it.
    pub async fn find(&self, from: Source, down_kb: u64, up_kb: u64) -> Result<Found, Fail> {
        let s = self.session(down_kb, up_kb).await?;
        let (add, magnet) = match from {
            Source::Magnet(m) => (AddTorrent::from_url(m), true),
            Source::File(b) => (AddTorrent::from_bytes(b), false),
        };
        let o = AddTorrentOptions { list_only: true, ..Default::default() };
        let r = tokio::time::timeout(FIND, s.add_torrent(add, Some(o))).await;
        let r = r.map_err(|_| fail("Nobody is sharing this torrent right now. Try again later."))?;
        let l = match r {
            Ok(AddTorrentResponse::ListOnly(l)) => l,
            Ok(_) => return Err(fail("This torrent is already in the list.")),
            Err(_) if magnet => return Err(fail("This magnet link doesn't work, or nobody is sharing it right now.")),
            Err(_) => return Err(fail("This isn't a working torrent file.")),
        };
        let mut files = vec![];
        for f in l.info.iter_file_details() {
            let p = f.filename.to_pathbuf();
            // Never write outside the torrent's own folder.
            let safe = p.components().all(|c| matches!(c, Component::Normal(n) if !n.to_string_lossy().contains(':')));
            if !safe || p.as_os_str().is_empty() {
                return Err(fail("This torrent has unsafe file names, so it was not downloaded."));
            }
            files.push(p);
        }
        let total = l.info.iter_file_lengths().sum();
        let single = (files.len() == 1).then(|| files[0].clone()).filter(|p| p.components().count() == 1);
        let name = l.info.info().name.as_ref().map(|n| String::from_utf8_lossy(n.as_ref()).into_owned());
        let name = single.as_ref().map(|p| p.to_string_lossy().into_owned()).or(name).unwrap_or_else(|| "torrent".into());
        Ok(Found { bytes: l.torrent_bytes, name, total, single, peers: l.seen_peers })
    }

    /// Downloads into `folder` until complete or cancelled. What is already there is checked and kept.
    pub async fn run(&self, f: &Found, trackers: Vec<String>, folder: &Path, ctl: &Ctl, limits: (u64, u64)) -> Result<Outcome, Fail> {
        let s = self.session(limits.0, limits.1).await?;
        let o = AddTorrentOptions {
            // Only ever a folder that sofastdm made for this torrent.
            overwrite: true,
            output_folder: Some(folder.to_string_lossy().into_owned()),
            initial_peers: Some(f.peers.clone()),
            trackers: Some(trackers),
            ..Default::default()
        };
        let (id, h) = match s.add_torrent(AddTorrent::from_bytes(f.bytes.clone()), Some(o)).await {
            Ok(AddTorrentResponse::Added(id, h)) => (id, h),
            Ok(_) => return Err(fail("This torrent is already being downloaded.")),
            Err(e) => return Err(Fail::Torrent(format!("The torrent could not be started: {e:#}"))),
        };
        let r = loop {
            let st = h.stats();
            ctl.set_received(st.progress_bytes);
            ctl.set_conns(st.live.as_ref().map_or(0, |l| l.snapshot.peer_stats.live as usize));
            if let Some(e) = st.error {
                break Err(Fail::Torrent(e));
            }
            if st.finished {
                break Ok(Outcome::Done);
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(400)) => {}
                _ = ctl.cancel.cancelled() => break Ok(Outcome::Paused),
            }
        };
        ctl.set_conns(0);
        // Also ends sharing: sofastdm uploads only while it downloads.
        let _ = s.delete(librqbit::api::TorrentIdOrHash::Id(id), false).await;
        r
    }
}
