#![windows_subsystem = "windows"]
#[macro_use]
mod language;
mod bridge;
mod budget;
mod buffer;
mod capture;
mod compat;
mod display;
mod editor;
mod encoder;
mod hardware_check;
mod health;
mod journal;
mod metrics;
mod mixer;
mod notify;
mod options;
mod panel;
mod pcm;
mod preferences;
mod profile;
mod publication;
mod startup;
mod widget;
use buffer::Clip;
use capture::Recorder;
use eframe::egui::{self, ViewportCommand as V};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem},
};
#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowDisplayAffinity(hwnd: isize, affinity: u32) -> i32;
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum OverlayCapture {
    Hidden,
    Shared,
    Unknown,
}
impl OverlayCapture {
    fn apply(self, hwnd: isize) -> std::io::Result<Self> {
        let affinity = match self {
            Self::Hidden => 0x11, // WDA_EXCLUDEFROMCAPTURE
            Self::Shared => 0,    // WDA_NONE
            Self::Unknown => unreachable!(),
        };
        if unsafe { SetWindowDisplayAffinity(hwnd, affinity) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(self)
    }
}

#[test]
#[ignore = "Needs an interactive Windows desktop"]
fn overlay_capture_roundtrip() {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let hwnd = CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        for (mode, expected) in [
            (OverlayCapture::Hidden, 0x11),
            (OverlayCapture::Shared, 0),
            (OverlayCapture::Hidden, 0x11),
        ] {
            mode.apply(hwnd as isize).unwrap();
            let mut actual = 0;
            assert_ne!(GetWindowDisplayAffinity(hwnd, &mut actual), 0);
            assert_eq!(actual, expected);
        }
        DestroyWindow(hwnd);
    }
}
fn output() -> PathBuf {
    if let Some(dir) = profile::portable_dir() {
        return dir.join("Clips");
    }
    PathBuf::from(std::env::var_os("USERPROFILE").unwrap())
        .join("Videos")
        .join("Rewind")
}
fn prefs() -> PathBuf {
    profile::path()
}
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq)]
struct Settings {
    #[serde(default)]
    english: bool,
    #[serde(default)]
    sound: audio::Config,
    #[serde(default = "budget::default_mib")]
    memory_mib: usize,
    enabled: [bool; 2],
    fps: [u32; 2],
    qp: u32,
    paused: bool,
    quick: usize,
    binds: [String; 2],
    #[serde(default)]
    options: options::Options,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            english: false,
            memory_mib: budget::default_mib(),
            enabled: [true, true],
            sound: Default::default(),
            fps: [60, 60],
            qp: 21,
            paused: false,
            quick: display::detect().primary,
            binds: Default::default(),
            options: Default::default(),
        }
    }
}
impl Settings {
    fn load(path: &std::path::Path) -> std::io::Result<Self> {
        let data = match std::fs::read(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        Self::decode(&data)
    }
    fn decode(data: &[u8]) -> std::io::Result<Self> {
        let s: Self = serde_json::from_slice(data)?;
        if s.options.validate().is_err()
            || !(512..=16384).contains(&s.memory_mib)
            || s.quick > 3
            || !s.fps.iter().all(|f| [30, 60].contains(f))
            || !(16..=32).contains(&s.qp)
        {
            return Err(std::io::Error::other(crate::language::tr(
                "Некорректные параметры записи",
                "Invalid recording settings",
            )));
        }
        Ok(s)
    }

    fn save(&self) -> std::io::Result<()> {
        profile::save(&prefs(), self, profile::portable_dir().is_some())
    }
}
enum Event {
    Health([Option<display::Mode>; 2]),
    HideStartup,
    Show,
    Hot(u32),
    Toggle,
    Pause,
    Quick,
    Exit,
    Done(String, bool),
    OpenPreferences,
    Preference(u32, bridge::Request),
    PreferencesClosed(u32),
    Thumb(u64, usize, Vec<u8>),
}
// Single-display quick saves must not wait for, trim to, or pin the other ring.
fn capture_snapshot(which: usize, mut get: impl FnMut(usize) -> Clip) -> [Clip; 2] {
    if which < 2 {
        let mut clips = [Clip::default(), Clip::default()];
        clips[which] = get(which);
        return clips;
    }
    let mut clips = [get(0), get(1)];
    if let Some(cut) = clips.iter().filter_map(|c| c.0.last().map(|s| s.end)).min() {
        for c in &mut clips {
            c.align(cut)
        }
    }
    clips
}
#[test]
fn independent_quick_save() {
    let now = Instant::now();
    let get = |i: usize| {
        Clip(
            (1..=if i == 0 { 5 } else { 2 })
                .map(|sec| buffer::Segment {
                    codec: Default::default(),
                    backend: Default::default(),
                    data: std::sync::Arc::from([1u8]),
                    end: now + Duration::from_secs(sec),
                })
                .collect(),
        )
    };
    for screen in 0..2 {
        let one = capture_snapshot(screen, |i| {
            assert_eq!(i, screen);
            get(i)
        });
        assert_eq!(one[screen].0.len(), get(screen).0.len());
        assert!(one[1 - screen].0.is_empty());
    }
    for choice in [2, 3] {
        assert_eq!(capture_snapshot(choice, get).map(|c| c.0.len()), [2, 2]);
    }
}
struct App {
    watches: [health::Watch; 2],
    sleep_ticks: u64,
    monitoring: std::sync::Arc<std::sync::atomic::AtomicBool>,
    benchmark: bool,
    monitor: Option<metrics::Monitor>,
    show_resources: bool,
    startup_enabled: bool,
    hide_after_paint: bool,
    context: egui::Context,
    editor: editor::Editor,
    engine: Option<audio::Engine>,
    pinned: audio::Snapshot,
    omit: std::collections::BTreeSet<String>,
    mixing: bool,
    layout: display::Layout,
    live_layout: display::Layout,
    _tray: TrayIcon,
    items: Vec<MenuItem>,
    keys: GlobalHotKeyManager,
    extra: Vec<Option<HotKey>>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    cfg: Settings,
    preferences: Option<bridge::Bridge>,
    rec: [Option<Recorder>; 2],
    frozen: [Clip; 2],
    chosen: usize,
    start: usize,
    end: usize,
    available: usize,
    visible: bool,
    status: String,
    thumbs: [Option<egui::TextureHandle>; 2],
    generation: u64,
    seek: Option<Instant>,
    busy: bool,
    hwnd: isize,
    overlay_capture: OverlayCapture,
    follow: bool,
    tail: bool,
    smoke: Option<Instant>,
    checked: bool,
}
fn post(ctx: &egui::Context, tx: &Sender<Event>, event: Event) {
    let _ = tx.send(event);
    ctx.request_repaint();
}
impl App {
    fn new(
        cc: &eframe::CreationContext<'_>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let ctx = cc.egui_ctx.clone();
        let hwnd = match cc.window_handle()?.as_raw() {
            RawWindowHandle::Win32(w) => w.hwnd.get(),
            _ => return Err("Expected a Win32 overlay window".into()),
        };
        let overlay_capture = OverlayCapture::Hidden
            .apply(hwnd)
            .unwrap_or(OverlayCapture::Unknown);
        let (tx, rx) = mpsc::channel();
        let menu = Menu::new();
        let mut items = Vec::new();
        for (id, label) in [
            ("show", "Rewind    Alt + \\"),
            (
                "pause",
                crate::language::tr("Пауза / Продолжить", "Pause / Resume"),
            ),
            (
                "quick",
                crate::language::tr("Сохранить откат", "Save replay"),
            ),
            ("settings", crate::language::tr("Настройки", "Settings")),
            ("exit", crate::language::tr("Выйти", "Exit")),
        ] {
            let item = MenuItem::with_id(id, label, true, None);
            menu.append(&item)?;
            items.push(item);
        }
        let mut rgba = vec![];
        for y in 0i32..32 {
            for x in 0i32..32 {
                let on = [4, 15]
                    .iter()
                    .any(|a| x >= *a && x <= a + 11 && (y - 16).abs() <= x - a);
                let v = if on { 245 } else { 26 };
                rgba.extend([v, v, v, 255]);
            }
        }
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Rewind")
            .with_icon(Icon::from_rgba(rgba, 32, 32)?)
            .build()?;
        let (c, t) = (ctx.clone(), tx.clone());
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            post(
                &c,
                &t,
                match e.id.0.as_str() {
                    "pause" => Event::Pause,
                    "quick" => Event::Quick,
                    "settings" => Event::OpenPreferences,
                    "exit" => Event::Exit,
                    _ => Event::Toggle,
                },
            )
        }));
        let keys = GlobalHotKeyManager::new()?;
        let mut status = String::new();
        let (c, t) = (ctx.clone(), tx.clone());
        GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
            if e.state == HotKeyState::Pressed {
                let _ = t.send(Event::Hot(e.id));
                c.request_repaint();
            }
        }));
        let smoke = std::env::args()
            .any(|a| a == "--self-test")
            .then(Instant::now);
        let benchmark = smoke.is_none() && std::env::args().any(|a| a == "--benchmark-video");
        let cfg: Settings = if benchmark {
            let primary = display::detect().primary;
            Settings {
                enabled: [primary == 0, primary == 1],
                qp: 23,
                sound: audio::Config {
                    mic: false,
                    mode: audio::Mode::Selected,
                    ..Default::default()
                },
                ..Default::default()
            }
        } else if smoke.is_some() {
            Settings {
                english: std::env::args().any(|a| a == "--english"),
                ..Settings::default()
            }
        } else {
            match profile::open() {
                Ok((cfg, recovered)) => {
                    if recovered {
                        language::set(cfg.english);
                        status = crate::language::tr(
                            "Настройки восстановлены из копии. Запись на паузе.",
                            "Settings restored from backup. Recording paused.",
                        )
                        .into();
                        journal::write("profile restored on pause");
                    }
                    cfg
                }
                Err(e) => {
                    status = tr_format!(
                        "Ошибка настроек • запись приостановлена: {e}",
                        "Settings error • capture paused: {e}"
                    );
                    Settings {
                        paused: true,
                        ..Default::default()
                    }
                }
            }
        };
        language::set(cfg.english);
        let tray_mode = benchmark || std::env::args().any(|a| a == "--tray");
        if benchmark {
            let c = ctx.clone();
            let t = tx.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(17));
                post(&c, &t, Event::Exit);
            });
        } else if smoke.is_none() {
            startup::listen(ctx.clone(), tx.clone());
        }
        if tray_mode
            && smoke.is_some()
            && let RawWindowHandle::Win32(w) = cc.window_handle()?.as_raw()
        {
            let h = w.hwnd.get();
            let t = tx.clone();
            let c = ctx.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(1150));
                if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(h as _) }
                    != 0
                {
                    std::process::exit(12)
                }
                post(&c, &t, Event::Show);
            });
        }
        let startup_enabled = startup::enabled().unwrap_or(false);
        let monitoring = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if smoke.is_none() {
            health::listen(&monitoring, ctx.clone(), tx.clone());
        }
        let mut a = Self {
            watches: Default::default(),
            sleep_ticks: health::sleep_ticks(),
            monitoring,
            benchmark,
            monitor: None,
            show_resources: false,
            startup_enabled,
            hide_after_paint: tray_mode,
            context: ctx.clone(),
            editor: Default::default(),
            layout: display::detect(),
            live_layout: display::detect(),
            _tray: tray,
            items,
            keys,
            extra: vec![],
            tx,
            rx,
            preferences: None,
            cfg,
            rec: Default::default(),
            frozen: Default::default(),
            chosen: 0,
            start: 0,
            end: 0,
            available: 0,
            visible: !tray_mode,
            engine: None,
            pinned: Default::default(),
            omit: Default::default(),
            mixing: false,
            status,
            thumbs: Default::default(),
            generation: 0,
            seek: None,
            busy: false,
            follow: true,
            tail: false,
            smoke,
            checked: false,
            hwnd,
            overlay_capture,
        };
        a.translate();
        a.bind();
        a.restart();
        Ok(a)
    }
    fn translate(&mut self) {
        language::set(self.cfg.english);
        self.layout = display::layout(self.layout.modes);
        self.live_layout = display::layout(self.live_layout.modes);
        self.items[0].set_text(format!("Rewind    {}", self.cfg.options.menu_key));
        for (item, label) in self.items.iter().skip(1).zip([
            crate::language::tr("Пауза / Продолжить", "Pause / Resume"),
            crate::language::tr("Сохранить откат", "Save replay"),
            crate::language::tr("Настройки", "Settings"),
            crate::language::tr("Выйти", "Exit"),
        ]) {
            item.set_text(label);
        }
    }
    fn bind(&mut self) {
        for h in self.extra.drain(..).flatten() {
            let _ = self.keys.unregister(h);
        }
        if self.smoke.is_some() || self.benchmark {
            self.extra = vec![None; 4];
            return;
        }
        for s in self.cfg.keys() {
            let h = s
                .trim()
                .parse::<HotKey>()
                .ok()
                .filter(|h| self.keys.register(*h).is_ok());
            if !s.trim().is_empty() && h.is_none() {
                self.status = tr_format!("Недоступно сочетание {s}", "Shortcut unavailable: {s}")
            }
            self.extra.push(h);
        }
    }
    fn clear(&mut self) {
        self.editor = Default::default();
        self.frozen = Default::default();
        self.pinned.clear();
        self.omit.clear();
        self.available = 0;
        self.start = 0;
        self.end = 0;
        self.thumbs = Default::default();
        self.generation += 1;
        self.seek = None;
    }
    fn restart(&mut self) {
        self.clear();
        self.follow = true;
        self.rec = Default::default();
        self.engine = None;
        self.watches = Default::default();
        self.sleep_ticks = health::sleep_ticks();
        if self.smoke.is_none() {
            self.monitoring
                .store(!self.cfg.paused, std::sync::atomic::Ordering::Release);
            if !self.cfg.paused {
                self.health(display::modes());
            }
            return;
        }
        if !self.cfg.paused {
            for i in 0..2 {
                if self.cfg.enabled[i] {
                    match Recorder::start(i, self.cfg.fps[i], self.cfg.qp, self.smoke.is_some()) {
                        Ok(r) => self.rec[i] = Some(r),
                        Err(e) => self.status = e,
                    }
                }
            }
        }
    }
    fn toggle_mic(&mut self) {
        if self.smoke.is_some() {
            return;
        }
        self.cfg.sound.mic = !self.cfg.sound.mic;
        if let Some(engine) = &self.engine {
            engine.update(self.cfg.sound.clone());
        }
        let on = self.cfg.sound.mic;
        self.reply(bridge::Reply::Mic(on));
        self.status = if on {
            crate::language::tr("Микрофон включён", "Microphone on")
        } else {
            crate::language::tr("Микрофон выключен", "Microphone off")
        }
        .into();
        if let Err(e) = self.cfg.save() {
            self.status = e.to_string();
        }
        if !self.visible {
            notify::show(
                self.hwnd,
                "Rewind",
                &self.status,
                false,
                self.cfg.options.notify,
            );
        }
    }
    fn pause(&mut self) {
        self.cfg.paused = !self.cfg.paused;
        self.status = if self.cfg.paused {
            crate::language::tr("История очищена", "History cleared").into()
        } else {
            "".into()
        };
        self.restart();
        if self.smoke.is_none()
            && let Err(e) = self.cfg.save()
        {
            self.status = e.to_string()
        }
    }
    fn snapshot(&self, which: usize) -> [Clip; 2] {
        capture_snapshot(which, |i| {
            self.rec[i]
                .as_ref()
                .filter(|r| r.error.lock().unwrap().is_empty())
                .map(Recorder::clip)
                .unwrap_or_default()
        })
    }
    fn freeze(&mut self) {
        self.clear();
        self.tail = false;
        self.layout = display::layout(self.live_layout.modes);
        self.frozen = self.snapshot(2);
        self.pinned = self.live_audio();
        self.available = self.frozen.iter().map(|c| c.0.len()).max().unwrap_or(0);
        let p = self.layout.primary;
        self.chosen = if self.frozen[p].0.is_empty() {
            1 - p
        } else {
            p
        };
        self.end = self.frozen[self.chosen].0.len() * 10;
        self.seek = Some(Instant::now());
    }
    fn preview(&mut self, ctx: &egui::Context) {
        self.seek = None;
        self.generation += 1;
        for i in 0..2 {
            let clip = &self.frozen[i];
            let n = clip.0.len();
            if n == 0 {
                continue;
            }
            let idx = n
                .saturating_sub(self.len().saturating_sub(if self.tail {
                    self.end.saturating_sub(1) / 10
                } else {
                    self.start / 10
                }))
                .min(n - 1);
            let part = clip.range(idx, idx + 1);
            let (t, c, g) = (self.tx.clone(), ctx.clone(), self.generation);
            thread::spawn(move || {
                if let Ok(v) = capture::preview(part) {
                    post(&c, &t, Event::Thumb(g, i, v))
                }
            });
        }
    }
    fn len(&self) -> usize {
        if self.chosen >= 2 {
            self.frozen.iter().map(|c| c.0.len()).min().unwrap()
        } else {
            self.frozen[self.chosen].0.len()
        }
    }
    fn save(&mut self, ctx: &egui::Context, quick: bool) {
        if self.busy || self.smoke.is_some() {
            return;
        }
        let (clips, which) = if quick {
            (self.snapshot(self.cfg.quick), self.cfg.quick)
        } else {
            (self.frozen.clone(), self.chosen)
        };
        let n = if which >= 2 {
            clips.iter().map(|c| c.0.len()).min().unwrap()
        } else {
            clips[which].0.len()
        };
        if n == 0 {
            self.status = if self.cfg.paused {
                crate::language::tr(
                    "Откат не сохранён. Запись на паузе",
                    "Replay not saved. Recording paused",
                )
            } else {
                crate::language::tr(
                    "Нет записи с выбранного экрана",
                    "No recording for the selected screen",
                )
            }
            .into();
            if quick && !self.visible {
                notify::show(
                    self.hwnd,
                    "Rewind",
                    &self.status,
                    false,
                    self.cfg.options.notify,
                );
            }
            return;
        }
        let (start, end) = if quick {
            (0, n * 10)
        } else {
            (self.start, self.end)
        };
        if start >= end || end > n * 10 {
            return;
        }
        let mut selected: Vec<_> = clips
            .into_iter()
            .enumerate()
            .filter(|(i, _)| which >= 2 || *i == which)
            .map(|(i, c)| (i, c.last(n).range(start / 10, end.div_ceil(10))))
            .collect();
        let mut tracks = if quick {
            self.live_audio()
        } else {
            self.pinned.clone()
        };
        if !quick {
            tracks.retain(|name, _| !self.omit.contains(name));
        }
        let mix = self.cfg.sound.mix;
        let stems = self.cfg.sound.stems;
        let order = if quick {
            self.live_layout.order
        } else {
            self.layout.order
        };
        let qp = self.cfg.qp;
        let options = self.cfg.options.clone();
        let stamp = options::Stamp::now();
        let fps = self.cfg.fps;
        self.busy = true;
        self.status = crate::language::tr("Сохранение…", "Saving…").into();
        let (t, c) = (self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            let id = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis();
            let run = || -> Result<(), String> {
                let video: u64 = selected
                    .iter()
                    .flat_map(|(_, clip)| &clip.0)
                    .map(|s| s.data.len() as u64)
                    .sum();
                let outputs = if which == 2 { 2 } else { 1 };
                let lanes = if tracks.is_empty() {
                    0
                } else {
                    usize::from(mix) + usize::from(stems) * tracks.len()
                };
                let audio = (end - start).div_ceil(10) as u64 * 24_000 * lanes as u64 * outputs;
                let mut batch = publication::Batch::new(&options.folder(), id, video + audio)?;
                if which == 3 {
                    if selected[0].0 != order[0] {
                        selected.swap(0, 1);
                    }
                    let right = selected.pop().unwrap().1;
                    let left = selected.pop().unwrap().1;
                    mux::export(
                        left,
                        &batch.path(options.available(&stamp, "32x9", false)?)?,
                        &tracks,
                        mix,
                        stems,
                        mux::Edit {
                            right: Some(right),
                            fps: fps[0].max(fps[1]),
                            qp,
                            leading: start % 10,
                            trailing: (10 - end % 10) % 10,
                        },
                    )?;
                    return batch.publish();
                }
                for (i, clip) in selected {
                    let p = batch.path(options.available(
                        &stamp,
                        &(i + 1).to_string(),
                        which == 2,
                    )?)?;
                    mux::export(
                        clip,
                        &p,
                        &tracks,
                        mix,
                        stems,
                        mux::Edit {
                            qp,
                            fps: fps[i],
                            leading: start % 10,
                            trailing: (10 - end % 10) % 10,
                            ..Default::default()
                        },
                    )?
                }
                batch.publish()
            };
            let result = run();
            let saved = result.is_ok();
            let msg = match result {
                Ok(()) => tr_format!("Сохранено • {}", "Saved • {}", editor::stamp(end - start)),
                Err(e) => {
                    journal::write("export failed");
                    e
                }
            };
            post(&c, &t, Event::Done(msg, saved));
        });
    }
    fn toggle(&mut self, ctx: &egui::Context) {
        self.hide_after_paint = false;
        self.visible = !self.visible;
        if !self.visible {
            self.monitor = None;
            self.show_resources = false;
        }
        if self.visible {
            self.live_layout = display::detect();
            self.freeze();
            self.follow = self.available == 0 || self.smoke.is_some();
        } else {
            self.clear()
        }
        ctx.send_viewport_cmd(V::Visible(self.visible));
        if self.visible && self.smoke.is_none() {
            ctx.send_viewport_cmd(V::Focus)
        }
    }
}
impl eframe::App for App {
    fn raw_input_hook(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        // Keep real clicks and shortcuts from changing the synthetic timeline.
        if self.smoke.is_some() {
            input.events.clear();
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        while let Ok(event) = self.rx.try_recv() {
            if self.benchmark
                && !matches!(event, Event::HideStartup | Event::Exit | Event::Health(_))
            {
                continue;
            }
            match event {
                Event::Health(modes) => self.health(modes),
                Event::Hot(id) => {
                    if self.extra[3].is_some_and(|h| h.id() == id) {
                        self.toggle(ctx)
                    } else if self.extra[0].is_some_and(|h| h.id() == id) {
                        self.pause()
                    } else if self.extra[1].is_some_and(|h| h.id() == id) {
                        self.save(ctx, true)
                    } else if self.extra[2].is_some_and(|h| h.id() == id) {
                        self.toggle_mic();
                    }
                }
                Event::HideStartup => {
                    if !self.visible {
                        ctx.send_viewport_cmd(V::Visible(false))
                    }
                }
                Event::Show => {
                    self.hide_after_paint = false;
                    if !self.visible {
                        self.toggle(ctx)
                    } else {
                        ctx.send_viewport_cmd(V::Focus)
                    }
                }
                Event::Toggle => self.toggle(ctx),
                Event::Pause => self.pause(),
                Event::Quick => self.save(ctx, true),
                Event::Exit => ctx.send_viewport_cmd(V::Close),
                Event::OpenPreferences => self.open_preferences(),
                Event::Preference(pid, r) => self.preference_request(pid, r),
                Event::PreferencesClosed(pid) => {
                    if self.preferences.as_ref().is_some_and(|b| b.id() == pid) {
                        self.preferences = None;
                        ctx.send_viewport_cmd(V::WindowLevel(egui::WindowLevel::AlwaysOnTop));
                    }
                }
                Event::Done(msg, saved) => {
                    let feedback = if saved {
                        msg.as_str()
                    } else {
                        crate::language::tr("Не удалось сохранить клип", "Could not save clip")
                    };
                    notify::show(
                        self.hwnd,
                        "Rewind",
                        feedback,
                        saved && self.cfg.options.chime,
                        self.cfg.options.notify,
                    );
                    self.busy = false;
                    self.status = msg
                }
                Event::Thumb(g, i, data) => {
                    if g == self.generation && data.len() == 480 * 270 * 3 {
                        self.thumbs[i] = Some(ctx.load_texture(
                            format!("screen{i}"),
                            egui::ColorImage::from_rgb([480, 270], &data),
                            Default::default(),
                        ))
                    }
                }
            }
        }
        if self.visible {
            if self.monitor.is_none() {
                self.monitor = Some(metrics::Monitor::start());
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.toggle(ctx);
                return;
            }
            if !self.cfg.paused && self.follow {
                let max = self
                    .rec
                    .iter()
                    .flatten()
                    .map(|r| r.ring.lock().unwrap().stats().0)
                    .max()
                    .unwrap_or(0);
                if max > self.available
                    || (max > 1
                        && self.frozen.iter().zip(&self.rec).any(|(c, r)| {
                            c.0.is_empty()
                                && r.as_ref()
                                    .is_some_and(|r| r.ring.lock().unwrap().stats().0 > 0)
                        }))
                {
                    let old = self.thumbs.clone();
                    self.freeze();
                    if self.available > 1 && old.iter().all(Option::is_some) {
                        self.thumbs = old;
                        self.seek = None;
                    }
                }
            }
            if let Some(s) = self.smoke {
                if !self.checked && self.thumbs.iter().all(Option::is_some) && self.available >= 2 {
                    if !self.mixing && !self.editor.open {
                        self.follow = false;
                        self.chosen = 3;
                        self.start = 2;
                        self.end = self.len() * 10 - 1;
                        self.pinned.insert(
                            "silent.exe".into(),
                            vec![audio::Packet {
                                at: self.frozen[0].0[0].end - Duration::from_secs(1),
                                samples: vec![0; 192000].into(),
                            }],
                        );
                        self.edit();
                        self.decode(true);
                        ctx.request_repaint();
                        return;
                    }
                    if self.editor.open {
                        if self.editor.pos < 9 && s.elapsed().as_secs() < 5 {
                            ctx.request_repaint_after(Duration::from_millis(30));
                            return;
                        }
                        assert!(self.editor.pos >= 9);
                        self.editor.pause();
                        self.editor.open = false;
                        self.pinned.clear();
                        self.chosen = self.layout.primary;
                        self.follow = false;
                        let at = self.frozen[self.chosen].0[0].end - Duration::from_secs(1);
                        for name in ["game.exe", "chat.exe", audio::MIC_NAME] {
                            self.pinned.insert(
                                name.into(),
                                vec![audio::Packet {
                                    at,
                                    samples: vec![0; 960].into(),
                                }],
                            );
                        }
                        self.mixing = true;
                        ctx.request_repaint();
                        return;
                    }
                    self.show_resources =
                        s.elapsed().as_millis() > 3950 && s.elapsed().as_millis() < 4800;
                    if s.elapsed().as_millis() < 5000 {
                        ctx.request_repaint_after(Duration::from_millis(100));
                        return;
                    }
                    assert_eq!(self.pinned.len(), 3);
                    self.pause();
                    assert_eq!(self.available, 0);
                    assert!(self.rec.iter().all(Option::is_none));
                    assert!(self.frozen.iter().all(|c| c.0.is_empty()));
                    self.checked = true;
                    self.mixing = false;
                    assert!(self.pinned.is_empty() && self.engine.is_none());
                }
                if s.elapsed().as_secs() > 6 {
                    if !self.checked {
                        for rec in self.rec.iter().flatten() {
                            eprintln!(
                                "synthetic recorder {:?}, error {:?}",
                                rec.ring.lock().unwrap().stats(),
                                rec.error.lock().unwrap()
                            );
                        }
                        eprintln!(
                            "available {}, follow {}, paused {}",
                            self.available, self.follow, self.cfg.paused
                        );
                        let code = if self.available < 2 {
                            21
                        } else if self.thumbs.iter().any(Option::is_none) {
                            22
                        } else if self.editor.open {
                            23
                        } else if self.mixing {
                            24
                        } else {
                            25
                        };
                        self.rec = Default::default();
                        std::process::exit(code)
                    }
                    ctx.send_viewport_cmd(V::Close)
                }
            }
            if self.seek.is_some_and(|s| Instant::now() >= s) {
                self.preview(ctx)
            }
            ctx.request_repaint_after(Duration::from_millis(if self.mixing { 80 } else { 200 }));
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        if self.hide_after_paint {
            self.hide_after_paint = false;
            let c = ui.ctx().clone();
            let tx = self.tx.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                post(&c, &tx, Event::HideStartup);
            });
            return;
        }
        if self.visible {
            self.panel(ui)
        }
    }
}
fn main() -> eframe::Result {
    let arg = |flag: &str| std::env::args().any(|a| a == flag);
    if arg("--check-encoders") {
        std::process::exit(hardware_check::run());
    }
    if arg("--preferences-child") {
        return preferences::run();
    }
    if arg("--enable-startup") || arg("--disable-startup") {
        if let Err(e) = startup::set(arg("--enable-startup")) {
            eprintln!("{e}");
            std::process::exit(1)
        }
        return Ok(());
    }
    let tray = arg("--tray") || arg("--benchmark-video");
    if !arg("--self-test") && !startup::single(tray).unwrap_or_else(|_| std::process::exit(1)) {
        return Ok(());
    }
    if let Some(dir) = profile::portable_dir()
        && !arg("--self-test")
        && let Err(message) = profile::check_package(dir)
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let text: Vec<_> = message.encode_utf16().chain([0]).collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                windows_sys::w!("Rewind Portable"),
                MB_OK | MB_ICONERROR,
            );
        }
        std::process::exit(2);
    }
    let opts = eframe::NativeOptions {
        centered: true,
        persist_window: false,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([736., 590.])
            .with_active(!tray && !arg("--self-test"))
            .with_mouse_passthrough(arg("--self-test"))
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top(),
        ..Default::default()
    };
    eframe::run_native("Rewind", opts, Box::new(|cc| Ok(Box::new(App::new(cc)?))))
}
mod audio;
mod mux;
mod player;
mod wasapi;
#[test]
fn remember_pause() {
    let path = PathBuf::from(format!("target/prefs-{}.json", std::process::id()));
    for paused in [true, false, true] {
        let s = Settings {
            paused,
            ..Settings::default()
        };
        startup::replace(&path, &serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(Settings::load(&path).unwrap().paused, paused);
    }
    startup::replace(&path, b"{").unwrap();
    assert!(Settings::load(&path).is_err());
    std::fs::remove_file(path).unwrap()
}
#[test]
fn language_compatibility() {
    let mut json = serde_json::to_value(Settings::default()).unwrap();
    json.as_object_mut().unwrap().remove("english");
    json.as_object_mut().unwrap().remove("options");
    json.as_object_mut().unwrap().remove("memory_mib");
    let mut old: Settings = serde_json::from_value(json).unwrap();
    assert!(!old.english);
    assert_eq!(old.options.seconds, 300);
    assert_eq!(old.memory_mib, 4096);
    old.english = true;
    old.paused = true;
    let bytes = serde_json::to_vec(&old).unwrap();
    let loaded: Settings = serde_json::from_slice(&bytes).unwrap();
    assert!(loaded.english && loaded.paused);
}

#[cfg(test)]
mod soak;
