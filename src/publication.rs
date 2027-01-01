//! Write next to the destination, validate MP4 boxes, then publish without replacement.
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}
fn ensure_space(available: u64, estimate: u64) -> Result<(), String> {
    let need = estimate
        .saturating_add(estimate / 4)
        .saturating_add(16 * 1024 * 1024);
    if available < need {
        let mib = need.div_ceil(1048576);
        return Err(tr_format!(
            "Мало места • нужно около {mib} МиБ",
            "Insufficient space • allow about {mib} MiB"
        ));
    }
    Ok(())
}
fn check_movie(path: &Path) -> io::Result<()> {
    let mut f = fs::OpenOptions::new().read(true).write(true).open(path)?;
    f.sync_all()?;
    let size = f.metadata()?.len();
    let mut pos = 0u64;
    let (mut ftyp, mut moov, mut mdat) = (false, false, false);
    let broken = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            crate::language::tr("Незавершённый MP4", "Incomplete MP4"),
        )
    };
    while pos < size {
        f.seek(SeekFrom::Start(pos))?;
        let mut header = [0; 8];
        f.read_exact(&mut header)?;
        let len = u32::from_be_bytes(header[..4].try_into().unwrap());
        let (bytes, base) = match len {
            0 => (size - pos, 8),
            1 => {
                let mut b = [0; 8];
                f.read_exact(&mut b)?;
                (u64::from_be_bytes(b), 16)
            }
            _ => (len as u64, 8),
        };
        if bytes < base || bytes > size - pos {
            return Err(broken());
        }
        match &header[4..] {
            b"ftyp" => ftyp |= bytes > base,
            b"moov" => moov |= bytes > base,
            b"mdat" => mdat |= bytes > base,
            _ => {}
        }
        pos += bytes;
    }
    if !ftyp || !moov || !mdat {
        return Err(broken());
    }
    Ok(())
}

/// Working folders are not something to look at in Explorer.
pub fn hide(path: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
    unsafe {
        SetFileAttributesW(wide(path).as_ptr(), FILE_ATTRIBUTE_HIDDEN);
    }
}
/// Bytes the user can still write where clips go, even before the folder exists.
pub fn free_space(folder: &Path) -> Option<u64> {
    let there = folder.ancestors().find(|p| p.is_dir())?;
    let mut free = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide(there).as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}
pub struct Batch {
    stage: PathBuf,
    files: Vec<(PathBuf, PathBuf)>,
}
impl Batch {
    pub fn new(folder: &Path, id: u128, estimate: u64) -> Result<Self, String> {
        fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        let mut available = 0;
        if unsafe {
            GetDiskFreeSpaceExW(
                wide(folder).as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error().to_string());
        }
        ensure_space(available, estimate)?;
        let stage = folder.join(format!(".rewind-{}-{id}.partial", std::process::id()));
        fs::create_dir(&stage).map_err(|e| e.to_string())?;
        Ok(Self {
            stage,
            files: Vec::new(),
        })
    }
    pub fn path(&mut self, filename: String) -> Result<String, String> {
        let target = self.stage.parent().unwrap().join(&filename);
        if target.try_exists().map_err(|e| e.to_string())? {
            return Err(crate::language::tr("Файл уже существует", "File already exists").into());
        }
        let temp = self.stage.join(filename);
        let path = temp.to_str().ok_or("Unsupported export path")?.to_owned();
        self.files.push((temp, target));
        Ok(path)
    }
    pub fn publish(self) -> Result<(), String> {
        for (temp, _) in &self.files {
            check_movie(temp).map_err(|e| e.to_string())?;
        }
        for (temp, target) in &self.files {
            if unsafe {
                MoveFileExW(
                    wide(temp).as_ptr(),
                    wide(target).as_ptr(),
                    MOVEFILE_WRITE_THROUGH,
                )
            } == 0
            {
                return Err(io::Error::last_os_error().to_string());
            }
        }
        Ok(())
    }
}
impl Drop for Batch {
    fn drop(&mut self) {
        for (temp, _) in &self.files {
            let _ = fs::remove_file(temp);
        }
        let _ = fs::remove_dir(&self.stage);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn space_and_failed_part() {
        assert!(ensure_space(128 * 1024 * 1024, 100 * 1024 * 1024).is_err());
        let dir = Path::new("target");
        let mut batch = Batch::new(dir, 1, 1).unwrap();
        let name = format!("incomplete-{}.mp4", std::process::id());
        let p = batch.path(name.clone()).unwrap();
        fs::write(&p, b"bad").unwrap();
        assert!(batch.publish().is_err());
        assert!(!Path::new(&p).exists() && !dir.join(name).exists());
    }
    #[test]
    fn valid_movie_and_racing_destination() {
        let dir = Path::new("target");
        let name = format!("publication-{}.mp4", std::process::id());
        let mut batch = Batch::new(dir, 2, 1).unwrap();
        let p = batch.path(name.clone()).unwrap();
        let output = crate::capture::ff()
            .args([
                "-f",
                "lavfi",
                "-i",
                "color=size=64x64:rate=5",
                "-t",
                "1",
                "-c:v",
                "libx264",
                "-n",
                &p,
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let movie = fs::read(&p).unwrap();
        batch.publish().unwrap();
        let final_file = dir.join(&name);
        assert_eq!(fs::read(&final_file).unwrap(), movie);
        fs::remove_file(&final_file).unwrap();
        let mut batch = Batch::new(dir, 3, 1).unwrap();
        let temp = batch.path(name).unwrap();
        fs::write(temp, &movie).unwrap();
        fs::File::create_new(&final_file).unwrap();
        assert!(batch.publish().is_err());
        assert_eq!(final_file.metadata().unwrap().len(), 0);
        fs::remove_file(final_file).unwrap();
    }
}
