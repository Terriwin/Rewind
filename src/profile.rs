//! A portable build resolves its entire profile relative to the executable,
// never to the process working directory or a configured startup shortcut.
use crate::{Settings, startup};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub fn portable_dir() -> Option<&'static Path> {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    if cfg!(all(feature = "portable", not(test))) {
        Some(DIR.get_or_init(|| {
            std::env::current_exe()
                .expect("Executable path")
                .parent()
                .unwrap()
                .to_owned()
        }))
    } else {
        None
    }
}

pub fn check_package(dir: &Path) -> Result<(), &'static str> {
    if !dir.join("ffmpeg.exe").is_file() {
        return Err(
            "Не найден ffmpeg.exe. Распакуйте весь ZIP в одну папку и запустите Rewind.exe оттуда.\n\nMissing ffmpeg.exe. Extract the entire ZIP into one folder before starting Rewind.exe.",
        );
    }
    let data = dir.join("Data");
    let probe = data.join(format!(
        ".write-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir_all(&data).and_then(|_|fs::File::create_new(&probe)).and_then(|f|{
        drop(f);fs::remove_file(probe)
    }).map_err(|_|"Нет доступа к папке Data. Перенесите Rewind в папку, где можно сохранять файлы.\n\nCannot write Data. Move Rewind to a writable folder.")
}

fn legacy() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Rewind").join("settings.json"))
}
pub fn path() -> PathBuf {
    if let Some(dir) = portable_dir() {
        dir.join("Data").join("settings.json")
    } else {
        legacy().unwrap_or_else(|| std::env::temp_dir().join("Rewind").join("settings.json"))
    }
}
pub fn open() -> io::Result<(Settings, bool)> {
    let path = path();
    if portable_dir().is_some() {
        initialize(&path, legacy().as_deref())
    } else {
        Ok((Settings::load(&path)?, false))
    }
}
fn backup(path: &Path) -> PathBuf {
    path.with_file_name("settings.backup.json")
}

fn read_existing(path: &Path) -> io::Result<Settings> {
    let s = Settings::decode(&fs::read(path)?)?;
    s.validate().map_err(io::Error::other)?;
    Ok(s)
}
fn initialize(path: &Path, previous: Option<&Path>) -> io::Result<(Settings, bool)> {
    let copy = backup(path);
    if path.try_exists()? || copy.try_exists()? {
        match read_existing(path) {
            Ok(settings) => {
                if !copy.try_exists()? {
                    startup::replace(&copy, &fs::read(path)?)?;
                }
                return Ok((settings, false));
            }
            Err(error) => {
                let mut recovered = read_existing(&copy).map_err(|_| error)?;
                recovered.paused = true;
                if path.try_exists()? {
                    fs::copy(path, path.with_file_name("settings.invalid.json"))?;
                }
                startup::replace(path, &serde_json::to_vec_pretty(&recovered)?)?;
                return Ok((recovered, true));
            }
        }
    }
    let settings = match previous {
        Some(old) if old.try_exists()? => read_existing(old)?,
        _ => Settings::default(),
    };
    save(path, &settings, true)?;
    Ok((settings, false))
}

pub fn save(path: &Path, settings: &Settings, rotate: bool) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(settings)?;
    fs::create_dir_all(path.parent().unwrap())?;
    if rotate {
        settings.validate().map_err(io::Error::other)?;
        let copy = backup(path);
        if path.try_exists()? && read_existing(path).is_ok() {
            startup::replace(&copy, &fs::read(path)?)?;
        } else if !copy.try_exists()? {
            startup::replace(&copy, &bytes)?;
        }
    }
    startup::replace(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migrate_move_and_recover() {
        let dir = PathBuf::from(format!(
            "target/portable профиль {}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("Data/settings.json");
        assert!(check_package(&dir).is_err());
        let stub = dir.join("ffmpeg.exe");
        fs::write(&stub, b"test").unwrap();
        check_package(&dir).unwrap();
        fs::remove_file(stub).unwrap();
        let old = dir.join("old.json");
        let mut legacy = serde_json::to_value(Settings::default()).unwrap();
        legacy["options"].as_object_mut().unwrap().remove("backend");
        legacy["options"]["seconds"] = 60.into();
        let original = serde_json::to_vec(&legacy).unwrap();
        fs::write(&old, &original).unwrap();
        let (mut cfg, restored) = initialize(&path, Some(&old)).unwrap();
        assert!(!restored && !cfg.paused && cfg.options.backend.is_none());
        assert_eq!(cfg.options.seconds, 60);
        assert_eq!(read_existing(&backup(&path)).unwrap().options.seconds, 60);
        cfg.options.seconds = 90;
        save(&path, &cfg, true).unwrap();
        assert_eq!(initialize(&path, Some(&old)).unwrap().0.options.seconds, 90);
        assert_eq!(fs::read(&old).unwrap(), original);
        let moved = dir.join("Новое место");
        fs::rename(path.parent().unwrap(), &moved).unwrap();
        let path = moved.join("settings.json");
        fs::write(&path, b"{").unwrap();
        let (cfg, restored) = initialize(&path, Some(&old)).unwrap();
        assert!(restored && cfg.paused);
        assert_eq!(cfg.options.seconds, 60);
        assert!(read_existing(&path).unwrap().paused);
        let invalid = moved.join("settings.invalid.json");
        assert_eq!(fs::read(&invalid).unwrap(), b"{");
        fs::remove_file(&path).unwrap();
        assert!(initialize(&path, None).unwrap().1);
        fs::write(&path, b"bad").unwrap();
        fs::write(backup(&path), b"bad").unwrap();
        assert!(initialize(&path, Some(&old)).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"bad");
        for file in [old, invalid, backup(&path), path] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(moved).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
