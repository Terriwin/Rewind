//! The preferences process owns its window only. The recorder owns hotkeys,
// settings persistence and all capture state. IPC uses inherited pipes.
use crate::{App, Event, OverlayCapture, Settings, language::tr};
use eframe::egui;
use global_hotkey::hotkey::HotKey;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Sender},
    thread,
};

#[derive(Serialize, Deserialize)]
pub enum Request {
    Apply(Box<Settings>, bool),
    Share(bool),
    Startup(bool),
}
#[derive(Serialize, Deserialize)]
pub enum Reply {
    State(Box<Settings>, bool, bool),
    Mic(bool),
    Focus,
    Shared(bool),
    Startup(bool),
    Error(String),
}
pub fn send(mut out: impl Write, value: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()
}
pub struct Bridge {
    child: Child,
    tx: Sender<Reply>,
}
impl Bridge {
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    fn open(ctx: egui::Context, tx: Sender<Event>) -> io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--preferences-child")
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (writer, rx) = mpsc::channel::<Reply>();
        thread::spawn(move || {
            for message in rx {
                if send(&mut input, &message).is_err() {
                    break;
                }
            }
        });
        let pid = child.id();
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(request) = serde_json::from_str::<Request>(&line) {
                    crate::post(&ctx, &tx, Event::Preference(pid, request));
                }
            }
            crate::post(&ctx, &tx, Event::PreferencesClosed(pid));
        });
        Ok(Self { child, tx: writer })
    }
}
impl Settings {
    pub fn keys(&self) -> [&str; 4] {
        [
            &self.binds[0],
            &self.binds[1],
            &self.options.mic_key,
            &self.options.menu_key,
        ]
    }
    pub fn checked_keys(&self) -> Result<Vec<Option<HotKey>>, String> {
        let mut keys = vec![];
        for (i, key) in self.keys().iter().enumerate() {
            if i != 3 && key.trim().is_empty() {
                keys.push(None);
                continue;
            }
            let h = key
                .trim()
                .parse::<HotKey>()
                .map_err(|_| tr_format!("Проверь сочетание «{key}»", "Check shortcut “{key}”"))?;
            if keys.contains(&Some(h)) {
                return Err(tr(
                    "Сочетания не должны повторяться",
                    "Shortcuts must be unique",
                )
                .into());
            }
            keys.push(Some(h));
        }
        Ok(keys)
    }
    pub fn validate(&self) -> Result<(), String> {
        self.options.validate()?;
        self.checked_keys()?;
        if self.quick > 3
            || (self.quick < 2 && !self.enabled[self.quick])
            || (self.quick >= 2 && self.enabled.contains(&false))
        {
            return Err(tr(
                "Для быстрого отката нужен включённый экран",
                "Quick save needs enabled displays",
            )
            .into());
        }
        if !(512..=16384).contains(&self.memory_mib)
            || !(16..=32).contains(&self.qp)
            || !self.fps.iter().all(|f| [30, 60].contains(f))
        {
            return Err(tr("Проверь параметры захвата", "Check capture settings").into());
        }
        Ok(())
    }
    pub fn changes_video(&self, other: &Self) -> bool {
        self.options.backend != other.options.backend
            || self.options.codec != other.options.codec
            || self.enabled != other.enabled
            || self.fps != other.fps
            || self.options.cbr != other.options.cbr
            || if self.options.cbr {
                self.options.mbps != other.options.mbps
            } else {
                self.qp != other.qp
            }
    }
}
impl App {
    pub fn reply(&self, r: Reply) {
        if let Some(window) = &self.preferences {
            let _ = window.tx.send(r);
        }
    }
    fn current(&self) -> Reply {
        Reply::State(
            Box::new(self.cfg.clone()),
            self.startup_enabled,
            self.overlay_capture == OverlayCapture::Shared,
        )
    }
    pub fn open_preferences(&mut self) {
        if self.smoke.is_some() {
            return;
        }
        self.editor.pause();
        if self.visible {
            self.context
                .send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::Normal,
                ));
        }
        if let Some(window) = self.preferences.as_mut()
            && matches!(window.child.try_wait(), Ok(None))
        {
            self.reply(Reply::Focus);
            return;
        }
        match Bridge::open(self.context.clone(), self.tx.clone()) {
            Ok(window) => {
                self.preferences = Some(window);
                self.startup_enabled = crate::startup::enabled().unwrap_or(false);
                self.reply(self.current());
            }
            Err(e) => self.status = e.to_string(),
        }
    }
    pub fn preference_request(&mut self, pid: u32, req: Request) {
        if self
            .preferences
            .as_ref()
            .is_none_or(|b| b.child.id() != pid)
        {
            return;
        }
        let reply = match req {
            Request::Share(shared) => {
                let mode = if shared {
                    OverlayCapture::Shared
                } else {
                    OverlayCapture::Hidden
                };
                match mode.apply(self.hwnd) {
                    Ok(mode) => {
                        self.overlay_capture = mode;
                        Reply::Shared(shared)
                    }
                    Err(e) => Reply::Error(e.to_string()),
                }
            }
            Request::Startup(on) => match crate::startup::set(on) {
                Ok(()) => {
                    self.startup_enabled = on;
                    Reply::Startup(on)
                }
                Err(e) => Reply::Error(e.to_string()),
            },
            Request::Apply(cfg, reset) => match self.apply_preferences(*cfg, reset) {
                Ok(()) => self.current(),
                Err(e) => Reply::Error(e),
            },
        };
        self.reply(reply);
    }
    fn apply_preferences(&mut self, mut next: Settings, reset: bool) -> Result<(), String> {
        next.paused = self.cfg.paused;
        if !reset {
            next.sound.allowed.clone_from(&self.cfg.sound.allowed);
            next.sound.excluded.clone_from(&self.cfg.sound.excluded);
        }
        next.validate()?;
        std::fs::create_dir_all(next.options.folder()).map_err(|e| e.to_string())?;
        let proposed = next.checked_keys()?;
        // Reserve only new keys first. The old registration survives a failed save.
        let mut added = Vec::new();
        for key in proposed.iter().flatten() {
            if self.extra.contains(&Some(*key)) {
                continue;
            }
            if self.keys.register(*key).is_err() {
                for k in added {
                    let _ = self.keys.unregister(k);
                }
                return Err(tr(
                    "Сочетание занято другим приложением",
                    "Shortcut in use by another application",
                )
                .into());
            }
            added.push(*key);
        }
        if let Err(e) = next.save() {
            for k in added {
                let _ = self.keys.unregister(k);
            }
            return Err(e.to_string());
        }
        for k in self.extra.iter().flatten() {
            if !proposed.contains(&Some(*k)) {
                let _ = self.keys.unregister(*k);
            }
        }
        self.extra = proposed;
        let restart = next.changes_video(&self.cfg);
        let audio = next.sound != self.cfg.sound;
        self.cfg = next;
        self.translate();
        if restart {
            self.restart();
        } else if audio && let Some(e) = &self.engine {
            e.update(self.cfg.sound.clone());
        }
        self.status = tr("Настройки сохранены", "Settings saved").into();
        Ok(())
    }
}
#[test]
fn migrate_encoder_preferences() {
    use crate::encoder::Backend;
    let old = Settings::default();
    let mut json = serde_json::to_value(&old).unwrap();
    json["options"].as_object_mut().unwrap().remove("backend");
    let mut next: Settings = serde_json::from_value(json).unwrap();
    assert_eq!(next.options.backend, None);
    assert!(!next.changes_video(&old));
    for b in Backend::ALL {
        next.options.backend = Some(b);
        assert!(next.changes_video(&old));
        let read: Settings = serde_json::from_slice(&serde_json::to_vec(&next).unwrap()).unwrap();
        assert_eq!(read.options.backend, Some(b));
    }
}
#[test]
fn validate_preferences() {
    let mut s = Settings::default();
    s.validate().unwrap();
    let old = s.clone();
    s.options.seconds = 60;
    s.options.mic_key = "Alt+F9".into();
    assert!(!s.changes_video(&old));
    s.binds[0] = "alt+f9".into();
    assert!(s.validate().is_err());
    s.binds[0] = String::new();
    s.options.cbr = true;
    assert!(s.changes_video(&old));
    s.options.seconds = 1201;
    assert!(s.validate().is_err());
}

