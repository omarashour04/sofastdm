//! The download engine.
//!
//! A file is cut into segments, each fetched over its own TCP connection. When a connection
//! finishes, it takes half of the largest segment still in progress, so every connection
//! stays busy until the end and one slow connection can't hold up the file.
use crate::{disk, limiter::Limiter, names};
use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use url::Url;

const MIN_SPLIT: u64 = 256 * 1024;
const WRITE_BUF: usize = 512 * 1024;
const STALL: Duration = Duration::from_secs(15);
const MAX_FAILS: u32 = 10;

#[derive(Debug, Clone, PartialEq)]
pub enum Fail {
    Http(u16),
    Net(String),
    /// The file on the server is no longer the one we started downloading.
    Changed,
    Disk(String),
    /// A stream that can't be saved, and why.
    Video(String),
    Torrent(String),
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Fail::Http(401 | 403) => write!(f, "The server refused access. The link may have expired or need a login."),
            Fail::Http(404 | 410) => write!(f, "The file is no longer at this link."),
            Fail::Http(429) => write!(f, "The server says too many requests. Try again later."),
            Fail::Http(c) => write!(f, "The server answered with error {c}."),
            Fail::Net(e) => write!(f, "Connection problem: {e}"),
            Fail::Changed => write!(f, "The file changed on the server during the download."),
            Fail::Video(e) | Fail::Torrent(e) => write!(f, "{e}"),
            Fail::Disk(e) => write!(f, "Could not write to disk: {e}"),
        }
    }
}

pub(crate) fn net(e: reqwest::Error) -> Fail {
    // The innermost cause is the useful part; the outer text repeats the URL.
    let mut src: &dyn std::error::Error = &e;
    while let Some(s) = src.source() {
        src = s;
    }
    Fail::Net(if e.is_timeout() { "timed out".into() } else { src.to_string() })
}

fn io(e: std::io::Error) -> Fail {
    Fail::Disk(e.to_string())
}

/// Bytes `[start, end)`. `claimed` is how far data has arrived, `written` how far it is in the file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Seg {
    pub start: u64,
    pub end: u64,
    pub written: u64,
    #[serde(skip)]
    pub claimed: u64,
    #[serde(skip)]
    pub active: bool,
}

impl Seg {
    fn new(start: u64, end: u64) -> Self {
        Seg { start, end, written: start, claimed: start, active: false }
    }
}

/// What identifies this exact version of the file, to resume safely.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    pub total: Option<u64>,
    pub ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

impl Meta {
    fn same_file(&self, other: &Meta) -> bool {
        self.total == other.total
            && match (&self.etag, &other.etag) {
                (Some(a), Some(b)) => a == b,
                _ => match (&self.last_modified, &other.last_modified) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                },
            }
    }

    fn if_range(&self) -> Option<&str> {
        match &self.etag {
            Some(e) if !e.starts_with("W/") => Some(e),
            _ => self.last_modified.as_deref(),
        }
    }
}

pub struct Probe {
    pub meta: Meta,
    pub final_url: Url,
    pub name: Option<String>,
    pub mime: String,
    start: u64,
    resp: Response,
}

