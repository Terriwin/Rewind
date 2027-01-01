//! Independent retry state for the two capture processes.
use crate::{buffer::Ring, capture::Recorder, display::Mode};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const STALL: Duration = Duration::from_secs(8);
#[derive(Default)]
pub struct Watch {
    mode: Option<Mode>,
    started: Option<Instant>,
    retry: Option<Instant>,
    failures: u32,
    pub recovering: bool,
    pub disconnected: bool,
    reason: Option<Failure>,
    route_index: usize,
    kept: Option<(Mode, Arc<Mutex<Ring>>)>,
    // Earlier streams that cannot be joined, such as before a resolution change.
    older: Vec<Arc<Mutex<Ring>>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Launch,
    Stalled,
    Encoder,
    Display,
    Stopped,
}
impl Failure {
    fn classify(line: &str) -> Self {
        let l = line.to_ascii_lowercase();
        if [
            "ddagrab",
            "dxgi",
            "duplicateoutput",
            "access lost",
            "desktop duplication",
        ]
        .iter()
        .any(|token| l.contains(token))
        {
            Self::Display
        } else if [
            "nvenc",
            "_amf",
            "_qsv",
            "mfx",
            "onevpl",
            "encode session",
            "encoder",
            "cuda",
        ]
        .iter()
        .any(|token| l.contains(token))
        {
            Self::Encoder
        } else {
            Self::Stopped
        }
    }
    fn hint(self) -> &'static str {
        use crate::language::tr;
        match self {
            Self::Launch => tr(
                "Не удалось запустить FFmpeg. Проверь путь и доступ к файлу.",
                "Cannot start FFmpeg. Check its location and permissions.",
            ),
            Self::Stalled => tr(
                "Нет новых кадров 8 секунд. Перезапускаем захват.",
                "No frames for 8 seconds. Restarting capture.",
            ),
            Self::Encoder => tr(
                "Ошибка кодировщика. Проверь кодек, драйвер и доступность GPU.",
                "Encoder failed. Check codec, driver and GPU availability.",
            ),
            Self::Display => tr(
                "DXGI потерял экран. Проверь режим игры и подключение.",
                "DXGI lost the display. Check game mode and display connection.",
            ),
            Self::Stopped => tr(
                "Видеопоток прерван. Перезапускаем захват.",
                "Video stream interrupted. Restarting capture.",
            ),
        }
    }
}
impl Watch {
    pub fn detail(&self) -> String {
        let hint = self
            .reason
            .map(Failure::hint)
            .unwrap_or_else(|| crate::language::tr("Восстановление…", "Reconnecting…"));
        if let Some(t) = self.retry {
            let seconds = t
                .saturating_duration_since(Instant::now())
                .as_secs_f32()
                .ceil() as u32;
            tr_format!(
                "Повтор через {seconds} с. {hint}",
                "Retry in {seconds}s. {hint}"
            )
        } else {
            hint.into()
        }
    }
    /// History outlives its encoder until capture resumes or the seconds expire.
    pub fn history(&self) -> Option<&Arc<Mutex<Ring>>> {
        self.kept.as_ref().map(|(_, ring)| ring)
    }
    pub fn older(&self) -> &[Arc<Mutex<Ring>>] {
        &self.older
    }
    fn stop(&mut self, rec: &mut Option<Recorder>, mode: Option<Mode>) {
        if let (Some(r), Some(mode)) = (rec.take(), mode) {
            self.kept = Some((mode, r.ring.clone()));
        }
    }
    fn failed(&mut self, now: Instant) {
        self.retry = Some(now + Duration::from_secs((1u64 << self.failures.min(5)).min(30)));
        self.failures = self.failures.saturating_add(1);
        self.recovering = true;
    }
    pub fn tick(
        &mut self,
        rec: &mut Option<Recorder>,
        mode: Option<Mode>,
        now: Instant,
        launch: impl FnOnce() -> Result<Recorder, String>,
    ) -> Option<&'static str> {
        self.disconnected = mode.is_none();
        let mut event = None;
        // Moving a monitor without changing its signal does not invalidate video.
        if let (Some(old), Some(new)) = (self.mode, mode)
            && old.same_signal(new)
        {
            self.mode = mode;
        }
        if mode != self.mode {
            self.reason = None;
            self.route_index = 0;
            let previous = self.mode.take();
            self.mode = mode;
            self.retry = None;
            self.failures = 0;
            if previous.is_some() {
                self.stop(rec, previous);
                self.recovering = true;
                event = Some(if mode.is_none() {
                    "display disconnected"
                } else {
                    "display mode changed"
                });
            }
        }
        if self.mode.is_none() {
            self.recovering = false;
            return event;
        }
        if let Some(r) = rec {
            let last = r.ring.lock().unwrap().last_complete();
            let start = self.started.unwrap_or(now);
            let failure = {
                let msg = r.error.lock().unwrap();
                (!msg.is_empty()).then(|| Failure::classify(&msg))
            };
            let broken = failure.is_some();
            if broken || now.saturating_duration_since(last.unwrap_or(start)) >= STALL {
                self.reason = failure.or(Some(Failure::Stalled));
                if last.is_none() {
                    self.route_index = self.route_index.wrapping_add(1);
                }
                self.stop(rec, self.mode);
                self.failed(now);
                return Some(if broken {
                    "encoder exited"
                } else {
                    "no completed video segments"
                });
            }
            if last.is_some() {
                if now.saturating_duration_since(start) >= Duration::from_secs(15) {
                    self.failures = 0;
                }
                if self.recovering {
                    self.reason = None;
                    self.recovering = false;
                    return Some("capture restored");
                }
            }
        } else if self.retry.is_none_or(|t| now >= t) {
            match launch() {
                Ok(r) => {
                    // A different picture size cannot continue the same video stream.
                    if let Some((old, ring)) = self.kept.take() {
                        let joined = {
                            let (mut new, before) = (r.ring.lock().unwrap(), ring.lock().unwrap());
                            let joined = self.mode.is_some_and(|m| m.same_picture(old))
                                && new.resume(&before);
                            new.tap = before
                                .tap
                                .clone()
                                .map(|tap| if joined { tap } else { tap.next_part() });
                            joined
                        };
                        if !joined {
                            self.older.push(ring);
                        }
                    }
                    *rec = Some(r);
                    self.started = Some(now);
                    self.retry = None;
                }
                Err(_) => {
                    self.reason = Some(Failure::Launch);
                    self.failed(now);
                    return Some("encoder start failed");
                }
            }
        }
        event
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryInterruptTime(time: *mut u64);
    fn QueryUnbiasedInterruptTime(time: *mut u64) -> i32;
}
// Both clocks count in 100 ns units. Only the first includes sleep.
pub fn sleep_ticks() -> u64 {
    let (mut all, mut awake) = (0, 0);
    unsafe {
        QueryInterruptTime(&mut all);
        if QueryUnbiasedInterruptTime(&mut awake) == 0 {
            return 0;
        }
    }
    all.saturating_sub(awake)
}
fn resumed(previous: u64, now: u64) -> bool {
    now.saturating_sub(previous) > 5_000_000
}

