use std::{io::Write, path::Path, time::SystemTime};
const MAX: u64 = 256 * 1024;
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub fn write(message: &str) {
    if cfg!(test) {
        return;
    }
    let Ok(_lock) = LOCK.lock() else {
        return;
    };
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let _ = append(&Path::new(&dir).join("Rewind"), message);
}
fn append(dir: &Path, message: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("events.log");
    let time = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let line = format!("{time} {}\n", message.chars().take(240).collect::<String>());
    if path
        .metadata()
        .is_ok_and(|m| m.len() + line.len() as u64 > MAX)
    {
        std::fs::copy(&path, dir.join("events.previous.log"))?;
        std::fs::write(&path, [])?;
    }
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)?
        .write_all(line.as_bytes())
}
#[test]
fn rotate() {
    let dir = std::env::temp_dir().join(format!(
        "rewind-log-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir(&dir).unwrap();
    let p = dir.join("events.log");
    std::fs::write(&p, vec![0; MAX as usize]).unwrap();
    append(&dir, "restored").unwrap();
    assert!(std::fs::read_to_string(&p).unwrap().contains("restored"));
    let old = dir.join("events.previous.log");
    assert_eq!(old.metadata().unwrap().len(), MAX);
    std::fs::remove_file(p).unwrap();
    std::fs::remove_file(old).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
