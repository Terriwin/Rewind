//! Per-user startup, with a named event to wake the existing tray instance.
use std::{
    io,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
    sync::mpsc::Sender,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW},
        System::{Registry::*, Threading::*},
    },
    core::w,
};

const KEY: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: *const u16 = w!("Rewind");
fn command() -> io::Result<String> {
    let exe = std::env::current_exe()?;
    Ok(format!("\"{}\" --tray", exe.display()))
}
fn read() -> io::Result<Option<String>> {
    let mut buf = [0u16; 2048];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            NAME,
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match rc {
        ERROR_FILE_NOT_FOUND => Ok(None),
        ERROR_SUCCESS => Ok(Some(String::from_utf16_lossy(
            &buf[..(bytes as usize / 2).saturating_sub(1)],
        ))),
        _ => Err(io::Error::from_raw_os_error(rc as i32)),
    }
}
pub fn enabled() -> io::Result<bool> {
    Ok(read()?.as_deref() == Some(command()?.as_str()))
}
pub fn set(on: bool) -> io::Result<()> {
    let cmd = command()?;
    if let Some(old) = read()?
        && old != cmd
    {
        return Err(io::Error::other(crate::language::tr(
            "Имя Rewind в автозагрузке уже занято другой программой",
            "Another application owns the Rewind startup entry",
        )));
    }
    if enabled()? == on {
        return Ok(());
    }
    let buf: Vec<_> = cmd.encode_utf16().chain([0]).collect();
    if buf.len() > 260 {
        return Err(io::Error::other(crate::language::tr(
            "Слишком длинный путь для автозапуска",
            "Startup path is too long",
        )));
    }
    let rc = unsafe {
        if on {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                KEY,
                NAME,
                REG_SZ,
                buf.as_ptr().cast(),
                (buf.len() * 2) as u32,
            )
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, NAME)
        }
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    if enabled()? != on {
        return Err(io::Error::other(crate::language::tr(
            "Не удалось проверить автозапуск",
            "Unable to verify startup",
        )));
    }
    Ok(())
}
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("json.new");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    if unsafe {
        MoveFileExW(
            wide(&tmp).as_ptr(),
            wide(path).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
// A separate name lets a test copy run beside the player's own Rewind.
fn instance() -> Vec<u16> {
    let suffix = std::env::var("REWIND_INSTANCE").unwrap_or_default();
    format!("Local\\Rewind.Overlay.4089ce11{suffix}")
        .encode_utf16()
        .chain([0])
        .collect()
}
pub fn single(tray: bool) -> io::Result<bool> {
    let h = unsafe { CreateEventW(null(), 0, 0, instance().as_ptr()) };
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            if !tray {
                SetEvent(h);
            }
            CloseHandle(h);
        }
        return Ok(false);
    }
    // Keep the handle alive until process exit, including during eframe initialization.
    Ok(true)
}
pub fn listen(ctx: eframe::egui::Context, tx: Sender<crate::Event>) {
    std::thread::spawn(move || unsafe {
        let h = OpenEventW(0x00100000, 0, instance().as_ptr());
        if h.is_null() {
            return;
        }
        while WaitForSingleObject(h, INFINITE) == WAIT_OBJECT_0 {
            if tx.send(crate::Event::Show).is_err() {
                break;
            }
            ctx.request_repaint();
        }
        CloseHandle(h);
    });
}
