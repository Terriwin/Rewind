use crate::language::tr;
use std::path::PathBuf;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Options {
    pub backend: Option<crate::encoder::Backend>,
    pub codec: crate::buffer::Codec,
    pub seconds: usize,
    pub cbr: bool,
    pub mbps: [u32; 2],
    pub folder: String,
    pub template: String,
    /// Put clips into a folder named after the game.
    pub by_game: bool,
    /// Seconds written by the save key and the panel.
    pub last: usize,
    /// Begin recording at launch even if replays were off before.
    pub record_on_start: bool,
    /// Begin recordings with the last seconds of the replay history.
    pub record_before: bool,
    pub notify: bool,
    pub chime: bool,
    pub mic_key: String,
    pub menu_key: String,
}
pub const TEMPLATE: &str = "{game} {date} {time}";
// The default before clips were named after games.
pub const OLD_TEMPLATE: &str = "Rewind-{date}_{time}-{screen}";
pub const LENGTHS: [usize; 5] = [15, 30, 60, 180, 300];
impl Default for Options {
    fn default() -> Self {
        Self {
            codec: Default::default(),
            backend: None,
            seconds: 300,
            cbr: false,
            mbps: [20, 20],
            folder: String::new(),
            template: TEMPLATE.into(),
            by_game: true,
            last: 30,
            record_on_start: false,
            record_before: false,
            notify: true,
            chime: false,
            mic_key: String::new(),
            menu_key: "Alt+\\".into(),
        }
    }
}
impl Options {
    pub fn folder(&self) -> PathBuf {
        if self.folder.trim().is_empty() {
            crate::output()
        } else {
            PathBuf::from(self.folder.trim())
        }
    }
    /// The same naming for recordings, marked so they do not mix with clips.
    pub fn for_recording(&self) -> Self {
        let name = self.template.trim();
        let name = name
            .strip_suffix(".mp4")
            .or_else(|| name.strip_suffix(".MP4"))
            .unwrap_or(name);
        Self {
            template: format!("{name} REC"),
            ..self.clone()
        }
    }
    /// A name typed for one clip replaces the template. An empty one changes nothing.
    pub fn named(&self, name: &str) -> Self {
        let name = crate::game::clean(name);
        let cut = name.len().saturating_sub(4);
        let name = match name.get(cut..) {
            Some(end) if end.eq_ignore_ascii_case(".mp4") => crate::game::clean(&name[..cut]),
            _ => name,
        };
        if name.is_empty() {
            return self.clone();
        }
        let mut options = Self {
            template: name,
            ..self.clone()
        };
        // Names such as CON belong to Windows.
        if options
            .filename(&Stamp::now(String::new()), "1", 0)
            .is_err()
        {
            options.template.insert(0, '_');
        }
        options
    }
    /// Where a clip of this moment goes.
    pub fn target(&self, stamp: &Stamp) -> PathBuf {
        if self.by_game && !stamp.game.is_empty() {
            self.folder().join(&stamp.game)
        } else {
            self.folder()
        }
    }
    /// The five lengths of the panel. A longer history replaces the last one.
    pub fn lengths(&self) -> [usize; 5] {
        let mut all = LENGTHS;
        if self.seconds > 300 {
            all[4] = self.seconds;
        }
        all
    }
    pub fn validate(&self) -> Result<(), String> {
        if !(30..=1200).contains(&self.seconds)
            || !(1..=1200).contains(&self.last)
            || self.mbps.iter().any(|b| !(1..=200).contains(b))
        {
            return Err(tr(
                "Проверь длительность и битрейт",
                "Check duration and bitrate",
            )
            .into());
        }
        let dir = self.folder();
        if !dir.is_absolute() || dir.is_file() || self.folder.contains('\0') {
            return Err(tr(
                "Укажи полный путь к папке",
                "Choose an absolute folder path",
            )
            .into());
        }
        self.filename(&Stamp::now(crate::game::desktop()), "32x9", 0)
            .map(|_| ())
    }
    pub fn filename(&self, stamp: &Stamp, screen: &str, seq: u32) -> Result<String, String> {
        let mut stem = self.template.trim().to_owned();
        if stem.to_ascii_lowercase().ends_with(".mp4") {
            stem.truncate(stem.len() - 4);
        }
        if stem.is_empty()
            || stem.ends_with(['.', ' '])
            || stem
                .chars()
                .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        {
            return Err(tr("Недопустимое имя файла", "Invalid filename").into());
        }
        stem = stem
            .replace("{game}", &stamp.game)
            .replace("{date}", &stamp.date)
            .replace("{time}", &stamp.time)
            .replace("{screen}", screen);
        if stem.contains(['{', '}']) {
            return Err(tr(
                "Допустимы {game}, {date}, {time}, {screen}",
                "Use {game}, {date}, {time}, {screen}",
            )
            .into());
        }
        let base = stem
            .split('.')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        if matches!(
            base.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].iter().any(|p| {
            base.strip_prefix(p)
                .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
        }) || stem.encode_utf16().count() > 180
        {
            return Err(tr(
                "Зарезервированное или слишком длинное имя",
                "Reserved or overly long filename",
            )
            .into());
        }
        if seq > 0 {
            stem.push_str(&format!("-{seq}"));
        }
        Ok(format!("{stem}.mp4"))
    }
    pub fn available(&self, stamp: &Stamp, screen: &str, pair: bool) -> Result<String, String> {
        let dir = self.target(stamp);
        for n in 0..10000 {
            let mut file = self.filename(stamp, screen, n)?;
            if pair && !self.template.contains("{screen}") {
                file.truncate(file.len() - 4);
                file.push_str(&format!("-{screen}.mp4"));
            }
            if !dir.join(&file).try_exists().map_err(|e| e.to_string())? {
                return Ok(file);
            }
        }
        Err(tr(
            "Не удалось подобрать имя",
            "Too many files with the same name",
        )
        .into())
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Stamp {
    game: String,
    date: String,
    time: String,
}
impl Stamp {
    pub fn game(&self) -> &str {
        &self.game
    }
    pub fn now(game: String) -> Self {
        let mut s = Default::default();
        unsafe {
            GetLocalTime(&mut s);
        }
        Self {
            game: crate::game::clean(&game),
            date: format!("{:04}-{:02}-{:02}", s.wYear, s.wMonth, s.wDay),
            time: format!("{:02}-{:02}-{:02}", s.wHour, s.wMinute, s.wSecond),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filenames() {
        let stamp = Stamp {
            game: "Veloren".into(),
            date: "2026-03-08".into(),
            time: "20-51-35".into(),
        };
        let mut o = Options::default();
        assert_eq!(
            o.filename(&stamp, "2", 0).unwrap(),
            "Veloren 2026-03-08 20-51-35.mp4"
        );
        o.template = OLD_TEMPLATE.into();
        assert_eq!(
            o.filename(&stamp, "2", 0).unwrap(),
            "Rewind-2026-03-08_20-51-35-2.mp4"
        );
        for bad in [
            "..",
            "..\\bad",
            "bad:stream",
            "CON",
            "com1.mp4",
            "{unknown}",
            "bad?",
            "a/clip",
            "",
        ] {
            o.template = bad.into();
            assert!(o.validate().is_err(), "{bad}");
        }
        let typed = |name: &str| {
            let named = Options::default().named(name);
            named.filename(&stamp, "1", 0).unwrap()
        };
        assert_eq!(typed(" Победа: 1/5? "), "Победа 1 5.mp4");
        assert_eq!(typed("clip.MP4"), "clip.mp4");
        assert_eq!(typed("{game} CON"), "game CON.mp4");
        assert_eq!(typed("con"), "_con.mp4");
        assert_eq!(typed("..."), "Veloren 2026-03-08 20-51-35.mp4");
        assert_eq!(typed(".mp4"), "Veloren 2026-03-08 20-51-35.mp4");
        assert_eq!(typed(&"я".repeat(300)).chars().count(), 64);
        let dir = std::env::temp_dir().join(format!("rewind-names-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        o.folder = dir.to_string_lossy().into();
        assert_eq!(o.target(&stamp), dir.join("Veloren"));
        o.by_game = false;
        o.template = "Клип.mp4".into();
        std::fs::write(dir.join("Клип.mp4"), []).unwrap();
        assert_eq!(o.available(&stamp, "2", false).unwrap(), "Клип-1.mp4");
        assert_ne!(
            o.available(&stamp, "1", true).unwrap(),
            o.available(&stamp, "2", true).unwrap()
        );
        std::fs::remove_file(dir.join("Клип.mp4")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
