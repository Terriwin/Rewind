use crate::{
    OverlayCapture, Settings,
    audio::Mode,
    bridge::{self, Reply, Request},
    buffer::Codec,
    compat::Report,
    encoder::{self, Backend},
    language::{self, tr},
    options::Stamp,
};
use eframe::egui::{self, Button, Color32 as C, RichText, Ui, ViewportCommand as V, vec2};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    io::{self, BufRead},
    sync::mpsc,
    thread,
};

pub fn run() -> eframe::Result {
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return Ok(());
    }
    let Ok(Reply::State(cfg, startup, shared)) = serde_json::from_str(&line) else {
        return Ok(());
    };
    language::set(cfg.english);
    let opts = eframe::NativeOptions {
        centered: true,
        persist_window: false,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([850., 595.])
            .with_min_inner_size([780., 530.]),
        ..Default::default()
    };
    eframe::run_native(
        tr("Rewind — Настройки", "Rewind — Settings"),
        opts,
        Box::new(move |cc| {
            let RawWindowHandle::Win32(win) = cc.window_handle()?.as_raw() else {
                return Err("Expected Win32".into());
            };
            let hwnd = win.hwnd.get();
            let (tx, rx) = mpsc::channel();
            let ctx = cc.egui_ctx.clone();
            thread::spawn(move || {
                for line in io::stdin().lock().lines().map_while(Result::ok) {
                    if let Ok(reply) = serde_json::from_str(&line) {
                        if tx.send(reply).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                }
                ctx.send_viewport_cmd(V::Close);
                ctx.request_repaint();
            });
            let (sender, probes) = mpsc::channel();
            let wake = cc.egui_ctx.clone();
            let start_mode = cfg.options.cbr;
            thread::spawn(move || {
                let devices = encoder::adapters();
                let unknown = devices.iter().all(Option::is_none);
                for cbr in [start_mode, !start_mode] {
                    for backend in Backend::ALL {
                        for codec in Codec::ALL {
                            let ok = (unknown || devices.contains(&Some(backend)))
                                && crate::capture::available(backend, codec, cbr.then_some(12));
                            if sender.send((cbr, backend, codec, ok)).is_err() {
                                return;
                            }
                            wake.request_repaint();
                        }
                    }
                }
            });
            let mut window = Preferences {
                probes,
                available: Support::default(),
                writer: Box::new(io::stdout()),
                current: *cfg.clone(),
                draft: *cfg,
                startup,
                shared,
                hwnd,
                rx,
                page: 0,
                waiting: false,
                reset: false,
                confirm: false,
                message: String::new(),
                error: false,
                mics: vec![],
                report: None,
                pending: None,
                inputs: None,
                layout: crate::display::detect(),
                refresh_at: std::time::Instant::now() + std::time::Duration::from_secs(2),
            };
            window.protect();
            Ok(Box::new(window))
        }),
    )
}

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
type Devices = Vec<(String, String)>;
struct Preferences {
    report: Option<Report>,
    pending: Option<mpsc::Receiver<Report>>,
    inputs: Option<mpsc::Receiver<Option<Devices>>>,
    probes: mpsc::Receiver<(bool, Backend, Codec, bool)>,
    available: Support,
    writer: Box<dyn io::Write>,
    current: Settings,
    draft: Settings,
    rx: mpsc::Receiver<Reply>,
    hwnd: isize,
    startup: bool,
    shared: bool,
    page: usize,
    waiting: bool,
    reset: bool,
    confirm: bool,
    message: String,
    error: bool,
    mics: Vec<(String, String)>,
    layout: crate::display::Layout,
    refresh_at: std::time::Instant,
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
fn card(ui: &mut Ui, show: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(C::from_gray(38))
        .corner_radius(10)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(10., 10.);
            show(ui)
        });
}
fn label(ui: &mut Ui, s: &str) {
    ui.label(RichText::new(s).strong().color(C::from_gray(232)).size(15.));
}
impl Preferences {
    fn protect(&mut self) {
        let mode = if self.shared {
            OverlayCapture::Shared
        } else {
            OverlayCapture::Hidden
        };
        if let Err(e) = mode.apply(self.hwnd) {
            self.fail(e.to_string());
        }
    }
    fn fail(&mut self, msg: String) {
        self.message = msg;
        self.waiting = false;
        self.error = true;
    }
    fn request(&mut self, r: Request) {
        self.waiting = true;
        self.message.clear();
        if let Err(e) = bridge::send(&mut self.writer, &r) {
            self.fail(e.to_string());
        }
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
    fn refresh_mics(&mut self, ctx: &egui::Context) {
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
    fn diagnostics(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            label(ui, tr("Совместимость", "Compatibility"));
            if self.pending.is_some() {
                ui.spinner();
            } else if ui.button(tr("Проверить", "Check")).clicked() {
                self.diagnose(ui.ctx());
            }
        });
        if let Some(report) = &self.report {
            let build = report
                .build
                .map(|b| b.to_string())
                .unwrap_or_else(|| "—".into());
            let version = report.ffmpeg.as_deref().unwrap_or("—");
            ui.weak(tr_format!(
                "Windows · сборка {build}    FFmpeg · {version}",
                "Windows · build {build}    FFmpeg · {version}"
            ));
            if let Some(warning) = report.video_warning() {
                ui.colored_label(C::LIGHT_YELLOW, warning);
            } else {
                ui.label(tr(
                    "Захват экрана ddagrab и AAC доступны",
                    "Desktop capture filter and AAC available",
                ));
            }
            if let Some(code) = report.loopback_error {
                ui.colored_label(
                    C::LIGHT_YELLOW,
                    tr_format!(
                        "Звук приложений недоступен · 0x{code:08X}",
                        "Per-app audio unavailable · 0x{code:08X}"
                    ),
                );
            } else {
                ui.label(tr(
                    "Раздельный захват звука доступен",
                    "Per-app audio available",
                ));
            }
        }
    }
    fn reset_draft(&mut self) {
        self.draft = Settings {
            paused: self.current.paused,
            ..Default::default()
        };
        self.reset = true;
        self.confirm = false;
        self.message.clear();
    }
    fn recording(&mut self, ui: &mut Ui) {
        let cfg = &mut self.draft;
        card(ui, |ui| {
            label(ui, tr("Мониторы", "Displays"));
            for i in self.layout.order {
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [185., 28.],
                        egui::Checkbox::new(&mut cfg.enabled[i], &self.layout.names[i]),
                    );
                    ui.add_sized(
                        [149., 28.],
                        egui::Label::new(self.layout.description(i)).truncate(),
                    )
                    .on_hover_text(self.layout.description(i));
                    ui.add_enabled_ui(cfg.enabled[i], |ui| {
                        for fps in [30, 60] {
                            ui.selectable_value(&mut cfg.fps[i], fps, format!("{fps} FPS"));
                        }
                        if cfg.options.cbr {
                            ui.add(
                                egui::DragValue::new(&mut cfg.options.mbps[i])
                                    .range(1..=200)
                                    .suffix(tr(" Мбит/с", " Mbps")),
                            );
                        }
                    });
                });
            }
            if self
                .layout
                .modes
                .iter()
                .flatten()
                .any(|m| m.hdr == Some(true))
            {
                ui.colored_label(
                    C::LIGHT_YELLOW,
                    tr(
                        "Обнаружен HDR. Rewind записывает SDR 8 бит. Цвета могут отличаться.",
                        "HDR detected. Rewind records 8-bit SDR. Colors may differ.",
                    ),
                );
            }
            if let Some(first) = cfg.enabled.iter().position(|v| *v)
                && (cfg.quick >= 2 && cfg.enabled.contains(&false)
                    || cfg.quick < 2 && !cfg.enabled[cfg.quick])
            {
                cfg.quick = first;
            }
            ui.separator();
            ui.horizontal(|ui| {
                let auto = tr("Авто", "Auto");
                egui::ComboBox::from_id_salt("encoder")
                    .width(120.)
                    .selected_text(cfg.options.backend.map(Backend::label).unwrap_or(auto))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut cfg.options.backend, None, auto);
                        for b in Backend::ALL {
                            let codecs = self.available.codecs(cfg.options.cbr, Some(b));
                            ui.add_enabled_ui(codecs.contains(&Some(true)), |ui| {
                                ui.selectable_value(&mut cfg.options.backend, Some(b), b.label())
                                    .on_disabled_hover_text(tr(
                                        "Нет доступных кодеков в этом режиме",
                                        "No available codecs in this mode",
                                    ));
                            });
                        }
                    })
                    .response
                    .on_hover_text(tr(
                        "Аппаратный кодировщик. Авто начинает с адаптера экрана.",
                        "Hardware encoder. Auto starts with the display adapter.",
                    ));

                ui.selectable_value(&mut cfg.options.cbr, false, tr("Качество", "Quality"));
                ui.selectable_value(&mut cfg.options.cbr, true, tr("Битрейт", "Bitrate"));
            });
            if cfg.options.cbr {
                ui.weak(tr(
                    "CBR · задай целевой битрейт для каждого экрана выше.",
                    "CBR · set the target bitrate for each display above.",
                ));
            } else {
                ui.horizontal(|ui| {
                    ui.add(egui::Slider::new(&mut cfg.qp, 16..=32).text(tr("Уровень", "Level")));
                    if cfg.options.backend == Some(Backend::Qsv) {
                        ui.weak(format!("ICQ {}", cfg.qp));
                    } else if cfg.options.backend.is_some() {
                        ui.weak(format!("QP {}", cfg.options.codec.qp(cfg.qp)));
                    }
                    for (n, title) in [
                        (28, tr("Эконом", "Small")),
                        (21, tr("Баланс", "Balanced")),
                        (17, tr("Высокое", "High")),
                    ] {
                        ui.selectable_value(&mut cfg.qp, n, title);
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.add_sized([120., 28.], egui::Label::new(tr("Кодек", "Codec")));
                let available = self.available.codecs(cfg.options.cbr, cfg.options.backend);
                for (codec, status) in Codec::ALL.into_iter().zip(available) {
                    let hint = if status.is_none() {
                        tr("Проверяем GPU…", "Checking GPU…")
                    } else {
                        tr(
                            "Проверь драйвер и свободные сеансы GPU.",
                            "Check driver and free GPU sessions.",
                        )
                    };
                    ui.add_enabled_ui(status == Some(true), |ui| {
                        ui.selectable_value(&mut cfg.options.codec, codec, codec.label())
                            .on_disabled_hover_text(hint);
                    });
                }
                if available.contains(&None) {
                    ui.spinner();
                } else if available[cfg.options.codec as usize] == Some(false) {
                    ui.colored_label(C::LIGHT_YELLOW, tr("Недоступен", "Unavailable"));
                }
            });
        });
        card(ui, |ui| {
            label(
                ui,
                tr("История в оперативной памяти", "Replay history in RAM"),
            );
            ui.horizontal(|ui| {
                ui.label(tr("Длина", "Length"));
                ui.add(
                    egui::DragValue::new(&mut cfg.options.seconds)
                        .range(30..=1200)
                        .suffix(tr(" с", " s")),
                );
                for n in [30, 60, 300, 600, 1200] {
                    let t = if n == 30 {
                        tr("30 с", "30 s").to_owned()
                    } else {
                        tr_format!("{} мин", "{} min", n / 60)
                    };
                    ui.selectable_value(&mut cfg.options.seconds, n, t);
                }
            });
            ui.horizontal(|ui| {
                ui.label(tr("Лимит", "Budget"));
                ui.add(
                    egui::DragValue::new(&mut cfg.memory_mib)
                        .speed(32)
                        .range(512..=16384)
                        .suffix(tr(" МиБ", " MiB")),
                );
                ui.weak(tr(
                    "На все экраны и звук вместе",
                    "Shared by video and audio",
                ));
            });
            if cfg.options.cbr {
                let video = cfg
                    .options
                    .mbps
                    .iter()
                    .zip(cfg.enabled)
                    .filter(|(_, on)| *on)
                    .map(|(r, _)| *r as usize)
                    .sum::<usize>()
                    * cfg.options.seconds
                    * 125000
                    / 1048576;
                ui.colored_label(
                    if video > cfg.memory_mib {
                        C::LIGHT_YELLOW
                    } else {
                        C::LIGHT_GRAY
                    },
                    tr_format!(
                        "Оценка видео без звука   ≈ {video} МиБ",
                        "Video only   ≈ {video} MiB"
                    ),
                );
            }
            ui.weak(tr(
                "При заполнении буфера самые старые секунды удаляются.",
                "When the budget is reached, the oldest seconds expire first.",
            ));
        });
        if cfg.changes_video(&self.current) {
            ui.colored_label(
                C::LIGHT_YELLOW,
                tr(
                    "При применении видеозахват начнётся заново. История очистится.",
                    "Applying restarts video capture and clears history.",
                ),
            );
        }
    }
    fn audio(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            label(ui, tr("Микрофон", "Microphone"));
            ui.checkbox(
                &mut self.draft.sound.mic,
                tr("Записывать микрофон", "Record microphone"),
            );
            ui.horizontal(|ui| {
                let id = &mut self.draft.sound.mic_id;
                let default = tr("По умолчанию в Windows", "Windows default");
                let title = if id.is_empty() {
                    default
                } else if self.inputs.is_some() {
                    tr("Поиск микрофонов…", "Checking microphones…")
                } else {
                    self.mics
                        .iter()
                        .find(|(k, _)| k == id)
                        .map(|(_, n)| n.as_str())
                        .unwrap_or(tr("Устройство отключено", "Device disconnected"))
                };
                egui::ComboBox::from_id_salt("input")
                    .width(360.)
                    .selected_text(title)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(id, String::new(), default);
                        for (key, name) in &self.mics {
                            ui.selectable_value(id, key.clone(), name);
                        }
                    });
                if ui.button(tr("Обновить", "Refresh")).clicked() {
                    self.refresh_mics(ui.ctx());
                }
            });
            ui.weak(tr(
                "Если выбранный микрофон отключён, другой не включится автоматически.",
                "An unavailable selected microphone will not be replaced automatically.",
            ));
        });
        let sound = &mut self.draft.sound;
        card(ui, |ui| {
            label(ui, tr("Звук приложений", "Application audio"));
            if sound.mode != Mode::Simple
                && self
                    .report
                    .as_ref()
                    .is_some_and(|r| r.loopback_error.is_some())
            {
                ui.colored_label(C::LIGHT_YELLOW,tr("Windows не открыла отдельный поток. Можно выбрать «Система», если нужен весь звук, включая исключённые приложения.","Windows could not open per-app audio. System mode includes all apps, even excluded ones."));
            }
            ui.horizontal(|ui| {
                for (m, name) in [
                    (Mode::Auto, tr("Авто", "Auto")),
                    (Mode::Selected, tr("Выборочно", "Selected")),
                    (Mode::Simple, tr("Система", "System")),
                ] {
                    ui.selectable_value(&mut sound.mode, m, name);
                }
            });
            ui.weak(match sound.mode {
                Mode::Auto => tr(
                    "Все приложения, кроме исключённых в микшере.",
                    "All applications except those excluded in the mixer.",
                ),
                Mode::Selected => tr(
                    "Только приложения, отмеченные в микшере.",
                    "Only applications enabled in the mixer.",
                ),
                Mode::Simple => tr(
                    "Общий звук Windows. Исключения по приложениям не действуют.",
                    "One Windows output stream. Application exclusions are ignored.",
                ),
            });
        });
        card(ui, |ui| {
            label(ui, tr("Дорожки MP4", "MP4 tracks"));
            ui.horizontal(|ui| {
                ui.checkbox(&mut sound.mix, tr("Общий микс", "Full mix"));
                ui.checkbox(&mut sound.stems, tr("Отдельные дорожки", "Separate tracks"));
            });
            if !sound.mix && !sound.stems {
                ui.colored_label(
                    C::LIGHT_YELLOW,
                    tr("Видео сохранится без звука", "Videos will be silent"),
                );
            }
        });
    }
    fn files(&mut self, ui: &mut Ui) {
        let cfg = &mut self.draft;
        let mut failure = None;
        card(ui, |ui| {
            label(ui, tr("Папка клипов", "Clip folder"));
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut cfg.options.folder)
                        .desired_width(ui.available_width() - 126.)
                        .hint_text(crate::output().display().to_string()),
                );
                if ui.button(tr("Выбрать…", "Browse…")).clicked() {
                    match pick_folder(self.hwnd) {
                        Ok(p) => cfg.options.folder = p,
                        Err(e) if e.code().0 as u32 == 0x800704C7 => {}
                        Err(e) => failure = Some(e.to_string()),
                    }
                }
            });
            label(ui, tr("Шаблон имени", "Filename template"));
            ui.add(
                egui::TextEdit::singleline(&mut cfg.options.template).desired_width(f32::INFINITY),
            );
            ui.horizontal(|ui| {
                for tag in ["{date}", "{time}", "{screen}"] {
                    if ui.small_button(tag).clicked() {
                        cfg.options.template.push_str(tag);
                    }
                }
                if ui.small_button(tr("Стандартный", "Default")).clicked() {
                    cfg.options.template = crate::options::Options::default().template;
                }
            });
            match cfg.options.filename(&Stamp::now(), "1", 0) {
                Ok(s) => {
                    ui.weak(s);
                }
                Err(e) => {
                    ui.colored_label(C::LIGHT_RED, e);
                }
            }
        });
        card(ui, |ui| {
            label(ui, tr("Быстрый откат", "Quick save"));
            ui.horizontal_wrapped(|ui| {
                for i in self.layout.order {
                    ui.add_enabled_ui(cfg.enabled[i], |ui| {
                        ui.selectable_value(&mut cfg.quick, i, &self.layout.names[i]);
                    });
                }
                ui.add_enabled_ui(cfg.enabled == [true, true], |ui| {
                    ui.selectable_value(&mut cfg.quick, 2, tr("Два файла", "Two files"));
                    ui.selectable_value(&mut cfg.quick, 3, "32:9");
                });
            });
        });
        card(ui, |ui| {
            label(ui, tr("После сохранения", "After saving"));
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut cfg.options.notify,
                    tr("Уведомления Windows", "Windows notifications"),
                );
                ui.checkbox(
                    &mut cfg.options.chime,
                    tr("Звуковой сигнал", "Play a sound"),
                );
            });
        });
        if let Some(e) = failure {
            self.fail(e);
        }
    }
    fn shortcuts(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            let [pause, quick] = &mut self.draft.binds;
            for (name, key) in [
                (
                    tr("Показать или скрыть оверлей", "Toggle overlay"),
                    &mut self.draft.options.menu_key,
                ),
                (tr("Пауза и очистка", "Pause and clear"), pause),
                (tr("Сохранить откат", "Quick save"), quick),
                (
                    tr("Вкл. или выкл. микрофон", "Toggle microphone"),
                    &mut self.draft.options.mic_key,
                ),
            ] {
                ui.horizontal(|ui| {
                    ui.add_sized([232., 34.], egui::Label::new(name));
                    ui.add(
                        egui::TextEdit::singleline(key)
                            .desired_width(176.)
                            .hint_text(tr("Не назначено", "Unassigned")),
                    );
                    if ui.small_button(tr("Очистить", "Clear")).clicked() {
                        key.clear();
                    }
                });
            }
            ui.separator();
            ui.weak(tr("Введи сочетание текстом, например Alt+F8 или Ctrl+Shift+M. Для оверлея оставь одно сочетание. Остальные можно очистить.","Type a shortcut such as Alt+F8 or Ctrl+Shift+M. Keep a shortcut for the overlay. Other shortcuts are optional."));
            if let Err(e) = self.draft.checked_keys() {
                ui.colored_label(C::LIGHT_RED, e);
            }
        });
    }
    fn general(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            label(ui, tr("Язык интерфейса", "Language"));
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.draft.english, false, "Русский");
                ui.selectable_value(&mut self.draft.english, true, "English");
            });
        });
        card(ui, |ui| {
            label(ui, tr("Действуют сразу", "Immediate controls"));
            let mut start = self.startup;
            if ui
                .checkbox(
                    &mut start,
                    tr(
                        "Запускать Rewind при входе в Windows",
                        "Start Rewind at sign-in",
                    ),
                )
                .changed()
            {
                self.request(Request::Startup(start));
            }
            ui.weak(tr(
                "При запуске сохранится последнее состояние записи или паузы.",
                "Rewind remembers whether recording was running or paused.",
            ));
            ui.separator();
            let mut share = self.shared;
            if ui
                .checkbox(
                    &mut share,
                    tr(
                        "Показывать оверлей на демке",
                        "Show overlay in screen shares",
                    ),
                )
                .changed()
            {
                self.request(Request::Share(share));
            }
            ui.weak(tr(
                "До перезапуска. Панель и настройки могут попасть в запись и трансляцию.",
                "Until restart. The overlay and settings may appear in recordings and streams.",
            ));
        });
        card(ui, |ui| self.diagnostics(ui));
        card(ui, |ui| {
            if self.confirm {
                ui.label(tr("Сбросить также исключения звука и клавиши? Автозапуск, режим демки и пауза сохранятся.","Also reset audio exclusions and shortcuts? Startup, sharing and pause will be preserved."));
                ui.horizontal(|ui| {
                    if ui.button(tr("Да, сбросить", "Reset defaults")).clicked() {
                        self.reset_draft();
                    }
                    if ui.button(tr("Отмена", "Cancel")).clicked() {
                        self.confirm = false;
                    }
                });
            } else if ui
                .button(tr("Сбросить настройки…", "Reset settings…"))
                .clicked()
            {
                self.confirm = true;
            }
        });
    }
}
impl eframe::App for Preferences {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(report) => {
                    self.report = Some(report);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.fail(tr("Проверка прервана", "Check interrupted").into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.inputs {
            match rx.try_recv() {
                Ok(Some(devices)) => {
                    self.mics = devices;
                    self.inputs = None;
                }
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.inputs = None;
                    self.fail(tr("Нет списка микрофонов", "Could not list microphones").into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        while let Ok(reply) = self.rx.try_recv() {
            match reply {
                Reply::Focus => {
                    ctx.send_viewport_cmd(V::Minimized(false));
                    ctx.send_viewport_cmd(V::Focus);
                }
                Reply::Mic(on) => {
                    self.current.sound.mic = on;
                    self.draft.sound.mic = on;
                }
                Reply::Error(e) => self.fail(e),
                Reply::State(cfg, start, shared) => {
                    self.current = *cfg.clone();
                    self.draft = *cfg;
                    self.reset = false;
                    self.waiting = false;
                    self.startup = start;
                    self.shared = shared;
                    language::set(self.draft.english);
                    ctx.send_viewport_cmd(V::Title(
                        tr("Rewind — Настройки", "Rewind — Settings").into(),
                    ));
                    self.layout = crate::display::detect();
                    self.message = tr("Настройки сохранены", "Settings saved").into();
                    self.error = false;
                }
                Reply::Shared(on) => {
                    self.waiting = false;
                    self.shared = on;
                    self.protect();
                }
                Reply::Startup(on) => {
                    self.waiting = false;
                    self.startup = on;
                }
            }
        }
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.render(ui)
    }
}
impl Preferences {
    fn render(&mut self, ui: &mut Ui) {
        if self.page == 0 || self.page == 2 {
            let now = std::time::Instant::now();
            if now >= self.refresh_at {
                if let Ok(modes) = crate::display::try_modes() {
                    self.layout = crate::display::layout(modes);
                }
                self.refresh_at = now + std::time::Duration::from_secs(2);
            }
            ui.ctx()
                .request_repaint_after(self.refresh_at.saturating_duration_since(now));
        }
        for (cbr, backend, codec, ok) in self.probes.try_iter() {
            self.available.0[cbr as usize][backend as usize][codec as usize] = Some(ok);
        }
        let ctx = ui.ctx().clone();
        let pages = [
            tr("Запись", "Recording"),
            tr("Звук", "Audio"),
            tr("Сохранение", "Saving"),
            tr("Горячие клавиши", "Shortcuts"),
            tr("Общие", "General"),
        ];
        let mut style = egui::Visuals::dark();
        style.panel_fill = C::from_gray(23);
        style.selection.bg_fill = C::from_gray(84);
        style.selection.stroke.color = C::WHITE;
        style.override_text_color = Some(C::from_gray(220));
        ui.style_mut().visuals = style;
        ui.spacing_mut().button_padding = vec2(12., 7.);
        ui.spacing_mut().item_spacing = vec2(10., 12.);
        egui::Panel::left("nav")
            .exact_size(192.)
            .resizable(false)
            .frame(egui::Frame::new().fill(C::from_gray(28)).inner_margin(16))
            .show(ui, |ui| {
                ui.add_space(8.);
                ui.label(RichText::new("Rewind").size(23.).strong().color(C::WHITE));
                ui.weak(if crate::profile::portable_dir().is_some() {
                    concat!("v", env!("CARGO_PKG_VERSION"), " · Portable")
                } else {
                    concat!("v", env!("CARGO_PKG_VERSION"))
                });
                ui.add_space(14.);
                for (n, title) in pages.iter().enumerate() {
                    if ui
                        .add_sized(
                            [ui.available_width(), 37.],
                            Button::new(*title)
                                .selected(n == self.page)
                                .corner_radius(7),
                        )
                        .clicked()
                    {
                        self.page = n;
                        self.confirm = false;
                        if (n == 1 || n == 4) && self.report.is_none() {
                            self.diagnose(ui.ctx());
                        }
                        if n == 1 {
                            self.refresh_mics(ui.ctx());
                        }
                    }
                }
            });
        egui::Panel::bottom("footer")
            .exact_size(65.)
            .resizable(false)
            .frame(egui::Frame::new().fill(C::from_gray(29)).inner_margin(14))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let dirty = self.reset || self.current != self.draft;
                    if ui
                        .add_enabled(
                            !self.waiting
                                && dirty
                                && ((self.current.options.codec == self.draft.options.codec
                                    && self.current.options.backend == self.draft.options.backend
                                    && self.current.options.cbr == self.draft.options.cbr)
                                    || self.available.codecs(
                                        self.draft.options.cbr,
                                        self.draft.options.backend,
                                    )[self.draft.options.codec as usize]
                                        == Some(true)),
                            Button::new(
                                RichText::new(tr("Применить", "Apply")).color(C::from_gray(21)),
                            )
                            .fill(C::from_gray(232))
                            .min_size(vec2(122., 34.)),
                        )
                        .clicked()
                    {
                        match self.draft.validate() {
                            Ok(()) => self
                                .request(Request::Apply(Box::new(self.draft.clone()), self.reset)),
                            Err(e) => self.fail(e),
                        }
                    }
                    if ui
                        .add_enabled(!self.waiting, Button::new(tr("Отмена", "Cancel")))
                        .clicked()
                    {
                        ctx.send_viewport_cmd(V::Close);
                    }
                    let text = if self.waiting {
                        tr("Сохранение…", "Saving…")
                    } else if dirty && !self.error {
                        tr("Есть изменения", "Unsaved changes")
                    } else {
                        &self.message
                    };
                    ui.add(
                        egui::Label::new(RichText::new(text).color(if self.error {
                            C::LIGHT_RED
                        } else {
                            C::LIGHT_GRAY
                        }))
                        .truncate(),
                    )
                    .on_hover_text(text);
                });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(C::from_gray(23)).inner_margin(22))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(pages[self.page])
                        .size(23.)
                        .strong()
                        .color(C::WHITE),
                );
                egui::ScrollArea::vertical()
                    .id_salt(self.page)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_enabled_ui(!self.waiting, |ui| match self.page {
                            0 => self.recording(ui),
                            1 => self.audio(ui),
                            2 => self.files(ui),
                            3 => self.shortcuts(ui),
                            _ => self.general(ui),
                        });
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    struct Capture(Rc<RefCell<Vec<u8>>>);
    impl io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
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
    fn settings_clicks_and_apply() {
        let ctx = egui::Context::default();
        let data = Rc::new(RefCell::new(Vec::new()));
        let current = Settings {
            paused: true,
            ..Default::default()
        };
        let mut app = Preferences {
            writer: Box::new(Capture(data.clone())),
            draft: current.clone(),
            current,
            hwnd: 0,
            startup: false,
            shared: false,
            rx: mpsc::channel().1,
            probes: mpsc::channel().1,
            available: Support([[[Some(true); 3]; 3]; 2]),
            page: 0,
            waiting: false,
            reset: false,
            confirm: false,
            message: String::new(),
            error: false,
            mics: vec![],
            report: None,
            pending: None,
            inputs: None,
            layout: crate::display::detect(),
            refresh_at: std::time::Instant::now() + std::time::Duration::from_secs(2),
        };
        app.layout.modes = [None, None];
        app.report = Some(Report::default());
        let frame = |app: &mut Preferences, events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(850., 595.),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| app.render(ui));
        };
        let click = |app: &mut Preferences, x, y| {
            let pos = egui::pos2(x, y);
            frame(app, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(
                    app,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    }],
                );
            }
            frame(app, vec![]);
        };
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        for b in &mut app.available.0[0] {
            b[2] = Some(false);
        }
        click(&mut app, 525., 295.);
        assert_eq!(app.draft.options.codec, Codec::H264);
        app.available.0[0][Backend::Qsv as usize][2] = Some(true);
        click(&mut app, 525., 295.);
        assert_eq!(app.draft.options.codec, Codec::Av1);
        click(&mut app, 476., 210.);
        assert!(app.draft.options.cbr, "CBR");
        click(&mut app, 645., 393.);
        assert_eq!(app.draft.options.seconds, 1200);
        for (page, y) in [(1, 170.), (2, 219.), (3, 268.), (4, 317.)] {
            click(&mut app, 90., y);
            assert_eq!(app.page, page);
        }
        click(&mut app, 255., 563.);
        let Request::Apply(cfg, reset) =
            serde_json::from_slice::<Request>(&data.borrow()).expect("expected Apply")
        else {
            panic!()
        };
        assert!(cfg.options.cbr && cfg.options.seconds == 1200 && !reset);
        assert_eq!(cfg.options.codec, Codec::Av1);
        app.reset_draft();
        assert!(app.draft.paused && app.reset && !app.draft.options.cbr);
        assert_eq!(app.draft.options.seconds, 300);
        assert_eq!(app.draft.options.codec, Codec::H264);
    }
}