pub fn client() -> Client {
    Client::builder()
        // HTTP/2 would push every segment through one TCP connection, defeating the point.
        .http1_only()
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(15))
        .pool_idle_timeout(Duration::from_secs(20))
        .user_agent(concat!("sofastdm/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("HTTP client")
}

fn text(h: &HeaderMap, k: header::HeaderName) -> Option<String> {
    // Servers often send raw UTF-8 here, which to_str() would reject.
    h.get(k).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
}

/// Parses "bytes 0-99/1000" into (first byte, total).
fn content_range(h: &HeaderMap) -> Option<(u64, Option<u64>)> {
    let v = text(h, header::CONTENT_RANGE)?;
    let (range, total) = v.trim().strip_prefix("bytes")?.trim().split_once('/')?;
    Some((range.split_once('-')?.0.trim().parse().ok()?, total.trim().parse().ok()))
}

/// Opens the first connection. Its response body is reused for the download itself.
pub async fn probe(client: &Client, url: &Url, headers: &HeaderMap, start: u64) -> Result<Probe, Fail> {
    let mut ranged = true;
    loop {
        let mut req = client.get(url.clone()).headers(headers.clone()).header(header::ACCEPT_ENCODING, "identity");
        if ranged {
            req = req.header(header::RANGE, format!("bytes={start}-"));
        }
        let resp = tokio::time::timeout(Duration::from_secs(30), req.send())
            .await
            .map_err(|_| Fail::Net("the server did not answer".into()))?
            .map_err(net)?;
        let h = resp.headers();
        let (total, ranges) = match resp.status() {
            StatusCode::PARTIAL_CONTENT => match content_range(h) {
                Some((s, Some(t))) if s == start => (Some(t), true),
                Some((0, None)) if start == 0 => (None, false),
                _ => return Err(Fail::Net("the server sent the wrong part of the file".into())),
            },
            StatusCode::OK => (resp.content_length(), false),
            // Empty files can't satisfy any range.
            StatusCode::RANGE_NOT_SATISFIABLE if ranged && start == 0 => {
                ranged = false;
                continue;
            }
            StatusCode::RANGE_NOT_SATISFIABLE => return Err(Fail::Changed),
            s => return Err(Fail::Http(s.as_u16())),
        };
        let name = text(h, header::CONTENT_DISPOSITION)
            .and_then(|v| names::from_disposition(&v))
            .or_else(|| names::from_url(resp.url()));
        return Ok(Probe {
            meta: Meta { total, ranges, etag: text(h, header::ETAG), last_modified: text(h, header::LAST_MODIFIED) },
            final_url: resp.url().clone(),
            name,
            mime: text(h, header::CONTENT_TYPE).unwrap_or_default(),
            start: if ranges { start } else { 0 },
            resp,
        });
    }
}

#[derive(Default)]
struct Work {
    segs: Vec<Seg>,
    alive: usize,
    fatal: Option<Fail>,
}

/// How many connections a site was worth, for the next download from it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Learned {
    pub conns: usize,
    /// The site refused more than this.
    pub capped: bool,
}

/// Live state of one download, shared with whoever is showing or saving its progress.
pub struct Ctl {
    pub cancel: CancellationToken,
    work: Mutex<Work>,
    received: AtomicU64,
    conns: AtomicUsize,
    /// The server turned some connections away.
    refused: AtomicBool,
    learned: Mutex<Option<Learned>>,
    file: Mutex<Option<Arc<File>>>,
    /// Where the finished file will go, once known.
    pub(crate) dest: Mutex<Option<PathBuf>>,
}

impl Ctl {
    pub fn new(mut segs: Vec<Seg>) -> Arc<Self> {
        for s in &mut segs {
            s.claimed = s.written;
            s.active = false;
        }
        let have = segs.iter().map(|s| s.written - s.start).sum();
        Arc::new(Ctl {
            cancel: CancellationToken::new(),
            work: Mutex::new(Work { segs, ..Default::default() }),
            received: AtomicU64::new(have),
            conns: AtomicUsize::new(0),
            refused: AtomicBool::new(false),
            learned: Mutex::new(None),
            file: Mutex::new(None),
            dest: Mutex::new(None),
        })
    }

    pub(crate) fn reset(&self) {
        self.work.lock().unwrap().segs.clear();
        self.received.store(0, Relaxed);
    }

    pub(crate) fn has_segs(&self) -> bool {
        !self.work.lock().unwrap().segs.is_empty()
    }

    pub fn received(&self) -> u64 {
        self.received.load(Relaxed)
    }

    pub(crate) fn count(&self, n: i64) {
        // Adding a negative number wraps around to a subtraction.
        self.received.fetch_add(n as u64, Relaxed);
    }

    pub(crate) fn set_received(&self, n: u64) {
        self.received.store(n, Relaxed);
    }

    pub(crate) fn set_conns(&self, n: usize) {
        self.conns.store(n, Relaxed);
    }

    /// Connections currently receiving data.
    pub fn conns(&self) -> usize {
        self.conns.load(Relaxed)
    }

    pub fn learned(&self) -> Option<Learned> {
        *self.learned.lock().unwrap()
    }

    pub fn segs(&self) -> Vec<Seg> {
        self.work.lock().unwrap().segs.clone()
    }

