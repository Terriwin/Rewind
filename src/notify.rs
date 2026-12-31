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
            if PlaySoundW(
                windows_sys::core::w!("SystemNotification"),
                std::ptr::null_mut(),
                SND_ALIAS | SND_ASYNC,
            ) == 0
            {
                crate::journal::write("PlaySound failed");
            }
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
        #[cfg(test)]
        {
            data.uFlags |= NIF_MESSAGE;
            data.uCallbackMessage = WM_APP + 37;
        }
        text(&mut data.szTip, "Rewind");
        if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
            crate::journal::write("Shell notification icon registration failed");
            return;
        }
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
        text(&mut data.szInfoTitle, &title);
        text(&mut data.szInfo, &msg);
        if Shell_NotifyIconW(NIM_MODIFY, &data) == 0 {
            crate::journal::write("Shell notification submission failed");
            Shell_NotifyIconW(NIM_DELETE, &data);
            return;
        }
        std::thread::sleep(Duration::from_secs(12));
        Shell_NotifyIconW(NIM_DELETE, &data);
    });
}

#[test]
#[ignore = "Shows a Windows notification and plays one chime. Measures only this process."]
fn windows_feedback() {
    use std::{
        ptr::{null, null_mut},
        sync::atomic::{AtomicBool, Ordering},
        time::Instant,
    };
    use windows_sys::Win32::Foundation::*;
    static SHOWN: AtomicBool = AtomicBool::new(false);
    unsafe extern "system" fn observe(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
        _: usize,
        _: usize,
    ) -> LRESULT {
        if msg == WM_APP + 37 && l as u32 == NIN_BALLOONSHOW {
            SHOWN.store(true, Ordering::Relaxed);
        }
        unsafe { DefSubclassProc(hwnd, msg, w, l) }
    }
    let _apt = crate::wasapi::Apartment::enter().unwrap();
    let stream = crate::wasapi::Stream::open(std::process::id()).unwrap();
    unsafe {
        let hwnd = CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            null(),
            WS_POPUP,
            0,
            0,
            64,
            64,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!hwnd.is_null());
        assert_ne!(SetWindowSubclass(hwnd, Some(observe), 1, 0), 0);
        let sample = |duration: Duration| {
            let start = Instant::now();
            let mut peak = 0;
            while start.elapsed() < duration {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&m);
                }
                stream
                    .read(|_, samples| {
                        peak =
                            peak.max(samples.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0));
                    })
                    .unwrap();
                std::thread::sleep(Duration::from_millis(10));
            }
            peak
        };
        show(
            hwnd as isize,
            "Rewind",
            "Проверка уведомлений Rewind",
            false,
            true,
        );
        let quiet = sample(Duration::from_secs(2));
        show(hwnd as isize, "Rewind", "", true, false);
        let peak = sample(Duration::from_secs(11));
        let shown = SHOWN.load(Ordering::Relaxed);
        println!("NIN_BALLOONSHOW={shown}, silent peak={quiet}, chime peak={peak}");
        RemoveWindowSubclass(hwnd, Some(observe), 1);
        DestroyWindow(hwnd);
        // WASAPI conversion to 16-bit PCM can leave a one-bit noise floor.
        assert!(quiet <= 1, "Unexpected sound with chime disabled");
        assert!(peak > 32, "No audio from this process");
        assert!(shown, "No balloon show callback from Windows");
    }
}
