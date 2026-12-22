//! Joins streamed MP4 pieces into one file. Streams often keep picture and sound apart;
//! here both go into a single file without re-encoding, so nothing is lost and it takes seconds.
use std::collections::HashMap;
use std::io::{self, Write};

pub type Pieces = Box<dyn Iterator<Item = io::Result<Vec<u8>>>>;

pub struct Track {
    /// The start of the stream, which describes it.
    pub init: Vec<u8>,
    pub pieces: Pieces,
}

type Kind = [u8; 4];

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("the video data is damaged ({what})"))
}

fn u32_at(b: &[u8], i: usize) -> io::Result<u32> {
    Ok(u32::from_be_bytes(b.get(i..i + 4).ok_or_else(|| bad("too short"))?.try_into().unwrap()))
}
fn u64_at(b: &[u8], i: usize) -> io::Result<u64> {
    Ok(((u32_at(b, i)? as u64) << 32) | u32_at(b, i + 4)? as u64)
}
fn put(b: &mut [u8], i: usize, v: &[u8]) -> io::Result<()> {
    b.get_mut(i..i + v.len()).ok_or_else(|| bad("too short"))?.copy_from_slice(v);
    Ok(())
}

/// The boxes directly inside `b`: (kind, start, content start, end).
fn boxes(b: &[u8]) -> io::Result<Vec<(Kind, usize, usize, usize)>> {
    let (mut v, mut at) = (vec![], 0);
    while at < b.len() {
        let kind: Kind = b.get(at + 4..at + 8).ok_or_else(|| bad("box"))?.try_into().unwrap();
        let (size, head) = match u32_at(b, at)? {
            0 => ((b.len() - at) as u64, 8),
            1 => (u64_at(b, at + 8)?, 16),
            n => (n as u64, 8),
        };
        let end = usize::try_from(size).ok().and_then(|s| at.checked_add(s)).filter(|e| *e <= b.len() && size >= head as u64);
        let end = end.ok_or_else(|| bad("box size"))?;
        v.push((kind, at, at + head, end));
        at = end;
    }
    Ok(v)
}

pub fn wrap(kind: &Kind, body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(body);
    v
}

/// Content range of the first box at `path`, looking inside `b`.
fn find(b: &[u8], path: &[&Kind]) -> io::Result<(usize, usize)> {
    let (mut from, mut to) = (0, b.len());
    for k in path {
        let (_, _, s, e) = boxes(&b[from..to])?.into_iter().find(|x| x.0 == **k).ok_or_else(|| bad("missing box"))?;
        (from, to) = (from + s, from + e);
    }
    Ok((from, to))
}

struct Source {
    pieces: Pieces,
    /// The stream's own track number -> (number in the joined file, ticks per second).
    ids: HashMap<u32, (u32, u32)>,
    next: Option<(f64, Vec<u8>)>,
}

