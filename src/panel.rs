//! The overlay screen: the side panel, its widgets and how they are arranged.
use crate::{
    App, V,
    audio::{MIC_NAME, Mode, SYSTEM_NAME},
    game,
    language::tr,
    look::{self, BAR, End, Icon, PAD, ROW},
};
use eframe::egui::{
    self, Align, Align2, Color32 as C, Key, Layout, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    UiBuilder, Vec2, pos2, vec2,
};
use std::time::{Duration, Instant};

pub const WIDTH: f32 = 360.;
const SHELF: f32 = 300.;
const TRIM: f32 = 820.;
const LOW_SPACE: u64 = 5 << 30;

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Widget {
    Screen,
    Trim,
    Audio,
    Mic,
    Pause,
    Load,
    Clips,
    Record,
}
impl Widget {
    const ALL: [Self; 8] = [
        Self::Screen,
        Self::Trim,
        Self::Audio,
        Self::Mic,
        Self::Pause,
        Self::Load,
        Self::Clips,
        Self::Record,
    ];
    fn icon(self) -> Icon {
        match self {
            Self::Screen => Icon::Screen,
            Self::Trim => Icon::Cut,
            Self::Audio => Icon::Audio,
            Self::Mic => Icon::Mic,
            Self::Pause => Icon::Rewind,
            Self::Load => Icon::Load,
            Self::Clips => Icon::Clips,
            Self::Record => Icon::Record,
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::Screen => tr("Экран", "Screen"),
            Self::Trim => tr("Обрезать", "Trim"),
            Self::Audio => tr("Звук приложений", "App audio"),
            Self::Mic => tr("Микрофон", "Microphone"),
            Self::Pause => tr("Откаты", "Replays"),
            Self::Load => tr("Нагрузка", "Usage"),
            Self::Clips => tr("Клипы", "Clips"),
            Self::Record => tr("Запись", "Recording"),
        }
    }
    fn about(self) -> &'static str {
        match self {
            Self::Screen => tr("Что попадёт в клип", "What goes into the clip"),
            Self::Trim => tr(
                "Выбрать отрезок перед сохранением",
                "Pick a part before saving",
            ),
            Self::Audio => tr("Кого записывать", "Which apps are recorded"),
            Self::Mic => tr("Включить или выключить", "Turn on or off"),
            Self::Pause => tr("Включить или выключить", "Turn on or off"),
            Self::Load => tr("CPU, GPU и память", "CPU, GPU and memory"),
            Self::Clips => tr("Последние сохранённые", "Recently saved"),
            Self::Record => tr("Без ограничения длины", "Without a length limit"),
        }
    }
}
/// What the player arranged. Saved with the other settings.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Design {
    pub right: bool,
    pub clear: u8,
    /// Colour of selected and active things.
    pub accent: [u8; 3],
    pub list: Vec<Widget>,
    pub foot: Vec<Widget>,
}
impl Default for Design {
    fn default() -> Self {
        Self {
            right: false,
            clear: 0,
            accent: look::VIOLET,
            list: vec![
                Widget::Screen,
                Widget::Trim,
                Widget::Audio,
                Widget::Mic,
                Widget::Clips,
            ],
            foot: vec![Widget::Load],
        }
    }
}
impl Design {
    /// Tolerate an edited file: every widget at most once, transparency in range.
    pub fn repair(&mut self) {
        let mut seen = Vec::new();
        for zone in [&mut self.list, &mut self.foot] {
            zone.retain(|w| {
                let new = !seen.contains(w);
                seen.push(*w);
                new
            });
        }
        self.clear = self.clear.min(100);
        // Untouched earlier defaults follow the new one.
        use Widget::*;
        let old: [&[Widget]; 2] = [
            &[Screen, Trim, Audio, Mic, Pause],
            &[Screen, Trim, Audio, Mic],
        ];
        if old.contains(&&self.list[..]) && self.foot == [Load] {
            self.list = Self::default().list;
        }
    }
    pub fn has(&self, w: Widget) -> bool {
        self.list.contains(&w) || self.foot.contains(&w)
    }
    fn remove(&mut self, w: Widget) {
        self.list.retain(|x| *x != w);
        self.foot.retain(|x| *x != w);
    }
    /// `at` counts the widgets of the zone without the moved one.
    fn place(&mut self, w: Widget, foot: bool, at: usize) {
        self.remove(w);
        let zone = if foot { &mut self.foot } else { &mut self.list };
        zone.insert(at.min(zone.len()), w);
    }
    /// One step up or down, crossing between the list and the bottom.
    fn step(&mut self, w: Widget, down: bool) {
        if let Some(i) = self.list.iter().position(|x| *x == w) {
            if !down && i > 0 {
                self.list.swap(i, i - 1)
            } else if down && i + 1 < self.list.len() {
                self.list.swap(i, i + 1)
            } else if down {
                self.place(w, true, 0)
            }
        } else if let Some(i) = self.foot.iter().position(|x| *x == w) {
            if !down && i == 0 {
                self.place(w, false, usize::MAX)
            } else if !down {
                self.foot.swap(i, i - 1)
            } else if i + 1 < self.foot.len() {
                self.foot.swap(i, i + 1)
            }
        }
    }
}
/// Panel state that lives only while the program runs.
#[derive(Default)]
pub struct View {
    pub edit: bool,
    pub open: Option<Widget>,
    pub drag: Option<Widget>,
    pub opened: Option<Instant>,
    /// Sliding away. True keeps an unfinished edit for a quick return.
    pub closing: Option<(Instant, bool)>,
    pub flash: Option<Instant>,
    pub space: Option<u64>,
    /// When pictures of the displays were last asked for.
    pub peeked: Option<Instant>,
    pub unbound: Option<String>,
    pub clips: Vec<(std::path::PathBuf, u64, egui::TextureHandle)>,
    pub foot_height: f32,
    pub slots: Vec<(bool, Widget, Rect)>,
}
fn zone(ui: &mut Ui, rect: Rect, salt: &str) -> Ui {
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt(salt)
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child
}
/// Header strip. Returns the free part on the right for buttons.
pub fn bar(ui: &mut Ui, title: &str, detail: &str) -> Ui {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), BAR), Sense::hover());
    ui.painter().rect_filled(rect, 0, C::from_white_alpha(10));
    let r = look::text(
        ui.painter(),
        pos2(rect.left() + PAD, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        look::semibold(15.),
        look::INK,
    );
    look::fit(
        ui.painter(),
        pos2(r.right() + 10., rect.center().y),
        Align2::LEFT_CENTER,
        detail,
        look::font(13.),
        look::dim(),
        rect.right() - 60. - r.right(),
    );
    ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::right_to_left(Align::Min)),
    )
}
pub fn duration(seconds: usize) -> String {
    if seconds < 60 {
        tr_format!("{} с", "{} s", seconds)
    } else if seconds.is_multiple_of(60) {
        tr_format!("{} мин", "{} min", seconds / 60)
    } else {
        tr_format!("{} мин {} с", "{} min {} s", seconds / 60, seconds % 60)
    }
}
/// Clock for anything that may last for hours.
fn long(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}
impl App {
    pub fn screen(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let full = ui.max_rect();
        let (clear, accent) = match &self.prefs {
            Some(p) => (p.draft.panel.clear, p.draft.panel.accent),
            None => (self.cfg.panel.clear, self.cfg.panel.accent),
        };
        look::set_clear(clear);
        look::set_accent(&ctx, accent);
        // The lowest layer: a click on the game closes the overlay.
        let away = ui.interact(full, ui.scope_id().with("away"), Sense::click());
        if away.clicked() && self.view.closing.is_none() {
            self.toggle(&ctx);
            return;
        }
        if self.view.closing.is_none()
            && ctx.input(|i| i.key_pressed(Key::Escape))
            && self.escape(&ctx)
        {
            return;
        }
        let slide = self
            .view
            .opened
            .map_or(1., |t| t.elapsed().as_secs_f32() / 0.18);
        let slide = if self.smoke.is_some() { 1. } else { slide };
        if slide < 1. {
            ctx.request_repaint();
        }
        // The same way back, a little faster.
        let away = self
            .view
            .closing
            .map(|(t, keep)| (t.elapsed().as_secs_f32() / 0.13, keep));
        if let Some((part, keep)) = away {
            if part >= 1. {
                self.finish_closing(&ctx, keep);
                return;
            }
            ctx.request_repaint();
        }
        let right = self.cfg.panel.right;
        let width = WIDTH.min(full.width());
        let target = if self.editor.open {
            TRIM.min(full.width() - width)
        } else {
            0.
        };
        let grown = if self.smoke.is_some() {
            target
        } else {
            // While the panel itself is moving, the editor is simply part of it.
            let time = if slide < 1. { 0. } else { 0.2 };
            ctx.animate_value_with_time(ui.scope_id().with("trim"), target, time)
        };
        let hidden = match away {
            Some((part, _)) => {
                let shelf = if self.view.edit { SHELF } else { 0. };
                (width + grown.max(shelf)) * part * part
            }
            None => width * (1. - slide.min(1.)).powi(3),
        };
        // Everything beside the panel grows towards the middle of the screen.
        let beside = |from: f32, width: f32| {
            let a = from - hidden;
            if right {
                Rect::from_min_max(
                    pos2(full.right() - a - width, full.top()),
                    pos2(full.right() - a, full.bottom()),
                )
            } else {
                Rect::from_min_max(
                    pos2(full.left() + a, full.top()),
                    pos2(full.left() + a + width, full.bottom()),
                )
            }
        };
        let main = beside(0., width);
        ui.painter()
            .rect_filled(main, 0, look::surface(look::SOLID, 0.));
        ui.interact(main, ui.scope_id().with("main"), Sense::click());
        if grown > 1. {
            let rect = beside(width, grown);
            ui.interact(rect, ui.scope_id().with("trim-back"), Sense::click());
            look::set_clear((clear).min(6));
            ui.painter()
                .rect_filled(rect, 0, look::surface(look::SOLID, 0.94));
            if self.editor.open && grown > target - 1. {
                let mut child = zone(ui, rect, "trim-zone");
                self.trim(&mut child);
            }
            look::set_clear(clear);
        } else if self.view.edit {
            let rect = beside(width, SHELF.min(full.width() - width));
            ui.interact(rect, ui.scope_id().with("shelf-back"), Sense::click());
            look::set_clear(clear.min(10));
            ui.painter()
                .rect_filled(rect, 0, look::surface(look::RAISE, 0.9));
            let mut child = zone(ui, rect, "shelf");
            self.shelf(&mut child);
            look::set_clear(clear);
        }
        let mut child = zone(ui, main, "column");
        self.column(&mut child, main);
        self.dragging(&ctx, main);
        if away.is_some() {
            // Nothing can be pressed on the way out.
            ui.interact(full, ui.scope_id().with("closing"), Sense::click());
            return;
        }
        if self.prefs.is_some() {
            ui.painter().rect_filled(full, 0, C::from_black_alpha(166));
            if ui
                .interact(full, ui.scope_id().with("veil"), Sense::click())
                .clicked()
            {
                self.close_settings();
                return;
            }
            look::set_clear(0);
            self.settings(ui, full);
            look::set_clear(clear);
        }
    }
    /// Close the innermost thing. True when the whole overlay was hidden.
    fn escape(&mut self, ctx: &egui::Context) -> bool {
        if let Some(p) = &mut self.prefs {
            if p.capture.take().is_some() {
                self.bind();
            } else {
                self.close_settings();
            }
        } else if self.view.edit {
            self.view.edit = false;
            self.view.drag = None;
        } else if self.editor.open {
            // The first press only leaves the name field.
            if !std::mem::take(&mut self.editor.typing) {
                self.close_trim();
            }
        } else {
            self.toggle(ctx);
            return true;
        }
        false
    }
    fn column(&mut self, ui: &mut Ui, main: Rect) {
        let ctx = ui.ctx().clone();
        let live = self.history_seconds();
        let mut right = bar(ui, "", "");
        let mark = pos2(main.left() + PAD + 10., main.top() + BAR / 2.);
        look::logo(ui.painter(), mark, 24., look::accent());
        look::text(
            ui.painter(),
            pos2(main.left() + PAD + 36., mark.y),
            Align2::LEFT_CENTER,
            "Rewind",
            look::semibold(15.),
            look::INK,
        );
        let at = pos2(main.left() + PAD + 100., main.top() + BAR / 2.);
        ui.painter().rect_filled(
            Rect::from_center_size(at + vec2(4., 0.), Vec2::splat(8.)),
            0,
            if !self.capturing() {
                look::dim()
            } else {
                look::accent()
            },
        );
        look::text(
            ui.painter(),
            at + vec2(16., 0.),
            Align2::LEFT_CENTER,
            &if let Some(r) = &self.record {
                let s = r.since.elapsed().as_secs();
                tr_format!("Запись {}", "Recording {}", long(s))
            } else if self.cfg.paused {
                tr("Выключено", "Off").to_owned()
            } else {
                format!("{:02}:{:02}", live / 60, live % 60)
            },
            look::font(13.),
            if self.record.is_some() {
                look::accent()
            } else {
                look::dim()
            },
        );
        if look::icon_button(
            &mut right,
            Icon::Close,
            false,
            tr("Скрыть, Esc", "Hide, Esc"),
        )
        .clicked()
        {
            self.toggle(&ctx);
            return;
        }
        if look::icon_button(&mut right, Icon::Gear, false, tr("Настройки", "Settings")).clicked()
        {
            self.open_settings();
        }
        if look::icon_button(
            &mut right,
            Icon::Pen,
            self.view.edit,
            tr("Изменить виджеты", "Edit widgets"),
        )
        .clicked()
        {
            self.view.edit = !self.view.edit;
            self.view.open = None;
            self.view.drag = None;
            if self.view.edit {
                self.close_trim();
            }
        }
        self.save_block(ui);
        for (title, detail) in self.warnings() {
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            ui.painter()
                .rect_filled(rect, 0, look::WARN.gamma_multiply(0.12));
            look::row_text(
                ui.painter(),
                rect,
                Icon::Warn,
                look::WARN,
                &title,
                &detail,
                PAD,
            );
            r.on_hover_text(detail);
        }
        let top = ui.min_rect().bottom();
        let empty = self.cfg.panel.foot.is_empty();
        let foot = if empty && !self.view.edit {
            0.
        } else if empty {
            ROW
        } else {
            self.view.foot_height.clamp(44., main.height() * 0.45)
        };
        let split = main.bottom() - foot;
        self.view.slots.clear();
        let list = Rect::from_min_max(pos2(main.left(), top), pos2(main.right(), split));
        let mut child = zone(ui, list, "list");
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                for w in self.cfg.panel.list.clone() {
                    ui.push_id(w as usize, |ui| self.card(ui, w, false));
                }
                if self.cfg.panel.list.is_empty() && !self.view.edit {
                    ui.add_space(12.);
                    ui.horizontal(|ui| {
                        ui.add_space(PAD);
                        look::note(
                            ui,
                            tr(
                                "Нажми карандаш, чтобы добавить виджеты.",
                                "Use the pencil to add widgets.",
                            ),
                            look::dim(),
                        );
                    });
                }
            });
        if foot > 0. {
            let rect = Rect::from_min_max(pos2(main.left(), split), main.max);
            ui.painter().rect_filled(
                Rect::from_min_size(rect.min, vec2(rect.width(), 1.)),
                0,
                look::line(),
            );
            let mut child = zone(ui, rect, "foot");
            if empty {
                look::text(
                    child.painter(),
                    pos2(rect.left() + PAD, rect.center().y),
                    Align2::LEFT_CENTER,
                    tr(
                        "Перетащи сюда, чтобы закрепить внизу",
                        "Drop here to pin to the bottom",
                    ),
                    look::font(13.),
                    look::dim(),
                );
            }
            let used = egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(&mut child, |ui| {
                    for w in self.cfg.panel.foot.clone() {
                        ui.push_id(w as usize, |ui| self.card(ui, w, true));
                    }
                })
                .content_size
                .y;
            if (used - self.view.foot_height).abs() > 0.5 {
                self.view.foot_height = used;
                ctx.request_repaint();
            }
        }
    }
    fn save_block(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let options = &self.cfg.options;
        let last = options.last.min(options.seconds);
        let done = self
            .view
            .flash
            .is_some_and(|t| t.elapsed() < Duration::from_millis(1600));
        // Only the shortcut is worth a second line here.
        let key = self.cfg.binds[1].trim().replace('+', " + ");
        let title = if self.busy {
            self.saving()
        } else {
            tr("Сохранить откат", "Save replay").into()
        };
        if look::row(
            ui,
            if done { Icon::Done } else { Icon::Save },
            look::accent(),
            &title,
            &key,
            End::None,
        )
        .clicked()
        {
            self.save(&ctx, Some(last));
        }
        let lengths = self.cfg.options.lengths();
        let width = ui.available_width() / lengths.len() as f32;
        ui.horizontal(|ui| {
            for n in lengths {
                ui.add_enabled_ui(n <= self.cfg.options.seconds, |ui| {
                    if look::tab(ui, width, &duration(n), n == last).clicked() {
                        self.cfg.options.last = n;
                        self.persist();
                    }
                });
            }
        });
        look::hline(ui, ui.min_rect().bottom() - 1.);
        // A running recording can always be stopped here, even without its widget.
        if self.record.is_some() && !self.cfg.panel.has(Widget::Record) {
            self.record_row(ui);
            look::hline(ui, ui.min_rect().bottom() - 1.);
        }
    }
    fn record_row(&mut self, ui: &mut Ui) {
        let key = self
            .cfg
            .key(crate::apply::Action::Record)
            .trim()
            .replace('+', " + ");
        let (icon, title, sub) = match &self.record {
            Some(r) if r.stopping => (Icon::Stop, tr("Останавливаю…", "Stopping…"), String::new()),
            Some(r) => {
                let bytes = r.bytes.load(std::sync::atomic::Ordering::Relaxed) as f64;
                let size = if bytes >= 1e9 {
                    tr_format!("{:.1} ГБ", "{:.1} GB", bytes / f64::from(1 << 30))
                } else {
                    tr_format!("{:.0} МБ", "{:.0} MB", bytes / f64::from(1 << 20))
                };
                let time = long(r.since.elapsed().as_secs());
                (
                    Icon::Stop,
                    tr("Остановить запись", "Stop recording"),
                    format!("{time}, {size}"),
                )
            }
            None if self.assembling > 0 => (
                Icon::Record,
                tr("Начать запись", "Start recording"),
                tr(
                    "Предыдущая собирается в файл",
                    "Assembling the previous one",
                )
                .into(),
            ),
            None => (Icon::Record, tr("Начать запись", "Start recording"), key),
        };
        let tint = if self.record.is_some() {
            look::accent()
        } else {
            look::INK
        };
        if look::row(ui, icon, tint, title, &sub, End::None).clicked() {
            let ctx = ui.ctx().clone();
            self.toggle_record(&ctx);
        }
    }
    fn history_seconds(&self) -> usize {
        (0..2)
            .filter_map(|i| self.ring(i))
            .map(|r| r.lock().unwrap().stats().0)
            .max()
            .unwrap_or(0)
    }
    /// Shown only while something needs attention.
    fn warnings(&self) -> Vec<(String, String)> {
        let mut list = Vec::new();
        if let Some(key) = &self.view.unbound {
            list.push((
                tr_format!("Сочетание {key} занято", "Shortcut {key} is taken"),
                tr(
                    "Выбери другое в настройках",
                    "Choose another one in settings",
                )
                .into(),
            ));
        }
        if self.view.space.is_some_and(|b| b < LOW_SPACE) {
            let left = self.view.space.unwrap() as f64 / f64::from(1 << 30);
            list.push((
                tr("Мало места на диске", "Low disk space").into(),
                tr_format!(
                    "Для клипов осталось {:.1} ГБ",
                    "{:.1} GB left for clips",
                    left
                ),
            ));
        }
        if !self.capturing() {
            return list;
        }
        for (i, w) in self.watches.iter().enumerate() {
            if w.recovering {
                list.push((
                    tr_format!(
                        "Захват прервался: {}",
                        "Capture interrupted: {}",
                        self.live_layout.names[i]
                    ),
                    w.detail(),
                ));
            }
        }
        if self.smoke.is_none()
            && self.watches.iter().any(|w| w.disconnected)
            && self.rec.iter().all(Option::is_none)
        {
            list.push((
                tr("Нет экрана для записи", "No display to record").into(),
                tr(
                    "Проверь подключение монитора",
                    "Check the display connection",
                )
                .into(),
            ));
        }
        if let Some(e) = &self.engine {
            let state = e.state.lock().unwrap();
            if let Some((name, error)) = state.errors.iter().next() {
                list.push((
                    tr("Часть звука не записывается", "Some audio is not recorded").into(),
                    format!("{}: {error}", name.trim_end_matches(".exe")),
                ));
            } else if self.cfg.sound.mic
                && state
                    .mic_quiet
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(60))
            {
                list.push((
                    tr("Микрофон молчит", "Microphone is silent").into(),
                    tr(
                        "Проверь, не выключен ли он в Windows",
                        "Check that it is not muted in Windows",
                    )
                    .into(),
                ));
            }
        }
        list
    }
    fn card(&mut self, ui: &mut Ui, w: Widget, foot: bool) {
        if !self.view.edit {
            return self.widget(ui, w, foot);
        }
        let (rect, r) = ui.allocate_exact_size(
            vec2(ui.available_width(), look::LINE),
            Sense::click_and_drag(),
        );
        self.view.slots.push((foot, w, rect));
        look::feedback(ui, rect, &r);
        look::row_text(
            ui.painter(),
            rect,
            w.icon(),
            look::INK,
            w.title(),
            "",
            PAD + 40.,
        );
        look::hline(ui, rect.bottom() - 1.);
        if self.view.drag == Some(w) {
            ui.painter().rect_filled(rect, 0, C::from_black_alpha(120));
        }
        if r.drag_started() {
            self.view.drag = Some(w);
        }
        if r.has_focus() {
            let (up, down) =
                ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    r.id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                )
            });
            if up || down {
                self.cfg.panel.step(w, down);
                self.persist();
            }
        }
        let cross = Rect::from_center_size(
            pos2(rect.right() - 26., rect.center().y),
            vec2(44., look::LINE),
        );
        let x = ui.interact(cross, ui.scope_id().with("remove"), Sense::click());
        look::feedback(ui, cross, &x);
        look::icon(ui.painter(), cross.center(), 18., Icon::Close, look::INK);
        if x.clicked() {
            self.cfg.panel.remove(w);
            self.persist();
        }
    }
    fn shelf(&mut self, ui: &mut Ui) {
        bar(ui, tr("Добавить", "Add"), "");
        let free: Vec<_> = Widget::ALL
            .into_iter()
            .filter(|w| !self.cfg.panel.has(*w))
            .collect();
        ui.add_space(14.);
        ui.horizontal(|ui| {
            ui.add_space(PAD);
            look::note(
                ui,
                if free.is_empty() {
                    tr(
                        "Все виджеты уже на панели.",
                        "All widgets are on the panel.",
                    )
                } else {
                    tr(
                        "Перетащи на панель или нажми.",
                        "Drag to the panel or click.",
                    )
                },
                look::dim(),
            );
        });
        ui.add_space(10.);
        for w in free {
            let (rect, r) = ui
                .push_id(w as usize, |ui| {
                    ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click_and_drag())
                })
                .inner;
            look::feedback(ui, rect, &r);
            look::row_text(
                ui.painter(),
                rect,
                w.icon(),
                look::INK,
                w.title(),
                w.about(),
                PAD,
            );
            if r.drag_started() {
                self.view.drag = Some(w);
            }
            if r.clicked() {
                self.cfg.panel.place(w, false, usize::MAX);
                self.persist();
            }
        }
    }
    fn dragging(&mut self, ctx: &egui::Context, main: Rect) {
        let Some(w) = self.view.drag else { return };
        let Some(at) = ctx.pointer_latest_pos() else {
            return;
        };
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        let split = main.bottom()
            - if self.cfg.panel.foot.is_empty() {
                ROW
            } else {
                self.view.foot_height.clamp(44., main.height() * 0.45)
            };
        let target = self.target(at, main, split, w);
        let p = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::unique("ghost"),
        ));
        if let Some((_, _, y)) = target {
            p.rect_filled(
                Rect::from_center_size(pos2(main.center().x, y), vec2(main.width(), 3.)),
                0,
                look::accent(),
            );
        }
        let rect = Rect::from_min_size(at - vec2(28., ROW / 2.), vec2(main.width() - 40., ROW));
        p.rect_filled(rect, 0, look::FIELD);
        look::row_text(&p, rect, w.icon(), look::INK, w.title(), w.about(), PAD);
        if ctx.input(|i| i.pointer.any_released()) {
            self.view.drag = None;
            if let Some((foot, index, _)) = target {
                self.cfg.panel.place(w, foot, index);
                self.persist();
            }
        }
    }
    /// Zone, index without the dragged widget, and where to draw the line.
    fn target(&self, at: Pos2, main: Rect, split: f32, w: Widget) -> Option<(bool, usize, f32)> {
        if at.x < main.left() || at.x > main.right() {
            return None;
        }
        let foot = at.y >= split;
        let rows: Vec<_> = self
            .view
            .slots
            .iter()
            .filter(|(f, x, _)| *f == foot && *x != w)
            .map(|(_, _, r)| *r)
            .collect();
        let index = rows.iter().filter(|r| r.center().y < at.y).count();
        let y = rows
            .get(index)
            .map(|r| r.top())
            .or_else(|| rows.last().map(|r| r.bottom()))
            .unwrap_or(if foot { split } else { main.top() + 160. });
        Some((foot, index, y.min(main.bottom() - 2.)))
    }
    fn fold(&mut self, w: Widget) -> bool {
        self.view.open = (self.view.open != Some(w)).then_some(w);
        self.view.open.is_some()
    }
    fn widget(&mut self, ui: &mut Ui, w: Widget, foot: bool) {
        let ctx = ui.ctx().clone();
        let open = self.view.open == Some(w);
        match w {
            Widget::Screen => {
                let q = self.cfg.quick;
                let sub = match q {
                    _ if self.live_layout.connected().len() == 1 => "",
                    0 | 1 => self.live_layout.names[q].as_str(),
                    2 => tr("Оба экрана, два файла", "Both screens, two files"),
                    _ => tr("Оба экрана, 32:9", "Both screens, 32:9"),
                };
                if look::row(ui, w.icon(), look::INK, w.title(), sub, End::Fold(open)).clicked()
                    && self.fold(w)
                {
                    self.peek(&ctx);
                }
                if open {
                    self.screens(ui);
                }
            }
            Widget::Trim => {
                if look::row(
                    ui,
                    w.icon(),
                    look::INK,
                    w.title(),
                    "",
                    End::Icon(Icon::Chevron),
                )
                .clicked()
                {
                    if self.editor.open {
                        self.close_trim()
                    } else {
                        self.open_trim()
                    }
                }
            }
            Widget::Audio => self.sources(ui, open),
            Widget::Mic => {
                let on = self.cfg.sound.mic;
                if look::row(ui, w.icon(), look::INK, w.title(), "", End::Switch(on)).clicked() {
                    self.toggle_mic();
                }
            }
            Widget::Pause => {
                let on = !self.cfg.paused;
                let mut r = look::row(ui, w.icon(), look::INK, w.title(), "", End::Switch(on));
                if on {
                    r = r.on_hover_text(tr(
                        "Выключение очистит историю",
                        "Turning off clears the history",
                    ));
                }
                if r.clicked() {
                    self.pause();
                }
            }
            Widget::Load => self.load(ui, foot),
            Widget::Clips => self.recent(ui),
            Widget::Record => self.record_row(ui),
        }
    }
    fn screens(&mut self, ui: &mut Ui) {
        let left = PAD + 36.;
        let size = vec2((ui.available_width() - left - PAD - 4.) / 2., 80.);
        let connected = self.live_layout.connected();
        let pair = connected.len() > 1;
        let mut pick = None;
        ui.horizontal(|ui| {
            ui.add_space(left);
            for (n, i) in connected.into_iter().enumerate() {
                if n > 0 {
                    ui.add_space(4.);
                }
                let (rect, r) = ui.allocate_exact_size(size + vec2(0., 26.), Sense::click());
                let shot = Rect::from_min_size(rect.min, size);
                ui.painter().rect_filled(shot, 0, C::BLACK);
                let enabled = self.cfg.enabled[i];
                if let Some(t) = &self.thumbs[i] {
                    ui.painter().image(
                        t.id(),
                        shot,
                        Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                        C::WHITE,
                    );
                } else {
                    look::fit(
                        ui.painter(),
                        shot.center(),
                        Align2::CENTER_CENTER,
                        if !enabled {
                            tr("Выключен", "Off")
                        } else if self.watches[i].disconnected {
                            tr("Не подключён", "Disconnected")
                        } else {
                            tr("Нет кадра", "No frame")
                        },
                        look::font(13.),
                        look::dim(),
                        size.x - 8.,
                    );
                }
                let on = self.cfg.quick == i || self.cfg.quick >= 2 || !pair;
                if on || r.hovered() || r.has_focus() {
                    ui.painter().rect_stroke(
                        shot,
                        0,
                        Stroke::new(2., if on { look::accent() } else { look::INK }),
                        StrokeKind::Inside,
                    );
                }
                look::fit(
                    ui.painter(),
                    pos2(rect.left(), shot.bottom() + 5.),
                    Align2::LEFT_TOP,
                    &self.live_layout.names[i],
                    look::font(13.),
                    if on { look::INK } else { look::dim() },
                    size.x,
                );
                if r.clicked() && enabled {
                    pick = Some(i);
                }
            }
        });
        if pair {
            ui.horizontal(|ui| {
                ui.add_space(left);
                ui.add_enabled_ui(self.cfg.enabled == [true, true], |ui| {
                    for (i, name) in [(2, tr("Два файла", "Two files")), (3, "32:9")] {
                        if look::tab(ui, size.x, name, self.cfg.quick == i).clicked() {
                            pick = Some(i);
                        }
                    }
                });
            });
        }
        ui.add_space(12.);
        if let Some(i) = pick {
            self.cfg.quick = i;
            self.persist();
            if self.editor.open {
                self.select(i);
            }
        }
    }
    fn sources(&mut self, ui: &mut Ui, open: bool) {
        let w = Widget::Audio;
        let mode = self.cfg.sound.mode;
        let (active, levels) = match &self.engine {
            Some(e) => {
                let s = e.state.lock().unwrap();
                (s.active.clone(), s.levels.clone())
            }
            None => Default::default(),
        };
        let mut names = active;
        match mode {
            Mode::Auto => names.extend(self.cfg.sound.excluded.iter().cloned()),
            Mode::Selected => names.extend(self.cfg.sound.allowed.iter().cloned()),
            Mode::Simple => names.clear(),
        }
        names.remove(MIC_NAME);
        names.remove(SYSTEM_NAME);
        if look::row(ui, w.icon(), look::INK, w.title(), "", End::Fold(open)).clicked() {
            self.fold(w);
        }
        if !open {
            return;
        }
        let mut changed = false;
        for name in &names {
            let mut on = self.cfg.sound.records(name);
            let level = levels
                .get(name)
                .filter(|(at, _)| at.elapsed().as_millis() < 350 && on)
                .map_or(0., |(_, n)| (f32::from(*n) / 32768.).sqrt());
            ui.push_id(name, |ui| {
                if source(ui, PAD + 36., name.trim_end_matches(".exe"), level, &mut on) {
                    self.cfg.sound.set(name, on);
                    changed = true;
                }
            });
        }
        if names.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(PAD + 36.);
                ui.set_max_width(ui.available_width() - PAD);
                look::note(
                    ui,
                    if mode == Mode::Simple {
                        tr(
                            "Чтобы разделить приложения, выбери «Авто» в настройках звука.",
                            "Choose Auto in audio settings to separate apps.",
                        )
                    } else {
                        tr(
                            "Приложение появится здесь, когда включит звук.",
                            "An app appears here once it plays sound.",
                        )
                    },
                    look::dim(),
                );
            });
        }
        ui.add_space(12.);
        if changed {
            if let Some(e) = &self.engine {
                e.update(self.cfg.sound.clone());
            }
            self.persist();
        }
    }
    fn load(&mut self, ui: &mut Ui, foot: bool) {
        let s = self
            .monitor
            .as_ref()
            .map(|m| *m.latest.lock().unwrap())
            .unwrap_or_default();
        let percent = |v: Option<f64>| match v {
            Some(v) if v < 10. => format!("{v:.1}%"),
            Some(v) => format!("{v:.0}%"),
            None => "–".into(),
        };
        let ram = if s.processes == 0 {
            "–".into()
        } else if s.ram >= 1 << 30 {
            tr_format!("{:.1} ГБ", "{:.1} GB", s.ram as f64 / f64::from(1 << 30))
        } else {
            tr_format!("{} МБ", "{} MB", s.ram >> 20)
        };
        let cells = [
            ("CPU", percent(s.cpu)),
            ("GPU", percent(s.gpu)),
            ("ENC", percent(s.enc)),
            ("RAM", ram),
        ];
        let mut hint = tr(
            "Сколько ресурсов занимает Rewind. ENC: видеокодировщик.",
            "Resources used by Rewind. ENC is the video encoder.",
        )
        .to_owned();
        for (i, r) in self.rec.iter().enumerate() {
            let Some(r) = r else { continue };
            let s = *r.stats.lock().unwrap();
            if s.at.is_some_and(|t| t.elapsed().as_secs() < 3) {
                hint += &tr_format!(
                    "\n{}: {}, {:.0} FPS, {:.1} Мбит/с, пропущено кадров {}",
                    "\n{}: {}, {:.0} FPS, {:.1} Mbps, {} dropped frames",
                    self.live_layout.names[i],
                    r.route.backend.label(),
                    s.fps,
                    s.mbps,
                    s.drops
                );
            }
        }
        if !foot {
            let sub = cells.map(|(k, v)| format!("{k} {v}")).join("   ");
            look::row(
                ui,
                Icon::Load,
                look::INK,
                Widget::Load.title(),
                &sub,
                End::None,
            )
            .on_hover_text(&hint);
            return;
        }
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 52.), Sense::hover());
        let step = (rect.width() - PAD) / 4.;
        for (i, (key, value)) in cells.iter().enumerate() {
            let x = rect.left() + PAD + step * i as f32;
            let k = look::text(
                ui.painter(),
                pos2(x, rect.center().y),
                Align2::LEFT_CENTER,
                key,
                look::font(12.),
                look::dim(),
            );
            look::text(
                ui.painter(),
                pos2(k.right() + 5., rect.center().y),
                Align2::LEFT_CENTER,
                value,
                look::semibold(13.5),
                look::INK,
            );
        }
        r.on_hover_text(&hint);
    }
    fn recent(&mut self, ui: &mut Ui) {
        let folder = self.cfg.options.folder();
        let name = folder
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if look::row(
            ui,
            Icon::Clips,
            look::INK,
            Widget::Clips.title(),
            &if self.view.clips.is_empty() {
                tr("Пока ничего не сохранено", "Nothing saved yet").to_owned()
            } else {
                name
            },
            End::Icon(Icon::Out),
        )
        .on_hover_text(tr("Открыть папку", "Open folder"))
        .clicked()
        {
            let _ = std::fs::create_dir_all(&folder);
            self.launch(ui.ctx(), folder);
            return;
        }
        if self.view.clips.is_empty() {
            return;
        }
        let mut open = None;
        ui.horizontal(|ui| {
            ui.add_space(PAD);
            for (i, (path, seconds, image)) in self.view.clips.iter().enumerate() {
                if i > 0 {
                    ui.add_space(4.);
                }
                let (rect, r) = ui.allocate_exact_size(vec2(78., 52.), Sense::click());
                ui.painter().image(
                    image.id(),
                    rect,
                    Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                    C::WHITE,
                );
                let label = format!("{:02}:{:02}", seconds / 60, seconds % 60);
                let galley = ui
                    .painter()
                    .layout_no_wrap(label, look::font(12.), look::INK);
                ui.painter().rect_filled(
                    Rect::from_min_size(rect.min, galley.size() + vec2(10., 2.)),
                    0,
                    C::from_black_alpha(217),
                );
                ui.painter()
                    .galley(rect.min + vec2(5., 1.), galley, look::INK);
                if r.hovered() || r.has_focus() {
                    ui.painter().rect_stroke(
                        rect,
                        0,
                        Stroke::new(2., look::INK),
                        StrokeKind::Inside,
                    );
                }
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                if r.on_hover_text(name.unwrap_or_default()).clicked() {
                    open = Some(path.clone());
                }
            }
        });
        ui.add_space(14.);
        if let Some(path) = open {
            self.launch(ui.ctx(), path);
        }
    }
    /// Hand a file or folder to Windows and get out of its way.
    pub fn launch(&mut self, ctx: &egui::Context, path: std::path::PathBuf) {
        if path.extension().is_none() {
            let _ = std::fs::create_dir_all(&path);
        }
        let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
        if self.visible {
            self.toggle(ctx);
        }
    }
    /// Current picture of each display for the screen widget.
    pub fn peek(&mut self, ctx: &egui::Context) {
        self.view.peeked = Some(Instant::now());
        self.generation += 1;
        for i in 0..2 {
            let clip = self.clip(i).last(1);
            if clip.0.is_empty() {
                continue;
            }
            let (t, c, g) = (self.tx.clone(), ctx.clone(), self.generation);
            std::thread::spawn(move || {
                if let Ok(v) = crate::capture::preview(clip) {
                    crate::post(&c, &t, crate::Event::Thumb(g, i, v))
                }
            });
        }
    }
    /// Slow lookups for a panel that has just appeared.
    pub fn refresh(&mut self, ctx: &egui::Context) {
        let folder = self.cfg.options.folder();
        let strip = self.cfg.panel.has(Widget::Clips);
        let (t, c) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            if let Some(free) = crate::publication::free_space(&folder) {
                crate::post(&c, &t, crate::Event::Space(free));
            }
            if strip {
                crate::post(&c, &t, crate::Event::Clips(crate::clips::latest(&folder)));
            }
        });
    }
    pub fn focus_lost(&mut self, ctx: &egui::Context) {
        // Another window is in front. A transparent full-screen window must not eat its clicks.
        if self.visible && self.view.closing.is_none() {
            self.close(ctx, true);
        }
    }
    pub fn remember_game(&mut self) {
        if let Some(name) = game::foreground() {
            self.game = Some(name);
        } else if self.game.is_none() {
            self.game = Some(game::desktop());
        }
    }
    pub fn open_trim(&mut self) {
        self.view.edit = false;
        self.freeze();
        self.edit();
    }
    pub fn close_trim(&mut self) {
        if self.editor.open {
            let muted = self.editor.muted;
            self.clear();
            self.editor.muted = muted;
        }
    }
    pub fn focus(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(V::Focus);
    }
}
/// Name, level and switch of one audio source. True when toggled.
pub fn source(ui: &mut Ui, indent: f32, name: &str, level: f32, on: &mut bool) -> bool {
    let width = ui.available_width();
    let (rect, r) = ui.allocate_exact_size(vec2(width, 44.), Sense::hover());
    let c = rect.center().y;
    let x = rect.left() + indent;
    let label = ((width - indent) * 0.36).max(76.);
    look::fit(
        ui.painter(),
        pos2(x, c),
        Align2::LEFT_CENTER,
        name,
        look::font(15.),
        look::INK,
        label - 8.,
    );
    let end = rect.right() - PAD - 48.;
    look::meter(
        ui.painter(),
        Rect::from_min_max(pos2(x + label, c - 1.5), pos2(end, c + 1.5)),
        level,
    );
    let mut child = ui.new_child(UiBuilder::new().max_rect(Rect::from_min_max(
        pos2(rect.right() - PAD - 41., rect.top()),
        rect.max,
    )));
    r.on_hover_text(name);
    look::switch(&mut child, on).changed()
}
#[test]
fn widgets_move_between_zones() {
    use Widget::*;
    let mut d = Design::default();
    d.step(Clips, true);
    assert_eq!((d.list.len(), &d.foot[..]), (4, &[Clips, Load][..]));
    d.step(Clips, false);
    assert_eq!(d, Design::default());
    d.place(Mic, true, 9);
    assert_eq!(d.foot, [Load, Mic]);
    d.place(Screen, false, 1);
    assert_eq!(d.list, [Trim, Screen, Audio, Clips]);
    let own = d.clone();
    d.repair();
    assert_eq!(d, own);
    for list in [
        vec![Screen, Trim, Audio, Mic],
        vec![Screen, Trim, Audio, Mic, Pause],
    ] {
        let mut old = Design {
            list,
            ..Default::default()
        };
        old.repair();
        assert_eq!(old, Design::default());
    }
    d.remove(Load);
    assert!(!d.has(Load) && d.has(Mic));
    let mut broken: Design =
        serde_json::from_str(r#"{"clear":200,"list":["Mic","Mic"],"foot":["Mic","Load"]}"#)
            .unwrap();
    broken.repair();
    assert_eq!(
        (broken.clear, broken.list, broken.foot),
        (100, vec![Mic], vec![Load])
    );
    assert_eq!(duration(90), "1 мин 30 с");
}
