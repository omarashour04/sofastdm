//! Saves one stream, to try the video code without the app: stream <url> <folder> [quality, like 720p]
use sofastdm_core::manager::*;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
    let mut a = std::env::args().skip(1);
    let (url, dir) = (a.next().expect("url"), std::path::PathBuf::from(a.next().expect("folder")));
    let m = Manager::open(dir.join("state.json"), tokio::runtime::Handle::current());
    m.set_settings(Settings { dir, sort: false, ..m.settings() }).unwrap();
    let want = a.next();
    let mut pick = (url.clone(), None);
    match sofastdm_core::video::look(m.client(), &url.parse().unwrap(), &Default::default()).await {
        Ok(c) => {
            for c in c {
                println!("{} about {} MB{}", c.label, c.size.unwrap_or(0) / 1_000_000, if c.audio.is_some() { ", separate sound" } else { "" });
                if want.as_ref() == Some(&c.label) {
                    pick = (c.url, c.audio);
                }
            }
        }
        Err(e) => return println!("{e}"),
    }
    let t = Instant::now();
    let id = m.add(Add { url: pick.0, name: Some("video".into()), video: Some(sofastdm_core::video::Video { audio: pick.1 }), ..Default::default() }).unwrap();
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let v = m.snapshot().into_iter().find(|v| v.id == id).unwrap();
        if matches!(v.state, State::Done | State::Failed) {
            println!("{:?} {} {:?} in {:.1}s {}", v.state, v.name, v.total, t.elapsed().as_secs_f32(), v.error.unwrap_or_default());
            break;
        }
    }
    m.shutdown();
}