pub fn listen(
    enabled: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ctx: eframe::egui::Context,
    tx: std::sync::mpsc::Sender<crate::Event>,
) {
    let weak = std::sync::Arc::downgrade(enabled);
    std::thread::spawn(move || {
        let mut failed = false;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let Some(flag) = weak.upgrade() else {
                break;
            };
            if !flag.load(std::sync::atomic::Ordering::Acquire) {
                continue;
            }
            let modes = match crate::display::try_modes() {
                Ok(modes) => {
                    failed = false;
                    modes
                }
                Err(_) if !failed => {
                    failed = true;
                    crate::journal::write("DXGI unavailable, retrying display query");
                    continue;
                }
                Err(_) => [None; 2],
            };
            if tx.send(crate::Event::Health(modes)).is_err() {
                break;
            }
            ctx.request_repaint();
        }
    });
}
impl crate::App {
    pub fn health(&mut self, modes: [Option<Mode>; 2]) {
        let ticks = sleep_ticks();
        let wake = resumed(self.sleep_ticks, ticks);
        self.sleep_ticks = ticks;
        // An edit left behind must not pin old history forever.
        if self
            .hidden_at
            .is_some_and(|t| t.elapsed() > Duration::from_secs(120))
        {
            self.hidden_at = None;
            self.close_trim();
        }
        if !self.capturing() || self.smoke.is_some() || self.exit != crate::Exit::No {
            return;
        }

        if self.live_layout.modes != modes {
            self.live_layout = crate::display::layout(modes);
            if !self.editor.open {
                self.layout = crate::display::layout(modes);
            }
        }
        if wake {
            crate::journal::write("resume: reinitializing capture");
            self.rec = Default::default();
            self.watches = Default::default();
            self.engine = None;
        }
        if !self.benchmark && self.engine.as_ref().is_none_or(|e| e.finished()) {
            self.engine = Some(crate::audio::Engine::start(self.cfg.sound.clone()));
        }
        for (i, mode) in modes.into_iter().enumerate() {
            if !self.cfg.enabled[i] {
                continue;
            }
            let fps = self.cfg.fps[i];
            let qp = self.cfg.qp;
            let route_index = if self.watches[i]
                .mode
                .zip(mode)
                .is_some_and(|(a, b)| a.same_signal(b))
            {
                self.watches[i].route_index
            } else {
                0
            };
            if let Some(event) =
                self.watches[i].tick(&mut self.rec[i], mode, Instant::now(), || {
                    let mode = mode.ok_or("Missing display")?;
                    let routes =
                        crate::encoder::for_adapter(self.cfg.options.backend, mode.adapter);
                    let route = routes[route_index % routes.len()];
                    Recorder::routed(
                        crate::capture::Source::Desktop {
                            adapter: mode.adapter,
                            output: mode.output,
                        },
                        fps,
                        qp,
                        self.cfg.options.cbr.then_some(self.cfg.options.mbps[i]),
                        self.cfg.options.codec,
                        route,
                    )
                })
            {
                let reason = self.watches[i].reason;
                crate::journal::write(&format!("screen {}: {event} {reason:?}", i + 1));
            }
        }
        self.attach();
        let mut audio = self.engine.as_ref().map(|e| e.state.lock().unwrap());
        for w in &mut self.watches {
            w.older.retain(|r| r.lock().unwrap().oldest_end().is_some());
        }
        let rings: Vec<_> = (0..2)
            .flat_map(|i| self.watches[i].older.iter().cloned().chain(self.ring(i)))
            .collect();
        let mut guards: Vec<_> = rings.iter().map(|r| r.lock().unwrap()).collect();
        // Recording alone needs the encoder, not the history.
        let seconds = if self.cfg.paused {
            2
        } else {
            self.cfg.options.seconds
        };
        if let Some(state) = audio.as_mut() {
            state.seconds = Some(seconds);
        }
        for ring in &mut guards {
            ring.set_seconds(seconds);
            // An interruption must not stretch history beyond the chosen duration.
            ring.evict_through(Instant::now() - Duration::from_secs(seconds as u64 + 2));
        }
        crate::budget::trim(
            guards.into_iter().map(Some),
            audio,
            self.cfg.memory_mib * 1024 * 1024,
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn mode(hz: u32) -> Mode {
        Mode {
            device: [0; 32],
            rect: [0, 0, 1920, 1080],
            hz,
            rotation: 0,
            adapter: 0,
            output: 0,
            hdr: None,
        }
    }
    #[test]
    fn fault_diagnostics() {
        assert_eq!(
            Failure::classify("[ddagrab] DXGI_ERROR_ACCESS_LOST"),
            Failure::Display
        );
        assert_eq!(
            Failure::classify("[hevc_nvenc] OpenEncodeSessionEx failed"),
            Failure::Encoder
        );
        assert_eq!(Failure::classify("Capture ended"), Failure::Stopped);
    }
    #[test]
    fn backoff_and_display_changes() {
        let mut w = Watch::default();
        let now = Instant::now();
        let mut rec = None;
        for i in 0..8 {
            let t = w.retry.unwrap_or(now);
            assert!(
                w.tick(&mut rec, Some(mode(60)), t, || Err("offline".into()))
                    .is_some()
            );
            assert_eq!(w.retry.unwrap() - t, Duration::from_secs((1 << i).min(30)));
            w.tick(&mut rec, Some(mode(60)), t, || panic!("too early"));
        }
        w.tick(&mut rec, None, now, || panic!("unplugged"));
        assert!(w.disconnected && !w.recovering && w.reason.is_none());
        w.tick(&mut rec, Some(mode(144)), now, || Err("offline".into()));
        assert_eq!(w.failures, 1);
        assert!(resumed(0, 20_000_000));
        assert!(!resumed(sleep_ticks(), sleep_ticks()));
    }
    #[test]
    #[ignore = "Kills only its own synthetic FFmpeg and verifies independent recovery"]
    fn recover_synthetic() {
        recover(true);
    }
    #[test]
    #[ignore = "Two actual DXGI displays in RAM, interrupt only the first test encoder"]
    fn recover_dual_dxgi() {
        recover(false);
    }
    fn recover(synthetic: bool) {
        let mut w = Watch::default();
        let mut rec = None;
        let fps = if synthetic { 30 } else { 60 };
        let other = Recorder::start(1, fps, 21, synthetic).unwrap();
        let launch = || Recorder::start(0, fps, 21, synthetic);
        let m = if synthetic {
            Some(mode(60))
        } else {
            std::thread::sleep(Duration::from_millis(850));
            crate::display::modes()[0]
        };
        w.tick(&mut rec, m, Instant::now(), launch);
        let old = rec.as_ref().unwrap().pid();
        std::thread::sleep(Duration::from_secs(3));
        let snapshot = rec.as_ref().unwrap().clip();
        assert!(!snapshot.0.is_empty());
        let other_before = other.clip().0.len();
        assert!(other_before > 0);
        let failure = Instant::now();
        rec.as_mut().unwrap().kill_for_test();
        for _ in 0..90 {
            std::thread::sleep(Duration::from_millis(100));
            w.tick(&mut rec, m, Instant::now(), launch);
            if rec
                .as_ref()
                .is_some_and(|r| r.pid() != old && !r.clip().0.is_empty())
                && !w.recovering
            {
                break;
            }
        }
        let fresh = rec.as_ref().unwrap();
        assert_ne!(fresh.pid(), old);
        let joined = fresh.clip();
        assert!(joined.joined() && joined.0.len() > snapshot.0.len());
        assert!(std::sync::Arc::ptr_eq(
            &joined.0[0].data,
            &snapshot.0[0].data
        ));
        assert!(!fresh.clip().0.is_empty() && !w.recovering);
        let other_after = other.clip().0.len();
        println!(
            "Recovery including first segment {:?}, uninterrupted segments {} -> {}",
            failure.elapsed(),
            other_before,
            other_after
        );
        assert!(other_after > other_before);
        assert!(crate::capture::preview(fresh.clip().last(1)).is_ok());
        assert!(crate::capture::preview(snapshot.last(1)).is_ok());
        if !synthetic {
            return;
        }
        let later = Instant::now() + STALL + Duration::from_secs(1);
        assert_eq!(
            w.tick(&mut rec, m, later, launch),
            Some("no completed video segments")
        );
        assert!(rec.is_none() && w.history().is_some());
        w.tick(&mut rec, Some(mode(144)), later, launch);
        assert!(!rec.as_ref().unwrap().clip().0.is_empty() && w.history().is_none());
        w.tick(&mut rec, None, later, launch);
        assert!(rec.is_none() && w.history().is_some());
        // Another picture size cannot continue the same stream.
        let mut small = mode(60);
        small.rect = [0, 0, 1280, 720];
        w.tick(&mut rec, Some(small), later, launch);
        assert!(rec.unwrap().clip().0.is_empty() && w.history().is_none());
        // It stays available as an earlier part.
        assert_eq!(w.older().len(), 1);
        assert!(w.older()[0].lock().unwrap().snapshot().0.len() > snapshot.0.len());
    }
}
