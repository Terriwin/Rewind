//! Opt-in desktop test. Only CSV counters leave RAM. Sound tests use configured devices only when explicitly selected.
use crate::{capture::Recorder, metrics::Monitor};
use std::{
    io::Write,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::{ProcessStatus::*, Threading::*},
};
pub(crate) fn usage(pid: u32) -> (usize, u32) {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
        assert!(!h.is_null());
        let mut info = PROCESS_MEMORY_COUNTERS_EX::default();
        let mut handles = 0;
        let ok = K32GetProcessMemoryInfo(
            h,
            (&raw mut info).cast(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        );
        let ok2 = GetProcessHandleCount(h, &mut handles);
        CloseHandle(h);
        assert!(ok != 0 && ok2 != 0);
        (info.PrivateUsage, handles)
    }
}
#[test]
#[ignore = "15 minutes of live DXGI capture on both displays in RAM. Writes only numeric measurements."]
fn dual_monitor_soak() {
    capture_soak(None);
}

#[test]
#[ignore = "15 minutes of both desktops and configured audio in RAM, numeric counters only"]
fn live_desktops_with_sound() {
    let settings = crate::Settings::load(&crate::prefs()).unwrap();
    assert!(!settings.paused && settings.enabled == [true, true]);
    capture_soak(Some(settings.sound));
}

fn capture_soak(sound: Option<crate::audio::Config>) {
    let path = if sound.is_some() {
        "target/dual-packed.csv"
    } else {
        "target/dual-soak.csv"
    };
    let mut file = std::fs::File::create(path).unwrap();
    writeln!(file,"sec,sec0,sec1,bytes0,bytes1,private_app,private_ff0,private_ff1,handles_app,handles_ff0,handles_ff1,rss_total,vram,cpu,enc,fps0,fps1,drop0,drop1,dup0,dup1,audio,packets,tracks,active,errors,pcm").unwrap();
    let pid = std::process::id();
    let monitor = Monitor::start();
    let before = usage(pid);
    println!("before {before:?}");
    let first = Recorder::start(0, 60, 21, false).unwrap();
    thread::sleep(Duration::from_millis(850));
    let rec = [first, Recorder::start(1, 60, 21, false).unwrap()];
    let engine = sound.map(crate::audio::Engine::start);
    let start = Instant::now();
    let mut faults = 0;
    for i in 1..=180 {
        let t = i * 5;
        thread::sleep(Duration::from_secs(t).saturating_sub(start.elapsed()));
        let samples = rec.each_ref().map(|r| *r.stats.lock().unwrap());
        let [(s0, b0), (s1, b1)] = rec.each_ref().map(|r| r.ring.lock().unwrap().stats());
        let [(p0, h0), (p1, h1)] = rec.each_ref().map(|r| usage(r.pid()));
        let (p, h) = usage(pid);
        let m = *monitor.latest.lock().unwrap();
        let [l, r] = samples;
        let (audio, packets, tracks, active, errors, pcm) = engine
            .as_ref()
            .map(|e| {
                let state = e.state.lock().unwrap();
                (
                    state.bytes,
                    state.packet_count(),
                    state.levels.len(),
                    state.active.len(),
                    state.errors.len(),
                    state.pcm_bytes,
                )
            })
            .unwrap_or_default();
        writeln!(file,"{t},{s0},{s1},{b0},{b1},{p},{p0},{p1},{h},{h0},{h1},{},{:.0},{:.3},{:.3},{:.3},{:.3},{},{},{},{},{audio},{packets},{tracks},{active},{errors},{pcm}",m.ram,m.vram.unwrap_or_default(),m.cpu.unwrap_or_default(),m.enc.unwrap_or_default(),l.fps,r.fps,l.drops,r.drops,l.duplicates,r.duplicates).unwrap();
        file.flush().unwrap();
        for (r, stats) in rec.iter().zip(samples) {
            let error = r.error.lock().unwrap();
            assert!(
                error.is_empty(),
                "Capture failed at {t}s, PID {}. {error}",
                r.pid()
            );
            if !stats
                .at
                .is_some_and(|at| at.elapsed() < Duration::from_secs(3))
            {
                faults += 1;
            }
        }
        assert!(s0 <= 300 && s1 <= 300 && b0 < 1600 * 1024 * 1024 && b1 < 1600 * 1024 * 1024);
        if i % 12 == 0 {
            println!("{t}s: {s0}/{s1}s, private {p}, video {}", b0 + b1);
        }
    }
    for r in &rec {
        let c = r.clip();
        assert!(c.0.len() > 1);
        for idx in [0, c.0.len() - 1] {
            let frame = crate::capture::preview(c.range(idx, idx + 1)).unwrap();
            assert_eq!(frame.len(), 480 * 270 * 3);
        }
    }
    drop(rec);
    println!("video released {:?}", usage(pid));
    drop(engine);
    thread::sleep(Duration::from_secs(3));
    println!("after {:?}, stale samples {faults}", usage(pid));
    assert_eq!(faults, 0);
}
#[test]
#[ignore = "Repeated dual preview seeks on synthetic clips, without capturing or playing sound"]
fn cancel_preview_soak() {
    use crate::player::{Player, Request};
    use std::sync::Arc;
    let rec = Recorder::start(0, 30, 21, true).unwrap();
    thread::sleep(Duration::from_millis(3300));
    let clip = rec.clip().last(2);
    drop(rec);
    assert_eq!(clip.0.len(), 2);
    let marker = Arc::downgrade(&clip.0[0].data);
    let pid = std::process::id();
    let ctx = eframe::egui::Context::default();
    let mut handles = 0;
    for cycle in 0..=4 {
        for seek in 0..12 {
            let p = Player::spawn(
                ctx.clone(),
                Request {
                    left: clip.clone(),
                    right: Some(clip.clone()),
                    audio: vec![],
                    offset: seek % 10,
                    ticks: 10,
                    play: true,
                },
                0,
            );
            if seek % 3 == 0 {
                let begin = Instant::now();
                loop {
                    let view = p.view.lock().unwrap();
                    assert!(view.error.is_none(), "{:?}", view.error);
                    if view.frame.is_some() {
                        break;
                    }
                    drop(view);
                    assert!(begin.elapsed() < Duration::from_secs(6));
                    thread::sleep(Duration::from_millis(10));
                }
            } else {
                thread::sleep(Duration::from_millis(25))
            }
            drop(p);
        }
        let begin = Instant::now();
        while marker.strong_count() > 1 && begin.elapsed() < Duration::from_secs(4) {
            thread::sleep(Duration::from_millis(50))
        }
        thread::sleep(Duration::from_millis(300));
        assert_eq!(marker.strong_count(), 1);
        let (private, h) = usage(pid);
        println!("{} seeks, private {private}, handles {h}", 12 * (cycle + 1));
        if cycle == 0 {
            handles = h
        } else {
            assert!(h <= handles + 6, "Preview handles accumulating");
        }
    }
    drop(clip);
    assert!(marker.upgrade().is_none());
}

