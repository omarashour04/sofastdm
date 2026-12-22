//! Videos that sites stream in pieces (HLS and DASH): lists the qualities, fetches the pieces over
//! several connections and joins them into one file.
use crate::engine::{Ctl, Fail, Meta};
use crate::{dash, limiter::Limiter, mp4, ts};
use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use reqwest::header::{HeaderMap, COOKIE, RANGE};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use url::Url;

const TRIES: u32 = 6;

/// Marks a download as a stream. `audio` is the separate sound that goes with it, if any.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Video {
    pub audio: Option<String>,
}

/// One quality the site offers.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Choice {
    pub label: String,
    pub url: String,
    pub audio: Option<String>,
    /// An estimate, from the length and bitrate.
    pub size: Option<u64>,
    pub secs: Option<f64>,
}

pub(crate) fn no(why: &str) -> Fail {
    Fail::Video(why.into())
}

pub fn is_playlist(url: &Url) -> bool {
    let p = url.path().to_ascii_lowercase();
    p.ends_with(".m3u8") || p.ends_with(".mpd")
}

/// Login cookies go only to the site they came from, not to other servers a playlist names.
fn headers_for(h: &HeaderMap, home: &Url, url: &Url) -> HeaderMap {
    let mut h = h.clone();
    if home.host_str() != url.host_str() {
        h.remove(COOKIE);
    }
    h
}

