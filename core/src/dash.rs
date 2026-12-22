//! Reads DASH manifests (.mpd), the other common way sites stream video in pieces.
use crate::engine::Fail;
use crate::video::{no, link, List, Piece, PROTECTED};
use roxmltree::{Document, Node};
use url::Url;

const MOST: u64 = 100_000;

#[derive(Debug)]
pub(crate) enum Source {
    List(List),
    /// One file whose own index says where its pieces are.
    Index { url: Url, init: (u64, u64), index: (u64, u64) },
}

#[derive(Debug)]
pub(crate) struct Rep {
    pub id: String,
    pub video: bool,
    pub height: u64,
    pub rate: u64,
    pub codecs: String,
    pub main: bool,
    pub set: usize,
    pub secs: f64,
    pub source: Source,
}

pub(crate) fn is_manifest(t: &str) -> bool {
    t.get(..t.len().min(4000)).unwrap_or(t).contains("<MPD")
}

/// PT1H2M3.5S in seconds.
fn secs(s: &str) -> Option<f64> {
    let (mut total, mut num) = (0.0, String::new());
    let mut time = false;
    for c in s.strip_prefix('P')?.chars() {
        let unit = match c {
            'T' => { time = true; continue }
            '0'..='9' | '.' => { num.push(c); continue }
            'D' => 86400.0,
            'H' => 3600.0,
            'M' if time => 60.0,
            'S' => 1.0,
            _ => return None,
        };
        total += num.parse::<f64>().ok()? * unit;
        num.clear();
    }
    Some(total)
}

/// "5-20" as (start, length).
fn range(s: &str) -> Option<(u64, u64)> {
    let (a, b) = s.split_once('-')?;
    let (a, b): (u64, u64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    Some((a, b.checked_sub(a)?.checked_add(1)?))
}

fn child<'a>(n: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    n.children().find(|c| c.tag_name().name() == name)
}

fn rebase(base: &Url, n: Node) -> Result<Url, Fail> {
    match child(n, "BaseURL").and_then(|b| b.text().map(str::trim)) {
        Some(t) => link(base, t),
        None => Ok(base.clone()),
    }
}

/// Fills in $Number%05d$ and friends.
fn fill(t: &str, id: &str, rate: u64, number: u64, time: u64) -> Option<String> {
    let mut out = String::new();
    for (i, part) in t.split('$').enumerate() {
        if i % 2 == 0 {
            out += part;
            continue;
        }
        let (name, width) = match part.split_once('%') {
            Some((n, w)) => (n, w.strip_suffix('d')?.parse::<usize>().ok().filter(|w| *w <= 20)?),
            None => (part, 1),
        };
        match name {
            "" => out.push('$'),
            "RepresentationID" => out += id,
            "Number" => out += &format!("{number:0width$}"),
            "Time" => out += &format!("{time:0width$}"),
            "Bandwidth" => out += &format!("{rate:0width$}"),
            _ => return None,
        }
    }
    Some(out)
}

pub(crate) fn parse(text: &str, base: &Url) -> Result<Vec<Rep>, Fail> {
    let damaged = || no("This video's list of pieces is damaged.");
    let doc = Document::parse(text.trim_start_matches('\u{feff}')).map_err(|_| damaged())?;
    let mpd = doc.root_element();
    if mpd.attribute("type") == Some("dynamic") {
        return Err(no("This is a live stream. It can be saved once it has ended."));
    }
    let periods: Vec<_> = mpd.children().filter(|n| n.tag_name().name() == "Period").collect();
    let [period] = periods[..] else {
        return Err(no("This video is split into separate parts, often because of ads, which sofastdm can't join yet."));
    };
    let total = period.attribute("duration").or(mpd.attribute("mediaPresentationDuration")).and_then(secs).unwrap_or(0.0);
    let base = rebase(&rebase(base, mpd)?, period)?;
    let (mut out, mut locked) = (vec![], false);
    for (set, a) in period.children().filter(|n| n.tag_name().name() == "AdaptationSet").enumerate() {
        let base = rebase(&base, a)?;
        for r in a.children().filter(|n| n.tag_name().name() == "Representation") {
            let get = |k: &str| r.attribute(k).or(a.attribute(k)).unwrap_or("");
            let mime = get("mimeType");
            if !matches!(mime, "video/mp4" | "audio/mp4") {
                continue;
            }
            if child(a, "ContentProtection").or(child(r, "ContentProtection")).is_some() {
                locked = true;
                continue;
            }
            let num = |k: &str| get(k).parse::<u64>().unwrap_or(0);
            let id = r.attribute("id").unwrap_or("");
            let at = rebase(&base, r)?;
            let Some(source) = source(&[r, a, period], &at, id, num("bandwidth"), total)? else { continue };
            out.push(Rep {
                id: id.into(),
                video: mime == "video/mp4",
                height: num("width").min(num("height")),
                rate: num("bandwidth"),
                codecs: get("codecs").into(),
                main: child(a, "Role").is_some_and(|n| n.attribute("value") == Some("main")),
                set,
                secs: total,
                source,
            });
        }
    }
    if out.iter().any(|r| r.video) {
        Ok(out)
    } else if locked {
        Err(no(PROTECTED))
    } else {
        Err(no("This video uses a format sofastdm can't save yet."))
    }
}

