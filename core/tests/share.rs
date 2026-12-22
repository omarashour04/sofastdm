//! Send to phone.
mod common;
use sofastdm_core::share::Share;

#[tokio::test(flavor = "multi_thread")]
async fn only_the_code_opens_the_file() {
    let dir = std::env::temp_dir().join(format!("sofastdm-s-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (p, d) = (dir.join("فيلم <1>.mp4".replace(['<', '>'], "&")), common::data(3_000_000, 9));
    std::fs::write(&p, &d).unwrap();
    let s = Share::default();
    let here = "127.0.0.1".parse().unwrap();
    let l = s.offer_on(here, p.clone()).await.unwrap();
    assert_eq!(l.code.len(), 32);
    assert_eq!(l.qr.len(), l.qr[0].len());
    let c = reqwest::Client::new();
    let page = c.get(&l.url).send().await.unwrap().text().await.unwrap();
    assert!(page.contains("فيلم &amp;1&amp;.mp4") && page.contains("2.9 MB"));

    let r = c.get(format!("{}/file", l.url)).header("range", "bytes=1000-1999").send().await.unwrap();
    assert_eq!((r.status().as_u16(), r.headers()["content-range"].to_str().unwrap()), (206, "bytes 1000-1999/3000000"));
    assert!(r.bytes().await.unwrap() == d[1000..2000]);
    let r = c.get(format!("{}/file", l.url)).send().await.unwrap();
    assert!(r.headers()["content-disposition"].to_str().unwrap().starts_with("attachment; filename*=UTF-8''%D9%81"));
    assert!(r.bytes().await.unwrap() == d);
    assert_eq!(s.progress(&l.code).unwrap().sent, 3_000_000);

    let root = l.url.rsplit_once('/').unwrap().0;
    for bad in ["/", "/0123", "/0123/file", &format!("/{}/other", l.code), &format!("/{}/../../state.json", l.code)] {
        assert_eq!(c.get(format!("{root}{bad}")).send().await.unwrap().status().as_u16(), 404, "{bad}");
    }
    let second = s.offer_on(here, p.clone()).await.unwrap();
    assert_ne!(second.code, l.code);
    // Continuing works only for the same version of the file.
    let r = c.get(format!("{}/file", l.url)).header("range", "bytes=10-19").header("if-range", "\"other\"").send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let tag = r.headers()["etag"].clone();
    let r = c.get(format!("{}/file", l.url)).header("range", "bytes=10-19").header("if-range", tag).send().await.unwrap();
    assert!(r.status().as_u16() == 206 && r.bytes().await.unwrap() == d[10..20]);

    // Stop sending, in the middle of a transfer
    let big = dir.join("big.bin");
    std::fs::write(&big, common::data(60_000_000, 3)).unwrap();
    let b = s.offer_on(here, big.clone()).await.unwrap();
    let mut r = c.get(format!("{}/file", b.url)).send().await.unwrap();
    r.chunk().await.unwrap().unwrap();
    assert!(s.sending() && s.progress(&b.code).unwrap().active);
    assert_eq!(s.offer_on(here, big).await.unwrap().code, b.code, "shows the transfer already going");
    assert_eq!(c.post(format!("{}/stop", b.url)).send().await.unwrap().status().as_u16(), 204);
    let mut got = 0;
    let cut = loop {
        match r.chunk().await { Ok(Some(b)) => got += b.len(), Ok(None) => break false, Err(_) => break true }
    };
    assert!(cut && got < 50_000_000, "cut {cut}, got {got}");
    while s.progress(&b.code).unwrap().active {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let state = c.get(format!("{}/state", b.url)).send().await.unwrap().text().await.unwrap();
    assert!(state.contains("\"stopped\":true"), "{state}");
    assert_eq!(c.get(format!("{}/file", b.url)).send().await.unwrap().status().as_u16(), 404);
    std::fs::remove_file(&p).unwrap();
    assert!(s.offer_on(here, p).await.is_err());
    std::fs::remove_dir_all(dir).unwrap();
}
