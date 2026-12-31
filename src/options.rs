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
    pub notify: bool,
    pub chime: bool,
    pub mic_key: String,
    pub menu_key: String,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            codec: Default::default(),
            backend: None,
            seconds: 300,
            cbr: false,
            mbps: [20, 20],
            folder: String::new(),
            template: "Rewind-{date}_{time}-{screen}".into(),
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
    pub fn validate(&self) -> Result<(), String> {
        if !(30..=1200).contains(&self.seconds) || self.mbps.iter().any(|b| !(1..=200).contains(b))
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
        self.filename(&Stamp::now(), "32x9", 0).map(|_| ())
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
            .replace("{date}", &stamp.date)
            .replace("{time}", &stamp.time)
            .replace("{screen}", screen);
        if stem.contains(['{', '}']) {
            return Err(tr(
                "Допустимы {date}, {time}, {screen}",
                "Use {date}, {time}, {screen}",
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
        let dir = self.folder();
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
pub struct Stamp {
    date: String,
    time: String,
}
impl Stamp {
    pub fn now() -> Self {
        let mut s = Default::default();
        unsafe {
            GetLocalTime(&mut s);
        }
        Self {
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
            date: "2026-03-08".into(),
            time: "20-51-35".into(),
        };
        let mut o = Options::default();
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
        let dir = std::env::temp_dir().join(format!("rewind-names-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        o.folder = dir.to_string_lossy().into();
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
