//! Keep the icon of Rewind's own shortcuts in the colour of the theme.
use std::{
    fs,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        System::Com::*,
        UI::Shell::{IShellLinkW, SHCNE_UPDATEITEM, SHCNF_PATHW, SHChangeNotify, ShellLink},
    },
    core::{HSTRING, Interface},
};

fn places() -> Vec<PathBuf> {
    let dir = |name: &str, tail: &str| {
        std::env::var_os(name).map(|p| PathBuf::from(p).join(tail).join("Rewind.lnk"))
    };
    [
        dir("APPDATA", "Microsoft\\Windows\\Start Menu\\Programs"),
        dir(
            "APPDATA",
            "Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar",
        ),
        dir("USERPROFILE", "Desktop"),
    ]
    .into_iter()
    .flatten()
    .filter(|p| p.is_file())
    .collect()
}
/// Change one shortcut, but only if it starts exactly this program.
fn recolor(link: &Path, program: &Path, icon: &Path) -> windows::core::Result<bool> {
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = shell.cast()?;
        file.Load(&HSTRING::from(link.as_os_str()), STGM_READWRITE)?;
        let mut buffer = [0u16; 1024];
        shell.GetPath(&mut buffer, std::ptr::null_mut(), 0)?;
        let end = buffer.iter().position(|c| *c == 0).unwrap_or(0);
        let target = String::from_utf16_lossy(&buffer[..end]);
        if !target.eq_ignore_ascii_case(&program.to_string_lossy()) {
            return Ok(false);
        }
        let mut index = 0;
        shell.GetIconLocation(&mut buffer, &mut index)?;
        let end = buffer.iter().position(|c| *c == 0).unwrap_or(0);
        if Path::new(&String::from_utf16_lossy(&buffer[..end])) == icon {
            return Ok(true);
        }
        shell.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0)?;
        file.Save(&HSTRING::from(link.as_os_str()), true)?;
        let path = HSTRING::from(link.as_os_str());
        SHChangeNotify(
            SHCNE_UPDATEITEM,
            SHCNF_PATHW,
            Some(path.as_ptr().cast()),
            None,
        );
        Ok(true)
    }
}
/// Runs on its own thread. Windows caches icons by file name, so each colour has one.
pub fn follow(color: [u8; 3]) {
    std::thread::spawn(move || {
        let links = places();
        let (Ok(program), Some(dir)) = (
            std::env::current_exe(),
            crate::prefs().parent().map(Path::to_owned),
        ) else {
            return;
        };
        if links.is_empty() {
            return;
        }
        let Ok(_com) = crate::wasapi::Apartment::enter() else {
            return;
        };
        let [r, g, b] = color;
        let icon = dir.join(format!("icon-{r:02x}{g:02x}{b:02x}.ico"));
        let _ = fs::create_dir_all(&dir);
        if !icon.is_file() && fs::write(&icon, crate::logo::ico(color)).is_err() {
            return;
        }
        let mut used = false;
        for link in links {
            match recolor(&link, &program, &icon) {
                Ok(own) => used |= own,
                Err(_) => crate::journal::write("shortcut icon not updated"),
            }
        }
        for item in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            let ours = name.starts_with("icon-") && name.ends_with(".ico");
            if ours && (!used || item.path() != icon) {
                let _ = fs::remove_file(item.path());
            }
        }
    });
}
#[test]
fn recolors_only_own_shortcuts() {
    let _com = crate::wasapi::Apartment::enter().unwrap();
    let dir = std::env::current_dir()
        .unwrap()
        .join(format!("target/link-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (link, icon) = (dir.join("Rewind.lnk"), dir.join("icon.ico"));
    fs::write(&icon, crate::logo::ico([98, 176, 234])).unwrap();
    let program = std::env::current_exe().unwrap();
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
        shell.SetPath(&HSTRING::from(program.as_os_str())).unwrap();
        let file: IPersistFile = shell.cast().unwrap();
        file.Save(&HSTRING::from(link.as_os_str()), true).unwrap();
    }
    assert!(!recolor(&link, Path::new("C:\\other.exe"), &icon).unwrap());
    let before = fs::read(&link).unwrap();
    assert!(recolor(&link, &program, &icon).unwrap());
    assert_ne!(fs::read(&link).unwrap(), before);
    assert!(recolor(&link, &program, &icon).unwrap());
    fs::remove_dir_all(dir).unwrap();
}
