use crate::{audio::State, buffer::Ring};
use std::sync::MutexGuard;
use std::time::Duration;

pub fn default_mib() -> usize {
    4096
}

// Evict by capture time, not by an equal split that starves a busy display.
// In-progress groups and already pinned snapshots are never cut in half.
pub fn trim<'a>(
    video: impl IntoIterator<Item = Option<MutexGuard<'a, Ring>>>,
    mut audio: Option<MutexGuard<'_, State>>,
    limit: usize,
) {
    let mut video: Vec<_> = video.into_iter().flatten().collect();
    for ring in &mut video {
        ring.limit = limit;
    }
    loop {
        let bytes = video.iter().map(|r| r.stats().1).sum::<usize>()
            + audio.as_ref().map_or(0, |s| s.bytes);
        if bytes <= limit {
            break;
        }
        let first = video.iter().filter_map(|r| r.oldest_end()).min();
        let audio_cut = audio
            .as_ref()
            .and_then(|a| a.oldest())
            .map(|at| at + Duration::from_secs(1));
        let Some(cut) = first.into_iter().chain(audio_cut).min() else {
            break;
        };
        for r in &mut video {
            r.evict_through(cut);
        }
        if let Some(state) = audio.as_mut() {
            state.evict_before(cut);
        }
    }
}

#[test]
fn shared_limit_respects_pins() {
    use crate::buffer::TS;
    use std::{sync::Mutex, time::Instant};
    let now = Instant::now();
    let rings = [Mutex::new(Ring::default()), Mutex::new(Ring::default())];
    let mut p = [0u8; TS];
    p[0] = 0x47;
    p[1] = 0x40;
    let audio = Mutex::new(State::default());
    for i in 0..10 {
        let at = now + Duration::from_secs(i);
        audio.lock().unwrap().push("test", at, &[150, -150]);
        for r in &rings {
            for j in [0, 1] {
                p[2] = j;
                r.lock().unwrap().packet(&p, at).unwrap();
            }
        }
    }
    let snapshot = rings[0].lock().unwrap().snapshot();
    trim(
        rings.each_ref().map(|r| Some(r.lock().unwrap())),
        Some(audio.lock().unwrap()),
        TS * 4 * 4 + 16,
    );
    assert_eq!(snapshot.0.len(), 9);
    for r in &rings {
        assert_eq!(r.lock().unwrap().stats().0, 3);
    }
    assert_eq!(audio.lock().unwrap().bytes, 16);
    trim([None, None], Some(audio.lock().unwrap()), 4);
    assert_eq!(audio.lock().unwrap().bytes, 4);
    trim(
        rings.each_ref().map(|r| Some(r.lock().unwrap())),
        None,
        TS * 4,
    );
    for r in &rings {
        let ring = r.lock().unwrap();
        assert_eq!(ring.stats().0, 0);
        // Eviction does not imply a stalled encoder.
        assert_eq!(ring.last_complete(), Some(now + Duration::from_secs(9)));
    }
}
