//! `--self-test`: the real window on synthetic video, without input, audio or settings.
//! `--shots DIR` also stores what the window drew at every step, for design checks.
use crate::{App, V, audio, panel::Widget};
use eframe::egui;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
pub struct Smoke {
    start: Instant,
    step: usize,
    settled: usize,
    shots: Option<PathBuf>,
    pub passed: bool,
}
impl Smoke {
    pub fn from_args() -> Option<Self> {
        let args: Vec<_> = std::env::args().collect();
        args.iter().any(|a| a == "--self-test").then(|| Self {
            start: Instant::now(),
            step: 0,
            settled: 0,
            shots: args
                .iter()
                .position(|a| a == "--shots")
                .and_then(|i| args.get(i + 1))
                .map(PathBuf::from),
            passed: false,
        })
    }
    fn shoot(&self, ctx: &egui::Context, name: &str) {
        let Some(dir) = &self.shots else { return };
        let path = dir.join(format!("{name}.pam"));
        ctx.send_viewport_cmd(V::Screenshot(egui::ScreenshotCallback::new(move |image| {
            let [w, h] = image.size;
            let mut out = format!(
                "P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
            )
            .into_bytes();
            // Stored colours are premultiplied, exactly as the compositor receives them.
            out.extend(image.pixels.iter().flat_map(|p| p.to_array()));
            let _ = std::fs::write(path, out);
        })));
    }
}
impl App {
    pub fn smoke_step(&mut self, ctx: &egui::Context) {
        let Some(mut s) = self.smoke.take() else {
            return;
        };
        ctx.request_repaint_after(Duration::from_millis(30));
        // Open and close over and over, to watch the monitor for stray frames.
        if std::env::args().any(|a| a == "--blink") {
            let phase = s.start.elapsed().as_millis() / 400;
            if phase >= 3 && self.visible != phase.is_multiple_of(2) {
                if self.view.closing.is_some() {
                } else if self.visible {
                    self.toggle(ctx);
                } else {
                    self.cover();
                    self.reveal(ctx);
                }
            }
            if phase > 30 {
                ctx.send_viewport_cmd(V::Close);
            }
            self.smoke = Some(s);
            return;
        }
        let limit = if s.shots.is_some() { 30 } else { 12 };
        if s.start.elapsed().as_secs() > limit {
            eprintln!("self-test stopped at step {}", s.step);
            for rec in self.rec.iter().flatten() {
                eprintln!(
                    "synthetic recorder {:?}, error {:?}",
                    rec.ring.lock().unwrap().stats(),
                    rec.error.lock().unwrap()
                );
            }
            self.rec = Default::default();
            std::process::exit(20 + s.step as i32);
        }
        if self.visible {
            s.settled += 1;
            // Give layout and textures a few frames before looking at the result.
            if s.settled > 5 && self.smoke_action(ctx, &mut s) {
                s.step += 1;
                s.settled = 0;
            }
        }
        self.smoke = Some(s);
    }
    fn smoke_action(&mut self, ctx: &egui::Context, s: &mut Smoke) -> bool {
        match s.step {
            0 => {
                if std::env::args().any(|a| a == "--tint") {
                    self.cfg.panel.accent = [255, 145, 77];
                }
                let ready = self
                    .rec
                    .iter()
                    .flatten()
                    .all(|r| r.ring.lock().unwrap().stats().0 >= 2);
                if ready {
                    let plain = std::env::args().any(|a| a == "--plain");
                    if std::env::args().any(|a| a == "--one-screen") {
                        let [a, _] = self.live_layout.modes;
                        self.live_layout = crate::display::layout([a, None]);
                    }
                    if std::env::args().any(|a| a == "--cover") {
                        self.cover();
                    }
                    self.view.open = (!plain).then_some(Widget::Screen);
                    self.peek(ctx);
                    if std::env::args().any(|a| a == "--recording") {
                        let folder = std::env::temp_dir().join("rewind-self-test");
                        let plan = crate::record::Plan {
                            options: crate::options::Options {
                                folder: folder.to_string_lossy().into(),
                                ..Default::default()
                            },
                            stamp: crate::options::Stamp::now("Test".into()),
                            mix: true,
                            stems: true,
                            screens: vec![],
                        };
                        let r = crate::record::Recording::start(plan, |_| {}, |_| {}).unwrap();
                        r.bytes
                            .store(1_930_000_000, std::sync::atomic::Ordering::Relaxed);
                        self.record = Some(r);
                    }
                }
                return ready;
            }
            1 => {
                let ready = self.thumbs.iter().all(Option::is_some);
                if ready {
                    s.shoot(ctx, "panel");
                }
                return ready;
            }
            2 => {
                self.cfg.quick = 3;
                self.open_trim();
                assert_eq!(self.chosen, 3);
                self.start = 2;
                self.end = self.len() * 10 - 1;
                let at = self.frozen[0].0[0].end - Duration::from_secs(1);
                for (name, samples) in [
                    ("silent.exe", vec![0; 192000]),
                    (
                        "Veloren.exe",
                        (0..192000).map(|i| (i / 6 % 9000) as i16).collect(),
                    ),
                    (audio::MIC_NAME, vec![500; 96000]),
                ] {
                    self.pinned.insert(
                        name.into(),
                        vec![audio::Packet {
                            at,
                            samples: samples.into(),
                        }],
                    );
                }
                self.editor.muted = true;
                self.editor.name = "Финал".into();
                self.decode(true);
            }
            3 => {
                if self.editor.pos < 9 {
                    return false;
                }
                s.shoot(ctx, "trim");
            }
            4 => {
                self.close_trim();
                assert!(self.pinned.is_empty() && self.frozen.iter().all(|c| c.0.is_empty()));
                self.view.edit = true;
            }
            5 => s.shoot(ctx, "edit"),
            6 => {
                self.view.edit = false;
                self.view.open = Some(Widget::Screen);
                self.cfg.panel.clear = 60;
                self.view.space = Some(3 << 30);
            }
            7 => s.shoot(ctx, "clear"),
            8..=19 => {
                self.view.open = None;
                self.cfg.panel.clear = 0;
                self.open_settings();
                let page = (s.step - 8) / 2;
                if s.step.is_multiple_of(2) {
                    let p = self.prefs.as_mut().unwrap();
                    p.page = page;
                    if page == 4 {
                        // The preview must load its own picture.
                        self.thumbs = Default::default();
                        self.view.peeked = None;
                        p.draft.panel.clear = 40;
                        if std::env::args().any(|a| a == "--tint") {
                            p.draft.panel.accent = [255, 145, 77];
                        }
                    }
                } else {
                    if page == 4 && self.thumbs.iter().all(Option::is_none) {
                        return false;
                    }
                    s.shoot(ctx, &format!("settings-{page}"));
                }
            }
            20 => {
                if let Some(mut r) = self.record.take() {
                    r.stop();
                }
                self.close_settings();
                self.pause();
                assert!(self.cfg.paused && self.rec.iter().all(Option::is_none));
                assert!(self.engine.is_none() && !self.editor.open && self.prefs.is_none());
            }
            _ => {
                s.passed = true;
                ctx.send_viewport_cmd(V::Close);
                return false;
            }
        }
        true
    }
}
