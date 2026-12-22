//! Speed at different numbers of connections: bench <url> <seconds each> <connections>... ("auto" chooses itself).
use sofastdm_core::engine::*;
use sofastdm_core::limiter::Limiter;
use std::{sync::Arc, time::{Duration, Instant}};

#[tokio::main]
async fn main() {
    let a: Vec<_> = std::env::args().skip(1).collect();
    let (url, secs) = (url::Url::parse(&a[0]).unwrap(), a[1].parse::<f64>().unwrap());
    for c in &a[2..] {
        let (start, max) = if c == "auto" { (8, 32) } else { let n = c.parse().unwrap(); (n, n) };
        let part = std::env::temp_dir().join(format!("sofastdm-bench-{}", std::process::id()));
        let (cl, ctl) = (client(), Ctl::new(vec![]));
        let p = match probe(&cl, &url, &Default::default(), 0).await { Ok(p) => p, Err(e) => { println!("{c:>5}: {e}"); continue } };
        let job = Job { client: cl, url: url.clone(), headers: Default::default(), part: part.clone(), start_conns: start, max_conns: max, limiter: Arc::new(Limiter::new(0)), ctl: ctl.clone() };
        let t = Instant::now();
        let run = tokio::spawn(run(job, p));
        // The first second is left out: every connection starts slowly.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (b0, t0) = (ctl.received(), Instant::now());
        while t.elapsed().as_secs_f64() < secs && !run.is_finished() { tokio::time::sleep(Duration::from_millis(50)).await }
        let rate = (ctl.received() - b0) as f64 / t0.elapsed().as_secs_f64() / 1e6;
        let n = ctl.conns();
        ctl.cancel.cancel();
        let r = run.await.unwrap();
        println!("{c:>5}: {rate:6.2} MB/s, {n} open at the end, learned {:?}, {r:?}", ctl.learned());
        let _ = std::fs::remove_file(part);
    }
}
