use std::time::Duration;
use windows_sys::Win32::{
    Media::Audio::*,
    UI::{Shell::*, WindowsAndMessaging::*},
};
fn text<const N: usize>(dst: &mut [u16; N], value: &str) {
    for (out, ch) in dst.iter_mut().take(N - 1).zip(value.encode_utf16()) {
        *out = ch;
    }
}
pub fn show(hwnd: isize, title: &str, msg: &str, chime: bool, notify: bool) {
    if chime {
        unsafe {
            PlaySoundW(
                windows_sys::core::w!("SystemNotification"),
                std::ptr::null_mut(),
                SND_ALIAS | SND_ASYNC,
            );
        }
    }
    if !notify {
        return;
    }
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(100);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let title = title.to_owned();
    let msg = msg.to_owned();
    std::thread::spawn(move || unsafe {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd as _,
            uID: id,
            uFlags: NIF_ICON | NIF_TIP,
            hIcon: LoadIconW(std::ptr::null_mut(), IDI_INFORMATION),
            ..Default::default()
        };
        text(&mut data.szTip, "Rewind");
        if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
            return;
        }
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
        text(&mut data.szInfoTitle, &title);
        text(&mut data.szInfo, &msg);
        Shell_NotifyIconW(NIM_MODIFY, &data);
        std::thread::sleep(Duration::from_secs(12));
        Shell_NotifyIconW(NIM_DELETE, &data);
    });
}