/// Splits `A=1,B="x,y"` into its parts.
fn attrs(s: &str) -> HashMap<String, String> {
    let (mut out, mut quoted, mut cur) = (HashMap::new(), false, String::new());
    for c in s.chars().chain([',']) {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                if let Some((k, v)) = cur.split_once('=') {
                    out.insert(k.trim().to_string(), v.trim().to_string());
                }
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    out
}

pub(crate) fn link(base: &Url, s: &str) -> Result<Url, Fail> {
    base.join(s).ok().filter(|u| matches!(u.scheme(), "http" | "https")).ok_or_else(|| no("This video's playlist has an unusable link."))
}

fn protected(a: &HashMap<String, String>) -> bool {
    let method = a.get("METHOD").map_or("NONE", |s| s.as_str());
    let format = a.get("KEYFORMAT").map_or("identity", |s| s.as_str());
    method != "NONE" && (method != "AES-128" || format != "identity")
}

pub(crate) const PROTECTED: &str = "This video is copy-protected, so it can't be saved.";

/// The qualities in a master playlist, best first. Empty if `text` is a plain playlist.
fn variants(text: &str, base: &Url) -> Result<Vec<(Choice, u64)>, Fail> {
    let mut sound: HashMap<String, (u8, String)> = HashMap::new();
    let mut found: Vec<(u64, bool, u64, Choice)> = vec![];
    let mut info = None;
    for l in text.lines().map(str::trim) {
        if let Some(a) = l.strip_prefix("#EXT-X-SESSION-KEY:") {
            if protected(&attrs(a)) {
                return Err(no(PROTECTED));
            }
        } else if let Some(a) = l.strip_prefix("#EXT-X-MEDIA:") {
            let a = attrs(a);
            if let (Some("AUDIO"), Some(g), Some(u)) = (a.get("TYPE").map(|s| s.as_str()), a.get("GROUP-ID"), a.get("URI")) {
                let rank = if a.get("DEFAULT").is_some_and(|d| d == "YES") { 2 } else { 1 };
                let u = link(base, u)?.to_string();
                if sound.get(g).is_none_or(|s| s.0 < rank) {
                    sound.insert(g.clone(), (rank, u));
                }
            }
        } else if let Some(a) = l.strip_prefix("#EXT-X-STREAM-INF:") {
            info = Some(attrs(a));
        } else if !l.is_empty() && !l.starts_with('#') {
            let Some(a) = info.take() else { continue };
            let n = |k: &str| a.get(k).and_then(|v| v.parse::<u64>().ok());
            // The short side, so an upright 720 x 1280 phone video is also called 720p.
            let height = a.get("RESOLUTION").and_then(|r| r.split_once('x')).and_then(|(w, h)| Some(w.parse::<u64>().ok()?.min(h.parse().ok()?)));
            let codecs = a.get("CODECS").map_or("", |s| s.as_str());
            // Every PC and phone plays H.264 with AAC; other formats may need an add-on.
            let plain = (codecs.is_empty() || codecs.contains("avc")) && !codecs.contains("ac-3") && !codecs.contains("ec-3");
            let rate = n("AVERAGE-BANDWIDTH").or(n("BANDWIDTH")).unwrap_or(0);
            let audio = a.get("AUDIO").cloned();
            let label = height.map_or("Sound only or unknown size".into(), |h| format!("{h}p"));
            found.push((height.unwrap_or(0), plain, rate, Choice { label, url: link(base, l)?.into(), audio, size: None, secs: None }));
        }
    }
    found.sort_by(|a, b| (b.0, b.1, b.2).cmp(&(a.0, a.1, a.2)));
    found.dedup_by_key(|f| f.0);
    Ok(found
        .into_iter()
        .map(|(_, _, rate, mut c)| {
            c.audio = c.audio.and_then(|g| Some(sound.get(&g)?.1.clone())).filter(|a| *a != c.url);
            (c, rate)
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Piece {
    pub url: Url,
    /// Start and length.
    pub range: Option<(u64, u64)>,
    pub key: Option<(Url, [u8; 16])>,
}

#[derive(Debug, Default)]
pub(crate) struct List {
    pub init: Option<Piece>,
    pub pieces: Vec<Piece>,
    pub secs: f64,
}

fn parse_iv(s: &str) -> Option<[u8; 16]> {
    let h = s.strip_prefix("0x").or(s.strip_prefix("0X"))?;
    (h.len() <= 32).then(|| u128::from_str_radix(h, 16).ok()).flatten().map(u128::to_be_bytes)
}

fn parse_list(text: &str, base: &Url) -> Result<List, Fail> {
    if !text.trim_start_matches('\u{feff}').trim_start().starts_with("#EXTM3U") {
        return Err(no("This link isn't a video stream."));
    }
    let mut out = List::default();
    let (mut seq, mut range, mut ended) = (0u64, None, false);
    let mut key: Option<(Url, Option<[u8; 16]>)> = None;
    let mut last_end: HashMap<Url, u64> = HashMap::new();
    let span = |s: &str| -> Option<(u64, Option<u64>)> {
        let (n, at) = s.split_once('@').map_or((s, None), |(n, a)| (n, Some(a)));
        Some((n.trim().parse().ok()?, at.and_then(|a| a.trim().parse().ok())))
    };
    for l in text.lines().map(str::trim) {
        if let Some(v) = l.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            seq = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = l.strip_prefix("#EXTINF:") {
            out.secs += v.split(',').next().and_then(|n| n.trim().parse::<f64>().ok()).unwrap_or(0.0);
        } else if let Some(v) = l.strip_prefix("#EXT-X-BYTERANGE:") {
            range = span(v);
        } else if let Some(v) = l.strip_prefix("#EXT-X-KEY:") {
            let a = attrs(v);
            if protected(&a) {
                return Err(no(PROTECTED));
            }
            key = match a.get("URI").filter(|_| a.get("METHOD").is_some_and(|m| m != "NONE")) {
                Some(u) => Some((link(base, u)?, a.get("IV").and_then(|s| parse_iv(s)))),
                None => None,
            };
        } else if let Some(v) = l.strip_prefix("#EXT-X-MAP:") {
            let a = attrs(v);
            let url = link(base, a.get("URI").map_or("", |s| s.as_str()))?;
            let range = a.get("BYTERANGE").and_then(|r| span(r)).map(|(n, at)| (at.unwrap_or(0), n));
            let p = Piece { url, range, key: key.clone().map(|(u, iv)| (u, iv.unwrap_or_default())) };
            if out.init.as_ref().is_some_and(|i| *i != p) {
                return Err(no("This video switches format partway, which sofastdm can't join yet."));
            }
            out.init = Some(p);
        } else if l == "#EXT-X-ENDLIST" || l == "#EXT-X-PLAYLIST-TYPE:VOD" {
            ended = true;
        } else if !l.is_empty() && !l.starts_with('#') {
            let url = link(base, l)?;
            let range = range.take().map(|(n, at): (u64, Option<u64>)| {
                let at = at.unwrap_or_else(|| last_end.get(&url).copied().unwrap_or(0));
                last_end.insert(url.clone(), at + n);
                (at, n)
            });
            let key = key.clone().map(|(u, iv)| (u, iv.unwrap_or((seq as u128).to_be_bytes())));
            out.pieces.push(Piece { url, range, key });
            seq += 1;
        }
    }
    if !ended {
        return Err(no("This is a live stream. It can be saved once it has ended."));
    }
    if out.pieces.is_empty() {
        return Err(no("This video's playlist is empty."));
    }
    Ok(out)
}

async fn text(client: &Client, url: &Url, h: &HeaderMap) -> Result<(String, Url), Fail> {
    let r = client.get(url.clone()).headers(h.clone()).timeout(Duration::from_secs(30)).send().await.map_err(net)?;
    if !r.status().is_success() {
        return Err(Fail::Http(r.status().as_u16()));
    }
    let at = r.url().clone();
    if r.content_length().is_some_and(|n| n > 20_000_000) {
        return Err(no("This link isn't a video stream."));
    }
    Ok((String::from_utf8_lossy(&r.bytes().await.map_err(net)?).into_owned(), at))
}

fn net(e: reqwest::Error) -> Fail {
    crate::engine::net(e)
}

/// Lists the qualities at `url`, best first, or says why the video can't be saved.
pub async fn look(client: &Client, url: &Url, h: &HeaderMap) -> Result<Vec<Choice>, Fail> {
    let (t, base) = text(client, url, h).await?;
    if dash::is_manifest(&t) {
        let reps = dash::parse(&t, &base)?;
        let sound = best_sound(&reps).map_or(0, |r| r.rate);
        return Ok(pictures(&reps).into_iter().map(|r| {
            let mut u = url.clone();
            // Remembers the choice in the part of the link that is never sent to the site.
            u.set_fragment(Some(&format!("{PICK}{}", r.id)));
            Choice {
                label: if r.height > 0 { format!("{}p", r.height) } else { "Original quality".into() },
                url: u.into(),
                audio: None,
                size: Some(((r.rate + sound) as f64 / 8.0 * r.secs) as u64).filter(|s| *s > 0),
                secs: Some(r.secs).filter(|s| *s > 0.0),
            }
        }).collect());
    }
    let mut all = variants(&t, &base)?;
    if all.is_empty() {
        let secs = parse_list(&t, &base)?.secs;
        return Ok(vec![Choice { label: "Original quality".into(), url: url.to_string(), audio: None, size: None, secs: Some(secs) }]);
    }
    // One look inside finds live and protected streams before anything is queued.
    let first = Url::parse(&all[0].0.url).map_err(|_| no("This link isn't a video stream."))?;
    let (t, base) = text(client, &first, &headers_for(h, url, &first)).await?;
    let secs = parse_list(&t, &base)?.secs;
    for (c, rate) in &mut all {
        c.secs = Some(secs);
        c.size = Some((*rate as f64 / 8.0 * secs) as u64).filter(|s| *s > 0);
    }
    Ok(all.into_iter().map(|c| c.0).collect())
}

const PICK: &str = "quality=";

/// One picture for each quality, best first.
fn pictures(all: &[dash::Rep]) -> Vec<&dash::Rep> {
    let mut v: Vec<_> = all.iter().filter(|r| r.video).collect();
    v.sort_by_key(|r| std::cmp::Reverse((r.height, r.codecs.is_empty() || r.codecs.contains("avc"), r.rate)));
    v.dedup_by_key(|r| r.height);
    v
}

fn best_sound(all: &[dash::Rep]) -> Option<&dash::Rep> {
    all.iter().filter(|r| !r.video).max_by_key(|r| (r.codecs.contains("mp4a"), r.main, std::cmp::Reverse(r.set), r.rate))
}

async fn dash_list(client: &Client, home: &Url, h: &HeaderMap, r: dash::Rep) -> Result<List, Fail> {
    let (url, init, index) = match r.source {
        dash::Source::List(l) => return Ok(l),
        dash::Source::Index { url, init, index } => (url, init, index),
    };
    let bytes = format!("bytes={}-{}", index.0, index.0 + index.1 - 1);
    let q = client.get(url.clone()).headers(headers_for(h, home, &url)).header(RANGE, bytes).timeout(Duration::from_secs(30));
    let q = q.send().await.map_err(net)?;
    if q.status() != StatusCode::PARTIAL_CONTENT {
        return Err(if q.status().is_success() { no("This site doesn't allow downloading a video in pieces.") } else { Fail::Http(q.status().as_u16()) });
    }
    dash::from_index(&q.bytes().await.map_err(net)?, &url, init, index, r.secs)
}

/// Everything needed to fetch one stream, worked out from its playlists.
pub struct Plan {
    home: Url,
    lists: Vec<List>,
    pub ext: &'static str,
}

pub async fn plan(client: &Client, url: &Url, v: &Video, h: &HeaderMap) -> Result<Plan, Fail> {
    let (mut t, mut base) = text(client, url, h).await?;
    if dash::is_manifest(&t) {
        let mut reps = dash::parse(&t, &base)?;
        let want = url.fragment().and_then(|f| f.strip_prefix(PICK)).map(|f| percent_encoding::percent_decode_str(f).decode_utf8_lossy().into_owned());
        let best = pictures(&reps)[0].id.clone();
        let picture = reps.iter().position(|r| r.video && want.as_ref() == Some(&r.id)).or(reps.iter().position(|r| r.video && r.id == best));
        let picture = reps.remove(picture.ok_or_else(|| no("This link isn't a video stream."))?);
        let sound = best_sound(&reps).map(|r| (r.set, r.id.clone()));
        let mut lists = vec![dash_list(client, url, h, picture).await?];
        if let Some(r) = sound.and_then(|(set, id)| reps.into_iter().find(|r| !r.video && r.set == set && r.id == id)) {
            lists.push(dash_list(client, url, h, r).await?);
        }
        return Ok(Plan { home: url.clone(), lists, ext: "mp4" });
    }
    let mut audio = v.audio.clone();
    if let Some((best, _)) = variants(&t, &base)?.into_iter().next() {
        audio = best.audio;
        let u = Url::parse(&best.url).map_err(|_| no("This link isn't a video stream."))?;
        (t, base) = text(client, &u, &headers_for(h, url, &u)).await?;
    }
    let mut lists = vec![parse_list(&t, &base)?];
    if let Some(a) = audio {
        let u = Url::parse(&a).map_err(|_| no("This link isn't a video stream."))?;
        let (t, base) = text(client, &u, &headers_for(h, url, &u)).await?;
        lists.push(parse_list(&t, &base)?);
    }
    let ext = match (&lists[0].init, lists[0].pieces[0].url.path()) {
        (None, p) if p.ends_with(".aac") => "aac",
        _ => "mp4",
    };
    Ok(Plan { home: url.clone(), lists, ext })
}

pub fn pieces_dir(part: &Path) -> PathBuf {
    let mut p = part.as_os_str().to_owned();
    p.push("s");
    p.into()
}

struct Fetch {
    client: Client,
    headers: HeaderMap,
    home: Url,
    limiter: Arc<Limiter>,
    ctl: Arc<Ctl>,
    keys: tokio::sync::Mutex<HashMap<Url, [u8; 16]>>,
}

impl Fetch {
    async fn once(&self, url: &Url, range: Option<(u64, u64)>) -> Result<Vec<u8>, Fail> {
        let mut r = self.client.get(url.clone()).headers(headers_for(&self.headers, &self.home, url));
        if let Some((at, n)) = range {
            r = r.header(RANGE, format!("bytes={at}-{}", (at + n).saturating_sub(1)));
        }
        let wait = Duration::from_secs(20);
        let slow = || Fail::Net("the server stopped answering".into());
        let mut r = tokio::time::timeout(wait, r.send()).await.map_err(|_| slow())?.map_err(net)?;
        if !r.status().is_success() {
            return Err(Fail::Http(r.status().as_u16()));
        }
        let whole = range.is_some() && r.status() != StatusCode::PARTIAL_CONTENT;
        let mut got = Counted { ctl: &self.ctl, n: 0 };
        let mut b = Vec::with_capacity(r.content_length().unwrap_or(0).min(64 << 20) as usize);
        while let Some(c) = tokio::time::timeout(wait, r.chunk()).await.map_err(|_| slow())?.map_err(net)? {
            self.limiter.take(c.len()).await;
            got.add(c.len() as u64);
            b.extend_from_slice(&c);
        }
        if let Some((at, n)) = range {
            if whole {
                b = b.get(at as usize..(at + n) as usize).ok_or_else(|| Fail::Net("the server sent the wrong part".into()))?.to_vec();
            } else if b.len() as u64 != n {
                return Err(Fail::Net("the server sent the wrong part".into()));
            }
        }
        got.keep();
        Ok(b)
    }

    async fn get(&self, url: &Url, range: Option<(u64, u64)>) -> Result<Vec<u8>, Fail> {
        let mut n = 0;
        loop {
            match self.once(url, range).await {
                Err(Fail::Net(_) | Fail::Http(408 | 429 | 500..=599)) if n + 1 < TRIES => n += 1,
                r => return r,
            }
            tokio::time::sleep(Duration::from_millis(300 << n)).await;
        }
    }

    async fn piece(&self, p: &Piece) -> Result<Vec<u8>, Fail> {
        let mut b = self.get(&p.url, p.range).await?;
        if let Some((k, iv)) = &p.key {
            let key = {
                let mut keys = self.keys.lock().await;
                match keys.get(k) {
                    Some(v) => *v,
                    None => {
                        let v: [u8; 16] = self.get(k, None).await?.try_into().map_err(|_| no("This video's key could not be read. You may need to sign in to the site."))?;
                        keys.insert(k.clone(), v);
                        v
                    }
                }
            };
            let n = cbc::Decryptor::<aes::Aes128>::new(&key.into(), iv.into())
                .decrypt_padded_mut::<Pkcs7>(&mut b)
                .map_err(|_| no("This video could not be decoded."))?
                .len();
            b.truncate(n);
        }
        Ok(b)
    }
}

/// Takes back what a failed attempt counted, so progress never overshoots.
struct Counted<'a> {
    ctl: &'a Ctl,
    n: u64,
}
impl Counted<'_> {
    fn add(&mut self, n: u64) {
        self.n += n;
        self.ctl.count(n as i64);
    }
    fn keep(mut self) {
        self.n = 0;
    }
}
impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.ctl.count(-(self.n as i64));
    }
}

pub struct Run {
    pub client: Client,
    pub headers: HeaderMap,
    pub limiter: Arc<Limiter>,
    pub ctl: Arc<Ctl>,
    pub part: PathBuf,
    pub conns: usize,
}

/// Fetches every piece, then joins them in `part`. Returns the kind of file it became. Finished pieces survive a pause or a crash.
pub async fn run(r: Run, plan: Plan, progress: impl Fn(Meta)) -> Result<Option<&'static str>, Fail> {
    let io = |e: std::io::Error| Fail::Disk(e.to_string());
    let dir = pieces_dir(&r.part);
    // Pieces left by a different version of the video must not be mixed in.
    let sign = plan.lists.iter().map(|l| format!("{} {:.2} {}\n", l.pieces.len(), l.secs, l.pieces[0].url.path())).collect::<String>();
    if std::fs::read_to_string(dir.join("list")).ok().as_ref() != Some(&sign) {
        let _ = std::fs::remove_dir_all(&dir);
    }
    std::fs::create_dir_all(&dir).map_err(io)?;
    std::fs::write(dir.join("list"), &sign).map_err(io)?;

    let mut jobs = vec![];
    for (k, l) in plan.lists.iter().enumerate() {
        jobs.extend(l.init.iter().map(|p| (dir.join(format!("{k}-init")), p.clone())));
        jobs.extend(l.pieces.iter().enumerate().map(|(i, p)| (dir.join(format!("{k}-{i:06}")), p.clone())));
    }
    let count = jobs.len();
    let (mut have, mut have_bytes) = (0, 0);
    jobs.retain(|(p, _)| match std::fs::metadata(p) {
        Ok(m) => {
            have += 1;
            have_bytes += m.len();
            false
        }
        Err(_) => true,
    });
    r.ctl.set_received(have_bytes);
    let (done, bytes) = (Arc::new(AtomicUsize::new(have)), Arc::new(AtomicU64::new(have_bytes)));
    let estimate = |done: usize, bytes: u64| Meta {
        // Pieces are about equal, so the finished ones tell the size of the whole.
        total: (done > 0).then(|| (bytes as f64 / done as f64 * count as f64) as u64).filter(|_| done >= 3 || done == count),
        ranges: true,
        ..Default::default()
    };
    progress(estimate(have, have_bytes));

    let f = Arc::new(Fetch { client: r.client, headers: r.headers, home: plan.home.clone(), limiter: r.limiter, ctl: r.ctl.clone(), keys: Default::default() });
    let mut set = JoinSet::new();
    let mut jobs = jobs.into_iter();
    loop {
        while set.len() < r.conns.max(1) {
            let Some((path, p)) = jobs.next() else { break };
            let (f, done, bytes) = (f.clone(), done.clone(), bytes.clone());
            set.spawn(async move {
                let b = f.piece(&p).await?;
                let tmp = path.with_extension("tmp");
                tokio::fs::write(&tmp, &b).await.map_err(|e| Fail::Disk(e.to_string()))?;
                tokio::fs::rename(&tmp, &path).await.map_err(|e| Fail::Disk(e.to_string()))?;
                bytes.fetch_add(b.len() as u64, Relaxed);
                done.fetch_add(1, Relaxed);
                Ok::<_, Fail>(())
            });
        }
        r.ctl.set_conns(set.len());
        let next = tokio::select! {
            n = set.join_next() => n,
            _ = r.ctl.cancel.cancelled() => {
                set.shutdown().await;
                r.ctl.set_conns(0);
                return Ok(None);
            }
        };
        match next {
            None => break,
            Some(Ok(Ok(()))) => progress(estimate(done.load(Relaxed), bytes.load(Relaxed))),
            Some(res) => {
                set.shutdown().await;
                r.ctl.set_conns(0);
                return Err(match res {
                    Ok(Err(e)) => e,
                    _ => Fail::Net("the download stopped unexpectedly".into()),
                });
            }
        }
    }
    r.ctl.set_conns(0);

    let part = r.part.clone();
    let (size, ext) = tokio::task::spawn_blocking(move || join(&plan, &dir, &part)).await.map_err(|e| Fail::Disk(e.to_string()))?.map_err(io)?;
    r.ctl.set_received(size);
    progress(Meta { total: Some(size), ranges: true, ..Default::default() });
    Ok(Some(ext))
}

