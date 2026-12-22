//! Send to phone: offers one finished file to other devices on the same network.
//!
//! The address holds a long random code that only the QR code shows, works for a limited
//! time, and leads to that one file and nothing else. Nothing listens until it is used.
use axum::body::Body;
use axum::extract::{Path as P, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::{routing::get, Router};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Serialize;
use std::collections::HashMap;
use std::io::SeekFrom;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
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
        let size = std::fs::metadata(&path).ok().filter(|m| m.is_file()).ok_or("The file was moved or deleted.")?.len();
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
            let app = Router::new().route("/{code}", get(page)).route("/{code}/file", get(file)).with_state(self.offers.clone());
            *at = Some((addr, tokio::spawn(async move {
                let _ = axum::serve(l, app).await;
            })));
        }
        let addr = at.as_ref().unwrap().0;
        let code: String = crate::disk::random().ok_or("Windows could not make a secret code.")?.iter().map(|b| format!("{b:02x}")).collect();
        let offer = Offer { path, size, until: Instant::now() + LASTS, reached: 0.into(), active: 0.into() };
        self.offers.0.lock().unwrap().insert(code.clone(), Arc::new(offer));
        let url = format!("http://{addr}/{code}");
        let q = qrcodegen::QrCode::encode_text(&url, qrcodegen::QrCodeEcc::Medium).map_err(|_| "Could not make the QR code.")?;
        let qr = (0..q.size()).map(|y| (0..q.size()).map(|x| if q.get_module(x, y) { '1' } else { '0' }).collect()).collect();
        Ok(Link { url, code, qr })
    }

    pub fn progress(&self, code: &str) -> Option<Progress> {
        let o = self.offers.get(code)?;
        Some(Progress { sent: o.reached.load(Relaxed), total: o.size, active: o.active.load(Relaxed) > 0 })
    }
}

fn gone() -> Response {
    (StatusCode::NOT_FOUND, Html(look("This link has expired", "<p>On the PC, press Send to phone again and scan the new code.</p>"))).into_response()
}

fn look(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"color-scheme\" content=\"light dark\"><title>sofastdm</title><style>\
        body{{margin:0;font:18px/1.45 system-ui,sans-serif;background:light-dark(#fffaf2,#2b1438);color:light-dark(#2b1438,#ffe8c2)}}\
        header{{padding:18px 22px;font-weight:700;color:#fff;background:linear-gradient(#7a3078 0 25%,#96386f 0 50%,#b14167 0 75%,#c2475f 0);border-bottom:4px solid #120718}}\
        main{{padding:26px 22px}}h1{{font-size:24px;line-height:1.25;margin:0 0 8px;overflow-wrap:anywhere}}p{{margin:0 0 22px}}\
        a{{display:block;text-align:center;padding:16px;font-weight:700;font-size:20px;text-decoration:none;background:#ff9f1c;color:#2b1438;box-shadow:inset 0 -5px #d66214,inset 0 4px #ffc46b}}</style>\
        <header>sofastdm</header><main><h1>{title}</h1>{body}</main></html>"
    )
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

async fn page(State(s): State<Arc<Offers>>, P(code): P<String>) -> Response {
    let Some(o) = s.get(&code) else { return gone() };
    let name = o.path.file_name().unwrap_or_default().to_string_lossy();
    let mb = o.size as f64 / 1_048_576.0;
    let size = if mb >= 1000.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{:.1} MB", mb.max(0.1)) };
    Html(look(&escape(&name), &format!("<p>{size}</p><a href=\"/{code}/file\">Download to this phone</a>"))).into_response()
}

/// Reads the file while noting how far the phone has got.
struct Counted {
    file: Take<tokio::fs::File>,
    at: u64,
    offer: Arc<Offer>,
}
impl AsyncRead for Counted {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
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
    let Some(o) = s.get(&code) else { return gone() };
    let Ok(mut f) = tokio::fs::File::open(&o.path).await else { return gone() };
    let range = part(&h, o.size);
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
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename*=UTF-8''{}", utf8_percent_encode(&name, NON_ALPHANUMERIC)));
    if range.is_some() {
        r = r.header(header::CONTENT_RANGE, format!("bytes {from}-{}/{}", to - 1, o.size));
    }
    o.active.fetch_add(1, Relaxed);
    let body = Counted { file: f.take(to - from), at: from, offer: o };
    r.body(Body::from_stream(tokio_util::io::ReaderStream::with_capacity(body, 256 * 1024))).unwrap_or_else(|_| gone())
}
