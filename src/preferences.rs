//! Settings in the middle of the overlay. Everything applies at once, except
//! recording parameters, which restart capture and therefore ask first.
use crate::{
    App, OverlayCapture, Settings,
    apply::Action,
    audio::Mode,
    buffer::Codec,
    compat::Report,
    encoder::{self, Backend},
    language::tr,
    look::{self, End, Icon, PAD, ROW},
    options::{self, Stamp},
    panel::{Design, bar, duration},
};
use eframe::egui::{
    self, Align, Align2, Color32 as C, Key, Layout, Rect, Sense, Ui, UiBuilder, pos2, vec2,
};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
type Devices = Vec<(String, String)>;
type Probe = (bool, Backend, Codec, bool);

#[derive(Default)]
struct Support([[[Option<bool>; 3]; 3]; 2]);
impl Support {
    fn codecs(&self, cbr: bool, backend: Option<Backend>) -> [Option<bool>; 3] {
        let table = &self.0[cbr as usize];
        if let Some(b) = backend {
            return table[b as usize];
        }
        std::array::from_fn(|i| {
            if table.iter().any(|r| r[i] == Some(true)) {
                Some(true)
            } else if table.iter().any(|r| r[i].is_none()) {
                None
            } else {
                Some(false)
            }
        })
    }
}
pub struct Prefs {
    pub draft: Settings,
    pub page: usize,
    pub capture: Option<Action>,
    // The last draft that could not be applied, so it is not retried every frame.
    refused: Option<Settings>,
    error: String,
    confirm: bool,
    mics: Devices,
    inputs: Option<mpsc::Receiver<Option<Devices>>>,
    report: Option<Report>,
    pending: Option<mpsc::Receiver<Report>>,
    support: Support,
    probes: Option<mpsc::Receiver<Probe>>,
}
fn pages() -> [(&'static str, Icon); 6] {
    [
        (tr("Запись", "Recording"), Icon::Screen),
        (tr("Звук", "Audio"), Icon::Audio),
        (tr("Сохранение", "Saving"), Icon::Save),
        (tr("Клавиши", "Shortcuts"), Icon::Key),
        (tr("Панель", "Panel"), Icon::Pen),
        (tr("Общие", "General"), Icon::Gear),
    ]
}
/// A settings row: title and hint on the left, controls on the right.
fn op(ui: &mut Ui, title: &str, sub: &str, controls: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
    let mut right = ui.new_child(
        UiBuilder::new()
            .id_salt(title)
            .max_rect(rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    controls(&mut right);
    let width = right.min_rect().left() - rect.left() - 16.;
    let (x, c) = (rect.left(), rect.center().y);
    let p = ui.painter();
    if sub.is_empty() {
        look::fit(
            p,
            pos2(x, c),
            Align2::LEFT_CENTER,
            title,
            look::font(15.),
            look::INK,
            width,
        );
    } else {
        look::fit(
            p,
            pos2(x, c - 1.),
            Align2::LEFT_BOTTOM,
            title,
            look::font(15.),
            look::INK,
            width,
        );
        look::fit(
            p,
            pos2(x, c + 1.),
            Align2::LEFT_TOP,
            sub,
            look::font(13.),
            look::dim(),
            width,
        );
    }
    p.rect_filled(
        Rect::from_min_size(pos2(x, rect.bottom() - 1.), vec2(rect.width(), 1.)),
        0,
        look::line(),
    );
}
fn choose<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, items: &[(T, &str)]) {
    let labels: Vec<_> = items.iter().map(|(v, s)| (*s, v == value)).collect();
    if let Some(i) = look::tabs(ui, &labels) {
        *value = items[i].0;
    }
}
fn pick_folder(hwnd: isize) -> windows::core::Result<String> {
    use windows::Win32::{Foundation::HWND, System::Com::*, UI::Shell::*};
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe { CoUninitialize() }
            }
        }
        let _com = Guard;
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_PICKFOLDERS
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_DONTADDTORECENT,
        )?;
        dialog.Show(Some(HWND(hwnd as _)))?;
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let result = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(result?)
    }
}
/// Modifiers arrive as keys of their own, often in the same frame as the real one.
fn is_modifier(key: Key) -> bool {
    ["Control", "Alt", "Shift", "Super", "Meta"]
        .iter()
        .any(|m| key.name().starts_with(m))
}
/// Text understood by the shortcut parser, or None while only modifiers are down.
fn combination(key: Key, m: egui::Modifiers) -> Option<String> {
    let name = match key {
        Key::Backslash => "\\",
        Key::Minus => "-",
        Key::Equals => "=",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Semicolon => ";",
        Key::Slash => "/",
        Key::Backtick => "`",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        other => other.name(),
    };
    let function = name.len() > 1 && name.starts_with('F') && name[1..].parse::<u8>().is_ok();
    // A bare letter would stop working in every other program.
    if !function && !(m.ctrl || m.alt) {
        return None;
    }
    let mut s = String::new();
    for (on, part) in [(m.ctrl, "Ctrl+"), (m.alt, "Alt+"), (m.shift, "Shift+")] {
        if on {
            s += part;
        }
    }
    s += name;
    s.parse::<global_hotkey::hotkey::HotKey>().ok().map(|_| s)
}
impl Prefs {
    fn new(cfg: Settings) -> Self {
        Self {
            draft: cfg,
            page: 0,
            capture: None,
            refused: None,
            error: String::new(),
            confirm: false,
            mics: vec![],
            inputs: None,
            report: None,
            pending: None,
            support: Support::default(),
            probes: None,
        }
    }
    fn probe(&mut self, ctx: &egui::Context) {
        if self.probes.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.probes = Some(rx);
        let wake = ctx.clone();
        let first = self.draft.options.cbr;
        thread::spawn(move || {
            let devices = encoder::adapters();
            let unknown = devices.iter().all(Option::is_none);
            for cbr in [first, !first] {
                for backend in Backend::ALL {
                    for codec in Codec::ALL {
                        let ok = (unknown || devices.contains(&Some(backend)))
                            && crate::capture::available(backend, codec, cbr.then_some(12));
                        if tx.send((cbr, backend, codec, ok)).is_err() {
                            return;
                        }
                        wake.request_repaint();
                    }
                }
            }
        });
    }
    fn list_mics(&mut self, ctx: &egui::Context) {
        if self.inputs.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.inputs = Some(rx);
        let wake = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(crate::wasapi::microphones().ok());
            wake.request_repaint();
        });
    }
    fn diagnose(&mut self, ctx: &egui::Context) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let wake = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(Report::check());
            wake.request_repaint();
        });
    }
    fn poll(&mut self) {
        for (cbr, backend, codec, ok) in self.probes.iter().flat_map(|p| p.try_iter()) {
            self.support.0[cbr as usize][backend as usize][codec as usize] = Some(ok);
        }
        if let Some(result) = self.inputs.as_ref().and_then(|r| r.try_recv().ok()) {
            self.inputs = None;
            self.mics = result.unwrap_or_default();
        }
        if let Some(report) = self.pending.as_ref().and_then(|r| r.try_recv().ok()) {
            self.pending = None;
            self.report = Some(report);
        }
    }
    fn encoder_ready(&self, live: &Settings) -> bool {
        let (a, b) = (&self.draft.options, &live.options);
        (a.codec, a.backend, a.cbr) == (b.codec, b.backend, b.cbr)
            || self.support.codecs(a.cbr, a.backend)[a.codec as usize] == Some(true)
    }
    fn recording(&mut self, ui: &mut Ui, screens: &crate::display::Layout) {
        let support = self
            .support
            .codecs(self.draft.options.cbr, self.draft.options.backend);
        let cfg = &mut self.draft;
        let mut connected = screens.connected();
        // The primary display comes first here, whatever side it stands on.
        connected.sort_by_key(|i| *i != screens.primary);
        for &i in &connected {
            let name = if connected.len() == 1 {
                tr("Экран", "Screen")
            } else {
                &screens.names[i]
            };
            op(ui, name, &screens.description(i), |ui| {
                ui.push_id(i, |ui| {
                    look::switch(ui, &mut cfg.enabled[i]);
                    ui.add_space(8.);
                    ui.add_enabled_ui(cfg.enabled[i], |ui| {
                        choose(ui, &mut cfg.fps[i], &[(30, "30 FPS"), (60, "60 FPS")]);
                    });
                });
            });
        }
        // The save key needs a display that is being recorded.
        if let Some(first) = cfg.enabled.iter().position(|on| *on)
            && (cfg.quick >= 2 && cfg.enabled.contains(&false)
                || cfg.quick < 2 && !cfg.enabled[cfg.quick])
        {
            cfg.quick = first;
        }
        if screens.modes.iter().flatten().any(|m| m.hdr == Some(true)) {
            ui.add_space(10.);
            look::note(
                ui,
                tr(
                    "Экран в режиме HDR. Rewind записывает SDR, цвета могут отличаться.",
                    "HDR display. Rewind records SDR, colors may differ.",
                ),
                look::WARN,
            );
            ui.add_space(10.);
        }
        op(ui, tr("Режим", "Mode"), "", |ui| {
            choose(
                ui,
                &mut cfg.options.cbr,
                &[
                    (false, tr("Постоянное качество", "Constant quality")),
                    (true, tr("Постоянный битрейт", "Constant bitrate")),
                ],
            );
        });
        if cfg.options.cbr {
            for i in connected {
                if !cfg.enabled[i] {
                    continue;
                }
                op(
                    ui,
                    &screens.names[i],
                    tr("Битрейт видео", "Video bitrate"),
                    |ui| {
                        ui.add_space(4.);
                        let mut rate = cfg.options.mbps[i] as f32;
                        ui.add_sized(
                            [76., 20.],
                            egui::Label::new(tr_format!(
                                "{} Мбит/с",
                                "{} Mbps",
                                cfg.options.mbps[i]
                            )),
                        );
                        ui.push_id(i, |ui| {
                            if look::slider(ui, 220., &mut rate, 2.0..=100.).changed() {
                                cfg.options.mbps[i] = rate as u32;
                            }
                        });
                    },
                );
            }
        } else {
            op(
                ui,
                tr("Качество", "Quality"),
                tr(
                    "Чем выше, тем больше памяти занимает история",
                    "Higher quality needs more memory",
                ),
                |ui| {
                    choose(
                        ui,
                        &mut cfg.qp,
                        &[
                            (28, tr("Эконом", "Small")),
                            (21, tr("Баланс", "Balanced")),
                            (17, tr("Высокое", "High")),
                        ],
                    );
                },
            );
        }
        let codec = if support.contains(&None) {
            tr("Проверяю видеокарту…", "Checking the GPU…")
        } else if support[cfg.options.codec as usize] == Some(false) {
            tr(
                "Этот кодек сейчас недоступен",
                "This codec is unavailable now",
            )
        } else {
            tr("Доступные на твоей видеокарте", "Available on your GPU")
        };
        op(ui, tr("Кодек", "Codec"), codec, |ui| {
            let mut pick = None;
            // Laid out right to left, so the last codec comes first.
            for codec in Codec::ALL.into_iter().rev() {
                ui.add_enabled_ui(support[codec as usize] == Some(true), |ui| {
                    if look::tab(ui, 66., codec.label(), cfg.options.codec == codec).clicked() {
                        pick = Some(codec);
                    }
                });
            }
            if let Some(c) = pick {
                cfg.options.codec = c;
            }
        });
        let auto = tr("Авто", "Auto");
        op(ui, tr("Кодировщик", "Encoder"), "", |ui| {
            egui::ComboBox::from_id_salt("encoder")
                .width(190.)
                .selected_text(cfg.options.backend.map_or(auto, Backend::label))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut cfg.options.backend, None, auto);
                    for b in Backend::ALL {
                        let known = self.support.codecs(cfg.options.cbr, Some(b));
                        ui.add_enabled_ui(known.contains(&Some(true)), |ui| {
                            ui.selectable_value(&mut cfg.options.backend, Some(b), b.label());
                        });
                    }
                });
        });
        op(
            ui,
            tr("Длина истории", "History length"),
            "",
            |ui| {
                let names = [30, 60, 300, 600, 1200].map(|n| (n, duration(n)));
                let items: Vec<_> = names.iter().map(|(n, s)| (*n, s.as_str())).collect();
                choose(ui, &mut cfg.options.seconds, &items);
            },
        );
        op(
            ui,
            tr("Лимит памяти", "Memory limit"),
            tr(
                "На все экраны и звук вместе",
                "For all screens and audio together",
            ),
            |ui| {
                let names = [2, 4, 8, 16].map(|n| (n * 1024, tr_format!("{} ГБ", "{} GB", n)));
                let items: Vec<_> = names.iter().map(|(n, s)| (*n, s.as_str())).collect();
                choose(ui, &mut cfg.memory_mib, &items);
            },
        );
        op(
            ui,
            tr("Запись с запасом", "Record with a head start"),
            &tr_format!(
                "Добавит в начало последние {} из откатов",
                "Begins with the last {} of the history",
                duration(cfg.options.last)
            ),
            |ui| {
                look::switch(ui, &mut cfg.options.record_before);
            },
        );
        if cfg.options.cbr {
            let rate: u32 = (0..2)
                .filter(|i| cfg.enabled[*i])
                .map(|i| cfg.options.mbps[i])
                .sum();
            let need = rate as usize * cfg.options.seconds * 125_000 / 1_048_576;
            if need > cfg.memory_mib {
                ui.add_space(10.);
                look::note(
                    ui,
                    &tr_format!(
                        "Для такой истории нужно около {} МБ. Она получится короче.",
                        "This history needs about {} MB. It will be shorter.",
                        need
                    ),
                    look::WARN,
                );
            }
        }
    }
    fn audio(&mut self, ui: &mut Ui) {
        let sound = &mut self.draft.sound;
        op(
            ui,
            tr("Микрофон", "Microphone"),
            tr(
                "Если выбранный отключён, другой не включится",
                "Another one is never used instead",
            ),
            |ui| {
                look::switch(ui, &mut sound.mic);
                ui.add_space(10.);
                let default = tr("По умолчанию в Windows", "Windows default");
                let title = if sound.mic_id.is_empty() {
                    default
                } else if self.inputs.is_some() {
                    tr("Ищу микрофоны…", "Looking for microphones…")
                } else {
                    self.mics
                        .iter()
                        .find(|(k, _)| *k == sound.mic_id)
                        .map_or(tr("Отключён", "Disconnected"), |(_, n)| n)
                };
                egui::ComboBox::from_id_salt("input")
                    .width(250.)
                    .truncate()
                    .selected_text(title)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut sound.mic_id, String::new(), default);
                        for (key, name) in &self.mics {
                            ui.selectable_value(&mut sound.mic_id, key.clone(), name);
                        }
                    });
            },
        );
        op(
            ui,
            tr("Звук приложений", "App audio"),
            match sound.mode {
                Mode::Auto => tr(
                    "Всё, кроме исключений на панели",
                    "Everything not turned off",
                ),
                Mode::Selected => tr("Только включённые на панели", "Only apps turned on"),
                Mode::Simple => tr("Весь звук одной дорожкой", "All audio as one track"),
            },
            |ui| {
                choose(
                    ui,
                    &mut sound.mode,
                    &[
                        (Mode::Auto, tr("Авто", "Auto")),
                        (Mode::Selected, tr("Выборочно", "Selected")),
                        (Mode::Simple, tr("Система", "System")),
                    ],
                );
            },
        );
        if sound.mode != Mode::Simple
            && self
                .report
                .as_ref()
                .is_some_and(|r| r.loopback_error.is_some())
        {
            ui.add_space(10.);
            look::note(
                ui,
                tr(
                    "Windows не даёт записать приложения отдельно. Работает только режим «Система».",
                    "Windows does not allow separate app capture. Only System mode works.",
                ),
                look::WARN,
            );
            ui.add_space(10.);
        }
        op(
            ui,
            tr("Общий микс", "Full mix"),
            tr("Одна дорожка со всем звуком", "One track with everything"),
            |ui| {
                look::switch(ui, &mut sound.mix);
            },
        );
        op(
            ui,
            tr("Отдельные дорожки", "Separate tracks"),
            tr("Удобно для монтажа", "Useful for editing"),
            |ui| {
                look::switch(ui, &mut sound.stems);
            },
        );
        if !sound.mix && !sound.stems {
            ui.add_space(10.);
            look::note(
                ui,
                tr("Клипы сохранятся без звука.", "Clips will be silent."),
                look::WARN,
            );
        }
    }
    /// True when the folder button was pressed. The dialog needs the whole app.
    fn files(&mut self, ui: &mut Ui, game: &str) -> bool {
        let o = &mut self.draft.options;
        let mut browse = false;
        op(
            ui,
            tr("Папка клипов", "Clip folder"),
            &o.folder().display().to_string(),
            |ui| {
                browse = look::button(ui, tr("Выбрать", "Browse"), false).clicked();
            },
        );
        op(
            ui,
            tr("Папка для каждой игры", "A folder for each game"),
            tr(
                "Клипы разложатся по играм и программам",
                "Clips are sorted by game or program",
            ),
            |ui| {
                look::switch(ui, &mut o.by_game);
            },
        );
        ui.add_space(16.);
        ui.label(tr("Имя файла", "File name"));
        ui.add_space(8.);
        let field = ui.add(
            egui::TextEdit::singleline(&mut o.template)
                .desired_width(f32::INFINITY)
                .margin(vec2(12., 11.)),
        );
        if field.has_focus() {
            ui.painter().rect_stroke(
                field.rect,
                0,
                egui::Stroke::new(2., look::accent()),
                egui::StrokeKind::Inside,
            );
        }
        ui.add_space(4.);
        ui.horizontal(|ui| {
            for (tag, name) in [
                ("{game}", tr("+ Игра", "+ Game")),
                ("{date}", tr("+ Дата", "+ Date")),
                ("{time}", tr("+ Время", "+ Time")),
                ("{screen}", tr("+ Экран", "+ Screen")),
            ] {
                let used = o.template.contains(tag);
                ui.add_enabled_ui(!used, |ui| {
                    if look::tab(ui, 88., name, false).clicked() {
                        if !o.template.is_empty() && !o.template.ends_with([' ', '-', '_']) {
                            o.template.push(' ');
                        }
                        o.template.push_str(tag);
                    }
                });
            }
            ui.add_enabled_ui(o.template != options::TEMPLATE, |ui| {
                if look::tab(ui, 122., tr("Сбросить", "Default"), false).clicked() {
                    o.template = options::TEMPLATE.into();
                }
            });
        });
        ui.add_space(4.);
        let stamp = Stamp::now(game.to_owned());
        match o.filename(&stamp, "1", 0) {
            Ok(name) => {
                let folder = o.target(&stamp);
                let folder = folder
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                look::note(
                    ui,
                    &tr_format!(
                        "Получится: {folder} \\ {name}",
                        "Result: {folder} \\ {name}"
                    ),
                    look::dim(),
                );
            }
            Err(e) => look::note(ui, &e, look::WARN),
        }
        ui.add_space(16.);
        look::hline(ui, ui.min_rect().bottom());
        op(
            ui,
            tr("Уведомления поверх игры", "Notices over the game"),
            tr(
                "Клип сохранён, откаты, микрофон",
                "Clip saved, replays, microphone",
            ),
            |ui| {
                look::switch(ui, &mut o.notify);
            },
        );
        op(
            ui,
            tr("Звук при сохранении", "Sound when saved"),
            "",
            |ui| {
                look::switch(ui, &mut o.chime);
            },
        );
        browse
    }
    fn shortcuts(&mut self, ui: &mut Ui) -> Option<Action> {
        let mut start = None;
        use Action::*;
        let groups: [(&str, &[Action]); 3] = [
            (
                tr("Сохранение", "Saving"),
                &[Save, SaveShort, SaveMinute, SaveAll],
            ),
            (tr("Запись", "Recording"), &[Record, Screen, Mic, Pause]),
            (tr("Окна", "Windows"), &[Menu, Trim, Settings, Folder]),
        ];
        let rows = groups.iter().flat_map(|(title, list)| {
            list.iter()
                .enumerate()
                .map(move |(i, a)| (*a, (i == 0).then_some(*title)))
        });
        for (slot, heading) in rows {
            let name = slot.name();
            if let Some(title) = heading {
                ui.add_space(18.);
                look::note(ui, title, look::dim());
                ui.add_space(2.);
            }
            let waiting = self.capture == Some(slot);
            let label = if waiting {
                tr("Нажми клавиши…", "Press keys…").to_owned()
            } else if self.draft.key(slot).trim().is_empty() {
                tr("Не назначено", "Not set").into()
            } else {
                self.draft.key(slot).trim().replace('+', " + ")
            };
            op(ui, name, "", |ui| {
                ui.push_id(name, |ui| {
                    let (rect, r) = ui.allocate_exact_size(vec2(190., 40.), Sense::click());
                    ui.painter().rect_filled(rect, 0, look::FIELD);
                    look::feedback(ui, rect, &r);
                    if waiting {
                        ui.painter().rect_stroke(
                            rect,
                            0,
                            egui::Stroke::new(2., look::accent()),
                            egui::StrokeKind::Inside,
                        );
                    }
                    look::fit(
                        ui.painter(),
                        rect.center(),
                        Align2::CENTER_CENTER,
                        &label,
                        look::font(15.),
                        if waiting { look::accent() } else { look::INK },
                        178.,
                    );
                    if r.clicked() {
                        start = Some(slot);
                    }
                });
            });
        }
        ui.add_space(14.);
        look::note(
            ui,
            tr(
                "Нажми на поле, затем на клавиши. Esc отменяет, Backspace убирает сочетание.",
                "Click a field, then press the keys. Esc cancels, Backspace clears.",
            ),
            look::dim(),
        );
        start
    }
    /// True when the widget editor should open.
    fn panel(&mut self, ui: &mut Ui, shot: Option<&egui::TextureHandle>) -> bool {
        let d = &mut self.draft.panel;
        ui.add_space(16.);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 214.), Sense::hover());
        preview(ui, rect, d, shot);
        ui.add_space(4.);
        op(
            ui,
            tr("Прозрачность", "Transparency"),
            tr(
                "0% сплошная, 100% только текст",
                "0% is solid, 100% is text only",
            ),
            |ui| {
                ui.add_sized([48., 20.], egui::Label::new(format!("{}%", d.clear)));
                let mut v = f32::from(d.clear);
                if look::slider(ui, 240., &mut v, 0.0..=100.).changed() {
                    d.clear = v as u8;
                }
            },
        );
        op(ui, tr("Цвет", "Color"), "", |ui| {
            colors(ui, &mut d.accent)
        });
        op(
            ui,
            tr("Сторона экрана", "Screen side"),
            "",
            |ui| {
                choose(
                    ui,
                    &mut d.right,
                    &[(false, tr("Слева", "Left")), (true, tr("Справа", "Right"))],
                );
            },
        );
        let mut edit = false;
        op(
            ui,
            tr("Виджеты", "Widgets"),
            tr(
                "Порядок и закрепление внизу",
                "Order and pinning to the bottom",
            ),
            |ui| {
                if look::button(ui, tr("Изменить", "Edit"), false).clicked() {
                    edit = true;
                }
                let base = Design::default();
                if d.list != base.list || d.foot != base.foot {
                    ui.add_space(8.);
                    if look::button(ui, tr("Сбросить", "Default"), false).clicked() {
                        d.list = base.list;
                        d.foot = base.foot;
                    }
                }
            },
        );
        edit
    }
}
/// Ready colours and a free choice, laid out right to left.
fn colors(ui: &mut Ui, value: &mut [u8; 3]) {
    const READY: [[u8; 3]; 8] = [
        look::VIOLET,
        look::BLUE,
        [72, 207, 173],
        [126, 211, 90],
        [255, 200, 70],
        [255, 145, 77],
        [255, 107, 107],
        [255, 130, 190],
    ];
    let mut own = *value;
    ui.scope(|ui| {
        ui.spacing_mut().interact_size = vec2(44., 28.);
        if ui
            .color_edit_button_srgb(&mut own)
            .on_hover_text(tr("Свой цвет", "Custom color"))
            .changed()
        {
            *value = own;
        }
    });
    ui.add_space(14.);
    for c in READY.into_iter().rev() {
        let (rect, r) = ui.allocate_exact_size(vec2(36., 44.), Sense::click());
        let chip = Rect::from_center_size(rect.center(), vec2(24., 24.));
        ui.painter()
            .rect_filled(chip, 0, C::from_rgb(c[0], c[1], c[2]));
        if *value == c || r.hovered() || r.has_focus() {
            ui.painter().rect_stroke(
                chip.expand(4.),
                0,
                egui::Stroke::new(2., if *value == c { look::INK } else { look::dim() }),
                egui::StrokeKind::Inside,
            );
        }
        if r.clicked() {
            *value = c;
        }
    }
}
/// A small copy of the panel over the current picture of the screen.
fn preview(ui: &Ui, rect: Rect, d: &Design, shot: Option<&egui::TextureHandle>) {
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    if let Some(t) = shot {
        let height = rect.width() * 9. / 16.;
        p.image(
            t.id(),
            Rect::from_center_size(rect.center(), vec2(rect.width(), height)),
            Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
            C::WHITE,
        );
    } else {
        // No frame yet, or replays are off.
        p.rect_filled(rect, 0, look::TRACK);
        let free = pos2(
            rect.center().x + if d.right { -125. } else { 125. },
            rect.center().y,
        );
        look::logo(&p, free, 84., C::from_white_alpha(40));
    }
    look::set_clear(d.clear);
    let mut side = rect;
    side.set_width(250.);
    if d.right {
        side = side.translate(vec2(rect.width() - 250., 0.));
    }
    p.rect_filled(side, 0, look::surface(look::SOLID, 0.));
    let head = Rect::from_min_size(side.min, vec2(250., 42.));
    p.rect_filled(head, 0, C::from_white_alpha(10));
    let mark = pos2(head.left() + PAD + 10., head.center().y);
    look::logo(&p, mark, 24., look::accent());
    look::text(
        &p,
        pos2(head.left() + PAD + 36., head.center().y),
        Align2::LEFT_CENTER,
        "Rewind",
        look::semibold(15.),
        look::INK,
    );
    for (i, (icon, title, sub)) in [
        (Icon::Save, tr("Сохранить откат", "Save replay"), ""),
        (
            Icon::Screen,
            tr("Экран", "Screen"),
            tr("Основной", "Primary"),
        ),
        (Icon::Mic, tr("Микрофон", "Microphone"), ""),
    ]
    .into_iter()
    .enumerate()
    {
        look::row_text(
            &p,
            Rect::from_min_size(
                pos2(side.left(), head.bottom() + 56. * i as f32),
                vec2(250., 56.),
            ),
            icon,
            if i == 0 { look::accent() } else { look::INK },
            title,
            sub,
            PAD,
        );
    }
    look::set_clear(0);
}
impl App {
    pub fn open_settings(&mut self) {
        if self.prefs.is_none() {
            self.editor.pause();
            self.prefs = Some(Prefs::new(self.cfg.clone()));
        }
    }
    pub fn close_settings(&mut self) {
        if self.prefs.take().is_some_and(|p| p.capture.is_some()) {
            self.bind();
        }
    }
    pub fn settings(&mut self, ui: &mut Ui, full: Rect) {
        let Some(mut p) = self.prefs.take() else {
            return;
        };
        let ctx = ui.ctx().clone();
        p.poll();
        let size = vec2(full.width().min(880.), full.height().min(620.));
        let rect = Rect::from_center_size(full.center(), size);
        ui.painter().rect_filled(rect, 0, look::SOLID);
        ui.interact(rect, ui.scope_id().with("settings-back"), Sense::click());
        let mut ui = ui.new_child(
            UiBuilder::new()
                .id_salt("settings")
                .max_rect(rect)
                .layout(Layout::top_down(Align::Min)),
        );
        ui.set_clip_rect(rect);
        let mut right = bar(&mut ui, tr("Настройки", "Settings"), "");
        let mut close = look::icon_button(&mut right, Icon::Close, false, "").clicked();
        let body = Rect::from_min_max(pos2(rect.left(), ui.min_rect().bottom()), rect.max);
        let nav = Rect::from_min_size(body.min, vec2(196., body.height()));
        ui.painter().rect_filled(nav, 0, look::RAISE);
        let mut side = ui.new_child(UiBuilder::new().id_salt("nav").max_rect(nav));
        side.add_space(8.);
        for (n, (name, icon)) in pages().into_iter().enumerate() {
            let (r, hit) = side.allocate_exact_size(vec2(nav.width(), 44.), Sense::click());
            let on = p.page == n;
            if on {
                side.painter().rect_filled(r, 0, look::hover());
            }
            look::feedback(&side, r, &hit);
            look::icon(
                side.painter(),
                pos2(r.left() + 28., r.center().y),
                20.,
                icon,
                if on { look::accent() } else { look::dim() },
            );
            look::text(
                side.painter(),
                pos2(r.left() + 52., r.center().y),
                Align2::LEFT_CENTER,
                name,
                look::font(15.),
                if on { look::INK } else { look::dim() },
            );
            if hit.clicked() && !on {
                p.page = n;
                p.confirm = false;
                if p.capture.take().is_some() {
                    self.bind();
                }
            }
        }
        look::text(
            side.painter(),
            pos2(nav.left() + PAD, nav.bottom() - 16.),
            Align2::LEFT_BOTTOM,
            &if crate::profile::portable_dir().is_some() {
                format!("Rewind {} Portable", env!("CARGO_PKG_VERSION"))
            } else {
                format!("Rewind {}", env!("CARGO_PKG_VERSION"))
            },
            look::font(13.),
            look::dim(),
        );
        // Start slow checks only for the page that shows them.
        if self.smoke.is_none() {
            match p.page {
                0 => p.probe(&ctx),
                1 if p.mics.is_empty() && p.report.is_none() => {
                    p.list_mics(&ctx);
                    p.diagnose(&ctx);
                }
                _ => {}
            }
        }
        let video = p.draft.changes_video(&self.cfg);
        let foot = if video || !p.error.is_empty() {
            64.
        } else {
            0.
        };
        let page = Rect::from_min_max(
            pos2(nav.right() + 24., body.top()),
            pos2(body.right() - 8., body.bottom() - foot),
        );
        let mut inner = ui.new_child(UiBuilder::new().id_salt("page").max_rect(page));
        inner.set_clip_rect(page);
        let mut browse = false;
        let mut capture = None;
        let mut widgets = false;
        egui::ScrollArea::vertical()
            .id_salt(p.page)
            .auto_shrink([false, false])
            .show(&mut inner, |ui| {
                ui.set_max_width(page.width() - 16.);
                match p.page {
                    0 => p.recording(ui, &self.live_layout),
                    1 => p.audio(ui),
                    2 => {
                        browse =
                            p.files(ui, &self.game.clone().unwrap_or_else(crate::game::desktop))
                    }
                    3 => capture = p.shortcuts(ui),
                    4 => {
                        // However the page was reached, a picture belongs here.
                        let asked = self.view.peeked;
                        if self.thumbs.iter().all(Option::is_none)
                            && asked.is_none_or(|t| t.elapsed() > Duration::from_secs(3))
                        {
                            self.peek(&ctx);
                        }
                        let i = self.cfg.quick.min(1);
                        let shot = self.thumbs[i].as_ref().or(self.thumbs[1 - i].as_ref());
                        widgets = p.panel(ui, shot);
                    }
                    _ => self.general(ui, &mut p),
                }
                ui.add_space(20.);
            });
        if foot > 0. {
            let r = Rect::from_min_max(pos2(nav.right(), body.bottom() - foot), body.max);
            ui.painter().rect_filled(r, 0, look::RAISE);
            let mut row = ui.new_child(
                UiBuilder::new()
                    .id_salt("confirm")
                    .max_rect(r.shrink2(vec2(24., 6.)))
                    .layout(Layout::right_to_left(Align::Center)),
            );
            let mut width = r.width() - 48.;
            if video {
                let ready = p.encoder_ready(&self.cfg) && self.record.is_none();
                row.add_enabled_ui(ready, |ui| {
                    if look::button(ui, tr("Применить", "Apply"), true).clicked() {
                        match self.apply(p.draft.clone()) {
                            Ok(()) => p.error.clear(),
                            Err(e) => p.error = e,
                        }
                    }
                });
                row.add_space(8.);
                if look::button(&mut row, tr("Отмена", "Cancel"), false).clicked() {
                    p.draft.keep_video(&self.cfg);
                    p.error.clear();
                }
                width -= 260.;
            }
            let text = if video && self.record.is_some() {
                tr("Сначала останови запись", "Stop the recording first")
            } else if p.error.is_empty() {
                tr(
                    "Запись перезапустится, история очистится",
                    "Recording restarts and history is cleared",
                )
            } else {
                &p.error
            };
            look::fit(
                ui.painter(),
                pos2(r.left() + 24., r.center().y),
                Align2::LEFT_CENTER,
                text,
                look::font(13.),
                look::WARN,
                width,
            );
        }
        if browse {
            // The system dialog takes focus from the overlay for a while.
            let chosen = pick_folder(self.hwnd);
            self.grace = Some(Instant::now() + Duration::from_secs(2));
            self.focus(&ctx);
            match chosen {
                Ok(path) => p.draft.options.folder = path,
                Err(e) if e.code().0 as u32 == 0x800704C7 => {}
                Err(e) => p.error = e.to_string(),
            }
        }
        if let Some(slot) = capture {
            // Registered shortcuts never reach the window, so release them first.
            self.unbind();
            p.capture = Some(slot);
        } else if let Some(slot) = p.capture {
            self.listen(&ctx, &mut p, slot);
        }
        if ctx.input(|i| !i.pointer.any_down()) {
            self.settle(&mut p);
        }
        if widgets {
            close = true;
            self.view.edit = true;
            self.view.open = None;
            self.close_trim();
        }
        self.prefs = Some(p);
        if close {
            self.close_settings();
        }
    }
    fn listen(&mut self, ctx: &egui::Context, p: &mut Prefs, slot: Action) {
        let pressed = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Key {
                    key,
                    physical_key,
                    pressed: true,
                    modifiers,
                    ..
                } => Some((physical_key.unwrap_or(*key), *modifiers))
                    .filter(|(key, _)| !is_modifier(*key)),
                _ => None,
            })
        });
        let Some((key, modifiers)) = pressed else {
            return;
        };
        let old = p.draft.key_mut(slot).clone();
        if matches!(key, Key::Backspace | Key::Delete) && modifiers.is_none() {
            // Without this key there would be no way back except the tray.
            if slot != Action::Menu {
                p.draft.key_mut(slot).clear();
            }
        } else if let Some(text) = combination(key, modifiers) {
            *p.draft.key_mut(slot) = text;
        } else {
            p.error = tr(
                "Добавь Ctrl или Alt, либо возьми клавишу F1–F12",
                "Add Ctrl or Alt, or use F1–F12",
            )
            .into();
            return;
        }
        p.error.clear();
        if let Err(e) = p.draft.checked_keys() {
            p.error = e;
            *p.draft.key_mut(slot) = old;
        }
        p.capture = None;
        self.bind();
    }
    /// Apply everything that does not restart recording.
    fn settle(&mut self, p: &mut Prefs) {
        if p.capture.is_some() || self.smoke.is_some() {
            return;
        }
        let mut next = p.draft.clone();
        next.keep_video(&self.cfg);
        next.paused = self.cfg.paused;
        if next == self.cfg || p.refused.as_ref() == Some(&next) {
            return;
        }
        match self.apply(next.clone()) {
            Ok(()) => {
                p.error.clear();
                p.refused = None;
            }
            Err(e) => {
                // A taken shortcut goes back to the one that works.
                if next.keys() != self.cfg.keys() {
                    for action in Action::ALL {
                        *p.draft.key_mut(action) = self.cfg.key(action).to_owned();
                    }
                }
                p.error = e;
                p.refused = Some(next);
            }
        }
    }
    fn general(&mut self, ui: &mut Ui, p: &mut Prefs) {
        op(ui, tr("Язык", "Language"), "", |ui| {
            choose(
                ui,
                &mut p.draft.english,
                &[(false, "Русский"), (true, "English")],
            );
        });
        op(
            ui,
            tr("Запускать вместе с Windows", "Start with Windows"),
            tr("Появится в трее", "Appears in the tray"),
            |ui| {
                let mut on = self.startup_enabled;
                if look::switch(ui, &mut on).changed() {
                    match crate::startup::set(on) {
                        Ok(()) => {
                            self.startup_enabled = on;
                            p.error.clear();
                        }
                        Err(e) => p.error = e.to_string(),
                    }
                }
            },
        );
        op(
            ui,
            tr("Начинать запись при запуске", "Record at launch"),
            tr(
                "Если выключить, останется как было в прошлый раз",
                "When off, the last state is kept",
            ),
            |ui| {
                look::switch(ui, &mut p.draft.options.record_on_start);
            },
        );
        op(
            ui,
            tr(
                "Показывать панель на трансляциях",
                "Show the panel in streams",
            ),
            tr(
                "До перезапуска. Попадёт и в твои клипы",
                "Until restart. Also appears in your clips",
            ),
            |ui| {
                let mut on = self.overlay_capture == OverlayCapture::Shared;
                if look::switch(ui, &mut on).changed() {
                    let mode = if on {
                        OverlayCapture::Shared
                    } else {
                        OverlayCapture::Hidden
                    };
                    match mode.apply(self.hwnd) {
                        Ok(mode) => self.overlay_capture = mode,
                        Err(e) => p.error = e.to_string(),
                    }
                }
            },
        );
        let state = match (&p.report, p.pending.is_some()) {
            (_, true) => tr("Проверяю…", "Checking…").to_owned(),
            (None, _) => tr("FFmpeg и захват звука", "FFmpeg and audio capture").into(),
            (Some(r), _) => match (r.video_warning(), r.loopback_error) {
                (Some(w), _) => w.into(),
                (None, Some(code)) => tr_format!(
                    "Звук приложений недоступен, 0x{:08X}",
                    "App audio unavailable, 0x{:08X}",
                    code
                ),
                (None, None) => tr_format!(
                    "Всё работает. FFmpeg {}, Windows {}",
                    "All good. FFmpeg {}, Windows {}",
                    r.ffmpeg
                        .as_deref()
                        .unwrap_or("–")
                        .split('-')
                        .next()
                        .unwrap_or("–"),
                    r.build.unwrap_or(0)
                ),
            },
        };
        let mut check = false;
        op(
            ui,
            tr("Совместимость", "Compatibility"),
            &state,
            |ui| {
                ui.add_enabled_ui(p.pending.is_none(), |ui| {
                    check = look::button(ui, tr("Проверить", "Check"), false).clicked();
                });
            },
        );
        if check {
            p.diagnose(ui.ctx());
        }
        let sub = if p.confirm {
            tr(
                "Сбросятся и клавиши, и виджеты",
                "Shortcuts and widgets reset too",
            )
        } else {
            ""
        };
        op(
            ui,
            tr("Сброс настроек", "Reset settings"),
            sub,
            |ui| {
                if p.confirm {
                    if look::button(ui, tr("Да, сбросить", "Yes, reset"), false).clicked()
                    {
                        p.draft = Settings {
                            paused: self.cfg.paused,
                            ..Default::default()
                        };
                        p.confirm = false;
                    }
                    ui.add_space(8.);
                    if look::button(ui, tr("Отмена", "Cancel"), false).clicked() {
                        p.confirm = false;
                    }
                } else if look::button(ui, tr("Сбросить", "Reset"), false).clicked() {
                    p.confirm = true;
                }
            },
        );
        if look::row(
            ui,
            Icon::Folder,
            look::dim(),
            tr("Журнал и настройки", "Log and settings"),
            tr("Открыть папку", "Open folder"),
            End::Icon(Icon::Out),
        )
        .clicked()
            && let Some(dir) = crate::prefs().parent()
        {
            let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
        }
    }
}
#[test]
fn capabilities_are_specific_to_adapter_and_rate_mode() {
    let mut support = Support::default();
    assert_eq!(support.codecs(false, None), [None; 3]);
    support.0[0] = [[Some(false); 3]; 3];
    support.0[0][Backend::Qsv as usize][Codec::Hevc as usize] = Some(true);
    assert_eq!(
        support.codecs(false, None),
        [Some(false), Some(true), Some(false)]
    );
    assert_eq!(support.codecs(false, Some(Backend::Amf)), [Some(false); 3]);
    assert_eq!(support.codecs(true, None), [None; 3]);
}
#[test]
fn pressed_keys_become_shortcuts() {
    use egui::Modifiers as M;
    let alt = M {
        alt: true,
        ..M::NONE
    };
    let all = M {
        ctrl: true,
        alt: true,
        shift: true,
        ..M::NONE
    };
    assert_eq!(combination(Key::Backslash, alt).unwrap(), "Alt+\\");
    assert_eq!(combination(Key::F9, M::NONE).unwrap(), "F9");
    assert_eq!(combination(Key::K, all).unwrap(), "Ctrl+Alt+Shift+K");
    assert_eq!(combination(Key::K, M::NONE), None);
    assert!(is_modifier(Key::ControlLeft) && is_modifier(Key::ShiftRight) && !is_modifier(Key::A));
    // Every key the window can report either parses or is refused, never saved broken.
    for key in Key::ALL {
        if let Some(s) = combination(*key, alt) {
            assert!(s.parse::<global_hotkey::hotkey::HotKey>().is_ok(), "{s}");
        }
    }
    for key in [
        Key::Num1,
        Key::Home,
        Key::Space,
        Key::ArrowUp,
        Key::Comma,
        Key::PageDown,
    ] {
        assert!(combination(key, alt).is_some(), "{key:?}");
    }
}
