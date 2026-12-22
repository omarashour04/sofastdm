//! Runs the engine against a local server that misbehaves on purpose.
mod common;
use common::*;
use sofastdm_core::{engine::*, limiter::Limiter};
use reqwest::header::HeaderMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

struct Tmp(PathBuf);
impl Tmp {
    fn new(n: &str) -> Self {
        Tmp(std::env::temp_dir().join(format!("sofastdm-{n}-{}.part", std::process::id())))
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn job(url: &Url, t: &Tmp, conns: usize, ctl: &Arc<Ctl>, rate: u64) -> Job {
    Job {
        client: client(),
        url: url.clone(),
        headers: HeaderMap::new(),
        part: t.0.clone(),
        start_conns: conns,
        max_conns: conns,
        limiter: Arc::new(Limiter::new(rate)),
        ctl: ctl.clone(),
    }
}
async fn go(url: &Url, t: &Tmp, conns: usize, rate: u64) -> (Result<Outcome, Fail>, Duration) {
    let ctl = Ctl::new(vec![]);
    let t0 = Instant::now();
    let p = probe(&client(), url, &HeaderMap::new(), 0).await.unwrap();
    let r = run(job(url, t, conns, &ctl, rate), p).await;
    (r, t0.elapsed())
}
fn same(t: &Tmp, d: &[u8]) {
    let f = std::fs::read(&t.0).unwrap();
    assert_eq!(f.len(), d.len());
    assert!(f == d, "contents differ");
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_and_odd_sizes() {
    for n in [0usize, 1, 1000, 262_144, 3_000_001, 50_000_000] {
        let d = data(n, 7);
        let (_, u) = serve(Cfg::default(), d.clone()).await;
        let t = Tmp::new(&format!("size{n}"));
        assert_eq!(go(&u, &t, 16, 0).await.0, Ok(Outcome::Done), "size {n}");
        same(&t, &d);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn many_connections_beat_one() {
    let d = data(8_000_000, 3);
    let (s, u) = serve(Cfg { rate: 1_000_000, ..Default::default() }, d.clone()).await;
    let t = Tmp::new("many");
    let (r, many) = go(&u, &t, 16, 0).await;
    assert_eq!(r, Ok(Outcome::Done));
    same(&t, &d);
    let (_, one) = go(&u, &Tmp::new("one"), 1, 0).await;
    println!("1 connection {one:?}, 16 connections {many:?}, peak {}", s.peak.load(SeqCst));
    assert!(many * 8 < one);
}

#[tokio::test(flavor = "multi_thread")]
async fn survives_dropped_connections() {
    let d = data(20_000_000, 5);
    let (s, u) = serve(Cfg { drop_every: 3, ..Default::default() }, d.clone()).await;
    let t = Tmp::new("drop");
    assert_eq!(go(&u, &t, 8, 0).await.0, Ok(Outcome::Done));
    assert!(s.hits.load(SeqCst) > 8);
    same(&t, &d);
}

#[tokio::test(flavor = "multi_thread")]
async fn server_that_limits_connections() {
    let d = data(4_000_000, 6);
    let (s, u) = serve(Cfg { max_conns: 3, rate: 2_000_000, ..Default::default() }, d.clone()).await;
    let t = Tmp::new("limit");
    assert_eq!(go(&u, &t, 16, 0).await.0, Ok(Outcome::Done));
    assert!(s.peak.load(SeqCst) <= 3);
    same(&t, &d);
}

#[tokio::test(flavor = "multi_thread")]
async fn no_ranges_and_no_length() {
    for length in [true, false] {
        let d = data(5_000_000, 8);
        let (_, u) = serve(Cfg { ranges: false, length, ..Default::default() }, d.clone()).await;
        let t = Tmp::new(&format!("norange{length}"));
        assert_eq!(go(&u, &t, 16, 0).await.0, Ok(Outcome::Done));
        same(&t, &d);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_many_times_then_finish() {
    let d = data(12_000_000, 9);
    let (_, u) = serve(Cfg { rate: 1_500_000, ..Default::default() }, d.clone()).await;
    let t = Tmp::new("pause");
    let (mut segs, mut meta, mut refetched, mut runs) = (vec![], None, 0, 0);
    loop {
        let ctl = Ctl::new(segs);
        let before = ctl.received();
        let p = probe(&client(), &u, &HeaderMap::new(), ctl.first_missing()).await.unwrap();
        if let Some(m) = &meta {
            assert!(can_resume(m, &p));
        }
        meta = Some(p.meta.clone());
        let c2 = ctl.clone();
        let h = tokio::spawn(run(job(&u, &t, 8, &c2, 0), p));
        tokio::time::sleep(Duration::from_millis(230)).await;
        ctl.cancel.cancel();
        let out = h.await.unwrap().unwrap();
        // Same path a restart takes: through the saved JSON.
        segs = serde_json::from_str(&serde_json::to_string(&ctl.segs()).unwrap()).unwrap();
        let have: u64 = segs.iter().map(|s: &Seg| s.written - s.start).sum();
        assert_eq!(have, ctl.received(), "progress shown must equal progress saved");
        assert!(have >= before);
        refetched += have - before;
        runs += 1;
        if out == Outcome::Done {
            break;
        }
    }
    assert!(runs > 2, "only {runs} runs");
    assert_eq!(refetched, d.len() as u64, "nothing may be downloaded twice");
    same(&t, &d);
}

#[tokio::test(flavor = "multi_thread")]
async fn notices_file_changed_on_server() {
    let (s, u) = serve(Cfg { rate: 500_000, ..Default::default() }, data(8_000_000, 1)).await;
    let t = Tmp::new("changed");
    let ctl = Ctl::new(vec![]);
    let p = probe(&client(), &u, &HeaderMap::new(), 0).await.unwrap();
    let meta = p.meta.clone();
    let h = tokio::spawn(run(job(&u, &t, 4, &ctl, 0), p));
    tokio::time::sleep(Duration::from_millis(300)).await;
    ctl.cancel.cancel();
    assert_eq!(h.await.unwrap(), Ok(Outcome::Paused));
    *s.data.lock().unwrap() = (Arc::new(data(8_000_000, 2)), "\"v2\"".into());
    let p = probe(&client(), &u, &HeaderMap::new(), ctl.first_missing()).await.unwrap();
    assert!(!can_resume(&meta, &p));
}

#[tokio::test(flavor = "multi_thread")]
async fn speed_limit_holds() {
    let d = data(3_000_000, 4);
    let (_, u) = serve(Cfg::default(), d.clone()).await;
    let t = Tmp::new("cap");
    let (r, took) = go(&u, &t, 8, 1_000_000).await;
    assert_eq!(r, Ok(Outcome::Done));
    println!("3 MB at 1 MB/s took {took:?}");
    assert!((2.7..3.6).contains(&took.as_secs_f64()), "{took:?}");
    same(&t, &d);
}

#[tokio::test(flavor = "multi_thread")]
async fn cookies_do_not_follow_redirects_to_other_sites() {
    let d = data(4_000_000, 11);
    let (target, u) = serve(Cfg::default(), d.clone()).await;
    let (entry, u0) = serve_to(Cfg::default(), vec![], Some(u.to_string())).await;
    let t = Tmp::new("cookie");
    let mut h = HeaderMap::new();
    h.insert("cookie", "session=secret".parse().unwrap());
    let ctl = Ctl::new(vec![]);
    let p = probe(&client(), &u0, &h, 0).await.unwrap();
    let mut j = job(&u0, &t, 8, &ctl, 0);
    j.headers = h;
    assert_eq!(run(j, p).await, Ok(Outcome::Done));
    assert!(entry.cookies_seen.load(SeqCst) > 0);
    assert_eq!(target.cookies_seen.load(SeqCst), 0);
    same(&t, &d);
}

/// Engine ceiling next to what the disk itself can do.
/// cargo test --release -p sofastdm-core -- --ignored --nocapture raw_speed
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn raw_speed() {
    const MB: usize = 256;
    let d = data(MB << 20, 12);
    let (_, u) = serve(Cfg::default(), d.clone()).await;
    for round in 1..=3 {
        let t = Tmp::new("rawdisk");
        let t0 = Instant::now();
        let mut f = std::fs::File::create(&t.0).unwrap();
        for c in d.chunks(512 * 1024) {
            std::io::Write::write_all(&mut f, c).unwrap();
        }
        let wrote = t0.elapsed();
        f.sync_all().unwrap();
        println!("round {round}: plain file write {wrote:?}, with flush {:?}", t0.elapsed());
        drop(f);
        for conns in [1, 4, 8, 16, 32] {
            let t = Tmp::new(&format!("raw{conns}"));
            let ctl = Ctl::new(vec![]);
            let p = probe(&client(), &u, &HeaderMap::new(), 0).await.unwrap();
            let t0 = Instant::now();
            let h = tokio::spawn(run(job(&u, &t, conns, &ctl, 0), p));
            while ctl.received() < d.len() as u64 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            let recv = t0.elapsed();
            assert_eq!(h.await.unwrap(), Ok(Outcome::Done));
            println!("  {conns:>2} connections: received in {recv:?} ({:.0} MB/s), on disk after {:?}", MB as f64 / recv.as_secs_f64(), t0.elapsed());
            same(&t, &d);
        }
    }
}