/// `at` lists where details may be given, the most specific first.
fn source(at: &[Node; 3], base: &Url, id: &str, rate: u64, total: f64) -> Result<Option<Source>, Fail> {
    let damaged = || no("This video's list of pieces is damaged.");
    let all = |name: &str| at.iter().filter_map(|n| n.children().find(|c| c.tag_name().name() == name)).collect::<Vec<_>>();
    let piece = |url: Url, range| Piece { url, range, key: None };

    let t = all("SegmentTemplate");
    if !t.is_empty() {
        let get = |k: &str| t.iter().find_map(|n| n.attribute(k));
        let num = |k: &str, or: u64| get(k).and_then(|v| v.parse().ok()).unwrap_or(or);
        let (scale, first) = (num("timescale", 1).max(1), num("startNumber", 1));
        let media = get("media").ok_or_else(damaged)?;
        let init = get("initialization").and_then(|i| fill(i, id, rate, 0, 0)).ok_or_else(damaged)?;
        let mut times = vec![];
        if let Some(line) = t.iter().find_map(|n| n.children().find(|c| c.tag_name().name() == "SegmentTimeline")) {
            let mut time = 0u64;
            let end = num("presentationTimeOffset", 0) + (total * scale as f64) as u64;
            let steps: Vec<_> = line.children().filter(|c| c.tag_name().name() == "S").collect();
            for (i, s) in steps.iter().enumerate() {
                let n = |k: &str| s.attribute(k).and_then(|v| v.parse::<i64>().ok());
                time = n("t").map_or(time, |t| t.max(0) as u64);
                let d = n("d").filter(|d| *d > 0).ok_or_else(damaged)? as u64;
                let count = match n("r").unwrap_or(0) {
                    r if r >= 0 => r as u64 + 1,
                    // Repeats until the next entry, or the end.
                    _ => steps.get(i + 1).and_then(|s| s.attribute("t")?.parse().ok()).unwrap_or(end).saturating_sub(time).div_ceil(d),
                };
                if times.len() as u64 + count > MOST {
                    return Err(damaged());
                }
                for _ in 0..count {
                    times.push(time);
                    time = time.checked_add(d).ok_or_else(damaged)?;
                }
            }
        } else {
            let d = num("duration", 0);
            let count = if d == 0 { 0 } else { (total * scale as f64 / d as f64 - 1e-6).ceil() as u64 };
            if count == 0 || count > MOST {
                return Err(damaged());
            }
            times.extend((0..count).map(|i| i * d));
        }
        let pieces = times.iter().enumerate().map(|(i, time)| {
            Ok(piece(link(base, &fill(media, id, rate, first + i as u64, *time).ok_or_else(damaged)?)?, None))
        });
        let pieces = pieces.collect::<Result<Vec<_>, Fail>>()?;
        if pieces.is_empty() {
            return Err(damaged());
        }
        return Ok(Some(Source::List(List { init: Some(piece(link(base, &init)?, None)), pieces, secs: total })));
    }

    if let Some(l) = all("SegmentList").first() {
        let i = child(*l, "Initialization").ok_or_else(damaged)?;
        let init = piece(link(base, i.attribute("sourceURL").unwrap_or(""))?, i.attribute("range").and_then(range));
        let pieces = l.children().filter(|c| c.tag_name().name() == "SegmentURL").map(|s| {
            Ok(piece(link(base, s.attribute("media").unwrap_or(""))?, s.attribute("mediaRange").and_then(range)))
        });
        let pieces = pieces.collect::<Result<Vec<_>, Fail>>()?;
        if pieces.is_empty() {
            return Err(damaged());
        }
        return Ok(Some(Source::List(List { init: Some(init), pieces, secs: total })));
    }

    let Some(b) = all("SegmentBase").first().copied() else { return Ok(None) };
    let Some(index) = b.attribute("indexRange").and_then(range) else { return Ok(None) };
    let init = child(b, "Initialization").and_then(|i| range(i.attribute("range")?)).unwrap_or((0, index.0));
    Ok(Some(Source::Index { url: base.clone(), init, index }))
}