#[test]
#[ignore = "Two simulated hours with an exactly repeating variable-rate video sequence"]
fn fixed_workload_soak() {
    use crate::buffer::{Ring, TS};
    let mut rings = [Ring::default(), Ring::default()];
    let mut packet = [0u8; TS];
    packet[0] = 0x47;
    packet[1] = 0x40;
    let pid = std::process::id();
    let mut plateau = None;
    let mut history = Vec::new();
    for sec in 0..=7200usize {
        let stamp = Instant::now();
        for (i, ring) in rings.iter_mut().enumerate() {
            let count = 100 + ((sec % 300) * 97 + i * 37) % 1400;
            for k in 0..count {
                packet[2] = u8::from(k != 0);
                ring.packet(&packet, stamp).unwrap();
            }
        }
        if sec > 0 && sec % 300 == 0 {
            let live = rings.iter().map(|r| r.stats().1).sum::<usize>();
            assert_eq!(live, *plateau.get_or_insert(live));
            history.push(usage(pid).0);
        }
    }
    println!(
        "payload={} bytes, 24 samples of private bytes: {history:?}",
        plateau.unwrap()
    );
    let warm = &history[5..];
    assert!(warm.iter().max().unwrap() - warm.iter().min().unwrap() < 16 * 1024 * 1024);
    drop(rings);
    println!("Private bytes after release={}", usage(pid).0);
}

#[test]
#[ignore = "Repeated start/stop of two synthetic video sources. No desktop or audio capture."]
fn restart_soak() {
    use std::sync::Arc;
    let pid = std::process::id();
    let mut baseline = None;
    for cycle in 1..=20 {
        let rec = [0, 1].map(|i| Recorder::start(i, 30, 21, true).unwrap());
        let refs = rec.each_ref().map(|r| {
            (
                Arc::downgrade(&r.ring),
                Arc::downgrade(&r.stats),
                Arc::downgrade(&r.error),
            )
        });
        let start = Instant::now();
        while rec.iter().any(|r| r.ring.lock().unwrap().stats().0 == 0) {
            assert!(start.elapsed() < Duration::from_secs(8), "Capture stalled");
            thread::sleep(Duration::from_millis(40));
        }
        drop(rec);
        for (ring, stats, error) in refs {
            assert!(ring.upgrade().is_none());
            assert!(stats.upgrade().is_none());
            assert!(error.upgrade().is_none());
        }
        let (bytes, handles) = usage(pid);
        println!("cycle {cycle}: {handles} handles, {bytes} private bytes");
        assert!(handles <= *baseline.get_or_insert(handles) + 4);
    }
}