    /// First byte still missing, where a resume should start.
    pub fn first_missing(&self) -> u64 {
        self.work.lock().unwrap().segs.iter().filter(|s| s.written < s.end).map(|s| s.written).min().unwrap_or(0)
    }

    /// Progress that is certain to be on disk, even after a power cut. Blocking.
    pub fn durable_segs(&self) -> Option<Vec<Seg>> {
        let file = self.file.lock().unwrap().clone()?;
        let segs = self.segs();
        file.sync_data().ok()?;
        Some(segs)
    }
}

pub struct Job {
    pub client: Client,
    pub url: Url,
    pub headers: HeaderMap,
    pub part: PathBuf,
    /// More are added up to `max_conns` for as long as that makes it faster.
    pub start_conns: usize,
    pub max_conns: usize,
    pub limiter: Arc<Limiter>,
    pub ctl: Arc<Ctl>,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done,
    Paused,
}

struct Shared {
    client: Client,
    url: Url,
    headers: HeaderMap,
    meta: Meta,
    file: Arc<File>,
    limiter: Arc<Limiter>,
    ctl: Arc<Ctl>,
    stop: CancellationToken,
}

/// Checks a resumed download against what the server has now.
pub fn can_resume(old: &Meta, p: &Probe) -> bool {
    old.ranges && p.meta.ranges && old.same_file(&p.meta)
}

pub async fn run(job: Job, p: Probe) -> Result<Outcome, Fail> {
    let ctl = job.ctl.clone();
    let r = run_inner(job, p).await;
    ctl.conns.store(0, Relaxed);
    *ctl.file.lock().unwrap() = None;
    r
}

async fn run_inner(job: Job, p: Probe) -> Result<Outcome, Fail> {
    let file = Arc::new(disk::open_part(&job.part).map_err(io)?);
    *job.ctl.file.lock().unwrap() = Some(file.clone());

    if let Some(total) = p.meta.total {
        let need = total.saturating_sub(job.ctl.received());
        if let Some(free) = job.part.parent().and_then(disk::free_space) {
            if free < need {
                return Err(Fail::Disk(format!("not enough free space ({} MB needed, {} MB free)", need >> 20, free >> 20)));
            }
        }
    }

    // Cookies and logins go only to the site they were given for, not to wherever it redirects.
    let mut headers = job.headers.clone();
    if p.final_url.origin() != job.url.origin() {
        headers.remove(header::COOKIE);
        headers.remove(header::AUTHORIZATION);
    }

    let s = Arc::new(Shared {
        client: job.client,
        url: p.final_url.clone(),
        headers,
        meta: p.meta.clone(),
        file,
        limiter: job.limiter,
        stop: job.ctl.cancel.child_token(),
        ctl: job.ctl,
    });
    let result = match p.meta.total {
        Some(total) if p.meta.ranges => ranged(&s, p, total, job.start_conns.clamp(1, job.max_conns.max(1)), job.max_conns.max(1)).await,
        _ => single(&s, p, &job.url, &job.headers).await,
    };
    if result == Ok(Outcome::Done) {
        let f = s.file.clone();
        tokio::task::spawn_blocking(move || {
            disk::set_sparse(&f, false);
            f.sync_all()
        })
        .await
        .unwrap()
        .map_err(io)?;
    }
    result
}

