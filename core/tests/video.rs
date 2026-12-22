//! Streams in pieces, through the real manager.
mod common;
use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use axum::extract::{Path as P, State as S};
use axum::http::{HeaderMap, StatusCode};
use common::data;
use sofastdm_core::{manager::*, video};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

struct Site {
    files: HashMap<String, Vec<u8>>,
    pieces: AtomicUsize,
    /// How long each piece takes.
    wait: Duration,
}

async fn file(S(s): S<Arc<Site>>, P(p): P<String>, h: HeaderMap) -> (StatusCode, Vec<u8>) {
    if h.get("cookie").is_none() {
        return (StatusCode::FORBIDDEN, vec![]);
    }
    if p.ends_with(".ts") {
        // Every fifth piece fails once in a while, as real servers do.
        if s.pieces.fetch_add(1, SeqCst) % 5 == 4 {
            return (StatusCode::SERVICE_UNAVAILABLE, vec![]);
        }
        tokio::time::sleep(s.wait).await;
    }
    s.files.get(&p).map_or((StatusCode::NOT_FOUND, vec![]), |b| (StatusCode::OK, b.clone()))
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_pauses_restarts_and_joins() {
    let dir = std::env::temp_dir().join(format!("sofastdm-v-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (key, n) = ([7u8; 16], 30usize);
    let mut files = HashMap::from([("key".to_string(), key.to_vec())]);
    let mut list = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:3\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n".to_string();
    let mut whole = vec![];
    for i in 0..n {
        let d = data(50_000 + i, i as u64 + 1);
        let iv = (3 + i as u128).to_be_bytes();
        let mut b = [d.as_slice(), &[0; 16]].concat();
        let len = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &iv.into()).encrypt_padded_mut::<Pkcs7>(&mut b, d.len()).unwrap().len();
        b.truncate(len);
        files.insert(format!("{i}.ts"), b);
        list += &format!("#EXTINF:2.0,\n{i}.ts\n");
        whole.extend(d);
    }
    files.insert("hd.m3u8".into(), (list + "#EXT-X-ENDLIST\n").into());
    let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=9,RESOLUTION=640x360\nsd.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=200000,RESOLUTION=1280x720\nhd.m3u8\n";
    files.insert("master.m3u8".into(), master.into());
    let site = Arc::new(Site { files, pieces: 0.into(), wait: Duration::from_millis(100) });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let app = axum::Router::new().route("/{file}", axum::routing::get(file)).with_state(site.clone());
    tokio::spawn(async move { axum::serve(l, app).await });

    let open = || {
        let m = Manager::open(dir.join("state.json"), Handle::current());
        m.set_settings(Settings { dir: dir.join("dl"), conns: 4, auto_conns: false, ..m.settings() }).unwrap();
        m
    };
    let headers = vec![("cookie".to_string(), "a=b".to_string())];
    let m = open();
    let url = format!("{base}/master.m3u8");
    let c = video::look(m.client(), &url.parse().unwrap(), &header_map(&headers)).await.unwrap();
    assert_eq!((c[0].label.as_str(), c[0].size, c.len()), ("720p", Some(1_500_000), 2));

    let id = m.add(Add { url, name: Some("My: talk v1.2".into()), headers, video: Some(Default::default()), ..Default::default() }).unwrap();
    let view = |m: &Manager| m.snapshot().into_iter().find(|v| v.id == id).unwrap();
    let t = Instant::now();
    while view(&m).received < 300_000 {
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", view(&m).error);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    m.shutdown();
    let before = site.pieces.load(SeqCst);
    assert!(before < n, "stopped partway");
    let m = open();
    while view(&m).state != State::Done {
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", view(&m).error);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(site.pieces.load(SeqCst) < n + 18, "finished pieces are kept over a restart");
    assert_eq!(view(&m).name, "My_ talk v1.2.ts");
    assert_eq!(view(&m).total, Some(whole.len() as u64));
    let out = dir.join("dl/Videos");
    assert!(std::fs::read(out.join("My_ talk v1.2.ts")).unwrap() == whole);
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "nothing left behind");
    m.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}