fn join(plan: &Plan, dir: &Path, part: &Path) -> std::io::Result<(u64, &'static str)> {
    let mut out = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(part)?);
    let files = |k: usize| (0..plan.lists[k].pieces.len()).map(|i| dir.join(format!("{k}-{i:06}"))).collect::<Vec<_>>();
    let mut tracks = vec![];
    for (k, l) in plan.lists.iter().enumerate().filter(|_| plan.ext == "mp4") {
        tracks.extend(match l.init {
            Some(_) => Some(mp4::Track { init: std::fs::read(dir.join(format!("{k}-init")))?, pieces: Box::new(files(k).into_iter().map(std::fs::read)) }),
            None => ts::repackage(files(k))?,
        });
    }
    let mut ext = plan.ext;
    let size = if tracks.len() == plan.lists.len() {
        mp4::join(tracks, plan.lists[0].secs, &mut out)?
    } else if plan.lists.len() > 1 {
        return Err(std::io::Error::other("this site uses a sound format sofastdm can't join yet"));
    } else {
        // An unusual format: keep it exactly as the site sent it.
        if ext == "mp4" {
            ext = "ts";
        }
        let mut n = 0;
        for p in files(0) {
            n += std::io::copy(&mut std::fs::File::open(p)?, &mut out)?;
        }
        n
    };
    out.flush()?;
    out.get_ref().sync_all()?;
    drop(out);
    std::fs::remove_dir_all(dir)?;
    Ok((size, ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://site.example/v/master.m3u8?t=1").unwrap()
    }

    #[test]
    fn qualities_best_first() {
        let t = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"x, y\",URI=\"fr.m3u8\"\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",DEFAULT=YES,URI=\"en.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=100,RESOLUTION=640x360,CODECS=\"avc1.4d,mp4a.40.2\",AUDIO=\"a\"\nlow.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900,RESOLUTION=1920x1080,CODECS=\"hvc1.1\"\nhevc.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=800,RESOLUTION=1920x1080,CODECS=\"avc1.64\",AUDIO=\"a\"\n/top.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=500,RESOLUTION=720x1280\nupright.m3u8\n";
        let v = variants(t, &base()).unwrap();
        let labels: Vec<_> = v.iter().map(|(c, _)| c.label.as_str()).collect();
        assert_eq!(labels, ["1080p", "720p", "360p"]);
        assert_eq!(v[0].0.url, "https://site.example/top.m3u8");
        assert_eq!(v[0].0.audio.as_deref(), Some("https://site.example/v/en.m3u8"));
        assert_eq!(v[1].0.audio, None);
    }

    #[test]
    fn playlists() {
        let l = parse_list("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:4.5,\n#EXT-X-BYTERANGE:10@5\na.ts\n#EXTINF:4,\n#EXT-X-BYTERANGE:20\na.ts\n#EXT-X-ENDLIST", &base()).unwrap();
        assert_eq!((l.pieces[0].range, l.pieces[1].range), (Some((5, 10)), Some((15, 20))));
        assert_eq!(l.pieces[1].key.as_ref().unwrap().1[15], 8, "the IV is the piece number");
        assert_eq!(l.secs, 8.5);
        let why = |t: &str| parse_list(t, &base()).unwrap_err().to_string();
        assert!(why("#EXTM3U\n#EXTINF:4,\na.ts").contains("live"));
        assert!(why("#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\"\n").contains("copy-protected"));
        assert!(why("<html>").contains("isn't a video"));
        assert!(why("#EXTM3U\n#EXTINF:4,\nfile:///c:/secret\n#EXT-X-ENDLIST").contains("unusable"));
    }
}