async fn ranged(s: &Arc<Shared>, p: Probe, total: u64, start: usize, max: usize) -> Result<Outcome, Fail> {
    let mut first = None;
    {
        let mut w = s.ctl.work.lock().unwrap();
        if w.segs.is_empty() {
            s.file.set_len(0).map_err(io)?;
            disk::set_sparse(&s.file, true);
            s.file.set_len(total).map_err(io)?;
            let n = (total / MIN_SPLIT).clamp(1, start as u64);
            w.segs = (0..n).map(|i| Seg::new(total * i / n, total * (i + 1) / n)).collect();
        } else if s.file.metadata().map_err(io)?.len() != total {
            return Err(Fail::Changed);
        }
        if let Some(i) = w.segs.iter().position(|g| g.claimed == p.start && g.claimed < g.end) {
            w.segs[i].active = true;
            first = Some((i, p.resp));
        }
        w.alive = start;
    }
    let mut set = JoinSet::new();
    for _ in 0..start {
        set.spawn(worker(s.clone(), first.take()));
    }
    let mut grow = (start < max).then(|| Grow { level: start, good: start, best: 0.0, settling: true, bytes: 0, since: Instant::now() });
    let mut every = tokio::time::interval(GROW);
    every.tick().await;
    loop {
        tokio::select! {
            r = set.join_next() => match r {
                None => break,
                Some(Ok(())) => {}
                Some(Err(e)) => {
                    s.stop.cancel();
                    return Err(Fail::Net(format!("internal error: {e}")));
                }
            },
            _ = every.tick(), if grow.is_some() => {
                let g = grow.as_mut().unwrap();
                let mut w = s.ctl.work.lock().unwrap();
                if s.ctl.refused.load(Relaxed) {
                    *s.ctl.learned.lock().unwrap() = Some(Learned { conns: w.alive.max(1), capped: true });
                    grow = None;
                } else if w.alive < g.level {
                    // Nearly done: there is no work left to share out.
                    grow = None;
                } else if let Some(more) = g.step(s.ctl.received(), max) {
                    w.alive += more;
                    for _ in 0..more {
                        set.spawn(worker(s.clone(), None));
                    }
                } else {
                    *s.ctl.learned.lock().unwrap() = Some(Learned { conns: g.good, capped: false });
                    grow = None;
                }
            }
        }
    }
    let mut w = s.ctl.work.lock().unwrap();
    if w.segs.iter().all(|g| g.written == g.end) {
        return Ok(Outcome::Done);
    }
    match w.fatal.take() {
        Some(e) => Err(e),
        None if s.ctl.cancel.is_cancelled() => Ok(Outcome::Paused),
        None => Err(Fail::Net("the download stopped early".into())),
    }
}

const GROW: Duration = Duration::from_millis(800);

/// Doubles the connections, sees whether that helped, and stops when it no longer does.
struct Grow {
    level: usize,
    good: usize,
    best: f64,
    /// New connections start slowly, so the first stretch after a change isn't measured.
    settling: bool,
    bytes: u64,
    since: Instant,
}

impl Grow {
    /// How many connections to add now. None once more no longer helps.
    fn step(&mut self, received: u64, max: usize) -> Option<usize> {
        let rate = received.saturating_sub(self.bytes) as f64 / self.since.elapsed().as_secs_f64().max(0.001);
        (self.bytes, self.since) = (received, Instant::now());
        if self.settling {
            self.settling = false;
            return Some(0);
        }
        if rate <= self.best * 1.15 {
            return None;
        }
        (self.best, self.good) = (rate, self.level);
        let more = max.min(self.level * 2) - self.level;
        if more == 0 {
            return None;
        }
        self.level += more;
        self.settling = true;
        Some(more)
    }
}

/// Picks an unowned segment, or takes half of the largest one in progress.
fn take_work(w: &mut Work) -> Option<usize> {
    if let Some(i) = w.segs.iter().position(|g| !g.active && g.claimed < g.end) {
        w.segs[i].active = true;
        return Some(i);
    }
    let i = (0..w.segs.len()).filter(|&i| w.segs[i].active).max_by_key(|&i| w.segs[i].end - w.segs[i].claimed)?;
    let g = &mut w.segs[i];
    let left = g.end - g.claimed;
    if left < 2 * MIN_SPLIT {
        return None;
    }
    let mid = g.claimed + left / 2;
    let mut new = Seg::new(mid, g.end);
    g.end = mid;
    new.active = true;
    w.segs.push(new);
    Some(w.segs.len() - 1)
}

