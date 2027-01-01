//! Trimming inside the overlay: player, timeline and the sources of this clip.
use crate::{
    App,
    audio::{MIC_NAME, SYSTEM_NAME},
    language::tr,
    look::{self, BAR, Icon, PAD},
    panel::{bar, source},
    player::{Player, Request, WIDTH},
};
use eframe::egui::{self, Align2, Color32 as C, Key, Stroke, TextureHandle, Ui, pos2, vec2};
use std::time::{Duration, Instant};
const COLUMNS: usize = 200;
const RAIL: f32 = 60.;
const HANDLE: f32 = 14.;
const NAME: f32 = 60.;
#[derive(Default)]
pub struct Editor {
    pub open: bool,
    pub pos: usize,
    pub muted: bool,
    /// File name for the next saved part. Empty means the usual template.
    pub name: String,
    /// The name field had the keyboard in the last frame.
    pub typing: bool,
    player: Option<Player>,
    image: Option<TextureHandle>,
    seek: Option<Instant>,
    drag: Option<u8>,
    resume: bool,
    peaks: Vec<f32>,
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
        self.editor = Editor {
            open: true,
            pos: self.start,
            muted: self.editor.muted,
            name: std::mem::take(&mut self.editor.name),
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
            self.clips()[i]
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
                .flat_map(|(_, frames)| left.retime(frames))
                .filter(|p| {
                    p.at < until
                        && p.at + Duration::from_secs_f64(p.samples.len() as f64 / 96000.) > from
                })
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
        let mut failure = None;
        let e = &mut self.editor;
        if let Some(p) = e.player.as_ref() {
            let mut v = p.view.lock().unwrap();
            if let Some(frame) = v.frame.take() {
                let image = egui::ColorImage::from_rgb([WIDTH, p.height], &frame);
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
                failure = Some(error)
            }
            let done = v.done;
            drop(v);
            if done {
                e.player = None;
            }
        }
        let seek = e.seek.is_some_and(|t| Instant::now() >= t);
        if let Some(error) = failure {
            self.warn(tr("Просмотр остановился", "Preview stopped"), error);
        }
        if seek {
            self.decode(false)
        }
        if self.editor.seek.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(25))
        }
    }
    /// Loudness over the whole timeline, one value per column of the rail.
    fn peaks(&self) -> Vec<f32> {
        let total = self.len();
        let mut peaks = vec![0u16; COLUMNS];
        let [l, _] = self.layout.order;
        let clip = self.clips()[if self.chosen < 2 { self.chosen } else { l }].last(total);
        let Some(first) = clip.0.first() else {
            return Vec::new();
        };
        let origin = first.end - Duration::from_secs(1);
        let span = total as f64;
        for frames in self.pinned.values() {
            for p in clip.retime(frames).iter().step_by(4) {
                let Some(at) = p.at.checked_duration_since(origin) else {
                    continue;
                };
                let i = (at.as_secs_f64() / span * COLUMNS as f64) as usize;
                if let Some(peak) = peaks.get_mut(i) {
                    let mut pcm = [0i16; 64];
                    p.samples.mix(&mut pcm, 0);
                    *peak = pcm.iter().fold(*peak, |m, v| m.max(v.unsigned_abs()));
                }
            }
        }
        peaks
            .into_iter()
            .map(|p| (f32::from(p) / 32768.).sqrt())
            .collect()
    }
    /// Sources heard inside the selection.
    fn heard(&self) -> Vec<String> {
        let n = self.len();
        let spans: Vec<_> = self
            .clips()
            .iter()
            .enumerate()
            .filter(|(i, _)| self.chosen >= 2 || *i == self.chosen)
            .flat_map(|(_, c)| c.last(n).spans(self.start, self.end))
            .collect();
        self.pinned
            .iter()
            .filter(|(_, packets)| {
                spans
                    .iter()
                    .any(|(a, b)| crate::audio::audible(packets, *a, *b))
            })
            .map(|(name, _)| name.clone())
            .collect()
    }
    /// Size of the selection before muxing.
    fn estimate(&self, sources: usize) -> f64 {
        let n = self.len();
        let seconds = (self.end - self.start) as f64 / 10.;
        let mut bytes = 0.;
        let mut files = 0;
        for (i, c) in self.clips().iter().enumerate() {
            if (self.chosen < 2 && i != self.chosen) || c.0.len() < n {
                continue;
            }
            let part = c.last(n).range(self.start / 10, self.end.div_ceil(10));
            let stored = part.0.iter().map(|s| s.data.len()).sum::<usize>() as f64;
            bytes += stored * seconds / part.0.len().max(1) as f64;
            files += 1;
        }
        if sources > 0 {
            let tracks =
                usize::from(self.cfg.sound.mix) + sources * usize::from(self.cfg.sound.stems);
            let copies = if self.chosen == 3 { 1 } else { files };
            bytes += (tracks * copies) as f64 * 24000. * seconds;
        }
        bytes
    }
    pub fn trim(&mut self, ui: &mut Ui) {
        self.transport(ui);
        let area = ui.max_rect();
        let n = self.len() * 10;
        let what = match self.chosen {
            3 => "32:9",
            2 => tr("Два файла", "Two files"),
            i => &self.layout.names[i],
        }
        .to_owned();
        let mut right = bar(ui, tr("Обрезка", "Trim"), &what);
        if look::icon_button(&mut right, Icon::Close, false, tr("Закрыть", "Close")).clicked()
        {
            self.close_trim();
            return;
        }
        if self.chosen < 2 {
            let (at, count) = self.piece(self.chosen);
            if count > 1
                && right
                    .add(
                        egui::Label::new(tr_format!(
                            "Часть {} из {}",
                            "Part {} of {}",
                            at + 1,
                            count
                        ))
                        .sense(egui::Sense::click()),
                    )
                    .on_hover_text(tr(
                        "Разрешение экрана менялось. Нажми, чтобы открыть другую часть.",
                        "The resolution changed. Click to open another part.",
                    ))
                    .clicked()
            {
                self.next_piece(self.chosen);
                return;
            }
        }
        if n == 0 {
            look::text(
                ui.painter(),
                area.center(),
                Align2::CENTER_CENTER,
                if self.cfg.paused {
                    tr(
                        "Откаты выключены, обрезать нечего",
                        "Replays are off, nothing to trim",
                    )
                } else {
                    tr("История ещё не накопилась", "No history yet")
                },
                look::font(15.),
                look::dim(),
            );
            return;
        }
        let names: Vec<_> = self.pinned.keys().cloned().collect();
        let columns = (((area.width() - PAD) / 260.) as usize).clamp(1, names.len().max(1));
        let lines = names.len().div_ceil(columns);
        let sound = if names.is_empty() {
            0.
        } else {
            (lines as f32 * 44. + 16.).min(area.height() * 0.3)
        };
        let below = 48. + RAIL + sound + NAME + BAR + 1.;
        let height = (area.bottom() - ui.min_rect().bottom() - below).max(120.);
        let (rect, response) =
            ui.allocate_exact_size(vec2(area.width(), height), egui::Sense::click());
        ui.painter().rect_filled(rect, 0, C::BLACK);
        if let Some(t) = &self.editor.image {
            let scale = (rect.width() / t.size_vec2().x).min(rect.height() / t.size_vec2().y);
            ui.painter().image(
                t.id(),
                egui::Rect::from_center_size(rect.center(), t.size_vec2() * scale),
                egui::Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                C::WHITE,
            );
        } else {
            look::text(
                ui.painter(),
                rect.center(),
                Align2::CENTER_CENTER,
                tr("Загружаю видео…", "Loading video…"),
                look::font(15.),
                look::dim(),
            );
        }
        if response.clicked() {
            self.toggle_play()
        }
        self.controls(ui, n);
        self.rail(ui, n);
        let heard = self.heard();
        if sound > 0. {
            self.tracks(ui, &names, &heard, columns, sound);
        }
        let bottom = egui::Rect::from_min_max(pos2(area.left(), area.bottom() - BAR), area.max);
        let entered = self.name_field(
            ui,
            egui::Rect::from_min_max(
                pos2(area.left() + PAD, bottom.top() - NAME + 6.),
                pos2(area.right() - PAD, bottom.top() - 12.),
            ),
        );
        ui.painter().rect_filled(
            egui::Rect::from_min_size(bottom.min - vec2(0., 1.), vec2(area.width(), 1.)),
            0,
            look::line(),
        );
        let used = heard.iter().filter(|n| !self.omit.contains(*n)).count();
        let bytes = self.estimate(used);
        let mut text = tr_format!(
            "Выбрано {}, около {:.0} МБ",
            "Selected {}, about {:.0} MB",
            stamp(self.end - self.start),
            (bytes / 1048576.).max(1.)
        );
        if self.chosen == 3 {
            text += tr(", с перекодированием", ", re-encoded");
        }
        if self.busy {
            text = tr(
                "Сохраняю в фоне, можно закрывать",
                "Saving in the background, you can close this",
            )
            .into();
        }
        look::fit(
            ui.painter(),
            pos2(bottom.left() + PAD, bottom.center().y),
            Align2::LEFT_CENTER,
            &text,
            look::font(13.),
            look::dim(),
            area.width() - 260.,
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bottom)
                .layout(egui::Layout::right_to_left(egui::Align::Min)),
        );
        if look::button(&mut child, tr("Сохранить отрезок", "Save part"), true).clicked() || entered
        {
            self.editor.pause();
            self.save(ui.ctx(), None);
        }
    }
    /// True when Enter was pressed in the field.
    fn name_field(&mut self, ui: &mut Ui, rect: egui::Rect) -> bool {
        let field = ui.put(
            rect,
            egui::TextEdit::singleline(&mut self.editor.name)
                .hint_text(tr("Название клипа", "Clip name"))
                .char_limit(60)
                .margin(vec2(12., 11.)),
        );
        self.editor.typing = field.has_focus();
        if self.editor.typing {
            ui.painter().rect_stroke(
                field.rect,
                0,
                Stroke::new(2., look::accent()),
                egui::StrokeKind::Inside,
            );
        }
        field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
    }
    fn controls(&mut self, ui: &mut Ui, n: usize) {
        let typing = ui.ctx().text_edit_focused() || self.prefs.is_some();
        let hot = |key| !typing && ui.input(|i| i.key_pressed(key));
        let (space, back, forward, mark_in, mark_out) = (
            hot(Key::Space),
            hot(Key::ArrowLeft),
            hot(Key::ArrowRight),
            hot(Key::I),
            hot(Key::O),
        );
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), 48.), egui::Sense::hover());
        let mut left = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::left_to_right(egui::Align::Min)),
        );
        left.add_space(4.);
        let playing = self.editor.playing();
        let play = look::icon_button(
            &mut left,
            if playing { Icon::Pause } else { Icon::Play },
            false,
            tr("Пробел", "Space"),
        );
        if play.clicked() || (space && !play.has_focus()) {
            self.toggle_play()
        }
        let muted = self.editor.muted;
        if look::icon_button(
            &mut left,
            Icon::Audio,
            !muted,
            if muted {
                tr("Включить звук просмотра", "Unmute preview")
            } else {
                tr("Выключить звук просмотра", "Mute preview")
            },
        )
        .clicked()
        {
            self.editor.muted = !muted;
            if playing {
                self.decode(true)
            }
        }
        look::text(
            left.painter(),
            pos2(left.min_rect().right() + 10., rect.center().y),
            Align2::LEFT_CENTER,
            &format!("{} / {}", stamp(self.editor.pos), stamp(n)),
            look::font(15.),
            look::INK,
        );
        if back {
            self.editor.seek_to(self.editor.pos.saturating_sub(1))
        }
        if forward {
            self.editor.seek_to((self.editor.pos + 1).min(n - 1))
        }
        let mut right = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::right_to_left(egui::Align::Min)),
        );
        right.add_space(6.);
        let end = look::tab(&mut right, 122., tr("Конец здесь", "End here"), false)
            .on_hover_text("O")
            .clicked();
        let start = look::tab(&mut right, 130., tr("Начало здесь", "Start here"), false)
            .on_hover_text("I")
            .clicked();
        let all = look::tab(&mut right, 64., tr("Всё", "All"), false).clicked();
        if start || mark_in {
            self.editor.pause();
            self.start = self.editor.pos.min(self.end - 1)
        }
        if end || mark_out {
            self.editor.pause();
            self.end = self.editor.pos.max(self.start + 1).min(n)
        }
        if all {
            self.start = 0;
            self.end = n;
        }
    }
    fn rail(&mut self, ui: &mut Ui, n: usize) {
        let (rail, res) = ui.allocate_exact_size(
            vec2(ui.available_width(), RAIL),
            egui::Sense::click_and_drag(),
        );
        // Handles stay reachable at both ends.
        let bar = rail.shrink2(vec2(HANDLE, 0.));
        let x = |t: usize| bar.left() + bar.width() * t as f32 / n as f32;
        let p = ui.painter();
        p.rect_filled(rail, 0, C::from_gray(13));
        if self.editor.peaks.is_empty() {
            self.editor.peaks = self.peaks();
        }
        let step = bar.width() / COLUMNS as f32;
        for (i, peak) in self.editor.peaks.iter().enumerate() {
            let h = 3. + 38. * peak;
            p.rect_filled(
                egui::Rect::from_center_size(
                    pos2(bar.left() + step * (i as f32 + 0.5), bar.center().y),
                    vec2((step * 0.6).max(1.), h),
                ),
                0,
                C::from_gray(107),
            );
        }
        let (a, b) = (x(self.start), x(self.end));
        let picked = egui::Rect::from_min_max(pos2(a, rail.top()), pos2(b, rail.bottom()));
        p.rect_filled(picked, 0, look::accent().gamma_multiply(0.2));
        for y in [rail.top(), rail.bottom() - 2.] {
            p.rect_filled(
                egui::Rect::from_min_size(pos2(a, y), vec2(b - a, 2.)),
                0,
                look::accent(),
            );
        }
        for left in [a - HANDLE, b] {
            let h = egui::Rect::from_min_size(pos2(left, rail.top()), vec2(HANDLE, RAIL));
            p.rect_filled(h, 0, look::accent());
            p.rect_filled(
                egui::Rect::from_center_size(h.center(), vec2(2., 20.)),
                0,
                look::on_accent(),
            );
        }
        p.vline(
            x(self.editor.pos),
            rail.y_range(),
            Stroke::new(2., C::WHITE),
        );
        if let Some(pt) = res.interact_pointer_pos() {
            let tick =
                (((pt.x - bar.left()) / bar.width()).clamp(0., 1.) * n as f32).round() as usize;
            if res.drag_started() {
                let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(pt).x;
                let near = |edge: f32| (edge - from).abs();
                let (da, db) = (near(a - HANDLE / 2.), near(b + HANDLE / 2.));
                self.editor.drag = Some(if da.min(db) > HANDLE {
                    0
                } else if da < db {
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
        if res.hovered() {
            let px = ui.input(|i| i.pointer.hover_pos()).map_or(0., |p| p.x);
            if (px - a + HANDLE / 2.)
                .abs()
                .min((px - b - HANDLE / 2.).abs())
                < HANDLE
            {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
        }
    }
    fn tracks(&mut self, ui: &mut Ui, names: &[String], heard: &[String], columns: usize, h: f32) {
        let area = ui.available_rect_before_wrap();
        let area = egui::Rect::from_min_size(area.min, vec2(area.width(), h));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
        child.set_clip_rect(area);
        egui::ScrollArea::vertical()
            .id_salt("tracks")
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                ui.add_space(8.);
                let width = ui.available_width() / columns as f32;
                for row in names.chunks(columns) {
                    ui.horizontal(|ui| {
                        for name in row {
                            let has = heard.contains(name);
                            let mut on = has && !self.omit.contains(name);
                            let label = match name.as_str() {
                                MIC_NAME => tr("Микрофон", "Microphone"),
                                SYSTEM_NAME => tr("Системный звук", "System audio"),
                                other => other.trim_end_matches(".exe"),
                            };
                            let level = if has { 1. } else { 0. };
                            let changed = ui
                                .push_id(name, |ui| {
                                    ui.allocate_ui(vec2(width, 44.), |ui| {
                                        ui.set_width(width);
                                        ui.add_enabled_ui(has, |ui| {
                                            source(
                                                ui,
                                                PAD,
                                                label,
                                                if on { level } else { 0. },
                                                &mut on,
                                            )
                                        })
                                        .inner
                                    })
                                    .inner
                                })
                                .inner;
                            if changed && on {
                                self.omit.remove(name);
                            } else if changed {
                                self.omit.insert(name.clone());
                            }
                            if changed && self.editor.playing() {
                                self.decode(true);
                            }
                        }
                    });
                }
            });
        ui.allocate_rect(area, egui::Sense::hover());
    }
}
