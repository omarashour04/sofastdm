//! Repackages the older stream format (MPEG-TS) as MP4, which phones and every player open.
//! Picture (H.264) and sound (AAC) are copied as they are, not re-encoded.
use crate::mp4::wrap;
use std::io;
use std::path::PathBuf;

const PACKET: usize = 188;
const TICKS: i64 = 90_000;

struct Frame {
    dts: i64,
    /// Shown this much later than decoded.
    delay: i32,
    key: bool,
    data: Vec<u8>,
}

#[derive(Clone, PartialEq)]
struct Aac {
    profile: u8,
    rate_index: u8,
    channels: u8,
}

const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// One packetised stream inside the file, collecting data until a unit is complete.
#[derive(Default)]
struct Pid {
    id: Option<u16>,
    buf: Vec<u8>,
    key: bool,
}

/// Turns raw 33-bit clock values into one steady timeline across breaks.
#[derive(Default)]
struct Clock {
    last: Option<i64>,
    shift: i64,
}
impl Clock {
    fn fix(&mut self, raw: i64) -> i64 {
        if let Some(last) = self.last {
            if (raw + self.shift - last).abs() > 10 * TICKS {
                self.shift = last + 3000 - raw;
            }
        }
        self.last = Some(raw + self.shift);
        raw + self.shift
    }
}

#[derive(Default)]
struct Demux {
    pmt: Option<u16>,
    video: Pid,
    audio: Pid,
    /// Something is in here that can't go into the MP4.
    foreign: bool,
    sps: Vec<u8>,
    pps: Vec<u8>,
    aac: Option<Aac>,
    frames: Vec<Frame>,
    sounds: Vec<Vec<u8>>,
    /// Bytes of a sound frame that continues in the next packet.
    rest: Vec<u8>,
    /// Where the next sound frame goes, in samples.
    at: Option<i64>,
    vclock: Clock,
    aclock: Clock,
    step: u32,
}

fn stamp(b: &[u8]) -> i64 {
    ((b[0] as i64 >> 1 & 7) << 30) | ((b[1] as i64) << 22) | ((b[2] as i64 >> 1) << 15) | ((b[3] as i64) << 7) | (b[4] as i64 >> 1)
}

/// Splits a packetised unit into (shown at, decoded at, data).
fn unit(b: &[u8]) -> Option<(Option<i64>, Option<i64>, &[u8])> {
    if b.len() < 9 || b[..3] != [0, 0, 1] {
        return None;
    }
    let data = b.get(9 + b[8] as usize..)?;
    let pts = (b[7] & 0x80 != 0 && b.len() >= 14).then(|| stamp(&b[9..14]));
    let dts = (b[7] & 0x40 != 0 && b.len() >= 19).then(|| stamp(&b[14..19])).or(pts);
    Some((pts, dts, data))
}