impl Source {
    /// Loads the next piece and notes when it plays, in seconds.
    fn load(&mut self) -> io::Result<()> {
        self.next = None;
        for p in self.pieces.by_ref() {
            let b = p?;
            let mut first = f64::INFINITY;
            for (_, _, s, e) in boxes(&b)?.into_iter().filter(|x| &x.0 == b"moof") {
                for (_, _, ts, te) in boxes(&b[s..e])?.into_iter().filter(|x| &x.0 == b"traf") {
                    let traf = &b[s + ts..s + te];
                    let rate = self.ids.get(&u32_at(traf, find(traf, &[b"tfhd"])?.0 + 4)?).ok_or_else(|| bad("unknown track"))?.1;
                    let t = find(traf, &[b"tfdt"])?.0;
                    let ticks = if traf.get(t) == Some(&1) { u64_at(traf, t + 4)? } else { u32_at(traf, t + 4)? as u64 };
                    first = first.min(ticks as f64 / rate.max(1) as f64);
                }
                if first.is_finite() {
                    self.next = Some((first, b));
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// Writes all `tracks` into one MP4 that lasts `secs`. Returns its size.
pub fn join(tracks: Vec<Track>, secs: f64, out: &mut impl Write) -> io::Result<u64> {
    let (mut traks, mut trexs, mut mvhd, mut ftyp) = (vec![], vec![], vec![], vec![]);
    let mut sources = vec![];
    let mut id = 0u32;
    for t in tracks {
        let mut ids = HashMap::new();
        for (kind, from, s, e) in boxes(&t.init)? {
            if &kind == b"ftyp" && ftyp.is_empty() {
                ftyp = t.init[from..e].to_vec();
            }
            if &kind != b"moov" {
                continue;
            }
            let moov = &t.init[s..e];
            let parts = boxes(moov)?;
            for (_, from, _, e) in parts.iter().filter(|x| &x.0 == b"trak") {
                let mut trak = moov[*from..*e].to_vec();
                let stsd = find(&trak, &[b"trak", b"mdia", b"minf", b"stbl", b"stsd"])?;
                if trak.get(stsd.0 + 12..stsd.0 + 16).is_some_and(|k| k == b"encv" || k == b"enca") {
                    return Err(io::Error::other("this video is copy-protected"));
                }
                let h = find(&trak, &[b"trak", b"tkhd"])?.0;
                let at = h + if trak[h] == 1 { 20 } else { 12 };
                let old = u32_at(&trak, at)?;
                id += 1;
                put(&mut trak, at, &id.to_be_bytes())?;
                let m = find(&trak, &[b"trak", b"mdia", b"mdhd"])?.0;
                ids.insert(old, (id, u32_at(&trak, m + if trak[m] == 1 { 20 } else { 12 })?));
                traks.push(trak);
            }
            for (kind, from, s, e) in &parts {
                if kind == b"mvhd" && mvhd.is_empty() {
                    mvhd = moov[*from..*e].to_vec();
                }
                if kind == b"mvex" {
                    for (_, f, bs, be) in boxes(&moov[*s..*e])?.into_iter().filter(|x| &x.0 == b"trex") {
                        let mut trex = moov[s + f..s + be].to_vec();
                        let old = u32_at(&trex, bs - f + 4)?;
                        let new = ids.get(&old).ok_or_else(|| bad("unknown track"))?.0;
                        put(&mut trex, bs - f + 4, &new.to_be_bytes())?;
                        trexs.push(trex);
                    }
                }
            }
        }
        sources.push(Source { pieces: t.pieces, ids, next: None });
    }
    if mvhd.is_empty() || traks.is_empty() {
        return Err(bad("no description"));
    }
    let n = mvhd.len();
    put(&mut mvhd, n - 4, &(id + 1).to_be_bytes())?;
    let rate = u32_at(&mvhd, 8 + if mvhd[8] == 1 { 20 } else { 12 })?;
    let mut mehd = vec![1, 0, 0, 0];
    mehd.extend(((secs * rate as f64) as u64).to_be_bytes());
    let mut mvex = wrap(b"mehd", &mehd);
    mvex.extend(trexs.concat());
    let moov = wrap(b"moov", &[mvhd, traks.concat(), wrap(b"mvex", &mvex)].concat());
    out.write_all(&ftyp)?;
    out.write_all(&moov)?;
    let mut at = (ftyp.len() + moov.len()) as u64;

    for s in &mut sources {
        s.load()?;
    }
    // Streams often start at some odd time; the file should start at zero.
    let zero = sources.iter().filter_map(|s| Some(s.next.as_ref()?.0)).fold(f64::INFINITY, f64::min);
    let mut seq = 0u32;
    while let Some(s) = sources.iter_mut().filter(|s| s.next.is_some()).min_by(|a, b| a.next.as_ref().unwrap().0.total_cmp(&b.next.as_ref().unwrap().0)) {
        let (_, mut b) = s.next.take().unwrap();
        for (kind, from, start, end) in boxes(&b)? {
            if &kind == b"moof" {
                seq += 1;
                patch(&mut b[start..end], seq, at, &s.ids, zero)?;
            } else if &kind != b"mdat" {
                continue; // Indexes and events that no longer apply
            }
            out.write_all(&b[from..end])?;
            at += (end - from) as u64;
        }
        s.load()?;
    }
    Ok(at)
}

/// Rewrites a fragment's header for its new place: `at` in the file, `zero` seconds earlier.
fn patch(moof: &mut [u8], seq: u32, at: u64, ids: &HashMap<u32, (u32, u32)>, zero: f64) -> io::Result<()> {
    for (kind, _, s, e) in boxes(moof)? {
        if &kind == b"mfhd" {
            put(moof, s + 4, &seq.to_be_bytes())?;
        }
        if &kind != b"traf" {
            continue;
        }
        let mut rate = 1;
        for (kind, _, bs, _) in boxes(&moof[s..e])? {
            let i = s + bs;
            if &kind == b"tfhd" {
                let (new, r) = *ids.get(&u32_at(moof, i + 4)?).ok_or_else(|| bad("unknown track"))?;
                rate = r;
                put(moof, i + 4, &new.to_be_bytes())?;
                if u32_at(moof, i)? & 1 != 0 {
                    put(moof, i + 8, &at.to_be_bytes())?;
                }
            } else if &kind == b"tfdt" {
                let back = (zero * rate as f64).round() as u64;
                if moof[i] == 1 {
                    let t = u64_at(moof, i + 4)?.saturating_sub(back);
                    put(moof, i + 4, &t.to_be_bytes())?;
                } else {
                    let t = (u32_at(moof, i + 4)? as u64).saturating_sub(back) as u32;
                    put(moof, i + 4, &t.to_be_bytes())?;
                }
            }
        }
    }
    Ok(())
}
