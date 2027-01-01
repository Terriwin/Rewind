#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub adapter: u32,
    pub output: u32,
    pub device: [u16; 32],
    pub rect: [i32; 4],
    pub hz: u32,
    pub rotation: i32,
    pub hdr: Option<bool>,
}
impl Mode {
    pub fn same_picture(self, other: Self) -> bool {
        self.same_signal(Self {
            hz: self.hz,
            adapter: self.adapter,
            output: self.output,
            ..other
        })
    }
    pub fn same_signal(self, other: Self) -> bool {
        let size = |m: Self| (m.rect[2] - m.rect[0], m.rect[3] - m.rect[1]);
        size(self) == size(other)
            && Self {
                rect: other.rect,
                ..self
            } == other
    }
}
pub fn modes() -> [Option<Mode>; 2] {
    try_modes().unwrap_or_default()
}
// A failed DXGI query is different from a successful poll with no outputs.
pub fn try_modes() -> windows::core::Result<[Option<Mode>; 2]> {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    unsafe {
        use windows::{
            Win32::Graphics::Dxgi::{Common::*, DXGI_ERROR_NOT_FOUND, IDXGIOutput6},
            core::Interface,
        };
        let factory = CreateDXGIFactory1::<IDXGIFactory1>()?;
        let mut found = Vec::new();
        for adapter in 0..32 {
            let a = match factory.EnumAdapters1(adapter) {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e),
            };
            for i in 0..32 {
                let output = match a.EnumOutputs(i) {
                    Ok(o) => o,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e),
                };
                let d = output.GetDesc()?;
                if !d.AttachedToDesktop.as_bool() {
                    continue;
                }
                let r = d.DesktopCoordinates;
                let mut dm = DEVMODEW {
                    dmSize: size_of::<DEVMODEW>() as u16,
                    ..Default::default()
                };
                let ok = EnumDisplaySettingsW(
                    windows::core::PCWSTR(d.DeviceName.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut dm,
                );
                found.push(Mode {
                    adapter,
                    output: i,
                    device: d.DeviceName,
                    rect: [r.left, r.top, r.right, r.bottom],
                    hz: if ok.as_bool() {
                        dm.dmDisplayFrequency
                    } else {
                        0
                    },
                    rotation: d.Rotation.0,
                    hdr: output
                        .cast::<IDXGIOutput6>()
                        .and_then(|o| o.GetDesc1())
                        .ok()
                        .map(|desc| desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020),
                });
            }
        }
        Ok(assign(&found))
    }
}
/// The first place always belongs to the Windows primary display, the second to the
/// next one. Settings keep their meaning when Windows numbers the displays differently.
fn assign(found: &[Mode]) -> [Option<Mode>; 2] {
    let main = found
        .iter()
        .position(|m| m.rect[..2] == [0, 0])
        .unwrap_or(0);
    let other = found
        .iter()
        .enumerate()
        .find(|(i, _)| *i != main)
        .map(|(_, m)| *m);
    [found.get(main).copied(), other]
}
#[test]
#[ignore = "Read current Windows display modes"]
fn modes_live() {
    let m = modes();
    assert!(
        m.iter()
            .flatten()
            .any(|d| d.hz > 0 && d.rect[2] > d.rect[0])
    );
    assert_eq!(m, modes());
}
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
#[derive(Debug)]
pub struct Layout {
    pub order: [usize; 2],
    pub primary: usize,
    pub names: [String; 2],
    pub modes: [Option<Mode>; 2],
}
pub fn detect() -> Layout {
    layout(modes())
}
pub fn layout(modes: [Option<Mode>; 2]) -> Layout {
    use crate::language::tr;
    let primary = modes
        .iter()
        .position(|m| m.is_some_and(|d| d.rect[..2] == [0, 0]))
        .or_else(|| modes.iter().position(Option::is_some))
        .unwrap_or_default();
    let mut names = [(); 2].map(|_| tr("Дополнительный", "Secondary").to_owned());
    names[primary] = tr("Основной", "Primary").into();
    let mut order = [0, 1];
    if let [Some(a), Some(b)] = modes {
        // Stacked displays may have different widths and left edges.
        let stacked = a.rect[3] <= b.rect[1] || b.rect[3] <= a.rect[1];
        let axis = usize::from(stacked);
        if a.rect[axis] > b.rect[axis] {
            order.swap(0, 1);
        }
    } else if primary == 1 {
        order.swap(0, 1);
    }
    Layout {
        order,
        primary,
        names,
        modes,
    }
}
impl Layout {
    /// Connected displays from left to right. Without any, both stay listed.
    pub fn connected(&self) -> Vec<usize> {
        let list: Vec<_> = self
            .order
            .into_iter()
            .filter(|i| self.modes[*i].is_some())
            .collect();
        if list.is_empty() {
            self.order.to_vec()
        } else {
            list
        }
    }
    pub fn description(&self, i: usize) -> String {
        let Some(m) = self.modes[i] else {
            return crate::language::tr("Нет подключения", "Disconnected").into();
        };
        let [l, t, r, b] = m.rect;
        let mut text = format!("{}×{}", r - l, b - t);
        if m.hz > 0 {
            text.push_str(&tr_format!(" · {} Гц", " · {} Hz", m.hz));
        }
        if m.hdr == Some(true) {
            text.push_str(" · HDR");
        }
        text
    }
}
#[test]
fn topology() {
    let mode = |rect| {
        Some(Mode {
            rect,
            hz: 60,
            rotation: 0,
            device: [0; 32],
            adapter: 0,
            output: 0,
            hdr: None,
        })
    };
    let main = mode([0, 0, 1920, 1080]);
    let upper = mode([200, -1080, 1800, 0]);
    let left = mode([-1080, -200, 0, 1720]);
    let base = main.unwrap();
    assert!(base.same_signal(Mode {
        rect: [-1920, 0, 0, 1080],
        ..base
    }));
    assert!(!base.same_signal(Mode {
        hdr: Some(true),
        ..base
    }));
    assert!(!base.same_signal(Mode { hz: 180, ..base }));
    assert!(!base.same_signal(Mode {
        rect: [0, 0, 1280, 720],
        ..base
    }));
    assert!(!base.same_signal(Mode { adapter: 1, ..base }));
    assert!(!base.same_signal(Mode { output: 1, ..base }));
    assert_eq!(layout([main, upper]).order, [1, 0]);
    assert_eq!(layout([main, left]).order, [1, 0]);
    assert_eq!(layout([None, main]).primary, 1);
    assert_eq!(layout([None, main]).order, [1, 0]);
    assert_eq!(layout([left, main]).primary, 1);
    assert_eq!(layout([None, None]).primary, 0);
    // One, two and three displays in any Windows order.
    let [m, l, u] = [main, left, upper].map(Option::unwrap);
    assert_eq!(assign(&[]), [None, None]);
    assert_eq!(assign(&[m]), [main, None]);
    assert_eq!(assign(&[l, m]), [main, left]);
    assert_eq!(assign(&[l, u, m]), [main, left]);
    assert_eq!(layout([main, None]).connected(), [0]);
    assert_eq!(layout([main, left]).connected(), [1, 0]);
    assert_eq!(layout([None, None]).connected().len(), 2);
    assert_eq!(layout([main, left]).names[0], "Основной");
}
#[test]
fn windows_layout() {
    let d = detect();
    println!("{d:?}");
    assert_ne!(d.order[0], d.order[1]);
}
