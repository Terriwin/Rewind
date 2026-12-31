//! Local capability checks run on a worker while the preferences window is open.
use crate::language::tr;
use std::{
    io::Read,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

#[derive(Default, Debug)]
pub struct Report {
    pub build: Option<u32>,
    pub ffmpeg: Option<String>,
    pub desktop: bool,
    pub aac: bool,
    pub loopback_error: Option<u32>,
}

fn build() -> Option<u32> {
    use windows_sys::{Win32::System::Registry::*, core::w};
    let mut buffer = [0u16; 32];
    let mut size = size_of_val(&buffer) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if rc != 0 {
        return None;
    }
    String::from_utf16_lossy(&buffer)
        .trim_end_matches('\0')
        .parse()
        .ok()
}

fn info(flag: &str) -> Option<String> {
    let mut child = crate::capture::ff()
        .arg(flag)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let out = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        out.take(1024 * 1024).read_to_end(&mut bytes).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return reader.join().ok().flatten(),
            Ok(Some(_)) => return None,
            Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}
fn component(list: &str, name: &str) -> bool {
    list.lines()
        .any(|line| line.split_whitespace().nth(1) == Some(name))
}
impl Report {
    pub fn check() -> Self {
        // Only request this process. Never expand to desktop audio on failure.
        let result = crate::wasapi::Apartment::enter().and_then(|_apt| {
            let _stream = crate::wasapi::Stream::open_input(std::process::id(), "")?;
            Ok(())
        });
        let version = info("-version").and_then(|v| {
            v.lines()
                .next()?
                .strip_prefix("ffmpeg version ")?
                .split_whitespace()
                .next()
                .map(str::to_owned)
        });
        Self {
            build: build(),
            desktop: version.is_some()
                && info("-filters").is_some_and(|s| component(&s, "ddagrab")),
            aac: version.is_some() && info("-encoders").is_some_and(|s| component(&s, "aac")),
            ffmpeg: version,
            loopback_error: result.err().map(|e| e.code().0 as u32),
        }
    }
    pub fn video_warning(&self) -> Option<&'static str> {
        if self.ffmpeg.is_none() && crate::profile::portable_dir().is_some() {
            Some(tr(
                "Проверь ffmpeg.exe рядом с Rewind.exe. Распакуй весь архив.",
                "Extract the entire archive. Keep ffmpeg.exe next to Rewind.exe.",
            ))
        } else if self.ffmpeg.is_none() {
            Some(tr(
                "FFmpeg не запустился. Проверь ffmpeg.exe рядом с Rewind или в PATH.",
                "Cannot run FFmpeg. Check ffmpeg.exe next to Rewind or on PATH.",
            ))
        } else if !self.desktop {
            Some(tr(
                "В FFmpeg не найден фильтр ddagrab для записи экрана.",
                "FFmpeg is missing the ddagrab desktop capture filter.",
            ))
        } else if !self.aac {
            Some(tr(
                "В FFmpeg не найден AAC. Экспорт со звуком может не работать.",
                "AAC not found in FFmpeg. Export with sound may fail.",
            ))
        } else {
            None
        }
    }
}
#[test]
fn component_names() {
    assert!(component(" ... ddagrab |->V Desktop", "ddagrab"));
    assert!(component(" A....D aac AAC", "aac"));
    assert!(!component(
        " A....D other Supports aac\n ... ddagrab2",
        "aac"
    ));
    assert!(!component(" ... ddagrab2", "ddagrab"));
}
#[test]
#[ignore = "Check installed FFmpeg and open process loopback for this test process only"]
fn local_capabilities() {
    let r = Report::check();
    println!("{r:?}");
    assert!(r.build.is_some() && r.video_warning().is_none() && r.loopback_error.is_none());
}
