//! The program in front when a moment is saved. Used only for file and folder names.
use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::PathBuf, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND},
    Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId},
};

pub fn desktop() -> String {
    crate::language::tr("Рабочий стол", "Desktop").into()
}
/// None for Rewind itself and for the Windows shell, which are never the subject of a clip.
pub fn foreground() -> Option<String> {
    let (path, title) = unsafe {
        let hwnd = GetForegroundWindow();
        (executable(hwnd)?, title(hwnd))
    };
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    if [
        "explorer",
        "searchhost",
        "startmenuexperiencehost",
        "shellexperiencehost",
        "lockapp",
    ]
    .contains(&stem.to_lowercase().as_str())
    {
        return None;
    }
    let facts = facts(&path);
    pick(&stem, &title, &facts)
}
fn pick(stem: &str, title: &str, facts: &[String]) -> Option<String> {
    // These executables host other programs, so their own names say nothing.
    let host = ["java", "javaw", "python", "pythonw", "electron", "love"]
        .contains(&stem.to_lowercase().as_str());
    let generic = |s: &str| {
        let s = s.to_lowercase();
        s.is_empty()
            || [
                "bootstrap",
                "unrealgame",
                "ue4game",
                "unity playback",
                "setup/uninstall",
            ]
            .iter()
            .any(|g| s.starts_with(g))
    };
    std::iter::once(title)
        .filter(|_| host)
        .chain(facts.iter().map(String::as_str).filter(|_| !host))
        .chain([stem.trim_end_matches("-Win64-Shipping")])
        .map(clean)
        .find(|s| !generic(s))
}
/// Safe both as a folder and as a part of a file name.
pub fn clean(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '™' | '®' | '©' | '{' | '}'))
        .map(|c| if r#"<>:"/\|?*"#.contains(c) { ' ' } else { c })
        .take(60)
        .collect();
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', ' '])
        .to_owned()
}
unsafe fn title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}
unsafe fn executable(hwnd: HWND) -> Option<PathBuf> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n);
        CloseHandle(h);
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..n as usize]).into())
    }
}
/// FileDescription and ProductName from the version resource, in this order.
fn facts(path: &std::path::Path) -> Vec<String> {
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut found = Vec::new();
    unsafe {
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), null_mut());
        if size == 0 {
            return found;
        }
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        if GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return found;
        }
        let query = |key: &str| -> Option<(*const u16, usize)> {
            let key: Vec<_> = key.encode_utf16().chain([0]).collect();
            let mut value: *mut c_void = null_mut();
            let mut len = 0;
            (VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut value, &mut len) != 0
                && len > 0
                && !value.is_null())
            .then_some((value.cast_const().cast(), len as usize))
        };
        let Some((lang, len)) = query("\\VarFileInfo\\Translation") else {
            return found;
        };
        if len < 4 {
            return found;
        }
        let (a, b) = (*lang, *lang.add(1));
        for name in ["FileDescription", "ProductName"] {
            if let Some((text, len)) = query(&format!("\\StringFileInfo\\{a:04x}{b:04x}\\{name}")) {
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
                found.push(s.trim_end_matches('\0').trim().to_owned());
            }
        }
    }
    found
}
#[test]
fn names() {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(clean("Tom: \"Rider\"™  2 / {x}. "), "Tom Rider 2 x");
    assert_eq!(
        pick("cs2", "x", &s(&["Counter-Strike 2", "CS"])).unwrap(),
        "Counter-Strike 2"
    );
    assert_eq!(
        pick("javaw", "Minecraft 1.21", &s(&["OpenJDK Platform binary"])).unwrap(),
        "Minecraft 1.21"
    );
    assert_eq!(
        pick(
            "Stray-Win64-Shipping",
            "",
            &s(&["", "BootstrapPackagedGame"])
        )
        .unwrap(),
        "Stray"
    );
    let notepad = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("explorer.exe");
    assert!(!facts(&notepad).is_empty());
}
