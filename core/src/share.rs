//! Send to phone: offers one finished file to other devices on the same network.
//!
//! The address holds a long random code that only the QR code shows, works for a limited
//! time, and leads to that one file and nothing else. Nothing listens until it is used.
use axum::body::Body;
use axum::extract::{Path as P, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::{routing::{get, post}, Json, Router};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Serialize;
use std::collections::HashMap;
use std::io::SeekFrom;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, ReadBuf, Take};

const LASTS: Duration = Duration::from_secs(30 * 60);
/// Always the same port, so Windows asks about the firewall only once.
const PORT: u16 = 47617;

struct Offer {
    path: PathBuf,
    size: u64,
    until: Instant,
    /// How far into the file a phone has got, and how many are fetching it now.
    reached: AtomicU64,
    active: AtomicUsize,
    stopped: AtomicBool,
    /// Changes when the file does, so a phone never joins two different versions.
    tag: String,
}

#[derive(Default)]
struct Offers(Mutex<HashMap<String, Arc<Offer>>>);

impl Offers {
    fn get(&self, code: &str) -> Option<Arc<Offer>> {
        let mut g = self.0.lock().unwrap();
        // A transfer that is still going may finish late.
        g.retain(|_, o| o.until > Instant::now() || o.active.load(Relaxed) > 0);
        g.get(code).cloned()
    }
    fn open(&self, code: &str) -> Option<Arc<Offer>> {
        self.get(code).filter(|o| !o.stopped.load(Relaxed))
    }
}

#[derive(Default)]
pub struct Share {
    offers: Arc<Offers>,
    at: tokio::sync::Mutex<Option<(SocketAddr, tokio::task::JoinHandle<()>)>>,
}

#[derive(Serialize)]
pub struct Link {
    pub url: String,
    pub code: String,
    /// The QR code, one string of 0 and 1 for each row.
    pub qr: Vec<String>,
}

#[derive(Serialize, PartialEq, Debug)]
pub struct Progress {
    pub sent: u64,
    pub total: u64,
    pub active: bool,
    pub stopped: bool,
}

impl Offer {
    fn progress(&self) -> Progress {
        Progress { sent: self.reached.load(Relaxed), total: self.size, active: self.active.load(Relaxed) > 0, stopped: self.stopped.load(Relaxed) }
    }
}

/// This PC's address on the network it currently uses. Sends nothing.
fn local_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() => Some(ip.into()),
        _ => None,
    }
}

impl Share {
    pub async fn offer(&self, path: PathBuf) -> Result<Link, String> {
        let ip = local_ip().ok_or("This PC isn't on a Wi-Fi or home network. Connect it to the same network as your phone.")?;
        self.offer_on(ip, path).await
    }

    pub async fn offer_on(&self, ip: IpAddr, path: PathBuf) -> Result<Link, String> {
        let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file()).ok_or("The file was moved or deleted.")?;
        let size = meta.len();
        let age = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        let tag = format!("\"{size:x}-{age:x}\"");
        let mut at = self.at.lock().await;
        // Start again if the PC has moved to another network since.
        if at.as_ref().is_none_or(|(a, _)| a.ip() != ip) {
            if let Some((_, task)) = at.take() {
                task.abort();
            }
            let l = match tokio::net::TcpListener::bind((ip, PORT)).await {
                Ok(l) => l,
                Err(_) => tokio::net::TcpListener::bind((ip, 0)).await.map_err(|e| format!("Could not open a connection for the phone: {e}"))?,
            };
            let addr = l.local_addr().map_err(|e| e.to_string())?;
            let app = Router::new().route("/{code}", get(page)).route("/{code}/file", get(file)).route("/{code}/state", get(state)).route("/{code}/stop", post(stop)).with_state(self.offers.clone());
            *at = Some((addr, tokio::spawn(async move {
                let _ = axum::serve(l, app).await;
            })));
        }
        let addr = at.as_ref().unwrap().0;
        // Opening the window again shows the transfer that is already going.
        let going = {
            let g = self.offers.0.lock().unwrap();
            g.iter().find(|(_, o)| o.path == path && o.tag == tag && o.active.load(Relaxed) > 0 && !o.stopped.load(Relaxed)).map(|(c, _)| c.clone())
        };
        let new: String = crate::disk::random().ok_or("Windows could not make a secret code.")?.iter().map(|b| format!("{b:02x}")).collect();
        let code = going.unwrap_or_else(|| {
            let offer = Offer { path, size, until: Instant::now() + LASTS, reached: 0.into(), active: 0.into(), stopped: false.into(), tag };
            self.offers.0.lock().unwrap().insert(new.clone(), Arc::new(offer));
            new
        });
        let url = format!("http://{addr}/{code}");
        let q = qrcodegen::QrCode::encode_text(&url, qrcodegen::QrCodeEcc::Medium).map_err(|_| "Could not make the QR code.")?;
        let qr = (0..q.size()).map(|y| (0..q.size()).map(|x| if q.get_module(x, y) { '1' } else { '0' }).collect()).collect();
        Ok(Link { url, code, qr })
    }

    pub fn progress(&self, code: &str) -> Option<Progress> {
        self.offers.get(code).map(|o| o.progress())
    }

    /// Ends the transfer and turns the link off.
    pub fn stop(&self, code: &str) {
        if let Some(o) = self.offers.get(code) {
            o.stopped.store(true, Relaxed);
        }
    }

    pub fn sending(&self) -> bool {
        self.offers.0.lock().unwrap().values().any(|o| o.active.load(Relaxed) > 0 && !o.stopped.load(Relaxed))
    }
}