async fn worker(s: Arc<Shared>, mut first: Option<(usize, Response)>) {
    let mut fails = 0u32;
    let mut ever = false;
    let mut seen = 0;
    loop {
        let (idx, resp) = match first.take() {
            Some((i, r)) => (i, Some(r)),
            None => {
                // Deciding to leave and leaving happen under one lock, so the last worker always knows it is last.
                let mut w = s.ctl.work.lock().unwrap();
                match if s.stop.is_cancelled() { None } else { take_work(&mut w) } {
                    Some(i) => (i, None),
                    None => {
                        w.alive -= 1;
                        return;
                    }
                }
            }
        };
        let mut got = 0;
        let r = transfer(&s, idx, resp, &mut got).await;
        if got > 0 {
            ever = true;
            fails = 0;
        }
        let pause = {
            let mut w = s.ctl.work.lock().unwrap();
            w.segs[idx].active = false;
            let Err(e) = r else { continue };
            if fails == 0 {
                seen = s.ctl.received();
            }
            fails += 1;
            let others_fine = s.ctl.received() > seen;
            let give_up = match &e {
                Fail::Changed | Fail::Disk(_) => {
                    w.fatal = Some(e);
                    s.stop.cancel();
                    w.alive -= 1;
                    return;
                }
                // The server limits connections: carry on with the ones it accepted.
                Fail::Http(_) if w.alive > 1 => true,
                Fail::Http(c) if (400..500).contains(c) && !matches!(c, 408 | 429) => fails >= 3,
                Fail::Net(_) if w.alive > 1 && !ever && fails >= 3 && others_fine => true,
                _ => fails >= MAX_FAILS,
            };
            if give_up {
                if w.alive == 1 {
                    w.fatal = Some(e);
                } else if matches!(e, Fail::Http(_)) {
                    s.ctl.refused.store(true, Relaxed);
                }
                w.alive -= 1;
                return;
            }
            Duration::from_millis((250u64 << fails.min(6)).min(8000))
        };
        tokio::select! {
            _ = tokio::time::sleep(pause) => {}
            _ = s.stop.cancelled() => {}
        }
    }
}

async fn open_range(s: &Shared, from: u64, to: u64) -> Result<Response, Fail> {
    let mut req = s
        .client
        .get(s.url.clone())
        .headers(s.headers.clone())
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::RANGE, format!("bytes={}-{}", from, to - 1));
    if let Some(v) = s.meta.if_range().and_then(|v| HeaderValue::from_str(v).ok()) {
        req = req.header(header::IF_RANGE, v);
    }
    let resp = tokio::time::timeout(STALL, req.send())
        .await
        .map_err(|_| Fail::Net("the server did not answer".into()))?
        .map_err(net)?;
    match resp.status() {
        StatusCode::PARTIAL_CONTENT => {}
        StatusCode::OK | StatusCode::RANGE_NOT_SATISFIABLE => return Err(Fail::Changed),
        c => return Err(Fail::Http(c.as_u16())),
    }
    let h = resp.headers();
    let now = Meta { total: s.meta.total, ranges: true, etag: text(h, header::ETAG), last_modified: text(h, header::LAST_MODIFIED) };
    match content_range(h) {
        Some((start, total)) if start == from && total.is_none_or(|t| Some(t) == s.meta.total) && s.meta.same_file(&now) => Ok(resp),
        Some((start, _)) if start == from => Err(Fail::Changed),
        _ => Err(Fail::Net("the server sent the wrong part of the file".into())),
    }
}

struct Live<'a>(&'a Ctl);
impl<'a> Live<'a> {
    fn new(c: &'a Ctl) -> Self {
        c.conns.fetch_add(1, Relaxed);
        Live(c)
    }
}
impl Drop for Live<'_> {
    fn drop(&mut self) {
        self.0.conns.fetch_sub(1, Relaxed);
    }
}

async fn write(s: &Shared, buf: &mut Vec<u8>, off: u64) -> Result<u64, Fail> {
    let n = buf.len() as u64;
    if n == 0 {
        return Ok(0);
    }
    let (data, file) = (std::mem::take(buf), s.file.clone());
    let (mut data, r) = tokio::task::spawn_blocking(move || {
        let r = disk::write_at(&file, &data, off);
        (data, r)
    })
    .await
    .map_err(|e| Fail::Disk(e.to_string()))?;
    r.map_err(io)?;
    data.clear();
    *buf = data;
    Ok(n)
}

