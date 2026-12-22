//! Receives downloads from the Chrome extension over 127.0.0.1.
//!
//! Any web page can send requests to this port, so each one must carry the extension's own
//! Origin (which pages can't fake) and a custom header (which pages can't send without
//! a permission this server never gives).
use crate::video::{self, Video};
use crate::{engine, torrent, manager::{header_map, Add, Manager, State as Stage}};
use axum::{extract::State, http::{HeaderMap, StatusCode}, routing::post, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub const PORT: u16 = 47616;
/// Keeps the app's first name, so an extension that hasn't been reloaded still works.
const HEADER: &str = "x-fast-dm";

pub type Hook = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
struct Ctx {
    m: Arc<Manager>,
    origin: Arc<str>,
    show: Hook,
    quit: Hook,
}

type Reply = (StatusCode, Json<Value>);

fn refuse(code: StatusCode, why: &str) -> Reply {
    (code, Json(json!({ "ok": false, "error": why })))
}

fn trusted(c: &Ctx, h: &HeaderMap) -> bool {
    h.contains_key(HEADER) && h.get("origin").is_some_and(|o| o.as_bytes() == c.origin.as_bytes())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Handoff {
    url: String,
    filename: Option<String>,
    referrer: Option<String>,
    cookies: Option<String>,
    user_agent: Option<String>,
    size: Option<i64>,
    /// For streams: the separate sound that belongs to the chosen quality.
    audio: Option<String>,
}

impl Handoff {
    fn headers(&self) -> Vec<(String, String)> {
        [("cookie", &self.cookies), ("referer", &self.referrer), ("user-agent", &self.user_agent)]
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_string(), v.clone().filter(|v| !v.is_empty())?)))
            .collect()
    }

    fn link(&self) -> Result<url::Url, Reply> {
        match url::Url::parse(&self.url) {
            Ok(u) if matches!(u.scheme(), "http" | "https") => Ok(u),
            _ => Err(refuse(StatusCode::BAD_REQUEST, "Only http and https links can be downloaded.")),
        }
    }
}

/// The qualities of a stream the extension saw on a page.
async fn look(State(c): State<Ctx>, h: HeaderMap, Json(r): Json<Handoff>) -> Reply {
    if !trusted(&c, &h) {
        return refuse(StatusCode::FORBIDDEN, "not allowed");
    }
    let url = match r.link() {
        Ok(u) => u,
        Err(e) => return e,
    };
    match video::look(c.m.client(), &url, &header_map(&r.headers())).await {
        Ok(v) => (StatusCode::OK, Json(json!({ "ok": true, "choices": v }))),
        Err(e) => refuse(StatusCode::UNPROCESSABLE_ENTITY, &e.to_string()),
    }
}

async fn add_video(State(c): State<Ctx>, h: HeaderMap, Json(r): Json<Handoff>) -> Reply {
    if !trusted(&c, &h) {
        return refuse(StatusCode::FORBIDDEN, "not allowed");
    }
    if r.audio.as_ref().is_some_and(|a| !a.starts_with("https://") && !a.starts_with("http://")) {
        return refuse(StatusCode::BAD_REQUEST, "Only http and https links can be downloaded.");
    }
    let headers = r.headers();
    match c.m.add(Add { url: r.url, name: r.filename, headers, video: Some(Video { audio: r.audio }), ..Default::default() }) {
        Ok(id) => (StatusCode::OK, Json(json!({ "ok": true, "id": id }))),
        Err(e) => refuse(StatusCode::BAD_REQUEST, &e),
    }
}

/// A magnet link or .torrent file that Windows opened with sofastdm while it was already running.
async fn open(State(c): State<Ctx>, h: HeaderMap, Json(b): Json<Value>) -> Reply {
    if !h.contains_key(HEADER) || h.contains_key("origin") {
        return refuse(StatusCode::FORBIDDEN, "not allowed");
    }
    match open_link(&c.m, b["what"].as_str().unwrap_or("")) {
        Ok(id) => (StatusCode::OK, Json(json!({ "ok": true, "id": id }))),
        Err(e) => refuse(StatusCode::BAD_REQUEST, &e),
    }
}

pub fn open_link(m: &Manager, what: &str) -> Result<u64, String> {
    if torrent::is_magnet(what) {
        return m.add(Add { url: what.into(), ..Default::default() });
    }
    m.add_torrent_file(std::path::Path::new(what))
}