fn gone() -> Response {
    (StatusCode::NOT_FOUND, Html(look("This link has expired", "<p>On the PC, press Send to phone again and scan the new code.</p>"))).into_response()
}

fn look(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"color-scheme\" content=\"light dark\"><title>sofastdm</title><style>\
        body{{margin:0;font:18px/1.45 system-ui,sans-serif;background:light-dark(#fffaf2,#2b1438);color:light-dark(#2b1438,#ffe8c2)}}\
        [hidden]{{display:none!important}}#bar{{height:18px;background:light-dark(#e2d5e8,#43264f);margin:0 0 10px}}#fill{{height:100%;width:0;background:#1ab3a6}}\
        button{{font:inherit;width:100%;margin-top:14px;padding:13px;border:0;background:light-dark(#e2d5e8,#43264f);color:inherit}}#state{{font-weight:600;font-variant-numeric:tabular-nums}}\
        header{{padding:18px 22px;font-weight:700;color:#fff;background:linear-gradient(#7a3078 0 25%,#96386f 0 50%,#b14167 0 75%,#c2475f 0);border-bottom:4px solid #120718}}\
        main{{padding:26px 22px}}h1{{font-size:24px;line-height:1.25;margin:0 0 8px;overflow-wrap:anywhere}}p{{margin:0 0 22px}}\
        a{{display:block;text-align:center;padding:16px;font-weight:700;font-size:20px;text-decoration:none;background:#ff9f1c;color:#2b1438;box-shadow:inset 0 -5px #d66214,inset 0 4px #ffc46b}}</style>\
        <header>sofastdm</header><main><h1>{title}</h1>{body}</main></html>"
    )
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The browser's own download manager does the transfer, so it goes on with the page closed or the
/// phone locked. The page only shows how far it has got.
const LIVE: &str = r#"<div id="live" hidden><div id="bar"><div id="fill"></div></div></div>
<p id="state" role="status"></p>
<a id="get" href="HERE/file" download>Download to this phone</a>
<button id="stop" hidden>Stop sending</button>
<p id="tip" hidden style="margin-top:22px">You can use other apps or lock the phone. The download continues in your browser.</p>
<script>
const $ = (id) => document.getElementById(id), mb = (n) => n > 1048576000 ? (n / 1073741824).toFixed(2) + " GB" : (n / 1048576).toFixed(1) + " MB";
let started = 0, last = null, speed = 0, timer;
async function look() {
  clearTimeout(timer);
  let p;
  try { p = await (await fetch("HERE/state", { cache: "no-store" })).json(); } catch { p = null; }
  if (!p) $("state").textContent = started ? "Can't reach the PC right now. The download may still be going." : "";
  else if (p.gone || p.stopped) {
    $("state").textContent = p.stopped ? "Sending was stopped. To start again, press Send to phone on the PC." : "This link has expired.";
    for (const id of ["get", "stop", "live", "tip"]) $(id).hidden = true;
    return;
  } else {
    const done = p.sent >= p.total && !p.active, now = Date.now();
    if (last && p.active && now > last.t) speed = speed * 0.6 + Math.max(0, p.sent - last.n) / (now - last.t) * 1000 * 0.4;
    last = { t: now, n: p.sent };
    const busy = p.active || (p.sent > 0 && !done);
    $("live").hidden = !busy && !done;
    $("fill").style.width = (p.total ? p.sent / p.total * 100 : 100) + "%";
    $("state").textContent = done && p.sent ? "Finished. Look in your phone's downloads."
      : p.active ? Math.floor(p.sent / p.total * 100) + "%, " + mb(p.sent) + " of " + mb(p.total) + (speed > 1000 ? ", " + mb(speed) + "/s" : "")
      : p.sent ? "Paused at " + Math.floor(p.sent / p.total * 100) + "%. Continue it from your browser's downloads, or start again."
      : now - started < 15000 ? "Starting. Your browser may ask you to confirm." : "";
    $("stop").hidden = $("tip").hidden = !busy;
    $("get").hidden = p.active;
    $("get").textContent = p.sent ? "Download again" : "Download to this phone";
  }
  timer = setTimeout(look, 1000);
}
$("get").onclick = () => { started = Date.now(); setTimeout(look, 500); };
$("stop").onclick = async () => { $("stop").disabled = true; try { await fetch("HERE/stop", { method: "POST" }); } catch {} $("stop").disabled = false; look(); };
document.addEventListener("visibilitychange", () => { if (!document.hidden) look(); });
look();
</script>"#;