/// The pieces between 00 00 01 markers.
fn nals(b: &[u8]) -> Vec<&[u8]> {
    let (mut v, mut start, mut i) = (vec![], None, 0);
    while i + 3 <= b.len() {
        if b[i + 2] > 1 {
            i += 3;
        } else if b[i..i + 3] == [0, 0, 1] {
            if let Some(s) = start {
                v.push(&b[s..i]);
            }
            start = Some(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    v.extend(start.map(|s| &b[s..]));
    v.into_iter().map(|n| &n[..n.iter().rposition(|x| *x != 0).map_or(0, |p| p + 1)]).filter(|n| !n.is_empty()).collect()
}

impl Demux {
    fn feed(&mut self, b: &[u8]) {
        // Some pieces have a few stray bytes in front.
        let Some(from) = (0..b.len().min(PACKET)).find(|&i| (0..3).all(|k| b.get(i + k * PACKET).is_none_or(|x| *x == 0x47))) else { return };
        for p in b[from..].chunks_exact(PACKET).filter(|p| p[0] == 0x47) {
            let start = p[1] & 0x40 != 0;
            let id = (p[1] as u16 & 0x1f) << 8 | p[2] as u16;
            let (mut at, mut key) = (4, false);
            if p[3] & 0x20 != 0 {
                key = p[4] > 0 && p[5] & 0x40 != 0;
                at = 5 + p[4] as usize;
            }
            if p[3] & 0x10 == 0 || at >= PACKET {
                continue;
            }
            let d = &p[at..];
            if id == 0 && start {
                self.programs(d);
            } else if Some(id) == self.pmt && start {
                self.streams(d);
            } else if Some(id) == self.video.id {
                if start {
                    self.picture();
                    self.video.key = key;
                }
                self.video.buf.extend_from_slice(d);
            } else if Some(id) == self.audio.id {
                if start {
                    self.sound();
                }
                self.audio.buf.extend_from_slice(d);
            }
        }
    }

    fn programs(&mut self, d: &[u8]) {
        let t = &d[(1 + d[0] as usize).min(d.len())..];
        if self.pmt.is_none() && t.len() >= 12 {
            self.pmt = t[8..t.len().min(3 + ((t[1] as usize & 15) << 8 | t[2] as usize) - 4)]
                .chunks_exact(4)
                .find(|c| c[0] != 0 || c[1] != 0)
                .map(|c| (c[2] as u16 & 0x1f) << 8 | c[3] as u16);
        }
    }

    fn streams(&mut self, d: &[u8]) {
        if self.video.id.is_some() || self.audio.id.is_some() {
            return;
        }
        let t = &d[(1 + d[0] as usize).min(d.len())..];
        if t.len() < 12 {
            return;
        }
        let end = t.len().min((3 + ((t[1] as usize & 15) << 8 | t[2] as usize)).saturating_sub(4));
        let mut i = 12 + ((t[10] as usize & 15) << 8 | t[11] as usize);
        while i + 5 <= end {
            let id = (t[i + 1] as u16 & 0x1f) << 8 | t[i + 2] as u16;
            match t[i] {
                0x1b if self.video.id.is_none() => self.video.id = Some(id),
                0x0f if self.audio.id.is_none() => self.audio.id = Some(id),
                // Other picture and sound formats: H.265, MPEG, Dolby and so on
                0x01..=0x04 | 0x10 | 0x11 | 0x24 | 0x80..=0x87 | 0xc1 | 0xdb | 0xcf => self.foreign = true,
                _ => {}
            }
            i += 5 + ((t[i + 3] as usize & 15) << 8 | t[i + 4] as usize);
        }
    }

    fn picture(&mut self) {
        let b = std::mem::take(&mut self.video.buf);
        let Some((pts, dts, data)) = unit(&b) else { return };
        let (mut out, mut key) = (vec![], self.video.key);
        for n in nals(data) {
            match n[0] & 31 {
                7 if self.sps.is_empty() => self.sps = n.to_vec(),
                8 if self.pps.is_empty() => self.pps = n.to_vec(),
                9 | 12 => continue,
                k => key |= k == 5,
            }
            if n != self.sps && n != self.pps {
                out.extend((n.len() as u32).to_be_bytes());
                out.extend_from_slice(n);
            }
        }
        match (pts, dts) {
            (Some(pts), Some(dts)) if !out.is_empty() => {
                // The difference survives the clock wrapping around.
                let delay = ((pts - dts) << 31 >> 31) as i32;
                self.frames.push(Frame { dts: self.vclock.fix(dts), delay, key, data: out });
            }
            _ => {
                if let Some(f) = self.frames.last_mut() {
                    f.data.extend(out);
                }
            }
        }
    }

    fn sound(&mut self) {
        let b = std::mem::take(&mut self.audio.buf);
        let Some((pts, _, data)) = unit(&b) else { return };
        let begun = !self.rest.is_empty() as i64;
        self.rest.extend_from_slice(data);
        let all = std::mem::take(&mut self.rest);
        let mut i = 0;
        let mut timed = false;
        while i + 7 <= all.len() {
            let h = &all[i..];
            if h[0] != 0xff || h[1] & 0xf6 != 0xf0 {
                i += 1;
                continue;
            }
            let len = (h[3] as usize & 3) << 11 | (h[4] as usize) << 3 | h[5] as usize >> 5;
            let head = if h[1] & 1 == 1 { 7 } else { 9 };
            if len <= head {
                i += 1;
                continue;
            }
            if h.len() < len {
                break;
            }
            let aac = Aac { profile: h[2] >> 6, rate_index: h[2] >> 2 & 15, channels: (h[2] & 1) << 2 | h[3] >> 6 };
            let Some(rate) = RATES.get(aac.rate_index as usize) else {
                i += 1;
                continue;
            };
            if let (Some(p), false) = (pts, timed) {
                timed = true;
                let want = self.aclock.fix(p) * *rate as i64 / TICKS - begun * 1024;
                // Follow our own count unless there is a real gap, since the clock is coarse.
                if self.at.is_none_or(|a| (a - want).abs() > *rate as i64 / 10) && self.sounds.is_empty() {
                    self.at = Some(want);
                }
            }
            self.aac.get_or_insert(aac);
            self.sounds.push(h[head..len].to_vec());
            i += len;
        }
        self.rest = all[i.min(all.len())..].to_vec();
    }

    fn ready(&self) -> bool {
        let video = self.video.id.is_none() || (!self.sps.is_empty() && !self.pps.is_empty());
        video && (self.audio.id.is_none() || self.aac.is_some()) && (self.video.id.is_some() || self.audio.id.is_some())
    }

    fn rate(&self) -> u32 {
        self.aac.as_ref().map_or(48000, |a| RATES[a.rate_index as usize])
    }

    /// Everything complete so far as one MP4 fragment. The last picture waits for the next
    /// one, which tells how long it stays on screen.
    fn fragment(&mut self, last: bool) -> Vec<u8> {
        if last {
            self.picture();
            self.sound();
        }
        let keep = if last { 0 } else { 1 };
        let frames: Vec<Frame> = self.frames.drain(..self.frames.len().saturating_sub(keep)).collect();
        let sounds = std::mem::take(&mut self.sounds);
        if frames.is_empty() && sounds.is_empty() {
            return vec![];
        }
        let mut mdat = vec![];
        let mut parts = vec![];
        if !frames.is_empty() {
            let mut t = vec![];
            for (i, f) in frames.iter().enumerate() {
                let next = frames.get(i + 1).or(self.frames.first()).map(|n| (n.dts - f.dts).clamp(1, 10 * TICKS) as u32);
                self.step = next.unwrap_or(self.step.max(1));
                for v in [self.step, f.data.len() as u32, if f.key { 0x0200_0000 } else { 0x0101_0000 }, f.delay as u32] {
                    t.extend(v.to_be_bytes());
                }
            }
            parts.push((1u32, frames[0].dts, None, 0xf01u32, frames.len(), t, mdat.len()));
            frames.iter().for_each(|f| mdat.extend_from_slice(&f.data));
        }
        if !sounds.is_empty() {
            let t = sounds.iter().flat_map(|s| (s.len() as u32).to_be_bytes()).collect();
            let at = self.at.unwrap_or(0);
            self.at = Some(at + 1024 * sounds.len() as i64);
            parts.push((2, at, Some(1024u32), 0x201, sounds.len(), t, mdat.len()));
            sounds.iter().for_each(|s| mdat.extend_from_slice(s));
        }
        let build = |base: usize| {
            let mut moof = wrap(b"mfhd", &[0; 8]);
            for (id, at, each, flags, n, table, off) in &parts {
                let mut tfhd = (0x20000u32 | if each.is_some() { 8 } else { 0 }).to_be_bytes().to_vec();
                tfhd.extend(id.to_be_bytes());
                tfhd.extend(each.iter().flat_map(|e| e.to_be_bytes()));
                let mut tfdt = vec![1, 0, 0, 0];
                tfdt.extend((*at).max(0).to_be_bytes());
                let mut trun = (0x0100_0000 | flags).to_be_bytes().to_vec();
                trun.extend((*n as u32).to_be_bytes());
                trun.extend(((base + 8 + off) as u32).to_be_bytes());
                trun.extend_from_slice(table);
                moof.extend(wrap(b"traf", &[wrap(b"tfhd", &tfhd), wrap(b"tfdt", &tfdt), wrap(b"trun", &trun)].concat()));
            }
            wrap(b"moof", &moof)
        };
        let size = build(0).len();
        let mut out = build(size);
        out.extend(wrap(b"mdat", &mdat));
        out
    }

    fn init(&self) -> Vec<u8> {
        let be = |v: &[u32]| v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
        const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
        let trak = |id: u32, rate: u32, (w, h): (u32, u32), kind: &[u8; 4], media: Vec<u8>, entry: Vec<u8>| {
            let sound = kind == b"soun";
            let mut tkhd = be(&[7, 0, 0, id, 0, 0, 0, 0, 0, if sound { 0x0100_0000 } else { 0 }]);
            tkhd.extend(be(&MATRIX));
            tkhd.extend(be(&[w << 16, h << 16]));
            let mut hdlr = be(&[0, 0]);
            hdlr.extend_from_slice(kind);
            hdlr.extend([0; 13]);
            let dinf = wrap(b"dinf", &wrap(b"dref", &[be(&[0, 1]), wrap(b"url ", &be(&[1]))].concat()));
            let none = |k: &[u8; 4]| wrap(k, &[0; 8]);
            let stbl = [wrap(b"stsd", &[be(&[0, 1]), entry].concat()), none(b"stts"), none(b"stsc"), wrap(b"stsz", &[0; 12]), none(b"stco")].concat();
            let minf = wrap(b"minf", &[media, dinf, wrap(b"stbl", &stbl)].concat());
            let mdhd = wrap(b"mdhd", &be(&[0, 0, 0, rate, 0, 0x55c4_0000]));
            wrap(b"trak", &[wrap(b"tkhd", &tkhd), wrap(b"mdia", &[mdhd, wrap(b"hdlr", &hdlr), minf].concat())].concat())
        };
        let (mut traks, mut trex) = (vec![], vec![]);
        if self.video.id.is_some() {
            let (w, h) = dimensions(&self.sps).unwrap_or((1280, 720));
            let mut e = [vec![0; 6], vec![0, 1], vec![0; 16]].concat();
            e.extend(be(&[w << 16 | h, 0x48_0000, 0x48_0000, 0, 0x1_0000]));
            // Compressor name (30 more bytes), depth, and a fixed -1
            e.extend([0; 30]);
            e.extend([0, 24, 255, 255]);
            let mut c = vec![1, self.sps[1], self.sps[2], self.sps[3], 0xff, 0xe1];
            c.extend((self.sps.len() as u16).to_be_bytes());
            c.extend_from_slice(&self.sps);
            c.push(1);
            c.extend((self.pps.len() as u16).to_be_bytes());
            c.extend_from_slice(&self.pps);
            e.extend(wrap(b"avcC", &c));
            traks.extend(trak(1, TICKS as u32, (w, h), b"vide", wrap(b"vmhd", &be(&[1, 0, 0])), wrap(b"avc1", &e)));
            trex.extend(wrap(b"trex", &be(&[0, 1, 1, 0, 0, 0])));
        }
        if let Some(a) = &self.aac {
            let rate = self.rate();
            let mut e = vec![0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, a.channels.max(1), 0, 16, 0, 0, 0, 0];
            e.extend(((rate.min(65535)) << 16).to_be_bytes());
            let conf = ((a.profile as u16 + 1) << 11) | (a.rate_index as u16) << 7 | (a.channels as u16) << 3;
            let mut d = vec![0, 0, 0, 0, 3, 25, 0, 0, 0, 4, 17, 0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 2];
            d.extend(conf.to_be_bytes());
            d.extend([6, 1, 2]);
            e.extend(wrap(b"esds", &d));
            traks.extend(trak(2, rate, (0, 0), b"soun", wrap(b"smhd", &[0; 8]), wrap(b"mp4a", &e)));
            trex.extend(wrap(b"trex", &be(&[0, 2, 1, 1024, 0, 0])));
        }
        let mut mvhd = be(&[0, 0, 0, 1000, 0, 0x10000, 0x0100_0000, 0, 0]);
        mvhd.extend(be(&MATRIX));
        mvhd.extend(be(&[0, 0, 0, 0, 0, 0, 3]));
        let moov = [wrap(b"mvhd", &mvhd), traks, wrap(b"mvex", &trex)].concat();
        [wrap(b"ftyp", b"isom\0\0\x02\0isomiso6mp41"), wrap(b"moov", &moov)].concat()
    }
}

/// Picture size from the H.264 description.
fn dimensions(sps: &[u8]) -> Option<(u32, u32)> {
    // 00 00 03 is an escape for 00 00
    let mut b = vec![];
    for (i, x) in sps.iter().enumerate() {
        if !(*x == 3 && i >= 2 && sps[i - 2..i] == [0, 0]) {
            b.push(*x);
        }
    }
    let mut pos = 32;
    let bit = |pos: &mut usize| -> Option<u32> {
        let v = b.get(*pos / 8)? >> (7 - *pos % 8) & 1;
        *pos += 1;
        Some(v as u32)
    };
    let ue = |pos: &mut usize| -> Option<u32> {
        let mut n = 0;
        while bit(pos)? == 0 {
            n += 1;
            if n > 31 {
                return None;
            }
        }
        let mut v = 1u64;
        for _ in 0..n {
            v = v << 1 | bit(pos)? as u64;
        }
        Some((v - 1) as u32)
    };
    let se = |pos: &mut usize| ue(pos).map(|v| if v & 1 == 1 { (v as i64 + 1) / 2 } else { -(v as i64 / 2) });
    ue(&mut pos)?;
    let (mut chroma, mut separate) = (1, 0);
    if matches!(b.get(1)?, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        chroma = ue(&mut pos)?;
        if chroma == 3 {
            separate = bit(&mut pos)?;
        }
        ue(&mut pos)?;
        ue(&mut pos)?;
        bit(&mut pos)?;
        if bit(&mut pos)? == 1 {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if bit(&mut pos)? == 1 {
                    let (mut last, mut next) = (8i64, 8i64);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + se(&mut pos)? + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    ue(&mut pos)?;
    match ue(&mut pos)? {
        0 => {
            ue(&mut pos)?;
        }
        1 => {
            bit(&mut pos)?;
            se(&mut pos)?;
            se(&mut pos)?;
            for _ in 0..ue(&mut pos)?.min(255) {
                se(&mut pos)?;
            }
        }
        _ => {}
    }
    ue(&mut pos)?;
    bit(&mut pos)?;
    let w = (ue(&mut pos)? + 1).checked_mul(16)?;
    let units = ue(&mut pos)? + 1;
    let whole = bit(&mut pos)?;
    let h = units.checked_mul(16 * (2 - whole))?;
    if whole == 0 {
        bit(&mut pos)?;
    }
    bit(&mut pos)?;
    let mut cut = [0; 4];
    if bit(&mut pos)? == 1 {
        for c in &mut cut {
            *c = ue(&mut pos)?;
        }
    }
    let (sx, sy) = match (chroma, separate) {
        (1, _) => (2, 2),
        (2, _) => (2, 1),
        _ => (1, 1),
    };
    let w = w.checked_sub(sx * (cut[0] + cut[1]))?;
    let h = h.checked_sub(sy * (2 - whole) * (cut[2] + cut[3]))?;
    (w > 0 && h > 0 && w < 65536 && h < 65536).then_some((w, h))
}

/// Prepares the pieces of one stream for joining. None if they hold a format MP4 can't take here.
pub fn repackage(files: Vec<PathBuf>) -> io::Result<Option<crate::mp4::Track>> {
    let mut d = Demux::default();
    for f in files.iter().take(5) {
        d.feed(&std::fs::read(f)?);
        // A unit counts as complete when the next begins, so close the open ones for this look.
        d.picture();
        d.sound();
        if d.foreign || d.ready() {
            break;
        }
    }
    if d.foreign || !d.ready() || (d.video.id.is_some() && d.sps.len() < 4) {
        return Ok(None);
    }
    let init = d.init();
    let mut d = Demux { pmt: d.pmt, video: Pid { id: d.video.id, ..Default::default() }, audio: Pid { id: d.audio.id, ..Default::default() }, sps: d.sps, pps: d.pps, aac: d.aac, ..Default::default() };
    let n = files.len();
    let pieces = files.into_iter().enumerate().map(move |(i, f)| {
        d.feed(&std::fs::read(f)?);
        Ok(d.fragment(i + 1 == n))
    });
    Ok(Some(crate::mp4::Track { init, pieces: Box::new(pieces) }))
}