/// The pieces a file's own index (a "sidx" box found at `index`) lists.
pub(crate) fn from_index(b: &[u8], url: &Url, init: (u64, u64), index: (u64, u64), secs: f64) -> Result<List, Fail> {
    let read = || -> Option<Vec<Piece>> {
        let n = |at: usize, len: usize| Some(b.get(at..at + len)?.iter().fold(0u64, |v, b| v << 8 | *b as u64));
        if b.get(4..8)? != b"sidx" {
            return None;
        }
        let (skip, mut at) = if *b.get(8)? == 0 { (n(24, 4)?, 28) } else { (n(28, 8)?, 36) };
        let count = n(at + 2, 2)?;
        let mut from = index.0.checked_add(n(0, 4)?)?.checked_add(skip)?;
        at += 4;
        let mut out = vec![];
        for _ in 0..count {
            let v = n(at, 4)?;
            // The top bit marks an index of indexes, which this doesn't follow.
            if v >> 31 == 1 {
                return None;
            }
            out.push(Piece { url: url.clone(), range: Some((from, v)), key: None });
            from = from.checked_add(v)?;
            at += 12;
        }
        (!out.is_empty()).then_some(out)
    };
    let pieces = read().ok_or_else(|| no("This video's index can't be read."))?;
    Ok(List { init: Some(Piece { url: url.clone(), range: Some(init), key: None }), pieces, secs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests() {
        let base = Url::parse("https://a.example/v/x.mpd?t=1").unwrap();
        let rep = |inner: &str| format!("<MPD mediaPresentationDuration=\"PT0H1M0.5S\"><Period><AdaptationSet mimeType=\"video/mp4\">{inner}</AdaptationSet></Period></MPD>");
        let urls = |t: &str| match parse(t, &base).unwrap().remove(0).source {
            Source::List(l) => l.pieces.iter().map(|p| p.url.path().to_string()).collect::<Vec<_>>(),
            _ => vec![],
        };
        let u = urls(&rep("<SegmentTemplate timescale=\"10\" duration=\"100\" startNumber=\"3\" media=\"$RepresentationID$/$Number%03d$.m4s\" initialization=\"i\"/><Representation id=\"b\" width=\"9\" height=\"4\"/>"));
        assert_eq!((u.len(), u[0].as_str(), u[6].as_str()), (7, "/v/b/003.m4s", "/v/b/009.m4s"));
        let u = urls(&rep("<Representation id=\"b\"><SegmentTemplate media=\"$Time$.m4s\" initialization=\"i\"><SegmentTimeline><S t=\"5\" d=\"10\" r=\"1\"/><S d=\"20\" r=\"-1\"/></SegmentTimeline></SegmentTemplate></Representation>"));
        assert_eq!(u, ["/v/5.m4s", "/v/15.m4s", "/v/25.m4s", "/v/45.m4s"]);
        let why = |t: &str| parse(t, &base).unwrap_err().to_string();
        assert!(why("<MPD type=\"dynamic\"/>").contains("live"));
        assert!(why(&rep("<ContentProtection/><Representation id=\"b\"/>")).contains("copy-protected"));
        assert!(why("<MPD><Period/><Period/></MPD>").contains("separate parts"));
        assert!(why(&rep("<SegmentTemplate duration=\"1\" timescale=\"9999999\" media=\"a\" initialization=\"i\"/><Representation/>")).contains("damaged"));
    }
}
