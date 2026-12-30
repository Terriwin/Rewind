use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
#[derive(Debug)]
pub struct Layout {
    pub order: [usize; 2],
    pub primary: usize,
    pub names: [String; 2],
}
pub fn detect() -> Layout {
    let mut layout = Layout {
        order: [0, 1],
        primary: 0,
        names: ["Экран 1".into(), "Экран 2".into()],
    };
    let mut coords = [(0, 0), (1, 0)];
    // Use the same DXGI output indices as FFmpeg's ddagrab.
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return layout;
        };
        let Ok(a) = f.EnumAdapters1(0) else {
            return layout;
        };
        for (i, pos) in coords.iter_mut().enumerate() {
            if let Ok(d) = a.EnumOutputs(i as u32).and_then(|o| o.GetDesc()) {
                let r = d.DesktopCoordinates;
                *pos = (r.left, r.top);
                if *pos == (0, 0) {
                    layout.primary = i;
                }
                let name = String::from_utf16_lossy(&d.DeviceName);
                if let Some(num) = name.trim_end_matches('\0').strip_prefix(r"\\.\DISPLAY") {
                    layout.names[i] = format!("Экран {num}");
                }
            }
        }
    }
    layout.order.sort_by_key(|&i| coords[i]);
    let [l, r] = layout.order;
    if coords[l].0 != coords[r].0 {
        layout.names[l] = "Левый".into();
        layout.names[r] = "Правый".into();
    } else {
        layout.names[l] = "Верхний".into();
        layout.names[r] = "Нижний".into();
    }
    layout.names[layout.primary].push_str(" · основной");
    layout
}
#[test]
fn windows_layout() {
    let d = detect();
    println!("{d:?}");
    assert_ne!(d.order[0], d.order[1]);
}
