//! The download list: queue, scheduling, settings, and saving it all between runs.
use crate::engine::{self, can_resume, Ctl, Fail, Job, Meta, Outcome, Probe, Seg};
use crate::video::{self, Video};
use crate::torrent::{self, Source, Torrents};
use crate::{disk, limiter::Limiter, log, names};
use base64::{prelude::BASE64_STANDARD as B64, Engine as _};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::runtime::Handle;
use tokio::sync::watch;
use url::Url;

const TICK: Duration = Duration::from_millis(250);
/// With automatic connections: where to begin on a new site, and the most to try.
/// Starts low: some servers refuse everything for a while after too many at once.
const AUTO: (usize, usize) = (4, 32);
/// Streams come in many small pieces, where more connections than this rarely help.
const AUTO_VIDEO: usize = 16;
const FORGET: u64 = 24 * 3600;

/// What a site was worth last time, so the next download starts at the right number of connections.
#[derive(Clone, Serialize, Deserialize)]
struct Site {
    conns: usize,
    capped: bool,
    when: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Started { name: String },
    Done { name: String },
    Failed { name: String, why: String },
}
type Listener = Box<dyn Fn(Event) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
}

#[derive(Clone, Serialize, Deserialize)]
struct Item {
    id: u64,
    url: String,
    name: String,
    /// False until the server has told us the real name.
    named: bool,
    dest: Option<PathBuf>,
    state: State,
    error: Option<String>,
    meta: Option<Meta>,
    segs: Vec<Seg>,
    received: u64,
    start_at: Option<u64>,
    added: u64,
    /// Cookies and similar headers, encrypted with the Windows account.
    secret: Option<String>,
    /// Set when this is a stream in pieces rather than one file.
    video: Option<Video>,
    /// The link is a magnet link or leads to a .torrent file.
    #[serde(default)]
    torrent: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub dir: PathBuf,
    pub sort: bool,
    pub max_active: usize,
    /// Used when `auto_conns` is off.
    pub conns: usize,
    pub auto_conns: bool,
    /// KB per second, 0 = unlimited.
    pub limit_kb: u64,
    /// Bring the window up when a download starts.
    pub popup: bool,
    /// Torrents also send to others while they download. KB per second, 0 = unlimited.
    pub upload_kb: u64,
    pub notify: bool,
    pub check_updates: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let dir = dirs::download_dir().or_else(dirs::home_dir).unwrap_or_else(|| "C:\\".into());
        Settings { dir, sort: true, max_active: 3, conns: 16, auto_conns: true, limit_kb: 0, popup: true, upload_kb: 100, notify: true, check_updates: true }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Data {
    next_id: u64,
    settings: Settings,
    items: Vec<Item>,
    sites: HashMap<String, Site>,
}

struct Active {
    ctl: Arc<Ctl>,
    last: u64,
    speed: f64,
}

struct Inner {
    data: Data,
    active: HashMap<u64, Active>,
    /// Connections already opened by the browser hand-off, waiting to be used.
    probes: HashMap<u64, Probe>,
    /// Removed while running: the task deletes the partial file when it stops.
    removed: HashSet<u64>,
}

pub struct Manager {
    inner: Mutex<Inner>,
    client: reqwest::Client,
    limiter: Arc<Limiter>,
    rt: Handle,
    file: PathBuf,
    dirty: AtomicBool,
    closing: AtomicBool,
    saving: Mutex<()>,
    changed: watch::Sender<u64>,
    listener: OnceLock<Listener>,
    torrents: Torrents,
}

#[derive(Default)]
pub struct Add {
    pub url: String,
    pub name: Option<String>,
    pub headers: Vec<(String, String)>,
    pub start_at: Option<u64>,
    pub probe: Option<Probe>,
    pub video: Option<Video>,
}

#[derive(Serialize)]
pub struct View {
    pub id: u64,
    pub url: String,
    pub name: String,
    pub category: &'static str,
    pub state: State,
    pub error: Option<String>,
    pub total: Option<u64>,
    pub received: u64,
    pub speed: u64,
    pub conns: usize,
    pub resumable: bool,
    pub torrent: bool,
    /// Finished as a folder of files.
    pub folder: bool,
    pub start_at: Option<u64>,
    pub added: u64,
    pub path: Option<PathBuf>,
    pub segs: Vec<(u64, u64, u64, bool)>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn header_map(h: &[(String, String)]) -> HeaderMap {
    let mut m = HeaderMap::new();
    for (k, v) in h {
        if let (Ok(k), Ok(v)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_bytes(v.as_bytes())) {
            m.insert(k, v);
        }
    }
    m
}

fn parse_url(s: &str) -> Result<Url, String> {
    let u = Url::parse(s.trim()).map_err(|_| "This isn't a valid link.".to_string())?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err("Only http and https links can be downloaded.".into());
    }
    Ok(u)
}

/// Servers sometimes give a name with no extension; the content type usually tells.
fn with_ext(name: String, mime: &str) -> String {
    if name.contains('.') {
        return name;
    }
    let ext = match mime.split(';').next().unwrap_or("").trim() {
        "application/pdf" => ".pdf",
        "application/zip" | "application/x-zip-compressed" => ".zip",
        "video/mp4" => ".mp4",
        "video/webm" => ".webm",
        "audio/mpeg" => ".mp3",
        "image/jpeg" => ".jpg",
        "image/png" => ".png",
        "text/html" => ".html",
        "text/plain" => ".txt",
        _ => "",
    };
    name + ext
}

impl Manager {
    /// Loads the saved list and starts the queue. Interrupted downloads continue.
    pub fn open(file: PathBuf, rt: Handle) -> Arc<Self> {
        let mut data: Data = match std::fs::read(&file) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|_| {
                let _ = std::fs::rename(&file, file.with_extension("damaged.json"));
                Data::default()
            }),
            Err(_) => Data::default(),
        };
        for i in &mut data.items {
            if i.state == State::Running {
                i.state = State::Queued;
            }
        }
        let m = Arc::new(Manager {
            limiter: Arc::new(Limiter::new(data.settings.limit_kb * 1024)),
            inner: Mutex::new(Inner { data, active: HashMap::new(), probes: HashMap::new(), removed: HashSet::new() }),
            client: engine::client(),
            rt: rt.clone(),
            file,
            dirty: AtomicBool::new(true),
            closing: AtomicBool::new(false),
            saving: Mutex::new(()),
            changed: watch::Sender::new(1),
            listener: OnceLock::new(),
            torrents: Torrents::default(),
        });
        rt.spawn(m.clone().tick());
        rt.spawn(m.clone().autosave());
        m
    }

    /// Told when a download starts, finishes or fails. Continuing an earlier one is not a start.
    pub fn listen(&self, f: impl Fn(Event) + Send + Sync + 'static) {
        let _ = self.listener.set(Box::new(f));
    }

    fn tell(&self, e: Event) {
        if let Some(f) = self.listener.get() {
            f(e);
        }
    }

    fn touch(&self) {
        self.dirty.store(true, SeqCst);
        self.changed.send_modify(|n| *n += 1);
    }

    /// Waits until there is something new to show: at once if the list changed since `seen`,
    /// in a moment while something downloads, and otherwise only when something happens.
    pub async fn wait_change(&self, seen: u64) -> u64 {
        let mut rx = self.changed.subscribe();
        if *rx.borrow_and_update() == seen {
            if self.active_count() > 0 {
                let _ = tokio::time::timeout(Duration::from_millis(400), rx.changed()).await;
            } else {
                let _ = rx.changed().await;
            }
        }
        let now = *rx.borrow();
        now
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Adds a .torrent file from this PC. A copy is kept, so the original can be deleted.
    pub fn add_torrent_file(&self, file: &Path) -> Result<u64, String> {
        let meta = std::fs::metadata(file).map_err(|e| format!("{} can't be opened: {e}", file_name(file)))?;
        if !meta.is_file() || meta.len() > torrent::MAX_FILE {
            return Err(format!("{} isn't a torrent file.", file_name(file)));
        }
        let b = std::fs::read(file).map_err(|e| format!("{} can't be opened: {e}", file_name(file)))?;
        if b.first() != Some(&b'd') {
            return Err(format!("{} isn't a torrent file.", file_name(file)));
        }
        let url = Url::from_file_path(file).map_err(|_| "Choose a file on this PC.")?;
        let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        self.insert(url, Add { name: Some(name), ..Default::default() }, Some(&b))
    }

    fn torrent_copy(&self, id: u64) -> PathBuf {
        self.file.with_file_name("torrents").join(format!("{id}.torrent"))
    }

    pub fn add(&self, mut a: Add) -> Result<u64, String> {
        let url = if torrent::is_magnet(&a.url) {
            a.name = a.name.or_else(|| torrent::magnet_name(a.url.trim())).or(Some("Torrent".into()));
            Url::parse(a.url.trim()).map_err(|_| "This isn't a valid link.".to_string())?
        } else {
            parse_url(&a.url)?
        };
        self.insert(url, a, None)
    }

    fn insert(&self, url: Url, a: Add, torrent_file: Option<&[u8]>) -> Result<u64, String> {
        let is_torrent = !matches!(url.scheme(), "http" | "https") || url.path().to_ascii_lowercase().ends_with(".torrent");
        let secret = if a.headers.is_empty() {
            None
        } else {
            let json = serde_json::to_vec(&a.headers).map_err(|e| e.to_string())?;
            Some(B64.encode(disk::protect(&json).ok_or("Windows could not encrypt the login data.")?))
        };
        let mut g = self.inner.lock().unwrap();
        if let Some(i) = g.data.items.iter().find(|i| i.url == url.as_str() && !matches!(i.state, State::Done | State::Failed)) {
            return Ok(i.id);
        }
        g.data.next_id += 1;
        let id = g.data.next_id;
        if let Some(b) = torrent_file {
            let p = self.torrent_copy(id);
            std::fs::create_dir_all(p.parent().unwrap()).and_then(|_| std::fs::write(p, b)).map_err(|e| format!("The torrent could not be saved: {e}"))?;
        }
        log::line(format!("#{id} added, {}", if is_torrent { "a torrent" } else { url.host_str().unwrap_or("") }));
        let named = a.name.is_some();
        let video = a.video.or_else(|| video::is_playlist(&url).then(Video::default));
        let name = names::sanitize(&a.name.or_else(|| names::from_url(&url)).unwrap_or_default());
        if let Some(p) = a.probe {
            g.probes.insert(id, p);
        }
        g.data.items.push(Item {
            id,
            url: url.into(),
            name,
            named,
            dest: None,
            state: State::Queued,
            error: None,
            meta: None,
            segs: vec![],
            received: 0,
            start_at: a.start_at,
            added: now(),
            secret,
            video,
            torrent: is_torrent,
        });
        self.touch();
        Ok(id)
    }

    pub fn pause(&self, id: u64) {
        let mut g = self.inner.lock().unwrap();
        if let Some(i) = g.data.items.iter_mut().find(|i| i.id == id && matches!(i.state, State::Queued | State::Running)) {
            i.state = State::Paused;
            log::line(format!("#{id} paused"));
        }
        if let Some(a) = g.active.get(&id) {
            a.ctl.cancel.cancel();
        }
        self.touch();
    }

    /// Continues a paused download, retries a failed one, or starts a scheduled one now.
    pub fn resume(&self, id: u64) {
        let mut g = self.inner.lock().unwrap();
        if let Some(i) = g.data.items.iter_mut().find(|i| i.id == id && !matches!(i.state, State::Done | State::Running)) {
            i.state = State::Queued;
            i.error = None;
            i.start_at = None;
            log::line(format!("#{id} resumed"));
        }
        self.touch();
    }

    pub fn pause_all(&self) {
        for id in self.ids(|s| matches!(s, State::Queued | State::Running)) {
            self.pause(id);
        }
    }

    pub fn resume_all(&self) {
        for id in self.ids(|s| matches!(s, State::Paused | State::Failed)) {
            self.resume(id);
        }
    }

    fn ids(&self, f: impl Fn(State) -> bool) -> Vec<u64> {
        self.inner.lock().unwrap().data.items.iter().filter(|i| f(i.state)).map(|i| i.id).collect()
    }

    /// Takes a download off the list. Unfinished data is deleted; finished files are kept.
    pub fn remove(&self, id: u64) {
        let mut g = self.inner.lock().unwrap();
        g.probes.remove(&id);
        let Some(p) = g.data.items.iter().position(|i| i.id == id) else { return };
        let item = g.data.items.remove(p);
        if item.torrent {
            let _ = std::fs::remove_file(self.torrent_copy(id));
        }
        log::line(format!("#{id} removed from the list"));
        if let Some(a) = g.active.get(&id) {
            a.ctl.cancel.cancel();
            g.removed.insert(id);
        } else if let (Some(d), true) = (&item.dest, item.state != State::Done) {
            discard(d);
        }
        self.touch();
    }

    pub fn clear_done(&self) {
        self.inner.lock().unwrap().data.items.retain(|i| i.state != State::Done);
        self.touch();
    }

    pub fn finished_path(&self, id: u64) -> Option<PathBuf> {
        let g = self.inner.lock().unwrap();
        g.data.items.iter().find(|i| i.id == id && i.state == State::Done)?.dest.clone()
    }

    pub fn settings(&self) -> Settings {
        self.inner.lock().unwrap().data.settings.clone()
    }

    pub fn set_settings(&self, mut s: Settings) -> Result<(), String> {
        if !s.dir.is_absolute() {
            return Err("Choose a full folder path, like C:\\Downloads.".into());
        }
        std::fs::create_dir_all(&s.dir).map_err(|e| format!("That folder can't be used: {e}"))?;
        s.max_active = s.max_active.clamp(1, 20);
        s.conns = s.conns.clamp(1, 32);
        self.limiter.set(s.limit_kb.saturating_mul(1024));
        self.torrents.set_limits(s.limit_kb, s.upload_kb);
        self.inner.lock().unwrap().data.settings = s;
        self.touch();
        Ok(())
    }

    pub fn active_count(&self) -> usize {
        self.inner.lock().unwrap().active.len()
    }

    pub fn snapshot(&self) -> Vec<View> {
        let g = self.inner.lock().unwrap();
        g.data
            .items
            .iter()
            .map(|i| {
                let a = g.active.get(&i.id);
                let segs = a.map(|a| a.ctl.segs()).unwrap_or_else(|| i.segs.clone());
                View {
                    id: i.id,
                    url: i.url.clone(),
                    name: i.name.clone(),
                    category: names::category(&i.name),
                    state: i.state,
                    error: i.error.clone(),
                    total: i.meta.as_ref().and_then(|m| m.total),
                    received: a.map_or(i.received, |a| a.ctl.received()),
                    speed: a.map_or(0, |a| a.speed as u64),
                    conns: a.map_or(0, |a| a.ctl.conns()),
                    resumable: i.meta.as_ref().is_some_and(|m| m.ranges),
                    torrent: i.torrent,
                    folder: i.torrent && i.state == State::Done && i.dest.as_ref().is_some_and(|d| d.is_dir()),
                    start_at: i.start_at,
                    added: i.added,
                    path: i.dest.clone(),
                    segs: segs.iter().map(|s| (s.start, s.end, s.claimed.max(s.written), s.active)).collect(),
                }
            })
            .collect()
    }

    async fn tick(self: Arc<Self>) {
        let mut every = tokio::time::interval(TICK);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last = Instant::now();
        let mut rx = self.changed.subscribe();
        loop {
            every.tick().await;
            rx.borrow_and_update();
            let idle = {
                let g = self.inner.lock().unwrap();
                g.active.is_empty() && !g.data.items.iter().any(|i| i.state == State::Queued)
            };
            // Nothing to run: sleep until the list changes.
            if idle && !self.closing.load(SeqCst) {
                let _ = rx.changed().await;
            }
            if self.closing.load(SeqCst) {
                return;
            }
            let dt = last.elapsed().as_secs_f64().max(0.001);
            last = Instant::now();
            let mut g = self.inner.lock().unwrap();
            for a in g.active.values_mut() {
                let r = a.ctl.received();
                let v = r.saturating_sub(a.last) as f64 / dt;
                // Smooth over roughly a second so the number is readable.
                a.speed = if a.speed == 0.0 { v } else { a.speed * 0.75 + v * 0.25 };
                a.last = r;
            }
            let t = now();
            while g.active.len() < g.data.settings.max_active {
                let Some(p) = g.data.items.iter().position(|i| {
                    i.state == State::Queued && i.start_at.is_none_or(|s| s <= t) && !g.active.contains_key(&i.id)
                }) else {
                    break;
                };
                let conns = if g.data.settings.auto_conns { AUTO_VIDEO } else { g.data.settings.conns };
                let item = &mut g.data.items[p];
                item.state = State::Running;
                item.start_at = None;
                let item = item.clone();
                let ctl = Ctl::new(item.segs.clone());
                g.active.insert(item.id, Active { ctl: ctl.clone(), last: ctl.received(), speed: 0.0 });
                let probe = g.probes.remove(&item.id);
                self.touch();
                self.rt.spawn(self.clone().drive(item, ctl, probe, conns));
            }
        }
    }

    /// Runs one download from start to finish and records how it ended.
    async fn drive(self: Arc<Self>, item: Item, ctl: Arc<Ctl>, probe: Option<Probe>, conns: usize) {
        let id = item.id;
        let (t0, had) = (Instant::now(), ctl.received());
        log::line(format!("#{id} {}", if had > 0 { "continuing" } else { "starting" }));
        let mut r = self.attempt(&item, &ctl, probe, conns).await;
        if r == Err(Fail::Changed) {
            // The partial data belongs to a different version of the file. Start over, once.
            log::line(format!("#{id} the file changed on the server, starting over"));
            ctl.reset();
            r = self.attempt(&item, &ctl, None, conns).await;
        }
        let mut g = self.inner.lock().unwrap();
        g.active.remove(&id);
        self.touch();
        let gone = g.removed.remove(&id);
        let Some(i) = g.data.items.iter_mut().find(|i| i.id == id) else {
            drop(g);
            if gone && r != Ok(Outcome::Done) {
                if let Some(d) = ctl.dest.lock().unwrap().take().or(item.dest) {
                    discard(&d);
                }
            }
            return;
        };
        i.received = ctl.received();
        i.segs = if i.meta.as_ref().is_some_and(|m| m.ranges) { ctl.segs() } else { vec![] };
        let (name, mut event) = (i.name.clone(), None);
        match r {
            Ok(Outcome::Done) => {
                let (n, s) = (i.received.saturating_sub(had) as f64 / 1e6, t0.elapsed().as_secs_f64());
                log::line(format!("#{id} finished: {name}, {n:.1} MB in {s:.0} s, {:.2} MB/s", n / s.max(0.001)));
                event = Some(Event::Done { name });
                i.state = State::Done;
                i.error = None;
                i.segs.clear();
                i.secret = None;
            }
            Ok(Outcome::Paused) => {}
            Err(e) if i.state == State::Running => {
                i.state = State::Failed;
                i.error = Some(e.to_string());
                log::line(format!("#{id} failed: {e}"));
                event = Some(Event::Failed { name, why: e.to_string() });
            }
            Err(_) => {}
        }
        drop(g);
        if let Some(e) = event {
            self.tell(e);
        }
    }

    async fn attempt(&self, item: &Item, ctl: &Arc<Ctl>, probe: Option<Probe>, conns: usize) -> Result<Outcome, Fail> {
        if item.torrent && !item.url.starts_with("http") {
            return self.attempt_torrent(item, HeaderMap::new(), ctl).await;
        }
        let url = parse_url(&item.url).map_err(Fail::Net)?;
        let headers = item
            .secret
            .as_ref()
            .and_then(|s| disk::unprotect(&B64.decode(s).ok()?))
            .and_then(|b| serde_json::from_slice::<Vec<(String, String)>>(&b).ok())
            .map(|h| header_map(&h))
            .unwrap_or_default();

        if item.torrent {
            return self.attempt_torrent(item, headers, ctl).await;
        }
        if let Some(v) = &item.video {
            return self.attempt_video(item, v, url, headers, ctl, conns).await;
        }

        let have_part = item.dest.as_ref().is_some_and(|d| names::part_path(d).exists());
        if !have_part {
            ctl.reset();
        }
        let start = ctl.first_missing();
        let mut p = match probe.filter(|_| start == 0) {
            Some(p) => p,
            None => match self.probe_retry(&url, &headers, start, ctl).await? {
                Some(p) => p,
                None => return Ok(Outcome::Paused),
            },
        };
        if ctl.has_segs() && !item.meta.as_ref().is_some_and(|m| can_resume(m, &p)) {
            ctl.reset();
            if start != 0 {
                p = match self.probe_retry(&url, &headers, 0, ctl).await? {
                    Some(p) => p,
                    None => return Ok(Outcome::Paused),
                };
            }
        }

        // Read the destination again: an earlier attempt in this run may have set it.
        let known = ctl.dest.lock().unwrap().clone().or_else(|| item.dest.clone().filter(|_| have_part));
        let fresh = known.is_none();
        let dest = match known {
            Some(d) => d,
            None => {
                let name = if item.named { item.name.clone() } else { p.name.clone().unwrap_or_else(|| item.name.clone()) };
                let name = names::sanitize(&with_ext(name, &p.mime));
                let s = self.settings();
                let dir = if s.sort { s.dir.join(names::category(&name)) } else { s.dir };
                names::reserve(&dir, &name).map_err(|e| Fail::Disk(e.to_string()))?
            }
        };
        *ctl.dest.lock().unwrap() = Some(dest.clone());
        if let Some(i) = self.inner.lock().unwrap().data.items.iter_mut().find(|i| i.id == item.id) {
            i.name = file_name(&dest);
            i.named = true;
            i.dest = Some(dest.clone());
            i.meta = Some(p.meta.clone());
        }
        self.touch();
        if fresh {
            self.started(item.id, &dest);
        }

        let host = url.host_str().unwrap_or("").to_string();
        let (start_conns, max_conns) = {
            let g = self.inner.lock().unwrap();
            let site = g.data.sites.get(&host).filter(|s| s.when + FORGET > now());
            match (g.data.settings.auto_conns, g.data.settings.limit_kb, site) {
                (false, ..) => (conns, conns),
                // With a speed limit there is nothing to learn from trying more.
                (true, 1.., _) => (8, 8),
                (true, 0, Some(s)) if s.capped => (s.conns, s.conns),
                (true, 0, Some(s)) => (s.conns, AUTO.1),
                (true, 0, None) => AUTO,
            }
        };
        let part = names::part_path(&dest);
        let job = Job {
            client: self.client.clone(),
            url,
            headers,
            part: part.clone(),
            start_conns,
            max_conns,
            limiter: self.limiter.clone(),
            ctl: ctl.clone(),
        };
        let out = engine::run(job, p).await;
        if let Some(l) = ctl.learned() {
            let (id, most) = (item.id, if l.capped { "the site allows" } else { "best for this site:" });
            log::line(format!("#{id} {most} {} connections", l.conns));
            let mut g = self.inner.lock().unwrap();
            g.data.sites.retain(|_, s| s.when + FORGET > now());
            g.data.sites.insert(host, Site { conns: l.conns, capped: l.capped, when: now() });
        }
        let out = out?;
        if out == Outcome::Done {
            self.finish_item(item.id, &part, &dest)?;
        }
        Ok(out)
    }

    fn started(&self, id: u64, dest: &Path) {
        let name = file_name(dest);
        log::line(format!("#{id} is {name}"));
        self.tell(Event::Started { name });
    }

    fn finish_item(&self, id: u64, part: &Path, dest: &Path) -> Result<(), Fail> {
        let fin = finish(part, dest).map_err(|e| Fail::Disk(e.to_string()))?;
        disk::mark_of_the_web(&fin);
        self.edit(id, |i| {
            i.name = file_name(&fin);
            i.dest = Some(fin);
        });
        Ok(())
    }

    fn edit(&self, id: u64, f: impl FnOnce(&mut Item)) {
        if let Some(i) = self.inner.lock().unwrap().data.items.iter_mut().find(|i| i.id == id) {
            f(i);
        }
        self.touch();
    }

    async fn attempt_video(&self, item: &Item, v: &Video, url: Url, headers: HeaderMap, ctl: &Arc<Ctl>, conns: usize) -> Result<Outcome, Fail> {
        let plan = tokio::select! {
            p = video::plan(&self.client, &url, v, &headers) => p?,
            _ = ctl.cancel.cancelled() => return Ok(Outcome::Paused),
        };
        let known = item.dest.clone().filter(|d| names::part_path(d).exists());
        let fresh = known.is_none();
        let dest = match known {
            Some(d) => d,
            None => {
                let stem = [".m3u8", ".mpd"].iter().find_map(|e| item.name.strip_suffix(e)).unwrap_or(&item.name);
                let name = names::sanitize(&format!("{stem}.{}", plan.ext));
                let s = self.settings();
                let dir = if s.sort { s.dir.join(names::category(&name)) } else { s.dir };
                names::reserve(&dir, &name).map_err(|e| Fail::Disk(e.to_string()))?
            }
        };
        *ctl.dest.lock().unwrap() = Some(dest.clone());
        self.edit(item.id, |i| {
            i.name = file_name(&dest);
            i.dest = Some(dest.clone());
        });
        if fresh {
            self.started(item.id, &dest);
        }
        let (part, plan_ext) = (names::part_path(&dest), plan.ext);
        let run = video::Run { client: self.client.clone(), headers, limiter: self.limiter.clone(), ctl: ctl.clone(), part: part.clone(), conns };
        let out = video::run(run, plan, |m| self.edit(item.id, |i| i.meta = Some(m))).await?;
        let Some(ext) = out else { return Ok(Outcome::Paused) };
        let dest = if ext == plan_ext { dest } else { dest.with_extension(ext) };
        self.finish_item(item.id, &part, &dest)?;
        Ok(Outcome::Done)
    }

    async fn torrent_bytes(&self, item: &Item, headers: HeaderMap) -> Result<Source, Fail> {
        if let Ok(b) = std::fs::read(self.torrent_copy(item.id)) {
            return Ok(Source::File(b.into()));
        }
        if torrent::is_magnet(&item.url) {
            return Ok(Source::Magnet(item.url.clone()));
        }
        let url = parse_url(&item.url).map_err(|_| Fail::Torrent("The torrent file is gone. Add it again.".into()))?;
        let r = self.client.get(url).headers(headers).timeout(Duration::from_secs(60)).send().await.map_err(engine::net)?;
        if !r.status().is_success() {
            return Err(Fail::Http(r.status().as_u16()));
        }
        if r.content_length().is_some_and(|n| n > torrent::MAX_FILE) {
            return Err(Fail::Torrent("This isn't a working torrent file.".into()));
        }
        Ok(Source::File(r.bytes().await.map_err(engine::net)?))
    }

    async fn attempt_torrent(&self, item: &Item, headers: HeaderMap, ctl: &Arc<Ctl>) -> Result<Outcome, Fail> {
        let io = |e: std::io::Error| Fail::Disk(e.to_string());
        let s = self.settings();
        let limits = (s.limit_kb, s.upload_kb);
        let find = async { self.torrents.find(self.torrent_bytes(item, headers).await?, limits.0, limits.1).await };
        let found = tokio::select! {
            r = find => r?,
            _ = ctl.cancel.cancelled() => return Ok(Outcome::Paused),
        };
        // Kept, so continuing later doesn't have to ask around for it again.
        let copy = self.torrent_copy(item.id);
        std::fs::create_dir_all(copy.parent().unwrap()).and_then(|_| std::fs::write(&copy, &found.bytes)).map_err(io)?;

        let known = item.dest.clone().filter(|d| names::part_path(d).is_dir());
        let fresh = known.is_none();
        let dest = match known {
            Some(d) => d,
            None => {
                let name = names::sanitize(&found.name);
                let kind = if found.single.is_some() { names::category(&name) } else { "Torrents" };
                let dir = if s.sort { s.dir.join(kind) } else { s.dir };
                names::reserve_folder(&dir, &name).map_err(io)?
            }
        };
        let part = names::part_path(&dest);
        let have = if fresh { 0 } else { item.received };
        if let (Some(free), need) = (disk::free_space(&part), found.total.saturating_sub(have)) {
            if free < need {
                if fresh {
                    let _ = std::fs::remove_dir(&part);
                }
                return Err(Fail::Disk(format!("not enough free space ({} MB needed, {} MB free)", need >> 20, free >> 20)));
            }
        }
        *ctl.dest.lock().unwrap() = Some(dest.clone());
        self.edit(item.id, |i| {
            i.name = file_name(&dest);
            i.dest = Some(dest.clone());
            i.meta = Some(Meta { total: Some(found.total), ranges: true, ..Default::default() });
        });
        if fresh {
            self.started(item.id, &dest);
        }
        let trackers = Url::parse(&item.url).map(|u| u.query_pairs().filter(|(k, _)| k == "tr").map(|(_, v)| v.into_owned()).collect()).unwrap_or_default();
        let out = self.torrents.run(&found, trackers, &part, ctl, limits).await?;
        if out == Outcome::Paused {
            return Ok(out);
        }
        match &found.single {
            Some(f) => {
                let file = part.join(f);
                self.finish_item(item.id, &file, &dest)?;
                let _ = std::fs::remove_dir(&part);
            }
            None => {
                mark_all(&part);
                self.finish_item(item.id, &part, &dest)?;
            }
        }
        let _ = std::fs::remove_file(copy);
        Ok(out)
    }

    async fn probe_retry(&self, url: &Url, h: &HeaderMap, start: u64, ctl: &Ctl) -> Result<Option<Probe>, Fail> {
        let mut n = 0;
        loop {
            let r = tokio::select! {
                r = engine::probe(&self.client, url, h, start) => r,
                _ = ctl.cancel.cancelled() => return Ok(None),
            };
            match r {
                Ok(p) => return Ok(Some(p)),
                Err(Fail::Net(_) | Fail::Http(408 | 429 | 500..=599)) if n < 4 => n += 1,
                Err(e) => return Err(e),
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1 << n)) => {}
                _ = ctl.cancel.cancelled() => return Ok(None),
            }
        }
    }

    async fn autosave(self: Arc<Self>) {
        let mut n = 0u32;
        let mut rx = self.changed.subscribe();
        loop {
            rx.borrow_and_update();
            if !self.dirty.load(SeqCst) && self.active_count() == 0 && !self.closing.load(SeqCst) {
                let _ = rx.changed().await;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            if self.closing.load(SeqCst) {
                return;
            }
            n += 1;
            let running = n.is_multiple_of(6) && self.active_count() > 0;
            if self.dirty.swap(false, SeqCst) || running {
                let m = self.clone();
                let _ = tokio::task::spawn_blocking(move || m.save()).await;
            }
        }
    }

    /// Writes the list to disk. Progress is flushed first, so it never claims bytes the file lacks.
    pub fn save(&self) {
        let _one = self.saving.lock().unwrap();
        let live: Vec<_> = self.inner.lock().unwrap().active.iter().map(|(k, a)| (*k, a.ctl.clone())).collect();
        let segs: Vec<_> = live.into_iter().filter_map(|(id, c)| Some((id, c.durable_segs()?))).collect();
        let json = {
            let mut g = self.inner.lock().unwrap();
            for (id, s) in segs {
                if !g.active.contains_key(&id) {
                    continue;
                }
                if let Some(i) = g.data.items.iter_mut().find(|i| i.id == id && i.meta.as_ref().is_some_and(|m| m.ranges)) {
                    i.received = s.iter().map(|x| x.written - x.start).sum();
                    i.segs = s;
                }
            }
            serde_json::to_vec(&g.data)
        };
        let write = || -> std::io::Result<()> {
            if let Some(d) = self.file.parent() {
                std::fs::create_dir_all(d)?;
            }
            let tmp = self.file.with_extension("tmp");
            let mut f = std::fs::File::create(&tmp)?;
            std::io::Write::write_all(&mut f, &json?)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &self.file)
        };
        if let Err(e) = write() {
            log::line(format!("could not save the download list: {e}"));
            eprintln!("could not save the download list: {e}");
            self.dirty.store(true, SeqCst);
        }
    }

    /// Stops everything cleanly. Running downloads continue the next time the app opens.
    pub fn shutdown(&self) {
        self.closing.store(true, SeqCst);
        self.touch();
        {
            let mut g = self.inner.lock().unwrap();
            let ids: Vec<u64> = g.active.keys().copied().collect();
            for i in g.data.items.iter_mut().filter(|i| ids.contains(&i.id) && i.state == State::Running) {
                i.state = State::Queued;
            }
            g.active.values().for_each(|a| a.ctl.cancel.cancel());
        }
        let t = Instant::now();
        while self.active_count() > 0 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.save();
    }
}

