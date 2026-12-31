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
            end: now,
        });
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
