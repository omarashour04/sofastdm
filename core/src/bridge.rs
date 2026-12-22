//! Receives downloads from the Chrome extension over 127.0.0.1.
//!
//! Any web page can send requests to this port, so each one must carry the extension's own
//! Origin (which pages can't fake) and a custom header (which pages can't send without
//! a permission this server never gives).
use crate::{engine, manager::{header_map, Add, Manager}};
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
}

/// Accepts a download only after the server really starts sending that file, so the
/// extension can safely leave anything else to Chrome.
async fn add(State(c): State<Ctx>, h: HeaderMap, Json(r): Json<Handoff>) -> Reply {
    if !trusted(&c, &h) {
        return refuse(StatusCode::FORBIDDEN, "not allowed");
    }
    let headers: Vec<(String, String)> = [("cookie", r.cookies), ("referer", r.referrer), ("user-agent", r.user_agent)]
        .into_iter()
        .filter_map(|(k, v)| Some((k.to_string(), v.filter(|v| !v.is_empty())?)))
        .collect();
    let url = match url::Url::parse(&r.url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => u,
        _ => return refuse(StatusCode::BAD_REQUEST, "Only http and https links can be downloaded."),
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
    match c.m.add(Add { url: r.url, name: r.filename, headers, start_at: None, probe: Some(p) }) {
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

pub async fn serve(l: tokio::net::TcpListener, m: Arc<Manager>, extension_id: &str, on_show: Hook, on_quit: Hook) {
    let ctx = Ctx { m, origin: format!("chrome-extension://{extension_id}").into(), show: on_show, quit: on_quit };
    let app = Router::new().route("/add", post(add)).route("/ping", post(ping)).route("/show", post(show)).route("/quit", post(quit)).with_state(ctx);
    let _ = axum::serve(l, app).await;
}

/// Asks an already running copy to "show" itself or to "quit".
pub async fn ask_running(port: u16, what: &str) -> bool {
    let r = engine::client().post(format!("http://127.0.0.1:{port}/{what}")).header(HEADER, "1").send().await;
    matches!(r, Ok(r) if r.status().is_success())
}
