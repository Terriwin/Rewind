//! Validate settings and put them into effect without losing the old ones on failure.
use crate::{App, Settings, language::tr};
use global_hotkey::hotkey::HotKey;

/// Everything a global shortcut can do. New ones go to the end.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, serde::Serialize, serde::Deserialize,
)]
pub enum Action {
    Pause,
    Save,
    Mic,
    Menu,
    SaveShort,
    SaveMinute,
    SaveAll,
    Trim,
    Screen,
    Folder,
    Settings,
    Record,
}
impl Action {
    pub const ALL: [Self; 12] = [
        Self::Pause,
        Self::Save,
        Self::Mic,
        Self::Menu,
        Self::SaveShort,
        Self::SaveMinute,
        Self::SaveAll,
        Self::Trim,
        Self::Screen,
        Self::Folder,
        Self::Settings,
        Self::Record,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Menu => tr("Показать или скрыть панель", "Show or hide the panel"),
            Self::Trim => tr("Открыть обрезку", "Open trimming"),
            Self::Settings => tr("Открыть настройки", "Open settings"),
            Self::Folder => tr("Открыть папку клипов", "Open the clip folder"),
            Self::Save => tr(
                "Сохранить выбранную длительность",
                "Save the selected length",
            ),
            Self::Record => tr("Начать или остановить запись", "Start or stop recording"),
            Self::SaveShort => tr("Сохранить 15 секунд", "Save 15 seconds"),
            Self::SaveMinute => tr("Сохранить 1 минуту", "Save 1 minute"),
            Self::SaveAll => tr("Сохранить всю историю", "Save the whole history"),
            Self::Screen => tr("Переключить экран", "Switch the screen"),
            Self::Mic => tr(
                "Включить или выключить микрофон",
                "Turn the microphone on or off",
            ),
            Self::Pause => tr("Включить или выключить откаты", "Turn replays on or off"),
        }
    }
}
impl Settings {
    pub fn key(&self, action: Action) -> &str {
        match action {
            Action::Pause => &self.binds[0],
            Action::Save => &self.binds[1],
            Action::Mic => &self.options.mic_key,
            Action::Menu => &self.options.menu_key,
            other => self.more_keys.get(&other).map_or("", String::as_str),
        }
    }
    pub fn key_mut(&mut self, action: Action) -> &mut String {
        match action {
            Action::Pause => &mut self.binds[0],
            Action::Save => &mut self.binds[1],
            Action::Mic => &mut self.options.mic_key,
            Action::Menu => &mut self.options.menu_key,
            other => self.more_keys.entry(other).or_default(),
        }
    }
    /// In the order of `Action::ALL`.
    pub fn keys(&self) -> Vec<&str> {
        Action::ALL.iter().map(|a| self.key(*a)).collect()
    }
    pub fn checked_keys(&self) -> Result<Vec<Option<HotKey>>, String> {
        let mut keys = vec![];
        for action in Action::ALL {
            let key = self.key(action);
            if action != Action::Menu && key.trim().is_empty() {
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
    /// Take the recording parameters from `other`, leaving everything else.
    pub fn keep_video(&mut self, other: &Self) {
        self.options.backend = other.options.backend;
        self.options.codec = other.options.codec;
        self.options.cbr = other.options.cbr;
        self.options.mbps = other.options.mbps;
        self.enabled = other.enabled;
        self.fps = other.fps;
        self.qp = other.qp;
        if self.validate().is_err() && other.validate().is_ok() {
            self.quick = other.quick;
        }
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
    pub fn apply(&mut self, mut next: Settings) -> Result<(), String> {
        next.paused = self.cfg.paused;
        next.validate()?;
        if self.record.is_some() && next.changes_video(&self.cfg) {
            return Err(tr("Сначала останови запись", "Stop the recording first").into());
        }
        if next.options.folder != self.cfg.options.folder {
            std::fs::create_dir_all(next.options.folder()).map_err(|e| e.to_string())?;
        }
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
        self.view.unbound = None;
        let restart = next.changes_video(&self.cfg);
        let audio = next.sound != self.cfg.sound;
        self.cfg = next;
        self.translate();
        if restart {
            self.restart();
        } else if audio && let Some(e) = &self.engine {
            e.update(self.cfg.sound.clone());
        }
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
    *s.key_mut(Action::SaveAll) = "Alt+F9".into();
    assert!(s.validate().is_err());
    *s.key_mut(Action::SaveAll) = "Alt+F10".into();
    s.validate().unwrap();
    assert_eq!(s.keys().len(), Action::ALL.len());
    let read: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(read.key(Action::SaveAll), "Alt+F10");
    s.options.cbr = true;
    assert!(s.changes_video(&old));
    s.options.seconds = 1201;
    assert!(s.validate().is_err());
    s.options.seconds = 60;
    s.enabled = [true, false];
    s.quick = 0;
    let mut old = old;
    old.quick = 1;
    s.keep_video(&old);
    assert!(!s.changes_video(&old) && s.options.seconds == 60);
}

#[test]
#[ignore = "Explicit opt-in only: exercise Apply with the real paused Windows profile and restore it"]
fn profile_apply() {
    use eframe::egui;
    use winit::platform::windows::EventLoopBuilderExtWindows;
    assert_eq!(
        std::env::var("REWIND_TEST_PROFILE").as_deref(),
        Ok("paused")
    );
    assert!(crate::startup::single(true).unwrap(), "Close Rewind first");
    let path = crate::prefs();
    let bytes = std::fs::read(&path).unwrap();
    let mut original = Settings::load(&path).unwrap();
    assert!(original.paused);
    original.options.record_on_start = false;
    struct Restore(Vec<u8>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::startup::replace(&crate::prefs(), &self.0).unwrap();
        }
    }
    let guard = Restore(bytes.clone());
    original.save().unwrap();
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
            app.apply(next.clone()).unwrap();
            assert_eq!(generation, app.generation);
            assert!(app.cfg == next && Settings::load(&crate::prefs())? == next);
            assert!(app.extra[2].is_some());
            let mut bad = next.clone();
            bad.binds[0] = next.options.mic_key.clone();
            assert!(app.apply(bad).is_err());
            assert!(app.cfg == next && Settings::load(&crate::prefs())? == next);
            next.options.cbr = !next.options.cbr;
            next.paused = false;
            app.apply(next.clone()).unwrap();
            next.paused = true;
            assert!(
                app.generation > generation
                    && app.cfg == next
                    && Settings::load(&crate::prefs())? == next
            );

            app.visible = false;
            app.cfg.options.notify = false;
            app.save(&cc.egui_ctx, Some(30));
            assert!(!app.busy && app.queue.is_empty());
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
