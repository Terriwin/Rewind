use crate::{
    App,
    player::{Player, Request},
};
use eframe::egui::{self, Color32 as C, Key, Stroke, TextureHandle, Ui, pos2, vec2};
use std::time::{Duration, Instant};
#[derive(Default)]
pub struct Editor {
    pub open: bool,
    pub pos: usize,
    pub muted: bool,
    player: Option<Player>,
    image: Option<TextureHandle>,
    seek: Option<Instant>,
    drag: Option<u8>,
    resume: bool,
}
impl Editor {
    pub fn pause(&mut self) {
        self.player = None;
        self.seek = None;
        self.resume = false;
    }
    fn playing(&self) -> bool {
        self.player.as_ref().is_some_and(|p| p.playing)
    }
    fn seek_to(&mut self, pos: usize) {
        self.player = None;
        self.pos = pos;
        self.seek = Some(Instant::now() + Duration::from_millis(85));
    }
}
pub fn stamp(t: usize) -> String {
    format!("{:02}:{:02}.{}", t / 600, (t / 10) % 60, t % 10)
}
impl App {
    pub fn edit(&mut self) {
        self.follow = false;
        self.seek = None;
        self.editor = Editor {
            open: true,
            pos: self.start,
            muted: self.editor.muted,
            ..Default::default()
        };
        self.decode(false);
    }
    pub fn decode(&mut self, play: bool) {
        let total = self.len();
        if total == 0 {
            return;
        }
        let pos = if play && (self.editor.pos < self.start || self.editor.pos >= self.end) {
            self.start
        } else {
            self.editor.pos.min(total * 10 - 1)
        };
        let stop = if play { self.end } else { pos + 1 };
        let slice = |i: usize| {
            self.frozen[i]
                .last(total)
                .range(pos / 10, stop.div_ceil(10))
        };
        let [l, r] = self.layout.order;
        let left = slice(if self.chosen < 2 { self.chosen } else { l });
        let right = (self.chosen >= 2).then(|| slice(r));
        let from =
            left.0[0].end - Duration::from_secs(1) + Duration::from_millis((pos % 10) as u64 * 100);
        let until = from + Duration::from_millis((stop - pos) as u64 * 100);
        let audio = if play && !self.editor.muted && (self.cfg.sound.mix || self.cfg.sound.stems) {
            self.pinned
                .iter()
                .filter(|(name, _)| !self.omit.contains(*name))
                .flat_map(|(_, frames)| frames.iter())
                .filter(|p| {
                    p.at < until
                        && p.at + Duration::from_secs_f64(p.samples.len() as f64 / 96000.) > from
                })
                .cloned()
                .collect()
        } else {
            vec![]
        };
        let req = Request {
            left,
            right,
            audio,
            offset: pos % 10,
            ticks: stop - pos,
            play,
        };
        self.editor.pause();
        self.editor.pos = pos;
        self.editor.player = Some(Player::spawn(self.context.clone(), req, pos));
    }
    fn toggle_play(&mut self) {
        if self.editor.playing() {
            self.editor.pause()
        } else {
            self.decode(true)
        }
    }
    fn transport(&mut self, ui: &mut Ui) {
        let e = &mut self.editor;
        if let Some(p) = e.player.as_ref() {
            let mut v = p.view.lock().unwrap();
            if let Some(frame) = v.frame.take() {
                let image = egui::ColorImage::from_rgb([640, p.height], &frame);
                if let Some(t) = &mut e.image {
                    t.set(image, egui::TextureOptions::LINEAR)
                } else {
                    e.image = Some(ui.ctx().load_texture(
                        "preview",
                        image,
                        egui::TextureOptions::LINEAR,
                    ))
                }
            }
            e.pos = p.origin + v.elapsed;
            if let Some(error) = v.error.take() {
                self.status = error
            }
            let done = v.done;
            drop(v);
            if done {
                e.player = None;
            }
        }
        if e.seek.is_some_and(|t| Instant::now() >= t) {
            self.decode(false)
        }
        if self.editor.seek.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(25))
        }
    }
    pub fn editor_ui(&mut self, ui: &mut Ui) {
        self.transport(ui);
        let n = self.len() * 10;
        let (rect, response) = ui.allocate_exact_size(vec2(692., 228.), egui::Sense::click());
        ui.painter().rect_filled(rect, 7, C::from_gray(10));
        if let Some(t) = &self.editor.image {
            let scale = (rect.width() / t.size_vec2().x).min(rect.height() / t.size_vec2().y);
            let image = egui::Rect::from_center_size(rect.center(), t.size_vec2() * scale);
            ui.painter().image(
                t.id(),
                image,
                egui::Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                C::WHITE,
            );
        } else {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                crate::language::tr("Подготовка видео…", "Loading video…"),
                egui::FontId::proportional(14.),
                C::GRAY,
            );
        }
        let hot = |key| ui.ctx().input(|i| i.key_pressed(key));
        if response.clicked() || hot(Key::Space) {
            self.toggle_play()
        }
        let (back, fwd, mark_in, mark_out) = (
            hot(Key::ArrowLeft),
            hot(Key::ArrowRight),
            hot(Key::I),
            hot(Key::O),
        );
        ui.horizontal(|ui| {
            if ui
                .button(if self.editor.playing() {
                    crate::language::tr("Пауза", "Pause")
                } else {
                    crate::language::tr("Пуск", "Play")
                })
                .on_hover_text(crate::language::tr("Пробел", "Space"))
                .clicked()
            {
                self.toggle_play()
            }
            if ui.button("−0.1").clicked() || back {
                self.editor.seek_to(self.editor.pos.saturating_sub(1))
            }
            if ui.button("+0.1").clicked() || fwd {
                self.editor.seek_to((self.editor.pos + 1).min(n - 1))
            }
            ui.monospace(format!("{} / {}", stamp(self.editor.pos), stamp(n)));
            if ui
                .button(if self.editor.muted {
                    crate::language::tr("Звук выкл", "Muted")
                } else {
                    crate::language::tr("Звук вкл", "Sound on")
                })
                .on_hover_text(crate::language::tr("Только предпросмотр", "Preview only"))
                .clicked()
            {
                self.editor.muted = !self.editor.muted;
                if self.editor.playing() {
                    self.decode(true)
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(if self.chosen == 3 {
                    "32:9"
                } else if self.chosen == 2 {
                    crate::language::tr("Два файла", "Two files")
                } else {
                    &self.layout.names[self.chosen]
                });
            });
        });
        let (rail, res) = ui.allocate_exact_size(vec2(692., 32.), egui::Sense::click_and_drag());
        let bar = rail.shrink2(vec2(8., 7.));
        let x = |t: usize| bar.left() + bar.width() * t as f32 / n as f32;
        let painter = ui.painter();
        painter.rect_filled(bar, 4, C::from_gray(52));
        let mut sel = bar;
        sel.min.x = x(self.start);
        sel.max.x = x(self.end);
        painter.rect_filled(sel, 3, C::from_gray(111));
        for at in [self.start, self.end] {
            painter.rect_filled(
                egui::Rect::from_center_size(pos2(x(at), bar.center().y), vec2(8., 26.)),
                3,
                C::from_gray(215),
            );
        }
        painter.vline(
            x(self.editor.pos),
            rail.y_range(),
            Stroke::new(2., C::WHITE),
        );
        if let Some(pt) = res.interact_pointer_pos() {
            let tick =
                (((pt.x - bar.left()) / bar.width()).clamp(0., 1.) * n as f32).round() as usize;
            if res.drag_started() {
                let orig = ui.input(|i| i.pointer.press_origin()).unwrap_or(pt);
                let a = (x(self.start) - orig.x).abs();
                let b = (x(self.end) - orig.x).abs();
                self.editor.drag = Some(if a.min(b) > 9. {
                    0
                } else if a < b {
                    1
                } else {
                    2
                });
                self.editor.resume = self.editor.playing() && self.editor.drag == Some(0);
            }
            if res.dragged() || res.clicked() {
                let resume = res.clicked() && self.editor.playing();
                match self.editor.drag {
                    Some(1) => {
                        self.start = tick.min(self.end - 1);
                        self.editor.seek_to(self.start)
                    }
                    Some(2) => {
                        self.end = tick.max(self.start + 1);
                        self.editor.seek_to(self.end - 1)
                    }
                    _ => self.editor.seek_to(tick.min(n - 1)),
                }
                if resume && tick >= self.start && tick < self.end {
                    self.decode(true)
                }
            }
        }
        if res.drag_stopped() {
            self.editor.drag = None;
            if self.editor.resume && self.editor.pos >= self.start && self.editor.pos < self.end {
                self.decode(true)
            }
            self.editor.resume = false
        }
        ui.horizontal(|ui| {
            if ui
                .button(tr_format!(
                    "I   Начало   {}",
                    "I   In   {}",
                    stamp(self.start)
                ))
                .clicked()
                || mark_in
            {
                self.editor.pause();
                self.start = self.editor.pos.min(self.end - 1)
            }
            if ui
                .button(tr_format!(
                    "O   Конец   {}",
                    "O   Out   {}",
                    stamp(self.end)
                ))
                .clicked()
                || mark_out
            {
                self.editor.pause();
                self.end = self.editor.pos.max(self.start + 1).min(n)
            }
            if ui.button(crate::language::tr("Всё", "All")).clicked() {
                self.start = 0;
                self.end = n;
                self.editor.seek_to(0)
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.monospace(tr_format!(
                    "Выбрано  {}",
                    "Selected  {}",
                    stamp(self.end - self.start)
                ));
            });
        });
        ui.horizontal(|ui| {
            if ui
                .button(crate::language::tr("К экранам", "Screens"))
                .clicked()
            {
                self.editor.pause();
                self.editor.open = false;
                self.tail = false;
                self.seek = Some(Instant::now())
            }
            if ui
                .button(crate::language::tr("С начала фрагмента", "Play from start"))
                .clicked()
            {
                self.editor.pos = self.start;
                self.decode(true)
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !self.busy,
                        egui::Button::new(
                            egui::RichText::new(crate::language::tr("Сохранить MP4", "Save MP4"))
                                .strong()
                                .color(C::BLACK),
                        )
                        .fill(C::from_gray(233))
                        .min_size(vec2(170., 32.)),
                    )
                    .clicked()
                {
                    self.editor.pause();
                    self.save(ui.ctx(), false)
                }
            });
        });
    }
}