#[test]
#[ignore = "Explicit opt-in only: exercise Apply with the real paused Windows profile and restore it"]
fn profile_apply() {
    use winit::platform::windows::EventLoopBuilderExtWindows;
    assert_eq!(
        std::env::var("REWIND_TEST_PROFILE").as_deref(),
        Ok("paused")
    );
    assert!(crate::startup::single(true).unwrap(), "Close Rewind first");
    let path = crate::prefs();
    let bytes = std::fs::read(&path).unwrap();
    let original = Settings::load(&path).unwrap();
    assert!(original.paused);
    struct Restore(Vec<u8>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::startup::replace(&crate::prefs(), &self.0).unwrap();
        }
    }
    let guard = Restore(bytes.clone());
    let opts = eframe::NativeOptions {
        event_loop_builder: Some(Box::new(|b| {
            b.with_any_thread(true);
        })),
        persist_window: false,
        viewport: egui::ViewportBuilder::default().with_visible(false),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Rewind profile test",
        opts,
        Box::new(move |cc| {
            let mut app = App::new(cc)?;
            assert!(app.cfg == original);
            let mut next = app.cfg.clone();
            next.options.folder = std::env::temp_dir().to_string_lossy().into_owned();
            next.options.seconds = if next.options.seconds == 1200 {
                60
            } else {
                1200
            };
            next.options.chime = !next.options.chime;
            next.options.notify = !next.options.notify;
            next.options.mic_key = "Ctrl+Shift+F11".into();
            next.memory_mib = 3072;
            let generation = app.generation;
            app.apply_preferences(next.clone(), false).unwrap();
            assert_eq!(generation, app.generation);
            assert!(app.cfg == next && Settings::load(&crate::prefs())? == next);
            assert!(app.extra[2].is_some());
            let mut bad = next.clone();
            bad.binds[0] = next.options.mic_key.clone();
            assert!(app.apply_preferences(bad, false).is_err());
            assert!(app.cfg == next && Settings::load(&crate::prefs())? == next);
            next.options.cbr = !next.options.cbr;
            next.paused = false;
            app.apply_preferences(next.clone(), false).unwrap();
            next.paused = true;
            assert!(
                app.generation > generation
                    && app.cfg == next
                    && Settings::load(&crate::prefs())? == next
            );

            app.visible = false;
            app.cfg.options.notify = false;
            app.save(&cc.egui_ctx, true);
            assert!(
                !app.busy
                    && app.status
                        == tr(
                            "Откат не сохранён. Запись на паузе",
                            "Replay not saved. Recording paused"
                        )
            );
            // Return before entering the event loop so no UI or capture is started.
            Err(std::io::Error::other("profile checks completed").into())
        }),
    );
    assert!(
        matches!(result,Err(eframe::Error::AppCreation(ref err)) if err.to_string()=="profile checks completed"),
        "{result:?}"
    );
    drop(guard);
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}