/// Hands `what` to the running copy.
pub async fn ask_to_open(port: u16, what: &str) -> bool {
    let body = json!({ "what": what }).to_string();
    let r = engine::client().post(format!("http://127.0.0.1:{port}/open")).header(HEADER, "1").header("content-type", "application/json").body(body).send().await;
    matches!(r, Ok(r) if r.status().is_success())
}

/// Accepts a download only after the server really starts sending that file, so the
/// extension can safely leave anything else to Chrome.
async fn add(State(c): State<Ctx>, h: HeaderMap, Json(r): Json<Handoff>) -> Reply {
    if !trusted(&c, &h) {
        return refuse(StatusCode::FORBIDDEN, "not allowed");
    }
    let headers = r.headers();
    if torrent::is_magnet(&r.url) {
        return match c.m.add(Add { url: r.url, ..Default::default() }) {
            Ok(id) => (StatusCode::OK, Json(json!({ "ok": true, "id": id }))),
            Err(e) => refuse(StatusCode::BAD_REQUEST, &e),
        };
    }
    let url = match r.link() {
        Ok(u) => u,
        Err(e) => return e,
    };
    let p = match engine::probe(c.m.client(), &url, &header_map(&headers), 0).await {
        Ok(p) => p,
        Err(e) => return refuse(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    let wants_html = r.filename.as_deref().is_some_and(|n| n.to_ascii_lowercase().contains(".htm"));
    if p.mime.starts_with("text/html") && !wants_html {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "This link opens a web page, not a file.");
    }
    if let (Some(a), Some(b)) = (r.size.filter(|s| *s > 0), p.meta.total) {
        if a as u64 != b {
            return refuse(StatusCode::UNPROCESSABLE_ENTITY, "The server sent a different file.");
        }
    }
    match c.m.add(Add { url: r.url, name: r.filename, headers, probe: Some(p), ..Default::default() }) {
        Ok(id) => (StatusCode::OK, Json(json!({ "ok": true, "id": id }))),
        Err(e) => refuse(StatusCode::BAD_REQUEST, &e),
    }
}

async fn ping(State(c): State<Ctx>, h: HeaderMap) -> Reply {
    if !trusted(&c, &h) {
        return refuse(StatusCode::FORBIDDEN, "not allowed");
    }
    (StatusCode::OK, Json(json!({ "ok": true, "active": c.m.active_count() })))
}

/// Used when the app is opened a second time, or from the extension's button.
async fn show(State(c): State<Ctx>, h: HeaderMap) -> Reply {
    if !h.contains_key(HEADER) || h.get("origin").is_some_and(|_| !trusted(&c, &h)) {
        return refuse(StatusCode::FORBIDDEN, "not allowed");
    }
    (c.show)();
    (StatusCode::OK, Json(json!({ "ok": true, "app": "sofastdm" })))
}

/// Used by the setup program, which can't replace the app while it runs. Never for the browser.
async fn quit(State(c): State<Ctx>, h: HeaderMap) -> Reply {
    if !h.contains_key(HEADER) || h.contains_key("origin") {
        return refuse(StatusCode::FORBIDDEN, "not allowed");
    }
    (c.quit)();
    (StatusCode::OK, Json(json!({ "ok": true })))
}

/// Used by AI apps, through `--mcp`. Browsers always name an origin, so no web page gets in.
async fn tool(State(c): State<Ctx>, h: HeaderMap, Json(b): Json<Value>) -> Reply {
    if !h.contains_key(HEADER) || h.contains_key("origin") {
        return refuse(StatusCode::FORBIDDEN, "not allowed");
    }
    match run_tool(&c.m, b["tool"].as_str().unwrap_or(""), &b["args"]).await {
        Ok(t) => (StatusCode::OK, Json(json!({ "ok": true, "text": t }))),
        Err(e) => refuse(StatusCode::OK, &e),
    }
}

async fn run_tool(m: &Manager, tool: &str, a: &Value) -> Result<String, String> {
    let link = || url::Url::parse(a["url"].as_str().unwrap_or("").trim()).ok().filter(|u| matches!(u.scheme(), "http" | "https")).ok_or("Give an http or https link.".to_string());
    let find = || {
        let id = a["id"].as_u64().ok_or("Give the download's id, a number.")?;
        m.snapshot().into_iter().find(|v| v.id == id).ok_or(format!("There is no download with id {id}."))
    };
    let look = |u: url::Url| async move { video::look(m.client(), &u, &HeaderMap::new()).await.map_err(|e| e.to_string()) };
    match tool {
        "download" if a["url"].as_str().is_some_and(torrent::is_magnet) => {
            let id = m.add(Add { url: a["url"].as_str().unwrap().into(), ..Default::default() })?;
            Ok(format!("Added the torrent to sofastdm as download {id}. Files are saved in {}.", m.settings().dir.display()))
        }
        "download" => {
            let mut url = link()?;
            let name = a["name"].as_str().filter(|n| !n.trim().is_empty()).map(String::from);
            let mut stream = None;
            if video::is_playlist(&url) {
                let all = look(url.clone()).await?;
                let pick = match a["quality"].as_str() {
                    Some(q) => all.iter().find(|c| c.label.eq_ignore_ascii_case(q)).ok_or_else(|| {
                        format!("That quality isn't offered. Choose from: {}.", all.iter().map(|c| c.label.as_str()).collect::<Vec<_>>().join(", "))
                    })?,
                    None => &all[0],
                };
                url = url::Url::parse(&pick.url).map_err(|e| e.to_string())?;
                stream = Some(Video { audio: pick.audio.clone() });
            }
            let id = m.add(Add { url: url.into(), name, video: stream, ..Default::default() })?;
            Ok(format!("Added to sofastdm as download {id}. Files are saved in {}.", m.settings().dir.display()))
        }
        "video_qualities" => {
            let all = look(link()?).await?;
            let size = |n: Option<u64>| n.map_or(String::new(), |n| format!(", about {} MB", (n / 1_048_576).max(1)));
            Ok(all.into_iter().map(|c| format!("{}{}", c.label, size(c.size))).collect::<Vec<_>>().join("\n"))
        }
        "list_downloads" => {
            let all: Vec<Value> = m.snapshot().into_iter().rev().map(|v| {
                json!({
                    "id": v.id, "name": v.name, "state": v.state, "received_bytes": v.received, "total_bytes": v.total,
                    "bytes_per_second": v.speed, "error": v.error, "file": v.path.filter(|_| v.state == Stage::Done)
                })
            }).collect();
            if all.is_empty() { Ok("There are no downloads.".into()) } else { serde_json::to_string_pretty(&all).map_err(|e| e.to_string()) }
        }
        "pause_download" => {
            let v = find()?;
            if !matches!(v.state, Stage::Running | Stage::Queued) {
                return Err(format!("{} isn't downloading.", v.name));
            }
            m.pause(v.id);
            Ok(format!("Paused {}.", v.name))
        }
        "resume_download" => {
            let v = find()?;
            if !matches!(v.state, Stage::Paused | Stage::Failed | Stage::Queued) {
                return Err(format!("{} isn't paused.", v.name));
            }
            m.resume(v.id);
            Ok(format!("Resumed {}.", v.name))
        }
        _ => Err("Unknown tool.".into()),
    }
}

/// Runs a tool in the running copy. None if it isn't running.
pub async fn use_tool(port: u16, body: &Value) -> Option<Result<String, String>> {
    let r = engine::client().post(format!("http://127.0.0.1:{port}/tool")).header(HEADER, "1").header("content-type", "application/json").body(body.to_string()).send().await;
    let r = match r {
        Ok(r) => r,
        Err(e) if e.is_connect() => return None,
        Err(e) => return Some(Err(format!("sofastdm didn't answer: {e}"))),
    };
    if r.status() == StatusCode::NOT_FOUND {
        return Some(Err("An older sofastdm is running. Quit it from its icon next to the clock, then try again.".into()));
    }
    let v: Value = serde_json::from_slice(&r.bytes().await.ok()?).ok()?;
    Some(match v["ok"].as_bool() {
        Some(true) => Ok(v["text"].as_str().unwrap_or("").into()),
        _ => Err(v["error"].as_str().unwrap_or("sofastdm refused the request.").into()),
    })
}

pub async fn serve(l: tokio::net::TcpListener, m: Arc<Manager>, extension_id: &str, on_show: Hook, on_quit: Hook) {
    let ctx = Ctx { m, origin: format!("chrome-extension://{extension_id}").into(), show: on_show, quit: on_quit };
    let app = Router::new().route("/add", post(add)).route("/look", post(look)).route("/video", post(add_video)).route("/tool", post(tool)).route("/open", post(open)).route("/ping", post(ping)).route("/show", post(show)).route("/quit", post(quit)).with_state(ctx);
    let _ = axum::serve(l, app).await;
}

/// Asks an already running copy to "show" itself or to "quit".
pub async fn ask_running(port: u16, what: &str) -> bool {
    let r = engine::client().post(format!("http://127.0.0.1:{port}/{what}")).header(HEADER, "1").send().await;
    matches!(r, Ok(r) if r.status().is_success())
}