/// Takes over the list saved under the app's old name. Never replaces a newer list.
pub fn adopt_list(old: &Path, new: &Path) -> std::io::Result<bool> {
    if new.exists() || !old.exists() {
        return Ok(false);
    }
    if let Some(d) = new.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::rename(old, new).map(|_| true)
}

/// Deletes what an unfinished download left behind.
fn discard(dest: &Path) {
    let part = names::part_path(dest);
    let _ = std::fs::remove_dir_all(video::pieces_dir(&part));
    if part.is_dir() {
        // A torrent's own folder, made by reserve_folder.
        let _ = std::fs::remove_dir_all(part);
    } else {
        let _ = std::fs::remove_file(part);
    }
}

/// Marks every file in a torrent as downloaded, so Windows warns before running one.
fn mark_all(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() => mark_all(&e.path()),
            Ok(t) if t.is_file() => disk::mark_of_the_web(&e.path()),
            _ => {}
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Gives the finished file its real name, never replacing a file that appeared meanwhile.
fn finish(part: &Path, dest: &Path) -> std::io::Result<PathBuf> {
    let fin = if dest.exists() {
        let p = names::reserve(dest.parent().unwrap_or(Path::new(".")), &file_name(dest))?;
        std::fs::remove_file(names::part_path(&p))?;
        p
    } else {
        dest.to_path_buf()
    };
    // Antivirus often holds a new file open for a moment.
    let mut tries = 0;
    loop {
        match std::fs::rename(part, &fin) {
            Ok(()) => return Ok(fin),
            Err(e) if tries >= 10 => return Err(e),
            Err(_) => tries += 1,
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