/// Downloads one segment until it ends, shrinks to nothing, fails, or is paused.
async fn transfer(s: &Shared, idx: usize, resp: Option<Response>, got: &mut u64) -> Result<(), Fail> {
    let (from, to) = {
        let w = s.ctl.work.lock().unwrap();
        (w.segs[idx].claimed, w.segs[idx].end)
    };
    let mut resp = match resp {
        Some(r) => r,
        None => tokio::select! {
            r = open_range(s, from, to) => r?,
            _ = s.stop.cancelled() => return Ok(()),
        },
    };
    let _live = Live::new(&s.ctl);
    let mut off = from;
    let mut buf = Vec::with_capacity(WRITE_BUF + 64 * 1024);
    let mut flushed = Instant::now();
    loop {
        let chunk = tokio::select! {
            c = tokio::time::timeout(STALL, resp.chunk()) => match c {
                Ok(Ok(Some(b))) => Ok(b),
                Ok(Ok(None)) => Err(Fail::Net("the server closed the connection early".into())),
                Ok(Err(e)) => Err(net(e)),
                Err(_) => Err(Fail::Net("the connection stalled".into())),
            },
            _ = s.stop.cancelled() => { save(s, idx, &mut buf, &mut off).await?; return Ok(()); }
        };
        let b = match chunk {
            Ok(b) => b,
            Err(e) => {
                save(s, idx, &mut buf, &mut off).await?;
                return Err(e);
            }
        };
        tokio::select! {
            _ = s.limiter.take(b.len()) => {}
            _ = s.stop.cancelled() => { save(s, idx, &mut buf, &mut off).await?; return Ok(()); }
        }
        let (n, done) = {
            let mut w = s.ctl.work.lock().unwrap();
            let g = &mut w.segs[idx];
            let n = (b.len() as u64).min(g.end - g.claimed);
            g.claimed += n;
            (n, g.claimed == g.end)
        };
        buf.extend_from_slice(&b[..n as usize]);
        *got += n;
        s.ctl.received.fetch_add(n, Relaxed);
        if done || buf.len() >= WRITE_BUF || flushed.elapsed() > Duration::from_secs(1) {
            save(s, idx, &mut buf, &mut off).await?;
            flushed = Instant::now();
        }
        if done {
            return Ok(());
        }
    }
}

async fn save(s: &Shared, idx: usize, buf: &mut Vec<u8>, off: &mut u64) -> Result<(), Fail> {
    *off += write(s, buf, *off).await?;
    s.ctl.work.lock().unwrap().segs[idx].written = *off;
    Ok(())
}

/// For servers that can't send parts of a file: one connection, and a retry starts over.
async fn single(s: &Arc<Shared>, first: Probe, url: &Url, headers: &HeaderMap) -> Result<Outcome, Fail> {
    let mut next = Some(first);
    let mut fails = 0;
    loop {
        let r = async {
            let p = match next.take() {
                Some(p) => p,
                None => probe(&s.client, url, headers, 0).await?,
            };
            stream(s, p).await
        };
        let r = tokio::select! {
            r = r => r,
            _ = s.stop.cancelled() => return Ok(Outcome::Paused),
        };
        match r {
            Ok(()) => return Ok(Outcome::Done),
            Err(e @ (Fail::Disk(_) | Fail::Http(400..=407 | 409..=428))) => return Err(e),
            Err(e) => {
                fails += 1;
                if fails >= 5 {
                    return Err(e);
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1 << fails)) => {}
            _ = s.stop.cancelled() => return Ok(Outcome::Paused),
        }
    }
}

async fn stream(s: &Arc<Shared>, p: Probe) -> Result<(), Fail> {
    let _live = Live::new(&s.ctl);
    s.file.set_len(0).map_err(io)?;
    s.ctl.received.store(0, Relaxed);
    s.ctl.work.lock().unwrap().segs.clear();
    let (mut resp, mut off, mut buf) = (p.resp, 0, Vec::with_capacity(WRITE_BUF + 64 * 1024));
    loop {
        let c = tokio::time::timeout(STALL * 2, resp.chunk())
            .await
            .map_err(|_| Fail::Net("the connection stalled".into()))?
            .map_err(net)?;
        if let Some(b) = &c {
            s.limiter.take(b.len()).await;
            buf.extend_from_slice(b);
            s.ctl.received.fetch_add(b.len() as u64, Relaxed);
        }
        if c.is_none() || buf.len() >= WRITE_BUF {
            off += write(s, &mut buf, off).await?;
        }
        if c.is_none() {
            break;
        }
    }
    match p.meta.total {
        Some(t) if t != off => Err(Fail::Net("the server closed the connection early".into())),
        _ => Ok(()),
    }
}
