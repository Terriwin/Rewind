//! Rewind's own notice at the top right. A plain Win32 window that never takes
//! focus or clicks, works while the overlay is hidden and stays out of recordings.
use std::{
    ptr::{null, null_mut},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        Media::Audio::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::w,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    Done,
    Info,
    Warn,
}
pub struct Toast {
    pub title: String,
    pub detail: String,
    pub tone: Tone,
    /// Percent, the same setting as the panel.
    pub clear: u8,
    /// Colour of the icon, unless it is a warning.
    pub accent: [u8; 3],
    /// Visible to screen capture, following the overlay sharing switch.
    pub shared: bool,
}
static LATEST: AtomicU32 = AtomicU32::new(0);
const WIDTH: i32 = 340;
const HEIGHT: i32 = 70;
const STAY: Duration = Duration::from_millis(4200);
const SLIDE: f32 = 0.2;

pub fn chime() {
    unsafe {
        if PlaySoundW(w!("SystemNotification"), null_mut(), SND_ALIAS | SND_ASYNC) == 0 {
            crate::journal::write("PlaySound failed");
        }
    }
}
/// The newest notice replaces the one on screen.
pub fn show(toast: Toast) {
    let id = LATEST.fetch_add(1, Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        if unsafe { run(id, toast) }.is_none() {
            crate::journal::write("notice window failed");
        }
    });
}
struct Paint {
    title: Vec<u16>,
    detail: Vec<u16>,
    glyph: [u16; 1],
    color: COLORREF,
    scale: f32,
    width: i32,
}
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_PAINT {
            let data = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Paint;
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if let Some(p) = data.as_ref() {
                paint(dc, p);
            }
            EndPaint(hwnd, &ps);
            return 0;
        }
        DefWindowProcW(hwnd, msg, a, b)
    }
}
unsafe fn paint(dc: HDC, p: &Paint) {
    unsafe {
        let px = |v: i32| (v as f32 * p.scale).round() as i32;
        let all = RECT {
            left: 0,
            top: 0,
            right: p.width,
            bottom: px(HEIGHT),
        };
        let brush = CreateSolidBrush(0x161616);
        FillRect(dc, &all, brush);
        DeleteObject(brush);
        SetBkMode(dc, TRANSPARENT as _);
        let write = |text: &[u16], face, size, weight, color, x, y, h| {
            let font = CreateFontW(
                -px(size),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as _,
                OUT_DEFAULT_PRECIS as _,
                CLIP_DEFAULT_PRECIS as _,
                ANTIALIASED_QUALITY as _,
                0,
                face,
            );
            let old = SelectObject(dc, font);
            SetTextColor(dc, color);
            let mut r = RECT {
                left: px(x),
                top: px(y),
                right: p.width - px(14),
                bottom: px(y + h),
            };
            DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                &mut r,
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SelectObject(dc, old);
            DeleteObject(font);
        };
        write(
            &p.glyph,
            w!("Segoe MDL2 Assets"),
            20,
            400,
            p.color,
            18,
            0,
            HEIGHT,
        );
        if p.detail.is_empty() {
            write(&p.title, w!("Segoe UI"), 15, 600, 0xf2f2f2, 56, 0, HEIGHT);
        } else {
            write(&p.title, w!("Segoe UI"), 15, 600, 0xf2f2f2, 56, 13, 22);
            write(&p.detail, w!("Segoe UI"), 13, 400, 0xa8a8a8, 56, 35, 20);
        }
    }
}
/// The monitor of the window in front, so the notice appears where the player looks.
unsafe fn place() -> (RECT, f32) {
    unsafe {
        let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info);
        let (mut x, mut y) = (96, 96);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        (info.rcMonitor, x as f32 / 96.)
    }
}
unsafe fn run(id: u32, t: Toast) -> Option<()> {
    unsafe {
        let class = w!("Rewind.Notice");
        let module = GetModuleHandleW(null());
        // Registering twice fails harmlessly.
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: module,
            lpszClassName: class,
            ..Default::default()
        });
        let (screen, scale) = place();
        let px = |v: i32| (v as f32 * scale).round() as i32;
        let (width, height) = (px(WIDTH), px(HEIGHT));
        let data = Box::new(Paint {
            title: t.title.encode_utf16().collect(),
            detail: t.detail.encode_utf16().collect(),
            glyph: [match t.tone {
                Tone::Done => 0xe73e,
                Tone::Info => 0xe946,
                Tone::Warn => 0xe7ba,
            }],
            color: if t.tone == Tone::Warn {
                0x4db8ff
            } else {
                let [r, g, b] = crate::look::readable(t.accent);
                u32::from_be_bytes([0, b, g, r])
            },
            scale,
            width,
        });
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            class,
            w!(""),
            WS_POPUP,
            screen.right,
            screen.top + px(24),
            1,
            height,
            null_mut(),
            null_mut(),
            module,
            null(),
        );
        if hwnd.is_null() {
            return None;
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *data) as isize);
        let alpha = (255. * (1. - t.clear as f32 / 100.).max(0.85)) as u8;
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
        if !t.shared && SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) == 0 {
            // Never burn a notice into the player's own recording.
            DestroyWindow(hwnd);
            return None;
        }
        let start = Instant::now();
        let mut leaving = None;
        let mut shown = -1;
        loop {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&m);
            }
            if LATEST.load(Ordering::Relaxed) != id {
                break;
            }
            if leaving.is_none() && start.elapsed() >= STAY {
                leaving = Some(Instant::now());
            }
            let part = match leaving {
                Some(at) => 1. - at.elapsed().as_secs_f32() / SLIDE,
                None => start.elapsed().as_secs_f32() / SLIDE,
            };
            if part <= 0. && leaving.is_some() {
                break;
            }
            let ease = 1. - (1. - part.clamp(0., 1.)).powi(3);
            // Growing from the edge keeps it off a neighbouring monitor.
            let now = ((width as f32 * ease) as i32).max(1);
            if now != shown {
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    screen.right - now,
                    screen.top + px(24),
                    now,
                    height,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                shown = now;
            }
            std::thread::sleep(Duration::from_millis(if part < 1. { 8 } else { 50 }));
        }
        DestroyWindow(hwnd);
        drop(data);
        Some(())
    }
}

#[test]
#[ignore = "Shows two notices on the desktop and plays one chime"]
fn notice_window() {
    let find = || unsafe { FindWindowW(w!("Rewind.Notice"), null()) };
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let front = unsafe { GetForegroundWindow() };
    let toast = |title: &str, tone| Toast {
        title: title.into(),
        detail: "30 с, Veloren".into(),
        tone,
        clear: 0,
        accent: crate::look::VIOLET,
        shared: false,
    };
    show(toast("Клип сохранён", Tone::Done));
    std::thread::sleep(Duration::from_millis(600));
    let first = find();
    assert!(!first.is_null() && unsafe { IsWindowVisible(first) } != 0);
    let mut affinity = 0;
    unsafe { GetWindowDisplayAffinity(first, &mut affinity) };
    assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE);
    assert_eq!(unsafe { GetForegroundWindow() }, front, "focus stolen");
    show(toast("Микрофон молчит", Tone::Warn));
    chime();
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(unsafe { IsWindow(first) }, 0, "old notice replaced");
    let second = find();
    assert!(!second.is_null());
    std::thread::sleep(STAY);
    std::thread::sleep(Duration::from_millis(600));
    assert!(find().is_null(), "notice closed");
}
