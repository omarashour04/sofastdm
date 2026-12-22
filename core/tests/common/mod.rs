//! A small HTTP server that can be slow, drop connections, or refuse ranges.
#![allow(dead_code)]
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

#[derive(Clone)]
pub struct Cfg {
    pub ranges: bool,
    pub length: bool,
    /// Bytes per second for each connection. 0 = unlimited.
    pub rate: usize,
    /// Cut every nth response off in the middle.
    pub drop_every: usize,
    pub max_conns: usize,
}
impl Default for Cfg {
    fn default() -> Self {
        Cfg { ranges: true, length: true, rate: 0, drop_every: 0, max_conns: 999 }
    }
}
pub struct Srv {
    pub data: Mutex<(Arc<Vec<u8>>, String)>,
    pub cfg: Cfg,
    pub open: AtomicUsize,
    pub peak: AtomicUsize,
    pub hits: AtomicUsize,
    pub cookies_seen: AtomicUsize,
    pub redirect: Option<String>,
}

pub fn data(n: usize, mut x: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(n + 8);
    while v.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(n);
    v
}

pub async fn serve_to(cfg: Cfg, d: Vec<u8>, redirect: Option<String>) -> (Arc<Srv>, Url) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/file.bin", l.local_addr().unwrap())).unwrap();
    let s = Arc::new(Srv {
        data: Mutex::new((Arc::new(d), "\"v1\"".into())),
        cfg,
        open: 0.into(),
        peak: 0.into(),
        hits: 0.into(),
        cookies_seen: 0.into(),
        redirect,
    });
    let s2 = s.clone();
    tokio::spawn(async move {
        while let Ok((c, _)) = l.accept().await {
            tokio::spawn(conn(s2.clone(), c));
        }
    });
    (s, url)
}
pub async fn serve(cfg: Cfg, d: Vec<u8>) -> (Arc<Srv>, Url) {
    serve_to(cfg, d, None).await
}

pub async fn conn(s: Arc<Srv>, mut c: TcpStream) {
    let _ = c.set_nodelay(true);
    let mut buf = Vec::new();
    loop {
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            match c.read_buf(&mut buf).await {
                Ok(n) if n > 0 => {}
                _ => return,
            }
        }
        let req = String::from_utf8_lossy(&buf).to_ascii_lowercase();
        buf.clear();
        let hit = s.hits.fetch_add(1, SeqCst) + 1;
        if req.contains("cookie:") {
            s.cookies_seen.fetch_add(1, SeqCst);
        }
        let open = s.open.fetch_add(1, SeqCst) + 1;
        let keep = if open > s.cfg.max_conns {
            c.write_all(b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\n\r\n").await.is_ok()
        } else {
            s.peak.fetch_max(open, SeqCst);
            respond(&s, &mut c, &req, hit).await
        };
        s.open.fetch_sub(1, SeqCst);
        if !keep {
            return;
        }
    }
}

pub async fn respond(s: &Srv, c: &mut TcpStream, req: &str, hit: usize) -> bool {
    if let Some(to) = &s.redirect {
        let h = format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n");
        return c.write_all(h.as_bytes()).await.is_ok();
    }
    let (d, etag) = s.data.lock().unwrap().clone();
    let get = |k: &str| req.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim().to_string());
    let fresh = get("if-range:").is_none_or(|v| v == etag);
    let range = get("range: bytes=").filter(|_| s.cfg.ranges && fresh);
    let (mut a, mut b, mut head) = (0, d.len(), "HTTP/1.1 200 OK\r\n".to_string());
    if let Some(r) = range {
        let (x, y) = r.split_once('-').unwrap();
        a = x.parse().unwrap();
        if a >= d.len() {
            return c.write_all(b"HTTP/1.1 416 No\r\nContent-Length: 0\r\n\r\n").await.is_ok();
        }
        b = y.parse::<usize>().map_or(d.len(), |y| y + 1);
        head = format!("HTTP/1.1 206 Partial\r\nContent-Range: bytes {a}-{}/{}\r\n", b - 1, d.len());
    }
    head += &if s.cfg.length { format!("Content-Length: {}\r\n", b - a) } else { "Connection: close\r\n".into() };
    head += &format!("ETag: {etag}\r\n\r\n");
    if c.write_all(head.as_bytes()).await.is_err() {
        return false;
    }
    let cut = s.cfg.drop_every > 0 && hit.is_multiple_of(s.cfg.drop_every);
    let stop = if cut { a + (b - a) / 2 } else { b };
    let step = if s.cfg.rate > 0 { (s.cfg.rate / 50).max(1) } else { 256 * 1024 };
    let t0 = Instant::now();
    let mut sent = 0;
    while a < stop {
        let n = step.min(stop - a);
        if c.write_all(&d[a..a + n]).await.is_err() {
            return false;
        }
        a += n;
        sent += n;
        if s.cfg.rate > 0 {
            tokio::time::sleep_until((t0 + Duration::from_secs_f64(sent as f64 / s.cfg.rate as f64)).into()).await;
        }
    }
    !cut && s.cfg.length
}
