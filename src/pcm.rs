//! Lossless storage for interleaved stereo PCM. Each WASAPI packet has its own
//! width. Only identical channels are collapsed, and no low bits are dropped.
use std::sync::Arc;

#[derive(Clone)]
pub struct Samples {
    words: Arc<[i16]>,
    count: usize,
    peak: u16,
    bits: u8,
    mono: bool,
}

impl Samples {
    pub fn non_silent(input: &[i16]) -> Option<(Self, u16)> {
        let peak = input.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0);
        (peak != 0).then(|| (Self::encode(input, peak), peak))
    }

    fn encode(input: &[i16], peak: u16) -> Self {
        let mono =
            input.len().is_multiple_of(2) && input.as_chunks::<2>().0.iter().all(|p| p[0] == p[1]);
        let bits = match peak {
            0..=1 => 2,
            2..=7 => 4,
            8..=127 => 8,
            _ => 16,
        };
        let stride = if mono { 2 } else { 1 };
        let words = if bits == 16 && !mono {
            Arc::from(input)
        } else {
            let mask = u16::MAX >> (16 - bits);
            input
                .chunks((16 / bits as usize) * stride)
                .map(|chunk| {
                    let mut word = 0u16;
                    for (i, &v) in chunk.iter().step_by(stride).enumerate() {
                        word |= (v as u16 & mask) << (i * bits as usize);
                    }
                    word as i16
                })
                .collect()
        };
        Self {
            words,
            count: input.len(),
            peak,
            bits,
            mono,
        }
    }

    /// Logical interleaved sample count, including both channels.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Append the packed form to a file. Returns its size.
    pub fn store(&self, mut w: impl std::io::Write) -> std::io::Result<usize> {
        let mut head = [0u8; 8];
        head[..4].copy_from_slice(&(self.count as u32).to_le_bytes());
        head[4..6].copy_from_slice(&self.peak.to_le_bytes());
        head[6] = self.bits;
        head[7] = u8::from(self.mono);
        w.write_all(&head)?;
        let words: Vec<u8> = self.words.iter().flat_map(|v| v.to_le_bytes()).collect();
        w.write_all(&words)?;
        Ok(head.len() + words.len())
    }
    pub fn restore(mut r: impl std::io::Read) -> std::io::Result<Self> {
        let bad = || std::io::Error::other("Damaged audio record");
        let mut head = [0u8; 8];
        r.read_exact(&mut head)?;
        let count = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
        let (bits, mono) = (head[6], head[7] == 1);
        // One packet is a few milliseconds. Anything huge is damage, not sound.
        if ![2, 4, 8, 16].contains(&bits) || count > 48000 * 2 * 60 {
            return Err(bad());
        }
        let per = (16 / usize::from(bits)) * if mono { 2 } else { 1 };
        let mut data = vec![0u8; count.div_ceil(per) * 2];
        r.read_exact(&mut data)?;
        Ok(Self {
            words: data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b))
                .collect(),
            count,
            peak: u16::from_le_bytes([head[4], head[5]]),
            bits,
            mono,
        })
    }

    /// Loudest absolute sample of the packet.
    pub fn peak(&self) -> u16 {
        self.peak
    }

    pub fn bytes(&self) -> usize {
        self.words.len() * 2
    }

    #[cfg(test)]
    pub fn weak(&self) -> std::sync::Weak<[i16]> {
        Arc::downgrade(&self.words)
    }

    /// Mix only the requested range. No temporary decoded packet is needed.
    pub fn mix(&self, out: &mut [i16], start: usize) {
        if start >= self.count {
            return;
        }
        let n = out.len().min(self.count - start);
        if self.bits == 16 && !self.mono {
            for (dst, src) in out[..n].iter_mut().zip(&self.words[start..]) {
                *dst = dst.saturating_add(*src);
            }
            return;
        }
        let bits = self.bits as usize;
        for (i, dst) in out[..n].iter_mut().enumerate() {
            let index = (start + i) >> usize::from(self.mono);
            let bit = index * bits;
            // Shift into the sign position before the arithmetic right shift.
            let value = (self.words[bit / 16] << (16 - bits - bit % 16)) >> (16 - bits);
            *dst = dst.saturating_add(value);
        }
    }
}

impl From<Vec<i16>> for Samples {
    fn from(v: Vec<i16>) -> Self {
        Self::encode(&v, v.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_for_all_widths_offsets_and_channels() {
        for peak in [1, 2, 7, 8, 127, 128, 32767, 32768i32] {
            for mono in [false, true] {
                let mut raw = vec![];
                for n in -peak..=peak.min(32767) {
                    raw.extend([n as i16, if mono { n as i16 } else { -(n as i16).signum() }]);
                }
                raw.extend([-1, if mono { -1 } else { 1 }]);
                let samples = Samples::from(raw.clone());
                assert_eq!(samples.len(), raw.len());
                assert!(samples.bytes() <= raw.len() * 2);
                let mut stored = Vec::new();
                let size = samples.store(&mut stored).unwrap();
                assert_eq!(size, stored.len());
                let samples = Samples::restore(&stored[..]).unwrap();
                assert!(Samples::restore(&stored[..size - 1]).is_err());
                for start in [0, 1, 2, 7, 16, raw.len() - 1, raw.len(), raw.len() + 4] {
                    let mut out = vec![0; raw.len() + 1];
                    samples.mix(&mut out, start);
                    let expected = raw.get(start..).unwrap_or_default();
                    assert_eq!(&out[..expected.len()], expected);
                    assert!(out[expected.len()..].iter().all(|v| *v == 0));
                }
                let mut clipped = [i16::MIN, 0];
                samples.mix(&mut clipped, 0);
                assert_eq!(clipped, [i16::MIN, raw[1]]);
            }
        }
    }
}
