#![windows_subsystem = "windows"]
#[macro_use]
mod language;
mod apply;
mod budget;
mod buffer;
mod capture;
mod clips;
mod compat;
mod display;
mod editor;
mod encoder;
mod game;
mod hardware_check;
mod health;
mod journal;
mod logo;
mod look;
mod metrics;
mod notify;
mod options;
mod panel;
mod pcm;
mod preferences;
mod profile;
mod publication;
mod record;
mod shortcut;
mod smoke;
mod startup;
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
/// Keep a shown window off the screen until it has something to show. Windows would
/// otherwise present its blank surface first, a white flash over the whole monitor.
fn cloak(hwnd: isize, on: bool) {
    dwm(
        hwnd,
        windows_sys::Win32::Graphics::Dwm::DWMWA_CLOAK as u32,
        on,
    );
}
fn dwm(hwnd: isize, attribute: u32, on: bool) {
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    let value = i32::from(on);
    unsafe {
        DwmSetWindowAttribute(
            hwnd as _,
            attribute,
            (&raw const value).cast(),
            size_of::<i32>() as u32,
        );
    }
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
    more_keys: std::collections::BTreeMap<apply::Action, String>,
    #[serde(default)]
    options: options::Options,
    #[serde(default)]
    panel: panel::Design,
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
            more_keys: Default::default(),
            options: Default::default(),
            panel: Default::default(),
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
        let mut s: Self = serde_json::from_slice(data)?;
        s.panel.repair();
        if s.options.template == options::OLD_TEMPLATE {
            s.options.template = options::TEMPLATE.into();
        }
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
        // Checks run on made-up settings that must never reach the player's profile.
        if std::env::args().any(|a| a == "--self-test" || a == "--benchmark-video") {
            return Ok(());
        }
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
    Record,
    Quick,
    Exit,
    Done(notify::Toast),
    /// Writing ended, capture is no longer needed for it.
    RecordClosed(record::Ending),
    Recorded(Result<u64, String>, String),
    OpenPreferences,
    Space(u64),
    Clips(Vec<clips::Clip>),
    Thumb(u64, usize, Vec<u8>),
}
const MAX_QUEUE: usize = 4;
/// The last seconds before now, by capture time, on every display and part.
fn latest(mut pieces: [Vec<Clip>; 2], seconds: usize) -> [Vec<Clip>; 2] {
    let ends = pieces.iter().flatten().filter_map(|c| c.0.last());
    if let Some(end) = ends.map(|s| s.end).max() {
        let span = Duration::from_secs(seconds as u64) - Duration::from_millis(500);
        for c in pieces.iter_mut().flatten() {
            c.0.retain(|s| end.saturating_duration_since(s.end) < span);
        }
        for list in &mut pieces {
            list.retain(|c| !c.0.is_empty());
        }
    }
    pieces
}
/// What one quick save writes. `wide` joins exactly two equal clips.
fn quick_parts(which: usize, mut pieces: [Vec<Clip>; 2]) -> (Vec<(usize, Clip)>, bool) {
    // Seconds around a brief mode switch are noise unless nothing else exists.
    for list in &mut pieces {
        if list.iter().any(|c| c.0.len() >= 3) {
            list.retain(|c| c.0.len() >= 3);
        } else {
            list.retain(|c| !c.0.is_empty());
        }
    }
    if which < 2 {
        let list = std::mem::take(&mut pieces[which]);
        return (list.into_iter().map(|c| (which, c)).collect(), false);
    }
    if let [[a], [b]] = pieces.each_ref().map(Vec::as_slice) {
        let longest = a.0.len().max(b.0.len());
        let recent = |c: &Clip| c.0.last().unwrap().end;
        let (x, y) = (recent(a), recent(b));
        let pair = buffer::pair([a.clone(), b.clone()]);
        let common = pair[0].0.len().min(pair[1].0.len());
        // Join only what both displays have. If that would drop a noticeable
        // part of either history, keep every display in full instead.
        if common > 0 && common + 10 >= longest && x.max(y) - x.min(y) <= Duration::from_secs(4) {
            let [a, b] = pair;
            return (vec![(0, a.last(common)), (1, b.last(common))], which == 3);
        }
    }
    let parts = pieces
        .into_iter()
        .enumerate()
        .flat_map(|(i, list)| list.into_iter().map(move |c| (i, c)))
        .collect();
    (parts, false)
}
#[derive(Clone, Copy, PartialEq)]
enum Exit {
    No,
    AfterSaving,
    Now,
}
struct Job {
    parts: Vec<(usize, Clip)>,
    wide: bool,
    tracks: audio::Snapshot,
    leading: usize,
    trailing: usize,
    order: [usize; 2],
    mix: bool,
    stems: bool,
    qp: u32,
    fps: [u32; 2],
    options: options::Options,
    /// The name was typed by hand.
    named: bool,
    stamp: options::Stamp,
    note: Option<String>,
}
#[test]
fn quick_save_keeps_everything() {
    let now = Instant::now();
    let clip = |from: u64, to: u64| {
        Clip(
            (from + 1..=to)
                .map(|sec| buffer::Segment {
                    codec: Default::default(),
                    backend: Default::default(),
                    fps: 60,
                    run: 0,
                    data: std::sync::Arc::from([1u8]),
                    end: now + Duration::from_secs(sec),
                })
                .collect(),
        )
    };
    let plan = |which, a: Vec<Clip>, b: Vec<Clip>| {
        let (parts, wide) = quick_parts(which, [a, b]);
        let sizes: Vec<_> = parts.into_iter().map(|(i, c)| (i, c.0.len())).collect();
        (sizes, wide)
    };
    // One display never waits for, or gets cut to, the other.
    let full = || vec![clip(0, 300)];
    assert_eq!(
        plan(0, full(), vec![clip(298, 300)]),
        (vec![(0, 300)], false)
    );
    assert_eq!(plan(1, full(), vec![]), (vec![], false));
    for which in [2, 3] {
        let wide = which == 3;
        assert_eq!(
            plan(which, full(), vec![clip(1, 301)]),
            (vec![(0, 299), (1, 299)], wide)
        );
        // Just reconnected, disconnected, and unplugged a minute ago.
        for (b, expected) in [
            (vec![clip(295, 300)], vec![(0, 300), (1, 5)]),
            (vec![], vec![(0, 300)]),
            (vec![clip(0, 240)], vec![(0, 300), (1, 240)]),
        ] {
            assert_eq!(plan(which, full(), b), (expected, false));
        }
        // A resolution change on the first display.
        assert_eq!(
            plan(which, vec![clip(0, 280), clip(282, 300)], full()),
            (vec![(0, 280), (0, 18), (1, 300)], false)
        );
    }
    let game = || vec![clip(0, 280), clip(281, 282), clip(283, 300)];
    assert_eq!(plan(0, game(), vec![]).0, [(0, 280), (0, 17)]);
    assert_eq!(plan(0, vec![clip(0, 1)], vec![]).0, [(0, 1)]);
    let sizes = |p: [Vec<Clip>; 2]| p.map(|l| l.iter().map(|c| c.0.len()).collect::<Vec<_>>());
    assert_eq!(
        sizes(latest([game(), full()], 30)),
        [vec![10, 1, 17], vec![30]]
    );
    assert_eq!(
        sizes(latest([full(), vec![clip(0, 240)]], 30)),
        [vec![30], vec![]]
    );
    assert_eq!(
        sizes(latest([vec![], vec![clip(0, 5)]], 30)),
        [vec![], vec![5]]
    );
}
struct App {
    watches: [health::Watch; 2],
    sleep_ticks: u64,
    monitoring: std::sync::Arc<std::sync::atomic::AtomicBool>,
    benchmark: bool,
    monitor: Option<metrics::Monitor>,
    startup_enabled: bool,
    hide_after_paint: bool,
    context: egui::Context,
    editor: editor::Editor,
    engine: Option<audio::Engine>,
    pinned: audio::Snapshot,
    omit: std::collections::BTreeSet<String>,
    layout: display::Layout,
    live_layout: display::Layout,
    _tray: TrayIcon,
    items: Vec<MenuItem>,
    keys: GlobalHotKeyManager,
    extra: Vec<Option<HotKey>>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    cfg: Settings,
    prefs: Option<preferences::Prefs>,
    view: panel::View,
    game: Option<String>,
    focused: bool,
    grace: Option<Instant>,
    hidden_at: Option<Instant>,
    // Frames painted since the window was asked to appear, while it is still cloaked.
    cloaked: Option<u8>,
    // Colour of the tray, window and shortcut icons as last drawn.
    icon: Option<([u8; 3], bool)>,
    record: Option<record::Recording>,
    // Recordings whose files are still being assembled.
    assembling: usize,
    rec: [Option<Recorder>; 2],
    frozen: [Clip; 2],
    // The same moments on both displays, for two-screen selections only.
    paired: [Clip; 2],
    pieces: [Vec<Clip>; 2],
    exit: Exit,
    failed: bool,
    chosen: usize,
    start: usize,
    end: usize,
    visible: bool,
    thumbs: [Option<egui::TextureHandle>; 2],
    generation: u64,
    busy: bool,
    queue: std::collections::VecDeque<Job>,
    hwnd: isize,
    overlay_capture: OverlayCapture,
    smoke: Option<smoke::Smoke>,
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
        look::install(&ctx);
        let hwnd = match cc.window_handle()?.as_raw() {
            RawWindowHandle::Win32(w) => w.hwnd.get(),
            _ => return Err("Expected a Win32 overlay window".into()),
        };
        // The self-test draws only synthetic content, which design checks may capture.
        let overlay_capture = if std::env::args().any(|a| a == "--self-test") {
            OverlayCapture::Shared
        } else {
            OverlayCapture::Hidden
        };
        let overlay_capture = overlay_capture
            .apply(hwnd)
            .unwrap_or(OverlayCapture::Unknown);
        cloak(hwnd, true);
        // The panel slides by itself. Windows would add its minimize animation on top.
        dwm(
            hwnd,
            windows_sys::Win32::Graphics::Dwm::DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            true,
        );
        let (tx, rx) = mpsc::channel();
        let menu = Menu::new();
        let mut items = Vec::new();
        for (id, label) in [
            ("show", "Rewind    Alt + \\"),
            (
                "record",
                crate::language::tr("Начать / остановить запись", "Start / stop recording"),
            ),
            (
                "pause",
                crate::language::tr("Включить / выключить откаты", "Turn replays on / off"),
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
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Rewind")
            .with_icon(Icon::from_rgba(
                logo::pixels(32, look::VIOLET, false),
                32,
                32,
            )?)
            .build()?;
        let (c, t) = (ctx.clone(), tx.clone());
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            post(
                &c,
                &t,
                match e.id.0.as_str() {
                    "record" => Event::Record,
                    "pause" => Event::Pause,
                    "quick" => Event::Quick,
                    "settings" => Event::OpenPreferences,
                    "exit" => Event::Exit,
                    _ => Event::Toggle,
                },
            )
        }));
        let keys = GlobalHotKeyManager::new()?;
        let mut trouble = None;
        let mut first = false;
        let (c, t) = (ctx.clone(), tx.clone());
        GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
            if e.state == HotKeyState::Pressed {
                let _ = t.send(Event::Hot(e.id));
                c.request_repaint();
            }
        }));
        let smoke = smoke::Smoke::from_args();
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
            // Only a real installation registers itself, and only the very first time.
            first = !profile::path().exists();
            let register = first
                && profile::portable_dir().is_none()
                && std::env::var_os("REWIND_INSTANCE").is_none();
            match profile::open() {
                Ok((mut cfg, recovered)) => {
                    if register && startup::set(true).is_err() {
                        journal::write("startup registration failed");
                    }
                    if first {
                        let _ = cfg.save();
                    }
                    if !recovered && cfg.options.record_on_start {
                        cfg.paused = false;
                    }
                    if recovered {
                        language::set(cfg.english);
                        trouble = Some((
                            crate::language::tr(
                                "Настройки восстановлены из копии",
                                "Settings restored from backup",
                            ),
                            crate::language::tr("Откаты выключены", "Replays are off").to_owned(),
                        ));
                        journal::write("profile restored on pause");
                    }
                    cfg
                }
                Err(e) => {
                    trouble = Some((
                        crate::language::tr(
                            "Настройки не читаются, откаты выключены",
                            "Settings unreadable, replays are off",
                        ),
                        e.to_string(),
                    ));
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
            prefs: None,
            view: panel::View {
                opened: Some(Instant::now()),
                ..Default::default()
            },
            game: None,
            focused: false,
            grace: None,
            hidden_at: None,
            cloaked: Some(0),
            icon: None,
            record: None,
            assembling: 0,
            cfg,
            rec: Default::default(),
            frozen: Default::default(),
            paired: Default::default(),
            pieces: Default::default(),
            exit: Exit::No,
            failed: false,
            chosen: 0,
            start: 0,
            end: 0,
            visible: !tray_mode,
            engine: None,
            pinned: Default::default(),
            omit: Default::default(),
            thumbs: Default::default(),
            generation: 0,
            busy: false,
            queue: Default::default(),
            smoke,
            hwnd,
            overlay_capture,
        };
        a.translate();
        a.bind();
        a.restart();
        if let Some((title, detail)) = trouble {
            a.warn(title, detail);
        } else if first && a.capturing() {
            // Nobody should find out later that recording starts by itself.
            a.say(
                crate::language::tr("Идёт запись экрана и звука", "Recording screen and audio"),
                if a.cfg.sound.mic {
                    crate::language::tr(
                        "Только в память, микрофон включён",
                        "In memory only, microphone is on",
                    )
                } else {
                    crate::language::tr("Только в память", "In memory only")
                },
                notify::Tone::Info,
            );
        }
        if a.smoke.is_none() && !a.benchmark {
            a.rescue(&ctx);
        }
        if a.visible && a.smoke.is_none() {
            a.remember_game();
            a.cover();
            a.refresh(&ctx);
        }
        Ok(a)
    }
    fn translate(&mut self) {
        language::set(self.cfg.english);
        self.layout = display::layout(self.layout.modes);
        self.live_layout = display::layout(self.live_layout.modes);
        self.items[0].set_text(format!("Rewind    {}", self.cfg.options.menu_key));
        for (item, label) in self.items.iter().skip(1).zip([
            crate::language::tr("Начать / остановить запись", "Start / stop recording"),
            crate::language::tr("Включить / выключить откаты", "Turn replays on / off"),
            crate::language::tr("Сохранить откат", "Save replay"),
            crate::language::tr("Настройки", "Settings"),
            crate::language::tr("Выйти", "Exit"),
        ]) {
            item.set_text(label);
        }
    }
    /// Redraw the mark wherever Windows shows it. Cheap when the colour is unchanged.
    fn brand(&mut self, ctx: &egui::Context) {
        let color = look::readable(self.cfg.panel.accent);
        let recording = self.record.is_some();
        if self.icon == Some((color, recording)) {
            return;
        }
        let repaint = self.icon.is_none_or(|(c, _)| c != color);
        self.icon = Some((color, recording));
        let mut mark = logo::pixels(32, color, false);
        if recording {
            logo::badge(&mut mark, 32);
        }
        let _ = self._tray.set_tooltip(Some(if recording {
            crate::language::tr("Rewind, идёт запись", "Rewind, recording")
        } else {
            "Rewind"
        }));
        if let Ok(icon) = Icon::from_rgba(mark, 32, 32) {
            let _ = self._tray.set_icon(Some(icon));
        }
        if !repaint {
            return;
        }
        ctx.send_viewport_cmd(V::Icon(Some(std::sync::Arc::new(egui::IconData {
            rgba: logo::pixels(64, color, true),
            width: 64,
            height: 64,
        }))));
        if self.smoke.is_none() && !self.benchmark && std::env::var_os("REWIND_INSTANCE").is_none()
        {
            shortcut::follow(color);
        }
    }
    fn unbind(&mut self) {
        for h in self.extra.iter_mut().filter_map(Option::take) {
            let _ = self.keys.unregister(h);
        }
    }
    /// Short notice at the top right. Always shown as an answer to a visible panel.
    fn say(&self, title: &str, detail: impl Into<String>, tone: notify::Tone) {
        if self.smoke.is_none() && !self.benchmark && (self.visible || self.cfg.options.notify) {
            notify::show(self.toast(title, detail.into(), tone));
        }
    }
    fn toast(&self, title: &str, detail: String, tone: notify::Tone) -> notify::Toast {
        notify::Toast {
            title: title.into(),
            detail,
            tone,
            clear: self.cfg.panel.clear,
            accent: self.cfg.panel.accent,
            shared: self.overlay_capture == OverlayCapture::Shared,
        }
    }
    fn warn(&self, title: &str, detail: impl Into<String>) {
        self.say(title, detail, notify::Tone::Warn);
    }
    fn persist(&mut self) {
        if self.smoke.is_none()
            && let Err(e) = self.cfg.save()
        {
            self.warn(
                crate::language::tr("Настройки не сохранились", "Settings not saved"),
                e.to_string(),
            );
        }
    }
    fn bind(&mut self) {
        self.unbind();
        self.extra.clear();
        self.view.unbound = None;
        if self.smoke.is_some() || self.benchmark {
            self.extra = vec![None; apply::Action::ALL.len()];
            return;
        }
        for action in apply::Action::ALL {
            let s = self.cfg.key(action).trim();
            let h = s
                .parse::<HotKey>()
                .ok()
                .filter(|h| self.keys.register(*h).is_ok());
            if !s.is_empty() && h.is_none() {
                self.view.unbound = Some(s.replace('+', " + "));
            }
            self.extra.push(h);
        }
    }
    fn perform(&mut self, ctx: &egui::Context, action: apply::Action) {
        use apply::Action::*;
        match action {
            Menu => self.toggle(ctx),
            Pause => self.pause(),
            Mic => self.toggle_mic(),
            Save => self.save(ctx, Some(self.cfg.options.last)),
            Record => self.toggle_record(ctx),
            SaveShort => self.save(ctx, Some(15)),
            SaveMinute => self.save(ctx, Some(60)),
            SaveAll => self.save(ctx, Some(self.cfg.options.seconds)),
            Screen => self.next_screen(),
            Folder => self.launch(ctx, self.cfg.options.folder()),
            Settings => {
                self.view.closing = None;
                if !self.visible {
                    self.reveal(ctx);
                }
                self.open_settings();
                self.peek(ctx);
            }
            Trim => {
                self.view.closing = None;
                if !self.visible {
                    self.reveal(ctx);
                }
                self.close_settings();
                self.open_trim();
            }
        }
    }
    /// The next choice that can really be recorded, announced because nothing else shows it.
    fn next_screen(&mut self) {
        let connected = self.live_layout.connected();
        let choices: Vec<_> = (0..4)
            .filter(|q| match q {
                0 | 1 => connected.contains(q) && self.cfg.enabled[*q],
                _ => connected.len() == 2 && self.cfg.enabled == [true, true],
            })
            .collect();
        let at = choices.iter().position(|q| *q == self.cfg.quick);
        let Some(next) = choices.get(at.map_or(0, |i| (i + 1) % choices.len())) else {
            return;
        };
        self.cfg.quick = *next;
        if let Some(p) = &mut self.prefs {
            p.draft.quick = *next;
        }
        self.persist();
        if self.editor.open {
            self.select(*next);
        }
        let name = match next {
            2 => crate::language::tr("Оба экрана, два файла", "Both screens, two files"),
            3 => crate::language::tr("Оба экрана, 32:9", "Both screens, 32:9"),
            i => &self.live_layout.names[*i],
        };
        self.say(
            crate::language::tr("Экран для записи", "Recorded screen"),
            name,
            notify::Tone::Info,
        );
    }
    fn clear(&mut self) {
        self.editor = Default::default();
        self.frozen = Default::default();
        self.paired = Default::default();
        self.pieces = Default::default();
        self.pinned.clear();
        self.omit.clear();
        self.start = 0;
        self.end = 0;
    }
    fn restart(&mut self) {
        self.clear();
        self.thumbs = Default::default();
        self.view.peeked = None;
        self.generation += 1;
        self.rec = Default::default();
        self.engine = None;
        self.watches = Default::default();
        self.sleep_ticks = health::sleep_ticks();
        if self.smoke.is_none() {
            self.monitoring
                .store(self.capturing(), std::sync::atomic::Ordering::Release);
            if self.capturing() {
                self.health(display::modes());
            }
            return;
        }
        if !self.cfg.paused {
            for i in 0..2 {
                if self.cfg.enabled[i] {
                    match Recorder::start(i, self.cfg.fps[i], self.cfg.qp, self.smoke.is_some()) {
                        Ok(r) => self.rec[i] = Some(r),
                        Err(e) => eprintln!("{e}"),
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
        if let Some(p) = &mut self.prefs {
            p.draft.sound.mic = on;
        }
        self.persist();
        if !self.visible {
            self.say(
                if on {
                    crate::language::tr("Микрофон включён", "Microphone on")
                } else {
                    crate::language::tr("Микрофон выключен", "Microphone off")
                },
                "",
                notify::Tone::Info,
            );
        }
    }
    fn pause(&mut self) {
        self.cfg.paused = !self.cfg.paused;
        if self.record.is_some() {
            // The recording keeps its encoder. Only the history comes or goes.
            self.clear();
            self.health(self.live_layout.modes);
        } else {
            self.restart();
        }
        self.persist();
        if !self.visible {
            let (title, detail) = if self.cfg.paused {
                (
                    crate::language::tr("Откаты выключены", "Replays off"),
                    crate::language::tr("История очищена", "History cleared"),
                )
            } else {
                (
                    crate::language::tr("Откаты включены", "Replays on"),
                    crate::language::tr("Буфер снова наполняется", "The buffer is filling again"),
                )
            };
            self.say(title, detail, notify::Tone::Info);
        }
    }
    /// Finish recordings left behind by a crash or a power cut.
    fn rescue(&mut self, ctx: &egui::Context) {
        let found = record::abandoned(&self.cfg.options.folder());
        self.assembling += found.len();
        if found.is_empty() {
            return;
        }
        journal::write("assembling an interrupted recording");
        let (c, t) = (ctx.clone(), self.tx.clone());
        thread::spawn(move || {
            for r in found {
                let name = crate::language::tr("восстановлена после сбоя", "recovered");
                post(&c, &t, Event::Recorded(r.rescue(), name.into()));
            }
        });
    }
    fn capturing(&self) -> bool {
        !self.cfg.paused || self.record.is_some()
    }
    fn unfinished(&self) -> bool {
        self.busy || self.record.is_some() || self.assembling > 0
    }
    /// Stop capture for good. Queued clips hold their own data.
    fn release(&mut self) {
        self.monitoring
            .store(false, std::sync::atomic::Ordering::Release);
        self.rec = Default::default();
        self.watches = Default::default();
        self.engine = None;
    }
    fn toggle_record(&mut self, ctx: &egui::Context) {
        if self.smoke.is_some() || self.exit != Exit::No {
            return;
        }
        if let Some(r) = &mut self.record {
            r.stop();
            return;
        }
        if !self.visible {
            self.remember_game();
        }
        let connected = self.live_layout.connected();
        let screens: Vec<_> = (0..2)
            .filter(|i| self.cfg.quick >= 2 || *i == self.cfg.quick)
            .filter(|i| self.cfg.enabled[*i] && connected.contains(i))
            .collect();
        let title = crate::language::tr("Запись не началась", "Recording did not start");
        if screens.is_empty() {
            self.warn(
                title,
                crate::language::tr("Выбранный экран недоступен", "The screen is unavailable"),
            );
            return;
        }
        let game = self.game.clone().unwrap_or_else(game::desktop);
        let plan = record::Plan {
            options: self.cfg.options.for_recording(),
            stamp: options::Stamp::now(game.clone()),
            mix: self.cfg.sound.mix,
            stems: self.cfg.sound.stems,
            screens,
        };
        let (c, t) = (ctx.clone(), self.tx.clone());
        let (c2, t2) = (ctx.clone(), self.tx.clone());
        let started = record::Recording::start(
            plan,
            move |ending| post(&c, &t, Event::RecordClosed(ending)),
            move |result| post(&c2, &t2, Event::Recorded(result, game)),
        );
        match started {
            Ok(r) => self.record = Some(r),
            Err(e) => {
                self.warn(title, e);
                return;
            }
        }
        if self.cfg.paused {
            self.restart();
        } else if self.cfg.options.record_before {
            self.head_start();
        }
        self.attach();
        journal::write("recording started");
        self.say(
            crate::language::tr("Запись началась", "Recording started"),
            match self.cfg.quick {
                i @ 0..2 => self.live_layout.names[i].clone(),
                _ => crate::language::tr("Оба экрана, два файла", "Both screens, two files").into(),
            },
            notify::Tone::Info,
        );
    }
    /// Connect the recording to every buffer that does not feed it yet.
    fn attach(&mut self) {
        self.feed(None);
    }
    fn head_start(&mut self) {
        self.feed(Some(self.cfg.options.last));
    }
    fn feed(&mut self, past: Option<usize>) {
        let Some(mut r) = self.record.take() else {
            return;
        };
        if !r.stopping {
            let cut = past.map(|s| Instant::now() - Duration::from_secs(s as u64));
            for screen in r.screens.clone() {
                let Some(ring) = self.ring(screen) else {
                    continue;
                };
                // Under one lock nothing is missed or repeated between past and future.
                let mut ring = ring.lock().unwrap();
                if ring.tap.is_some() {
                    continue;
                }
                let tap = r.tap(screen);
                if let Some(cut) = cut {
                    for s in ring.snapshot().0.iter().filter(|s| s.end > cut) {
                        tap.send(s);
                    }
                }
                ring.tap = Some(tap);
            }
            if let Some(engine) = &self.engine {
                let mut state = engine.state.lock().unwrap();
                if state.tap.is_none() {
                    let tx = r.sound();
                    if let Some(cut) = cut {
                        // A second more, because video seconds are stamped at their end.
                        let cut = cut - Duration::from_secs(1);
                        for (name, packets) in state.snapshot() {
                            for p in packets.into_iter().filter(|p| p.at > cut) {
                                let _ = tx.send(record::Feed::Audio(name.clone(), p));
                            }
                        }
                    }
                    state.tap = Some(tx);
                }
            }
        }
        self.record = Some(r);
    }
    fn record_closed(&mut self, ending: record::Ending) {
        self.record = None;
        self.assembling += 1;
        for i in 0..2 {
            if let Some(ring) = self.ring(i) {
                ring.lock().unwrap().tap = None;
            }
        }
        if let Some(engine) = &self.engine {
            engine.state.lock().unwrap().tap = None;
        }
        match ending {
            record::Ending::Asked => {}
            record::Ending::DiskFull => self.warn(
                crate::language::tr("Запись остановлена", "Recording stopped"),
                crate::language::tr("На диске почти нет места", "The disk is almost full"),
            ),
            record::Ending::Failed => self.warn(
                crate::language::tr("Запись прервалась", "Recording interrupted"),
                crate::language::tr("Не удалось записать на диск", "Could not write to disk"),
            ),
        }
        if self.exit != Exit::No {
            self.release();
        } else if self.cfg.paused {
            self.restart();
        }
    }
    fn recorded(&mut self, ctx: &egui::Context, result: Result<u64, String>, game: String) {
        self.assembling = self.assembling.saturating_sub(1);
        match result {
            Ok(seconds) => {
                if self.cfg.options.chime {
                    notify::chime();
                }
                self.say(
                    crate::language::tr("Запись сохранена", "Recording saved"),
                    format!("{}, {game}", panel::duration(seconds as usize)),
                    notify::Tone::Done,
                );
            }
            Err(e) => {
                journal::write("recording not assembled");
                self.failed = true;
                self.warn(
                    crate::language::tr("Запись не собралась", "Recording not assembled"),
                    e.lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(120)
                        .collect::<String>(),
                );
            }
        }
        if self.visible {
            self.refresh(ctx);
        }
        self.leave(ctx);
    }
    /// Close once everything asked for before Exit is on disk.
    fn leave(&mut self, ctx: &egui::Context) {
        if self.exit != Exit::AfterSaving || self.unfinished() {
            return;
        }
        self.exit = Exit::Now;
        // Leave time to read the failure notice.
        let delay = if self.failed { 8 } else { 0 };
        let (c, t) = (ctx.clone(), self.tx.clone());
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(delay));
            post(&c, &t, Event::Exit);
        });
    }
    /// Clips already requested are written before the process ends. Asking
    /// again closes at once.
    fn quit(&mut self, ctx: &egui::Context) {
        if !self.unfinished() || self.exit != Exit::No {
            self.exit = Exit::Now;
            ctx.send_viewport_cmd(V::Close);
            return;
        }
        self.exit = Exit::AfterSaving;
        self.failed = false;
        if self.visible {
            self.toggle(ctx);
        }
        match &mut self.record {
            // Capture goes on for the last second and ends with the recording.
            Some(r) => r.stop(),
            None => self.release(),
        }
        let _ = self._tray.set_tooltip(Some(crate::language::tr(
            "Rewind • сохраняет клипы перед выходом",
            "Rewind • saving clips before exit",
        )));
        self.say(
            crate::language::tr("Сохраняю клипы и закрываюсь", "Saving clips, then closing"),
            crate::language::tr("«Выйти» ещё раз закроет сразу", "Exit again closes now"),
            notify::Tone::Info,
        );
    }
    /// The live buffer, or the one left by an interrupted encoder.
    fn ring(&self, i: usize) -> Option<std::sync::Arc<std::sync::Mutex<buffer::Ring>>> {
        self.rec[i]
            .as_ref()
            .map(|r| r.ring.clone())
            .or_else(|| self.watches[i].history().cloned())
    }
    fn clip(&self, i: usize) -> Clip {
        self.ring(i)
            .map(|r| r.lock().unwrap().snapshot())
            .unwrap_or_default()
    }
    fn live_audio(&self) -> audio::Snapshot {
        self.engine
            .as_ref()
            .map(audio::Engine::snapshot)
            .unwrap_or_default()
    }
    /// Separate streams of one display, oldest first. Usually just one.
    fn pieces(&self, i: usize) -> Vec<Clip> {
        if self.cfg.paused {
            return Vec::new();
        }
        self.watches[i]
            .older()
            .iter()
            .map(|r| r.lock().unwrap().snapshot())
            .chain([self.clip(i)])
            .filter(|c| !c.0.is_empty())
            .collect()
    }
    /// The chosen screen, or the other one when the chosen has nothing recorded.
    fn wanted(&self) -> usize {
        match self.cfg.quick {
            i @ 0..2 if self.pieces(i).is_empty() && !self.pieces(1 - i).is_empty() => 1 - i,
            i => i,
        }
    }
    fn clips(&self) -> &[Clip; 2] {
        if self.chosen >= 2 {
            &self.paired
        } else {
            &self.frozen
        }
    }
    fn freeze(&mut self) {
        self.clear();
        self.layout = display::layout(self.live_layout.modes);
        self.pieces = [self.pieces(0), self.pieces(1)];
        // Opening the overlay can itself switch the resolution of a game, so
        // start with the longest part instead of the newest one.
        self.frozen = std::array::from_fn(|i| {
            let best = self.pieces[i].iter().max_by_key(|c| c.0.len());
            best.cloned().unwrap_or_default()
        });
        self.paired = buffer::pair(self.frozen.clone());
        self.pinned = self.live_audio();
        let both = self.paired.iter().all(|c| !c.0.is_empty());
        self.chosen = match self.cfg.quick {
            q @ 2.. if both => q,
            q => {
                let first = if q < 2 { q } else { self.layout.primary };
                if self.frozen[first].0.is_empty() {
                    1 - first
                } else {
                    first
                }
            }
        };
        self.end = self.len() * 10;
        self.start = self.end.saturating_sub(self.cfg.options.last * 10);
    }
    /// Show another display in the editor, keeping the distance to the present.
    fn select(&mut self, i: usize) {
        let before = self.len() * 10;
        self.chosen = i;
        let after = self.len() * 10;
        self.start = after
            .saturating_sub(before - self.start)
            .min(after.saturating_sub(1));
        self.end = after
            .saturating_sub(before - self.end)
            .max(self.start + 1)
            .min(after);
        self.edit();
    }
    /// Position of the shown part and the number of parts for one display.
    fn piece(&self, i: usize) -> (usize, usize) {
        let list = &self.pieces[i];
        let last = |c: &Clip| c.0.last().map(|s| s.end);
        let at = list.iter().position(|c| last(c) == last(&self.frozen[i]));
        (at.unwrap_or(0), list.len())
    }
    fn next_piece(&mut self, i: usize) {
        let (at, count) = self.piece(i);
        if count < 2 {
            return;
        }
        self.frozen[i] = self.pieces[i][(at + 1) % count].clone();
        self.paired = buffer::pair(self.frozen.clone());
        self.start = 0;
        self.end = self.len() * 10;
        self.edit();
    }
    fn len(&self) -> usize {
        if self.chosen >= 2 {
            self.paired.iter().map(|c| c.0.len()).min().unwrap()
        } else {
            self.frozen[self.chosen].0.len()
        }
    }
    /// The last `seconds` of the chosen screen, or the trimmed selection without them.
    fn save(&mut self, ctx: &egui::Context, seconds: Option<usize>) {
        let quick = seconds.is_some();
        if self.smoke.is_some() {
            return;
        }
        if self.busy && self.queue.len() >= MAX_QUEUE {
            self.warn(
                crate::language::tr("Откат не сохранён", "Replay not saved"),
                crate::language::tr("Очередь сохранения заполнена", "The save queue is full"),
            );
            return;
        }
        if quick && !self.visible {
            self.remember_game();
        }
        let (parts, wide) = if let Some(seconds) = seconds {
            quick_parts(
                self.wanted(),
                latest(
                    [self.pieces(0), self.pieces(1)],
                    seconds.min(self.cfg.options.seconds),
                ),
            )
        } else {
            let n = self.len();
            if self.start >= self.end || self.end > n * 10 {
                return;
            }
            let range = self.start / 10..self.end.div_ceil(10);
            let parts = self
                .clips()
                .iter()
                .enumerate()
                .filter(|(i, _)| self.chosen >= 2 || *i == self.chosen)
                .map(|(i, c)| (i, c.last(n).range(range.start, range.end)))
                .collect();
            (parts, self.chosen == 3)
        };
        if parts.is_empty() {
            self.warn(
                crate::language::tr("Откат не сохранён", "Replay not saved"),
                if self.cfg.paused {
                    crate::language::tr("Откаты выключены", "Replays are off")
                } else {
                    crate::language::tr(
                        "Нет записи с выбранного экрана",
                        "No recording of the selected screen",
                    )
                },
            );
            return;
        }
        if quick {
            self.view.flash = Some(Instant::now());
        }
        let (leading, trailing) = if quick {
            (0, 0)
        } else {
            (self.start % 10, (10 - self.end % 10) % 10)
        };
        let note = if !quick || self.live_layout.connected().len() == 1 {
            None
        } else if let Some(only) = [0, 1]
            .into_iter()
            .find(|i| parts.iter().all(|(s, _)| s == i))
        {
            // Said only when the clip differs from what was chosen.
            (self.cfg.quick != only).then(|| {
                tr_format!(
                    "Сохранён {} экран",
                    "Saved the {} screen",
                    self.live_layout.names[only].to_lowercase()
                )
            })
        } else if self.cfg.quick == 3 && !wide {
            Some(
                crate::language::tr(
                    "Экраны сохранены отдельными файлами",
                    "Screens saved as separate files",
                )
                .into(),
            )
        } else {
            None
        };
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
        let name = if quick {
            String::new()
        } else {
            std::mem::take(&mut self.editor.name)
        };
        let options = self.cfg.options.named(&name);
        let job = Job {
            named: options.template != self.cfg.options.template,
            parts,
            wide,
            tracks,
            leading,
            trailing,
            order,
            mix,
            stems,
            qp,
            fps: self.cfg.fps,
            options,
            stamp: options::Stamp::now(self.game.clone().unwrap_or_else(game::desktop)),
            note,
        };
        if self.busy {
            // The replay is already pinned here. It only waits for the encoder.
            self.queue.push_back(job);
            return;
        }
        self.export(ctx, job);
    }
    fn saving(&self) -> String {
        if self.queue.is_empty() {
            crate::language::tr("Сохранение…", "Saving…").into()
        } else {
            tr_format!(
                "Сохранение… В очереди {}",
                "Saving… {} queued",
                self.queue.len()
            )
        }
    }
    fn export(&mut self, ctx: &egui::Context, job: Job) {
        let Job {
            mut parts,
            wide,
            tracks,
            leading,
            trailing,
            order,
            mix,
            stems,
            qp,
            fps,
            options,
            named,
            stamp,
            note,
        } = job;
        self.busy = true;
        let longest = parts.iter().map(|(_, c)| c.0.len()).max().unwrap_or(0);
        let length = (longest * 10 - leading - trailing).div_ceil(10);
        let done = self.toast(
            note.as_deref()
                .unwrap_or(crate::language::tr("Клип сохранён", "Clip saved")),
            format!(
                "{}, {}",
                panel::duration(length),
                if named {
                    &options.template
                } else {
                    stamp.game()
                }
            ),
            notify::Tone::Done,
        );
        let (t, c) = (self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            let id = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis();
            let mut run = || -> Result<(), String> {
                let video: u64 = parts
                    .iter()
                    .flat_map(|(_, clip)| &clip.0)
                    .map(|s| s.data.len() as u64)
                    .sum();
                let lanes = if tracks.is_empty() {
                    0
                } else {
                    usize::from(mix) + usize::from(stems) * tracks.len()
                };
                let seconds = if wide {
                    parts[0].1.0.len()
                } else {
                    parts.iter().map(|(_, c)| c.0.len()).sum()
                };
                let audio = seconds as u64 * 24_000 * lanes as u64;
                let mut batch =
                    publication::Batch::new(&options.target(&stamp), id, video + audio)?;
                if wide {
                    if parts[0].0 != order[0] {
                        parts.swap(0, 1);
                    }
                    let right = parts.pop().unwrap().1;
                    let left = parts.pop().unwrap().1;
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
                            leading,
                            trailing,
                            ..Default::default()
                        },
                    )?;
                    return batch.publish();
                }
                let several = parts.len() > 1;
                let mut written = [0; 2];
                for n in 0..parts.len() {
                    let (i, clip) = parts[n].clone();
                    written[i] += 1;
                    // Parts of one display are numbered from the oldest.
                    let label = if parts.iter().filter(|(s, _)| *s == i).count() > 1 {
                        format!("{}-part{}", i + 1, written[i])
                    } else {
                        (i + 1).to_string()
                    };
                    let p = batch.path(options.available(&stamp, &label, several)?)?;
                    mux::export(
                        clip,
                        &p,
                        &tracks,
                        mix,
                        stems,
                        mux::Edit {
                            qp,
                            fps: fps[i],
                            mbps: options.cbr.then_some(options.mbps[i]),
                            leading,
                            trailing,
                            ..Default::default()
                        },
                    )?
                }
                batch.publish()
            };
            let done = match run() {
                Ok(()) => done,
                Err(e) => {
                    journal::write("export failed");
                    notify::Toast {
                        title: crate::language::tr("Клип не сохранился", "Clip not saved").into(),
                        detail: e
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(120)
                            .collect(),
                        tone: notify::Tone::Warn,
                        ..done
                    }
                }
            };
            post(&c, &t, Event::Done(done));
        });
    }
    /// Cover the monitor the player is looking at.
    fn cover(&self) {
        use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};
        unsafe {
            let front = GetForegroundWindow();
            let monitor = MonitorFromWindow(front, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return;
            }
            let r = info.rcMonitor;
            // One pixel short: drivers turn an exact fit into opaque full-screen output.
            SetWindowPos(
                self.hwnd as _,
                HWND_TOPMOST,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top - 1,
                SWP_NOACTIVATE,
            );
        }
    }
    fn reveal(&mut self, ctx: &egui::Context) {
        self.hide_after_paint = false;
        self.visible = true;
        self.focused = false;
        self.hidden_at = None;
        self.view.opened = Some(Instant::now());
        self.view.closing = None;
        self.cloaked = Some(0);
        cloak(self.hwnd, true);
        if self.smoke.is_none() {
            self.live_layout = display::detect();
            self.remember_game();
            self.cover();
            self.refresh(ctx);
            if self.view.open == Some(panel::Widget::Screen) {
                self.peek(ctx);
            }
        }
        ctx.send_viewport_cmd(V::Visible(true));
        if self.smoke.is_none() {
            self.focus(ctx);
        }
    }
    /// Leave the screen but keep an unfinished edit for a quick return.
    fn hide(&mut self, ctx: &egui::Context) {
        // Off the screen first, so nothing else of the hiding is ever seen.
        cloak(self.hwnd, true);
        self.visible = false;
        self.view.closing = None;
        self.hidden_at = Some(Instant::now());
        self.monitor = None;
        self.view.drag = None;
        self.editor.pause();
        self.thumbs = Default::default();
        self.view.peeked = None;
        self.generation += 1;
        if self
            .prefs
            .as_mut()
            .is_some_and(|p| p.capture.take().is_some())
        {
            self.bind();
        }
        ctx.send_viewport_cmd(V::Visible(false));
    }
    fn toggle(&mut self, ctx: &egui::Context) {
        if !self.visible {
            self.reveal(ctx);
        } else if self.view.closing.take().is_some() {
            // Pressed again on the way out: come back.
            self.view.opened = Some(Instant::now());
        } else {
            self.close(ctx, false);
        }
    }
    fn close(&mut self, ctx: &egui::Context, keep: bool) {
        self.view.drag = None;
        self.view.closing = Some((Instant::now(), keep));
        ctx.request_repaint();
    }
    fn finish_closing(&mut self, ctx: &egui::Context, keep: bool) {
        self.hide(ctx);
        if !keep {
            self.close_settings();
            self.view.edit = false;
            self.clear();
        }
    }
}
impl eframe::App for App {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.; 4]
    }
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
            // Only finish saving after Exit. Nothing may start recording again.
            if self.exit != Exit::No
                && !matches!(
                    event,
                    Event::Exit | Event::Done(..) | Event::RecordClosed(_) | Event::Recorded(..)
                )
            {
                continue;
            }
            match event {
                Event::Health(modes) => self.health(modes),
                Event::Hot(id) => {
                    let hit = self
                        .extra
                        .iter()
                        .position(|h| h.is_some_and(|h| h.id() == id));
                    if let Some(i) = hit {
                        self.perform(ctx, apply::Action::ALL[i]);
                    }
                }
                Event::HideStartup => {
                    if !self.visible {
                        ctx.send_viewport_cmd(V::Visible(false))
                    }
                }
                Event::Show => {
                    self.hide_after_paint = false;
                    self.view.closing = None;
                    if self.visible {
                        self.focus(ctx)
                    } else {
                        self.reveal(ctx)
                    }
                }
                Event::Toggle => self.toggle(ctx),
                Event::Pause => self.pause(),
                Event::Record => self.toggle_record(ctx),
                Event::Quick => self.perform(ctx, apply::Action::Save),
                Event::Exit => self.quit(ctx),
                Event::OpenPreferences => self.perform(ctx, apply::Action::Settings),
                Event::Space(free) => self.view.space = Some(free),
                Event::Clips(list) => {
                    self.view.clips = list
                        .into_iter()
                        .map(|c| {
                            let image = egui::ColorImage::from_rgb(clips::SIZE, &c.pixels);
                            let name = c.path.display().to_string();
                            (
                                c.path,
                                c.seconds,
                                ctx.load_texture(name, image, Default::default()),
                            )
                        })
                        .collect()
                }
                Event::Done(toast) => {
                    let saved = toast.tone == notify::Tone::Done;
                    if saved && self.cfg.options.chime {
                        notify::chime();
                    }
                    if self.visible || self.cfg.options.notify {
                        notify::show(toast);
                    }
                    if self.visible {
                        self.refresh(ctx);
                    }
                    self.busy = false;
                    self.failed |= !saved;
                    if let Some(job) = self.queue.pop_front() {
                        self.export(ctx, job);
                    } else {
                        self.leave(ctx);
                    }
                }
                Event::RecordClosed(ending) => self.record_closed(ending),
                Event::Recorded(result, game) => self.recorded(ctx, result, game),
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
        self.brand(ctx);
        // Alt+F4 on the overlay follows the same rule as the tray menu.
        if self.unfinished()
            && self.exit != Exit::Now
            && ctx.input(|i| i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(V::CancelClose);
            self.quit(ctx);
        }
        if self.smoke.is_some() {
            self.smoke_step(ctx);
        } else if self.visible {
            match ctx.input(|i| i.viewport().focused) {
                Some(true) => self.focused = true,
                Some(false) if self.focused && self.grace.is_none_or(|t| Instant::now() > t) => {
                    self.focus_lost(ctx)
                }
                _ => {}
            }
        }
        if self.visible {
            if self.cfg.panel.has(panel::Widget::Load) {
                self.monitor.get_or_insert_with(metrics::Monitor::start);
            } else {
                self.monitor = None;
            }
            let lively = self.view.open == Some(panel::Widget::Audio);
            ctx.request_repaint_after(Duration::from_millis(if lively { 80 } else { 200 }));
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
        if !self.visible {
            return;
        }
        if let Some(frames) = &mut self.cloaked {
            *frames += 1;
            // Several buffers of the final size were presented before this pass.
            if *frames > 3 {
                self.cloaked = None;
                self.view.opened = Some(Instant::now());
                cloak(self.hwnd, false);
            } else {
                ui.ctx().request_repaint();
            }
        }
        self.screen(ui)
    }
}
fn main() -> eframe::Result {
    let arg = |flag: &str| std::env::args().any(|a| a == flag);
    if arg("--check-encoders") {
        std::process::exit(hardware_check::run());
    }
    // Used by the installer build for the entry in installed programs.
    if arg("--write-icon") {
        let path = std::env::args().skip_while(|a| a != "--write-icon").nth(1);
        let done = path.is_some_and(|p| std::fs::write(p, logo::ico(look::VIOLET)).is_ok());
        std::process::exit(i32::from(!done));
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
        persist_window: false,
        viewport: egui::ViewportBuilder::default()
            .with_title("Rewind")
            .with_icon(egui::IconData {
                rgba: logo::pixels(64, look::VIOLET, true),
                width: 64,
                height: 64,
            })
            .with_inner_size([1280., 720.])
            .with_transparent(true)
            .with_taskbar(false)
            .with_active(!tray && !arg("--self-test"))
            .with_mouse_passthrough(arg("--self-test") && !arg("--cover") && !arg("--blink"))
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
    old.options.template = options::OLD_TEMPLATE.into();
    let moved = Settings::decode(&serde_json::to_vec(&old).unwrap()).unwrap();
    assert_eq!(moved.options.template, options::TEMPLATE);
}

#[cfg(test)]
mod soak;
