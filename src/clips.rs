//! The last saved clips for the optional panel strip. Read only while the panel shows them.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::SystemTime,
};
pub const COUNT: usize = 4;
pub const SIZE: [usize; 2] = [156, 104];
pub struct Clip {
    pub path: PathBuf,
    pub seconds: u64,
    pub pixels: Vec<u8>,
}
fn newest(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut scan = |dir: &Path, deeper: bool| {
        let mut folders = Vec::new();
        for item in fs::read_dir(dir).into_iter().flatten().flatten().take(5000) {
            let path = item.path();
            let Ok(meta) = item.metadata() else { continue };
            if meta.is_dir() {
                if deeper && !item.file_name().to_string_lossy().starts_with('.') {
                    folders.push(path);
                }
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
                && let Ok(time) = meta.modified()
            {
                found.push((time, path));
            }
        }
        folders
    };
    // Clips are at most one game folder deep.
    for folder in scan(dir, true) {
        scan(&folder, false);
    }
    found.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    found.into_iter().take(COUNT).map(|(_, p)| p).collect()
}
/// Duration from the MP4 movie header, without decoding.
fn seconds(path: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    let mut pos = 0;
    while pos + 8 <= size {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let mut len = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
        let mut head = 8;
        if len == 1 {
            f.read_exact(&mut h[8..]).ok()?;
            len = u64::from_be_bytes(h[8..].try_into().unwrap());
            head = 16;
        }
        if &h[4..8] == b"moov" {
            pos += head;
            continue;
        }
        if &h[4..8] == b"mvhd" {
            let mut b = [0; 32];
            f.read_exact(&mut b).ok()?;
            let (scale, time) = if b[0] == 1 {
                (
                    u32::from_be_bytes(b[20..24].try_into().unwrap()) as u64,
                    u64::from_be_bytes(b[24..32].try_into().unwrap()),
                )
            } else {
                (
                    u32::from_be_bytes(b[12..16].try_into().unwrap()) as u64,
                    u32::from_be_bytes(b[16..20].try_into().unwrap()) as u64,
                )
            };
            return (scale > 0).then(|| (time + scale / 2) / scale);
        }
        if len < head {
            return None;
        }
        pos += len;
    }
    None
}
fn picture(path: &Path) -> Option<Vec<u8>> {
    let [w, h] = SIZE;
    let out = crate::capture::ff()
        .args(["-threads", "1", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-an", "-vf"])
        .arg(format!(
            "scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}"
        ))
        .args(["-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    (out.stdout.len() == w * h * 3).then_some(out.stdout)
}
pub fn latest(dir: &Path) -> Vec<Clip> {
    newest(dir)
        .into_iter()
        .filter_map(|path| {
            Some(Clip {
                seconds: seconds(&path)?,
                pixels: picture(&path)?,
                path,
            })
        })
        .collect()
}
#[test]
fn reads_saved_clips() {
    let dir = PathBuf::from(format!("target/clips-{}", std::process::id()));
    let game = dir.join("Игра");
    fs::create_dir_all(&game).unwrap();
    fs::create_dir_all(dir.join(".rewind-1.partial")).unwrap();
    for (file, t) in [(dir.join("a.mp4"), "2"), (game.join("b.mp4"), "3")] {
        let ok = crate::capture::ff()
            .args([
                "-f",
                "lavfi",
                "-i",
                "color=red:size=320x180:rate=10",
                "-t",
                t,
            ])
            .args(["-c:v", "libx264", "-y"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(ok.success());
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    fs::write(dir.join("broken.mp4"), b"no").unwrap();
    fs::write(dir.join(".rewind-1.partial/c.mp4"), b"no").unwrap();
    let list = latest(&dir);
    assert_eq!(list.iter().map(|c| c.seconds).collect::<Vec<_>>(), [3, 2]);
    assert!(list[0].path.ends_with("Игра/b.mp4") && list[0].pixels[0] > 200);
    fs::remove_dir_all(dir).unwrap();
}
