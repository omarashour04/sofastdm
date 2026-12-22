//! Torrents, from another copy of the torrent engine on this PC. Nothing goes over the internet.
mod common;
use librqbit::*;
use sofastdm_core::manager::*;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A tracker that always answers with the one person sharing.
async fn tracker(peer: u16) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/announce", l.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let _ = s.read(&mut [0; 4096]).await;
                let mut b = b"d8:intervali60e5:peers6:".to_vec();
                b.extend([127, 0, 0, 1]);
                b.extend(peer.to_be_bytes());
                b.push(b'e');
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len());
                let _ = s.write_all(&[head.as_bytes(), &b].concat()).await;
            });
        }
    });
    url
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(25), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn magnet_and_file() {
    let root = std::env::temp_dir().join(format!("sofastdm-t-{}", std::process::id()));
    let have = root.join("have");
    std::fs::create_dir_all(have.join("Holiday/extra")).unwrap();
    let (a, b, one) = (common::data(9_000_000, 5), common::data(70_001, 6), common::data(3_000_003, 7));
    std::fs::write(have.join("Holiday/film.mp4"), &a).unwrap();
    std::fs::write(have.join("Holiday/extra/notes.txt"), &b).unwrap();
    std::fs::write(have.join("song.mp3"), &one).unwrap();

    let up = Session::new_with_opts(have.clone(), SessionOptions {
        dht: None,
        disable_local_service_discovery: true,
        listen: Some(ListenerOptions { listen_addr: "127.0.0.1:0".parse().unwrap(), ipv4_only: true, ..Default::default() }),
        ..Default::default()
    }).await.unwrap();
    let t = tracker(up.listen_addr().unwrap().port()).await;
    let mut made = vec![];
    for (path, out) in [("Holiday", "Holiday"), ("song.mp3", "")] {
        let o = CreateTorrentOptions { name: None, trackers: vec![t.clone()], piece_length: Some(65536) };
        let r = create_torrent(&have.join(path), o, &spawn_utils::BlockingSpawner::new(2)).await.unwrap();
        let o = AddTorrentOptions { overwrite: true, output_folder: Some(have.join(out).to_string_lossy().into()), ..Default::default() };
        let h = up.add_torrent(AddTorrent::from_bytes(r.as_bytes().unwrap()), Some(o)).await.unwrap().into_handle().unwrap();
        h.wait_until_completed().await.unwrap();
        made.push(r);
    }

    let m = Manager::open(root.join("app/list.json"), tokio::runtime::Handle::current());
    m.set_settings(Settings { dir: root.join("dl"), limit_kb: 2000, ..Default::default() }).unwrap();
    let view = |id: u64| m.snapshot().into_iter().find(|v| v.id == id).unwrap();

    // A magnet link with a folder in it, paused halfway and continued
    let id = m.add(Add { url: made[0].as_magnet().to_string(), ..Default::default() }).unwrap();
    until("some of it", || view(id).received > 2_000_000 || view(id).state == State::Failed).await;
    assert_eq!(view(id).error, None);
    m.pause(id);
    until("paused", || m.active_count() == 0).await;
    assert_eq!(view(id).state, State::Paused);
    assert!(!root.join("dl/Torrents/Holiday").exists(), "unfinished files don't look finished");
    let mut s = m.settings();
    s.limit_kb = 0;
    m.set_settings(s).unwrap();
    m.resume(id);
    until("done", || matches!(view(id).state, State::Done | State::Failed)).await;
    assert_eq!(view(id).error, None);
    let got = root.join("dl/Torrents/Holiday");
    assert!(std::fs::read(got.join("film.mp4")).unwrap() == a && std::fs::read(got.join("extra/notes.txt")).unwrap() == b);
    assert!(view(id).folder);

    // A .torrent file with one file in it ends as that plain file, and never replaces another
    std::fs::create_dir_all(root.join("dl/Music")).unwrap();
    std::fs::write(root.join("dl/Music/song.mp3"), "mine").unwrap();
    let f = root.join("x.torrent");
    std::fs::write(&f, made[1].as_bytes().unwrap()).unwrap();
    let id = m.add_torrent_file(&f).unwrap();
    std::fs::remove_file(&f).unwrap();
    until("file done", || matches!(view(id).state, State::Done | State::Failed)).await;
    assert_eq!(view(id).error, None);
    assert_eq!(std::fs::read(root.join("dl/Music/song.mp3")).unwrap(), b"mine");
    assert!(std::fs::read(root.join("dl/Music/song (1).mp3")).unwrap() == one && !view(id).folder);
    assert_eq!(std::fs::read_dir(root.join("app/torrents")).unwrap().count(), 0);

    // Removing one that is running leaves nothing behind
    m.set_settings(Settings { dir: root.join("dl2"), limit_kb: 500, ..Default::default() }).unwrap();
    let id = m.add(Add { url: made[0].as_magnet().to_string(), ..Default::default() }).unwrap();
    until("running", || view(id).received > 100_000).await;
    m.remove(id);
    until("stopped", || m.active_count() == 0).await;
    until("cleaned", || std::fs::read_dir(root.join("dl2/Torrents")).unwrap().count() == 0).await;

    std::fs::write(&f, "<html>").unwrap();
    assert!(m.add_torrent_file(&f).is_err());
    m.shutdown();
    let _ = std::fs::remove_dir_all(root);
}