async fn state(State(s): State<Arc<Offers>>, P(code): P<String>) -> Response {
    match s.get(&code) {
        Some(o) => Json(o.progress()).into_response(),
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "gone": true }))).into_response(),
    }
}

async fn stop(State(s): State<Arc<Offers>>, P(code): P<String>) -> StatusCode {
    match s.get(&code) {
        Some(o) => {
            o.stopped.store(true, Relaxed);
            StatusCode::NO_CONTENT
        }
        None => StatusCode::NOT_FOUND,
    }
}

async fn page(State(s): State<Arc<Offers>>, P(code): P<String>) -> Response {
    let Some(o) = s.open(&code) else { return gone() };
    let name = o.path.file_name().unwrap_or_default().to_string_lossy();
    let mb = o.size as f64 / 1_048_576.0;
    let size = if mb >= 1000.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{:.1} MB", mb.max(0.1)) };
    Html(look(&escape(&name), &format!("<p>{size}</p>{}", LIVE.replace("HERE", &format!("/{code}"))))).into_response()
}

/// Reads the file while noting how far the phone has got.
struct Counted {
    file: Take<tokio::fs::File>,
    at: u64,
    offer: Arc<Offer>,
}
impl AsyncRead for Counted {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        if self.offer.stopped.load(Relaxed) {
            return Poll::Ready(Err(std::io::Error::other("stopped")));
        }
        let before = buf.filled().len();
        let r = Pin::new(&mut self.file).poll_read(cx, buf);
        self.at += (buf.filled().len() - before) as u64;
        self.offer.reached.fetch_max(self.at, Relaxed);
        r
    }
}
impl Drop for Counted {
    fn drop(&mut self) {
        self.offer.active.fetch_sub(1, Relaxed);
    }
}

/// The part of the file a "bytes=" header asks for, as (first, end).
fn part(h: &HeaderMap, size: u64) -> Option<(u64, u64)> {
    let (a, b) = h.get(header::RANGE)?.to_str().ok()?.strip_prefix("bytes=")?.split_once('-')?;
    let (from, to) = match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(a), Ok(b)) => (a, b.saturating_add(1).min(size)),
        (Ok(a), Err(_)) if b.is_empty() => (a, size),
        (Err(_), Ok(n)) if a.is_empty() => (size.saturating_sub(n), size),
        _ => return None,
    };
    (from < to).then_some((from, to))
}

async fn file(State(s): State<Arc<Offers>>, P(code): P<String>, h: HeaderMap) -> Response {
    let Some(o) = s.open(&code) else { return gone() };
    let Ok(mut f) = tokio::fs::File::open(&o.path).await else { return gone() };
    // A phone that continues an old download gets the rest only if the file is still the same.
    let same = h.get(header::IF_RANGE).is_none_or(|v| v.as_bytes() == o.tag.as_bytes());
    let range = part(&h, o.size).filter(|_| same);
    let (from, to) = range.unwrap_or((0, o.size));
    if f.seek(SeekFrom::Start(from)).await.is_err() {
        return gone();
    }
    let name = o.path.file_name().unwrap_or_default().to_string_lossy();
    let mime = match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    };
    let mut r = Response::builder()
        .status(if range.is_some() { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK })
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, to - from)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, &o.tag)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename*=UTF-8''{}", utf8_percent_encode(&name, NON_ALPHANUMERIC)));
    if range.is_some() {
        r = r.header(header::CONTENT_RANGE, format!("bytes {from}-{}/{}", to - 1, o.size));
    }
    if from == 0 && o.active.load(Relaxed) == 0 {
        o.reached.store(0, Relaxed);
    }
    o.active.fetch_add(1, Relaxed);
    let body = Counted { file: f.take(to - from), at: from, offer: o };
    r.body(Body::from_stream(tokio_util::io::ReaderStream::with_capacity(body, 256 * 1024))).unwrap_or_else(|_| gone())
}