#[test]
#[ignore = "11 minutes of configured WASAPI sources in RAM, numeric counters only"]
fn audio_memory_soak() {
    let settings = crate::Settings::load(&crate::prefs()).unwrap();
    assert!(!settings.paused);
    let mut file = std::fs::File::create("target/audio-memory.csv").unwrap();
    writeln!(
        file,
        "sec,private_app,handles_app,audio,pcm,packets,tracks,active,errors"
    )
    .unwrap();
    let pid = std::process::id();
    let engine = crate::audio::Engine::start(settings.sound);
    let start = Instant::now();
    for i in 1..=132 {
        let t = i * 5;
        thread::sleep(Duration::from_secs(t).saturating_sub(start.elapsed()));
        let (p, h) = usage(pid);
        let line = {
            let state = engine.state.lock().unwrap();
            format!(
                "{t},{p},{h},{},{},{},{},{},{}",
                state.bytes,
                state.pcm_bytes,
                state.packet_count(),
                state.levels.len(),
                state.active.len(),
                state.errors.len()
            )
        };
        writeln!(file, "{line}").unwrap();
        if i % 12 == 0 {
            println!("{line}");
        }
    }
    drop(engine);
    thread::sleep(Duration::from_secs(2));
    println!("after {:?}", usage(pid));
}

#[test]
#[ignore = "Restart configured audio 12 times in RAM, logging only aggregate resource counts"]
fn live_audio_restarts() {
    let settings = crate::Settings::load(&crate::prefs()).unwrap();
    assert!(!settings.paused);
    let pid = std::process::id();
    let mut file = std::fs::File::create("target/audio-restarts.csv").unwrap();
    writeln!(file, "cycle,active,errors,private_after,handles_after").unwrap();
    let (p, h) = usage(pid);
    writeln!(file, "0,0,0,{p},{h}").unwrap();
    let mut counts = Vec::new();
    for cycle in 1..=12 {
        let engine = crate::audio::Engine::start(settings.sound.clone());
        thread::sleep(Duration::from_secs(2));
        let (active, errors) = {
            let state = engine.state.lock().unwrap();
            (state.active.len(), state.errors.len())
        };
        let weak = std::sync::Arc::downgrade(&engine.state);
        drop(engine);
        assert!(weak.upgrade().is_none());
        thread::sleep(Duration::from_secs(1));
        let (p, h) = usage(pid);
        writeln!(file, "{cycle},{active},{errors},{p},{h}").unwrap();
        counts.push(h);
    }
    thread::sleep(Duration::from_secs(10));
    println!(
        "handles after each stop {counts:?}, after cooldown {:?}",
        usage(pid)
    );
    let warm = &counts[3..];
    assert!(
        warm.last().unwrap() <= &(warm[0] + 12),
        "Check whether Windows audio handles keep accumulating"
    );
}

#[test]
#[ignore = "Two accelerated hours at variable desktop bitrates, about 1 GiB of RAM"]
fn high_bitrate_soak() {
    use crate::buffer::{Ring, TS};
    let mut rings = [Ring::default(), Ring::default()];
    let pid = std::process::id();
    let mut packet = [0u8; TS];
    packet[0] = 0x47;
    packet[1] = 0x40;
    let mut rng = 73812u32;
    let mut file = std::fs::File::create("target/high-rate.csv").unwrap();
    writeln!(file, "sec,video,private_app,extra").unwrap();
    let mut previous = None;
    for sec in 0..=7200 {
        let stamp = Instant::now();
        for (i, ring) in rings.iter_mut().enumerate() {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            // Vary the main display from ~0.2 to 6 MiB/s and the other around 0.2 MiB/s.
            let count = if i == 0 {
                1000 + rng % 32000
            } else {
                750 + rng % 600
            };
            for k in 0..count {
                packet[2] = u8::from(k != 0);
                ring.packet(&packet, stamp).unwrap();
            }
        }
        if sec > 0 && sec % 300 == 0 {
            let video = rings.iter().map(|r| r.stats().1).sum::<usize>();
            let private = usage(pid).0;
            writeln!(
                file,
                "{sec},{video},{private},{}",
                private.saturating_sub(video)
            )
            .unwrap();
            if let Some(old) = previous.take() {
                let weak: std::sync::Weak<[u8]> = old;
                assert!(weak.upgrade().is_none());
            }
            previous = Some(std::sync::Arc::downgrade(&rings[0].snapshot().0[0].data));
            assert!(rings.iter().all(|r| r.stats().0 == 300));
        }
    }
    drop(rings);
    assert!(previous.unwrap().upgrade().is_none());
    println!("After 24 rotations and release {:?}", usage(pid));
}
