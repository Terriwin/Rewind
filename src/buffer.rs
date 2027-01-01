#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Codec {
    #[default]
    H264,
    Hevc,
    Av1,
}
impl Codec {
    pub const ALL: [Self; 3] = [Self::H264, Self::Hevc, Self::Av1];
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
        }
    }
    // Keep the 0.8 quality control; AV1 uses a wider quantizer scale.
    pub fn qp(self, quality: u32) -> u32 {
        if self == Self::Av1 {
            quality * 4
        } else {
            quality
        }
    }
    pub fn format(self) -> &'static str {
        if self == Self::Av1 { "ivf" } else { "mpegts" }
    }
}
use crate::audio::Packet;
use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::Arc,
    time::{Duration, Instant},
};

// FFmpeg emits a PAT before every IDR. A segment begins with the transport
// headers, so a snapshot can be fed directly to a fresh demuxer.
pub const TS: usize = 188;
// Keep scratch space for the next GOP, but release atypically large bursts.
const MAX_SCRATCH: usize = 2 * 1024 * 1024;
const LIMIT: usize = 1536 * 1024 * 1024;
#[derive(Clone)]
pub struct Segment {
    pub codec: Codec,
    pub backend: crate::encoder::Backend,
    pub data: Arc<[u8]>,
    pub end: Instant,
    pub fps: u32,
    // Changes when capture restarted or seconds were skipped before this segment.
    pub run: u32,
}
impl Segment {
    /// Coded frames: one PES packet each in a transport stream, one record each in IVF.
    pub fn frames(&self) -> usize {
        if self.codec != Codec::Av1 {
            let (packets, _) = self.data.as_chunks::<TS>();
            let video = |p: &&[u8; TS]| p[1] & 0x5f == 0x41 && p[2] == 0;
            return packets.iter().filter(video).count();
        }
        let (mut at, mut count) = (32, 0);
        while let Some(size) = self.data.get(at..at + 4) {
            at += 12 + u32::from_le_bytes(size.try_into().unwrap()) as usize;
            count += 1;
        }
        count
    }
}
#[derive(Default)]
pub struct Ring {
    pub codec: Codec,
    pub backend: crate::encoder::Backend,
    full: VecDeque<Segment>,
    building: Vec<u8>,
    bytes: usize,
    pub(crate) limit: usize,
    last_segment: Option<Instant>,
    seconds: Option<usize>,
    pub fps: u32,
    run: u32,
    /// Receives every finished second while a recording runs.
    pub tap: Option<crate::record::Tap>,
}
#[derive(Default, Clone)]
pub struct Clip(pub Vec<Segment>);
impl Ring {
    pub fn set_seconds(&mut self, secs: usize) {
        self.seconds = Some(secs);
        while self.full.len() > secs {
            self.bytes -= self.full.pop_front().unwrap().data.len();
        }
    }
    /// Continue after a restarted encoder. Only compressed data is shared, and
    /// `last_complete` stays empty so a silent new encoder is still detected.
    pub fn resume(&mut self, old: &Self) -> bool {
        if (self.codec, self.backend, self.fps) != (old.codec, old.backend, old.fps) {
            return false;
        }
        self.run = old.run + 1;
        for s in &mut self.full {
            s.run = self.run;
        }
        for s in old.full.iter().rev() {
            self.bytes += s.data.len();
            self.full.push_front(s.clone());
        }
        true
    }
    pub fn last_complete(&self) -> Option<Instant> {
        self.last_segment
    }
    pub fn oldest_end(&self) -> Option<Instant> {
        self.full.front().map(|s| s.end)
    }
    pub fn evict_through(&mut self, cut: Instant) {
        while self.oldest_end().is_some_and(|t| t <= cut) {
            self.bytes -= self.full.pop_front().unwrap().data.len();
        }
    }
    pub fn packet(&mut self, p: &[u8], now: Instant) -> io::Result<()> {
        if p.len() != TS || p[0] != 0x47 {
            return Err(io::Error::other("Invalid MPEG-TS packet"));
        }
        if p[1] & 0x5f == 0x40 && p[2] == 0 && !self.building.is_empty() {
            // The very first SDT may precede the first PAT.
            if self.building.len() > TS {
                self.complete(Arc::from(self.building.as_slice()), now);
            }
            self.building.clear();
            if self.building.capacity() > MAX_SCRATCH {
                self.building = Vec::new();
            }
        }
        if self.building.len() > 64 * 1024 * 1024 {
            return Err(io::Error::other("Missing keyframes"));
        }
        self.building.extend_from_slice(p);
        Ok(())
    }
    pub fn complete(&mut self, data: Arc<[u8]>, now: Instant) {
        self.last_segment = Some(now);
        self.bytes += data.len();
        self.full.push_back(Segment {
            data,
            codec: self.codec,
            backend: self.backend,
            fps: self.fps,
            run: self.run,
            end: now,
        });
        if let (Some(tap), Some(segment)) = (&self.tap, self.full.back()) {
            tap.send(segment);
        }
        while self.full.len() > self.seconds.unwrap_or(300)
            || self.bytes > (if self.limit == 0 { LIMIT } else { self.limit })
        {
            self.bytes -= self.full.pop_front().unwrap().data.len();
        }
    }
    pub fn snapshot(&self) -> Clip {
        Clip(self.full.iter().cloned().collect())
    }
    pub fn stats(&self) -> (usize, usize) {
        (self.full.len(), self.bytes + self.building.len())
    }
}
impl Clip {
    pub fn last(&self, n: usize) -> Self {
        Self(self.0[self.0.len().saturating_sub(n)..].to_vec())
    }
    pub fn range(&self, start: usize, end: usize) -> Self {
        Self(self.0[start..end].to_vec())
    }
    pub fn backend(&self) -> crate::encoder::Backend {
        self.0.first().map(|s| s.backend).unwrap_or_default()
    }
    pub fn codec(&self) -> Codec {
        self.0.first().map(|s| s.codec).unwrap_or_default()
    }
    pub fn chunks(&self) -> impl Iterator<Item = &[u8]> {
        self.0.iter().enumerate().map(|(i, s)| {
            // Each AV1 second is independently readable, but a stream has one IVF header.
            if i > 0 && s.codec == Codec::Av1 {
                &s.data[32..]
            } else {
                &s.data[..]
            }
        })
    }
    pub fn write(&self, mut w: impl Write) -> io::Result<()> {
        for bytes in self.chunks() {
            w.write_all(bytes)?
        }
        Ok(())
    }
    pub fn align(&mut self, cut: Instant) {
        self.0.retain(|s| s.end <= cut + Duration::from_millis(500));
    }
    pub fn fps(&self) -> u32 {
        self.0.first().map_or(0, |s| s.fps)
    }
    /// A restarted encoder resets its timestamps. Such clips need frame-based timing.
    pub fn joined(&self) -> bool {
        self.fps() > 0 && self.0.windows(2).any(|w| w[0].run != w[1].run)
    }
    pub fn clock(&self) -> String {
        if self.joined() {
            format!("setpts=N/({0}*TB),fps={0}", self.fps())
        } else {
            "setpts=PTS-STARTPTS".into()
        }
    }
    /// Capture times covered by a selection in tenths of a second, one span per
    /// uninterrupted run. The clip itself plays these spans back to back.
    pub fn spans(&self, start: usize, end: usize) -> Vec<(Instant, Instant)> {
        let mut spans = Vec::new();
        let mut first = 0;
        for run in self.0.chunk_by(|a, b| a.run == b.run) {
            let (from, to) = (start.max(first), end.min(first + run.len() * 10));
            if from < to {
                let origin = run[0].end - Duration::from_secs(1);
                let at = |t: usize| origin + Duration::from_millis((t - first) as u64 * 100);
                spans.push((at(from), at(to)));
            }
            first += run.len() * 10;
        }
        spans
    }
    /// Move audio captured around an interruption onto the joined video timeline.
    pub fn retime(&self, packets: &[Packet]) -> Vec<Packet> {
        let spans = self.spans(0, self.0.len() * 10);
        if spans.len() < 2 {
            return packets.to_vec();
        }
        let mut result = Vec::new();
        let mut to = spans[0].0;
        for (i, (from, until)) in spans.into_iter().enumerate() {
            result.extend(
                packets
                    .iter()
                    .filter(|p| p.at < until && (i == 0 || p.at >= from))
                    .map(|p| Packet {
                        at: if i == 0 { p.at } else { to + (p.at - from) },
                        samples: p.samples.clone(),
                    }),
            );
            to += until - from;
        }
        result
    }
}
/// Keep the seconds both displays have, so equal positions mean equal times.
pub fn pair(mut clips: [Clip; 2]) -> [Clip; 2] {
    if clips.iter().any(|c| c.0.is_empty()) {
        return clips;
    }
    let cut = clips.iter().map(|c| c.0.last().unwrap().end).min().unwrap();
    for c in &mut clips {
        c.align(cut);
    }
    if !clips.iter().any(Clip::joined) {
        return clips;
    }
    let [a, b] = &clips;
    let (mut i, mut j) = (a.0.len(), b.0.len());
    let mut matches = Vec::new();
    while i > 0 && j > 0 {
        let (x, y) = (a.0[i - 1].end, b.0[j - 1].end);
        if x.max(y) - x.min(y) <= Duration::from_millis(750) {
            i -= 1;
            j -= 1;
            matches.push([i, j]);
        } else if x > y {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    matches.reverse();
    std::array::from_fn(|side| {
        let source = &clips[side].0;
        let mut run = 0;
        let mut previous: Option<usize> = None;
        Clip(
            matches
                .iter()
                .map(|m| {
                    let n = m[side];
                    if previous.is_some_and(|p| p + 1 != n || source[p].run != source[n].run) {
                        run += 1;
                    }
                    previous = Some(n);
                    Segment {
                        run,
                        ..source[n].clone()
                    }
                })
                .collect(),
        )
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reuse_scratch_without_retaining_bursts() {
        let mut r = Ring::default();
        let now = Instant::now();
        let mut packet = [0; TS];
        packet[0] = 0x47;
        packet[1] = 0x40;
        for count in [128, 128, MAX_SCRATCH / TS + 1] {
            let capacity = r.building.capacity();
            for n in 0..count {
                if n == 1 && capacity > 0 {
                    assert_eq!(r.building.capacity(), capacity);
                }
                packet[2] = u8::from(n != 0);
                r.packet(&packet, now).unwrap();
            }
            if count == 128 {
                assert!(r.building.capacity() >= 128 * TS);
            }
        }
        packet[2] = 0;
        r.packet(&packet, now).unwrap();
        assert_eq!(r.full.len(), 3);
        assert!(r.building.capacity() <= MAX_SCRATCH);
        assert!(r.full.back().unwrap().data.len() > MAX_SCRATCH);
    }
    #[test]
    fn length_changes_without_reset() {
        let mut r = Ring::default();
        r.set_seconds(1200);
        let mut p = [0u8; TS];
        p[0] = 0x47;
        p[1] = 0x40;
        for _ in 0..1230 {
            for pid in [0, 1] {
                p[2] = pid;
                r.packet(&p, Instant::now()).unwrap();
            }
        }
        let saved = r.snapshot();
        assert_eq!(saved.0.len(), 1200);
        r.set_seconds(30);
        assert_eq!(r.stats(), (30, 31 * 2 * TS));
        assert_eq!(saved.0.len(), 1200);
    }
    #[test]
    fn bounded_and_pinned() {
        let mut r = Ring::default();
        let mut p = [0u8; TS];
        p[0] = 0x47;
        p[1] = 0x40;
        let mut saved = Clip::default();
        for i in 0..410 {
            p[3] = i as u8;
            for pid in [0, 1] {
                p[2] = pid;
                r.packet(&p, Instant::now()).unwrap()
            }
            if i == 4 {
                saved = r.snapshot().range(1, 3)
            }
        }
        assert_eq!(r.stats().0, 300);
        assert_eq!(saved.0[0].data[3], 1);
        assert_eq!(r.snapshot().last(30).0.len(), 30);
        assert!(r.packet(&[0; TS], Instant::now()).is_err());
    }
}
#[test]
fn repeated_pinning_releases_evicted_segments() {
    let mut r = Ring::default();
    let mut p = [0u8; TS];
    p[0] = 0x47;
    p[1] = 0x40;
    let mut previous = None;
    for n in 0..7200 {
        for pid in [0, 1, 2] {
            p[2] = pid;
            r.packet(&p, Instant::now()).unwrap();
        }
        if n % 320 == 310 {
            if let Some((weak, clip)) = previous.take() {
                let weak: std::sync::Weak<[u8]> = weak;
                assert_eq!(weak.strong_count(), 1);
                drop(clip);
                assert_eq!(weak.strong_count(), 0);
            }
            let clip = r.snapshot();
            previous = Some((Arc::downgrade(&clip.0[0].data), clip));
            assert_eq!(r.stats(), (300, 301 * 3 * TS));
        }
    }
}

#[test]
fn interrupted_history_keeps_time() {
    let base = Instant::now() + Duration::from_secs(100);
    let at = |t: f64| base + Duration::from_secs_f64(t);
    let clip = |times: &[(f64, u32)]| {
        Clip(
            times
                .iter()
                .map(|&(t, run)| Segment {
                    codec: Codec::H264,
                    backend: Default::default(),
                    data: Arc::from([1u8]),
                    end: at(t),
                    fps: 60,
                    run,
                })
                .collect(),
        )
    };
    // Four seconds are missing between 3 and 7 on the first display.
    let a = clip(&[(1., 0), (2., 0), (3., 0), (8., 1), (9., 1)]);
    let b = clip(&[
        (1.3, 0),
        (2.3, 0),
        (3.3, 0),
        (4.3, 0),
        (5.3, 0),
        (6.3, 0),
        (7.3, 0),
        (8.3, 0),
        (9.3, 0),
    ]);
    assert!(a.joined() && !b.joined());
    assert_eq!(a.spans(15, 45), [(at(1.5), at(3.)), (at(7.), at(8.5))]);
    let packet = |t| Packet {
        at: at(t),
        samples: vec![9; 960].into(),
    };
    let moved = a.retime(&[packet(0.5), packet(5.), packet(7.25), packet(8.75)]);
    assert_eq!(
        moved.iter().map(|p| p.at).collect::<Vec<_>>(),
        [at(0.5), at(3.25), at(4.75)]
    );
    assert_eq!(b.retime(&[packet(5.)]).len(), 1);
    let [x, y] = pair([a, b.clone()]);
    let ends = |c: &Clip| c.0.iter().map(|s| s.end).collect::<Vec<_>>();
    assert_eq!(ends(&x), [1., 2., 3., 8., 9.].map(at));
    assert_eq!(ends(&y), [1.3, 2.3, 3.3, 8.3, 9.3].map(at));
    assert!(x.joined() && y.joined());
    assert!(!pair([b.clone(), b]).iter().any(Clip::joined));
}
