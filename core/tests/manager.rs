//! Queue, scheduling, sorting, restart and browser hand-off, through the real manager.
mod common;
use common::*;
use sofastdm_core::bridge;
use sofastdm_core::manager::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

struct Dir(PathBuf);
impl Dir {
    fn new(n: &str) -> Self {
        let d = std::env::temp_dir().join(format!("sofastdm-m-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn open(&self) -> Arc<Manager> {
        let m = Manager::open(self.0.join("state.json"), Handle::current());
        m.set_settings(Settings { dir: self.0.join("dl"), max_active: 2, conns: 8, ..m.settings() }).unwrap();
        m
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(20), "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
fn link(url: impl ToString) -> Add {
    Add { url: url.to_string(), ..Default::default() }
}
fn view(m: &Manager, id: u64) -> View {
    m.snapshot().into_iter().find(|v| v.id == id).unwrap()
}
fn parts(d: &Path) -> usize {
    let Ok(r) = std::fs::read_dir(d) else { return 0 };
    r.flatten().map(|e| if e.path().is_dir() { parts(&e.path()) } else { e.path().to_string_lossy().ends_with(".fdpart") as usize }).sum()
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_sorts_and_never_overwrites() {
    let dir = Dir::new("queue");
    let d = data(1_500_000, 1);
    let (_, u) = serve(Cfg { rate: 500_000, ..Default::default() }, d.clone()).await;
    let m = dir.open();
    let names = ["a.mp4", "b.zip", "c.pdf", "x/a.mp4", "d.weird"];
    let ids: Vec<u64> = names.iter().map(|n| m.add(link(u.join(&format!("/{n}")).unwrap())).unwrap()).collect();
    assert_eq!(m.add(link(u.join("/b.zip").unwrap())).unwrap(), ids[1], "same link twice is one download");
    let mut peak = 0;
    let t = Instant::now();
    while m.snapshot().iter().any(|v| v.state != State::Done) {
        assert!(t.elapsed() < Duration::from_secs(20));
        peak = peak.max(m.active_count());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(peak, 2);
    for f in ["Videos/a.mp4", "Videos/a (1).mp4", "Archives/b.zip", "Documents/c.pdf", "Other/d.weird"] {
        assert!(std::fs::read(dir.0.join("dl").join(f)).unwrap() == d, "{f}");
    }
    assert_eq!(parts(&dir.0), 0);
    let mark = std::fs::read_to_string(dir.0.join("dl/Archives/b.zip:Zone.Identifier")).unwrap();
    assert!(mark.contains("ZoneId=3"));
}

#[tokio::test(flavor = "multi_thread")]
async fn continues_after_the_app_restarts() {
    let dir = Dir::new("restart");
    let d = data(6_000_000, 2);
    let (s, u) = serve(Cfg { rate: 400_000, ..Default::default() }, d.clone()).await;
    let m = dir.open();
    let id = m.add(link(&u)).unwrap();
    until("some progress", || view(&m, id).received > 1_000_000).await;
    let m2 = m.clone();
    tokio::task::spawn_blocking(move || m2.shutdown()).await.unwrap();
    let before = view(&m, id).received;
    drop(m);
    let m = dir.open();
    assert_eq!(view(&m, id).received, before);
    until("done", || view(&m, id).state == State::Done).await;
    assert!(std::fs::read(dir.0.join("dl/Other/file.bin")).unwrap() == d);

    // Paused, then the file changes on the server: it must start over, not mix versions.
    let id = m.add(link(u.join("/two.zip").unwrap())).unwrap();
    until("some progress", || view(&m, id).received > 500_000).await;
    m.pause(id);
    until("stopped", || m.active_count() == 0).await;
    assert_eq!(view(&m, id).state, State::Paused);
    let new = data(6_000_000, 99);
    *s.data.lock().unwrap() = (Arc::new(new.clone()), "\"v2\"".into());
    m.resume(id);
    until("done", || view(&m, id).state == State::Done).await;
    assert!(std::fs::read(dir.0.join("dl/Archives/two.zip")).unwrap() == new);
}

#[tokio::test(flavor = "multi_thread")]
async fn schedule_remove_and_errors() {
    let dir = Dir::new("sched");
    let (_, u) = serve(Cfg { rate: 100_000, ..Default::default() }, data(3_000_000, 3)).await;
    let m = dir.open();
    let id = m.add(Add { start_at: Some(now() + 2), ..link(&u) }).unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(view(&m, id).state, State::Queued);
    until("scheduled start", || view(&m, id).received > 0).await;
    assert_eq!(parts(&dir.0), 1);
    m.remove(id);
    until("partial file deleted", || parts(&dir.0) == 0).await;
    assert!(m.snapshot().is_empty());

    assert!(m.add(link("file:///C:/Windows/win.ini")).is_err());
    assert!(m.add(link("nonsense")).is_err());
    let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = gone.local_addr().unwrap();
    drop(gone);
    let id = m.add(link(format!("http://{a}/x.zip"))).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    m.pause(id);
    until("pausing works while connecting", || m.active_count() == 0).await;
    assert_eq!(view(&m, id).state, State::Paused);
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_handoff() {
    const EXT: &str = "abcdefghijklmnopabcdefghijklmnop";
    let dir = Dir::new("bridge");
    let d = data(2_000_000, 4);
    let (site, u) = serve(Cfg { rate: 1_000_000, ..Default::default() }, d.clone()).await;
    let m = dir.open();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let shown = Arc::new(AtomicUsize::new(0));
    let quits = Arc::new(AtomicUsize::new(0));
    let (m2, s2, q2) = (m.clone(), shown.clone(), quits.clone());
    tokio::spawn(async move { bridge::serve(l, m2, EXT, Arc::new(move || { s2.fetch_add(1, SeqCst); }), Arc::new(move || { q2.fetch_add(1, SeqCst); })).await });

    let post = |path: &str, origin: Option<&str>, header: bool, body: serde_json::Value| {
        let mut r = reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}{path}"))
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(o) = origin {
            r = r.header("origin", o);
        }
        if header {
            r = r.header("x-fast-dm", "1");
        }
        async move { r.send().await.unwrap().status().as_u16() }
    };
    let good = format!("chrome-extension://{EXT}");
    let body = serde_json::json!({ "url": u.as_str(), "filename": "../Report.pdf", "cookies": "session=secret", "size": d.len() });

    assert_eq!(post("/add", Some("https://evil.example"), true, body.clone()).await, 403);
    assert_eq!(post("/add", Some(&good), false, body.clone()).await, 403);
    assert_eq!(post("/add", None, true, body.clone()).await, 403);
    assert_eq!(post("/show", Some("https://evil.example"), true, body.clone()).await, 403);
    let mut wrong = body.clone();
    wrong["size"] = 5.into();
    assert_eq!(post("/add", Some(&good), true, wrong).await, 422);
    assert!(m.snapshot().is_empty());

    assert_eq!(post("/add", Some(&good), true, body).await, 200);
    let id = m.snapshot()[0].id;
    m.save();
    let saved = std::fs::read_to_string(dir.0.join("state.json")).unwrap();
    assert!(!saved.contains("session=secret"), "cookies must not be saved readable");
    until("done", || view(&m, id).state == State::Done).await;
    assert!(std::fs::read(dir.0.join("dl/Documents/Report.pdf")).unwrap() == d);
    assert_eq!(site.cookies_seen.load(SeqCst), site.hits.load(SeqCst));
    assert!(bridge::ask_running(port, "show").await);
    assert_eq!(shown.load(SeqCst), 1);
    for o in ["https://evil.example", good.as_str()] {
        assert_eq!(post("/quit", Some(o), true, serde_json::json!({})).await, 403);
    }
    assert_eq!(post("/quit", None, false, serde_json::json!({})).await, 403);
    assert_eq!(quits.load(SeqCst), 0);
    // AI apps: no browser gets in, and the answers make sense
    let list = serde_json::json!({ "tool": "list_downloads", "args": {} });
    for o in ["https://evil.example", good.as_str(), "null"] {
        assert_eq!(post("/tool", Some(o), true, list.clone()).await, 403);
    }
    assert_eq!(post("/tool", None, false, list.clone()).await, 403);
    let ask = |v: serde_json::Value| async move { bridge::use_tool(port, &v).await.unwrap() };
    assert!(ask(list).await.unwrap().contains("Report.pdf"));
    let r = ask(serde_json::json!({ "tool": "download", "args": { "url": u.join("/ai.zip").unwrap().as_str(), "name": "../../ai.zip" } })).await.unwrap();
    assert!(r.contains("download 2"), "{r}");
    assert!(ask(serde_json::json!({ "tool": "pause_download", "args": { "id": 2 } })).await.unwrap().contains("ai.zip"));
    assert!(ask(serde_json::json!({ "tool": "resume_download", "args": { "id": 2 } })).await.is_ok());
    until("ai done", || view(&m, 2).state == State::Done).await;
    assert!(dir.0.join("dl/Archives/ai.zip").exists());
    assert!(ask(serde_json::json!({ "tool": "download", "args": { "url": "file:///C:/x" } })).await.is_err());
    assert!(ask(serde_json::json!({ "tool": "pause_download", "args": { "id": 99 } })).await.is_err());
    assert!(bridge::ask_running(port, "quit").await);
    assert_eq!(quits.load(SeqCst), 1);
}

#[test]
fn takes_over_the_old_list_once() {
    let dir = Dir::new("adopt");
    let (old, new) = (dir.0.join("fast-dm/downloads.json"), dir.0.join("sofastdm/downloads.json"));
    assert!(!adopt_list(&old, &new).unwrap(), "nothing to take over");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, "first").unwrap();
    assert!(adopt_list(&old, &new).unwrap());
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "first");
    std::fs::write(&old, "second").unwrap();
    assert!(!adopt_list(&old, &new).unwrap());
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "first");
}
