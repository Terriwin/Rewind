//! Match FFmpeg's encoder-specific options across capture, export and probing.
use crate::buffer::Codec;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Backend {
    #[default]
    Nvenc,
    Amf,
    Qsv,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Route {
    pub backend: Backend,
    pub download: bool,
}

impl Backend {
    pub const ALL: [Self; 3] = [Self::Nvenc, Self::Amf, Self::Qsv];
    pub fn label(self) -> &'static str {
        match self {
            Self::Nvenc => "NVIDIA NVENC",
            Self::Amf => "AMD AMF",
            Self::Qsv => "Intel QSV",
        }
    }
    fn from_vendor(id: u32) -> Option<Self> {
        match id {
            0x10de => Some(Self::Nvenc),
            0x1002 => Some(Self::Amf),
            0x8086 => Some(Self::Qsv),
            _ => None,
        }
    }
    pub fn encoder(self, codec: Codec) -> String {
        let prefix = match codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        };
        let suffix = match self {
            Self::Nvenc => "nvenc",
            Self::Amf => "amf",
            Self::Qsv => "qsv",
        };
        format!("{prefix}_{suffix}")
    }
    pub fn args(self, codec: Codec, level: u32, mbps: Option<u32>, record: bool) -> Vec<String> {
        let mut v = vec!["-c:v".into(), self.encoder(codec)];
        let qp = codec.qp(level).to_string();
        let mut add = |args: &[&str]| v.extend(args.iter().map(|s| s.to_string()));
        match self {
            Self::Nvenc => {
                add(&["-preset", "p4"]);
                if record {
                    add(&[
                        "-tune",
                        "ll",
                        "-no-scenecut",
                        "1",
                        "-delay",
                        "1",
                        "-surfaces",
                        "4",
                        "-forced-idr",
                        "1",
                    ]);
                }
                if mbps.is_some() {
                    add(&["-rc", "cbr"])
                } else {
                    add(&["-rc", "constqp", "-qp", &qp])
                }
            }
            Self::Amf => {
                add(&["-quality", "balanced"]);
                if record {
                    add(&["-usage", "lowlatency", "-forced_idr", "1"]);
                    match codec {
                        Codec::H264 => (),
                        Codec::Hevc => {
                            add(&["-header_insertion_mode", "idr", "-gops_per_idr", "1"])
                        }
                        Codec::Av1 => add(&["-header_insertion_mode", "gop"]),
                    }
                }
                if mbps.is_some() {
                    add(&["-rc", "cbr"])
                } else {
                    add(&["-rc", "cqp", "-qp_i", &qp, "-qp_p", &qp])
                }
            }
            Self::Qsv => {
                add(&["-preset", "medium"]);
                if record {
                    add(&["-async_depth", "2", "-forced_idr", "1", "-adaptive_i", "0"]);
                    if codec != Codec::Av1 {
                        add(&["-idr_interval", "0"]);
                    }
                }
                // QSV ICQ uses a 1..51 level, including for AV1.
                if mbps.is_none() {
                    add(&["-global_quality", &level.to_string()]);
                }
            }
        }
        if let Some(rate) = mbps {
            let b = format!("{rate}M");
            add(&["-b:v", &b, "-maxrate", &b, "-bufsize", &b]);
        }
        if record {
            add(&["-bf", "0"]);
        } else {
            add(&[
                "-pix_fmt",
                if self == Self::Nvenc {
                    "yuv420p"
                } else {
                    "nv12"
                },
            ]);
        }
        v
    }
}
pub fn adapters() -> Vec<Option<Backend>> {
    let mut list = Vec::new();
    unsafe {
        if let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() {
            for i in 0..32 {
                let Ok(a) = f.EnumAdapters1(i) else { break };
                list.push(
                    a.GetDesc1()
                        .ok()
                        .and_then(|d| Backend::from_vendor(d.VendorId)),
                );
            }
        }
    }
    list
}
pub fn for_adapter(manual: Option<Backend>, adapter: u32) -> Vec<Route> {
    let mut list = adapters();
    if (adapter as usize) < list.len() {
        list.swap(0, adapter as usize);
    } else {
        list.insert(0, None);
    }
    routes(manual, &list)
}
fn routes(manual: Option<Backend>, devices: &[Option<Backend>]) -> Vec<Route> {
    let primary = devices.first().copied().flatten();
    let mut candidates = Vec::new();
    for &b in devices.iter().flatten() {
        if !candidates.contains(&b) {
            candidates.push(b);
        }
    }
    if let Some(b) = manual {
        candidates = vec![b];
    }
    if candidates.is_empty() {
        candidates.extend(Backend::ALL);
    }
    let mut result = Vec::new();
    for backend in candidates {
        // Share a texture only with the adapter that produced it. Intel expects
        // NV12, and cross-adapter D3D11 textures cannot be passed directly.
        if Some(backend) == primary && backend != Backend::Qsv {
            result.push(Route {
                backend,
                download: false,
            });
        }
        result.push(Route {
            backend,
            download: true,
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use Backend::*;
    #[test]
    fn hybrid() {
        let devices = [Some(Qsv), Some(Nvenc), Some(Nvenc), None];
        assert_eq!(
            routes(None, &devices),
            [
                Route {
                    backend: Qsv,
                    download: true
                },
                Route {
                    backend: Nvenc,
                    download: true
                }
            ]
        );
        assert_eq!(
            routes(Some(Amf), &devices),
            [Route {
                backend: Amf,
                download: true
            }]
        );
        assert!(!routes(None, &[Some(Amf)])[0].download);
        assert!(routes(None, &[Some(Amf)])[1].download);
        assert_eq!(routes(None, &[]).len(), 3);
        assert_eq!(Backend::from_vendor(0x1002), Some(Amf));
        assert_eq!(Backend::from_vendor(0x8086), Some(Qsv));
    }
    #[test]
    fn rates_and_export() {
        for backend in Backend::ALL {
            for codec in Codec::ALL {
                for rate in [Some(18), None] {
                    let args = backend.args(codec, 21, rate, true);
                    let opt = |k: &str| args.windows(2).find(|a| a[0] == k).map(|a| a[1].as_str());
                    assert_eq!(opt("-b:v"), rate.map(|_| "18M"));
                    assert_eq!(opt("-maxrate"), opt("-b:v"));
                    assert_eq!(opt("-bf"), Some("0"));
                    assert_eq!(
                        opt("-global_quality"),
                        (backend == Qsv && rate.is_none()).then_some("21")
                    );
                    assert_eq!(
                        opt("-qp_i"),
                        (backend == Amf && rate.is_none()).then_some(if codec == Codec::Av1 {
                            "84"
                        } else {
                            "21"
                        })
                    );
                    assert_eq!(opt("-surfaces").is_some(), backend == Nvenc);
                    assert_eq!(opt("-forced_idr").is_some(), backend != Nvenc);
                }
                let export = backend.args(codec, 21, None, false);
                assert_eq!(export[1], backend.encoder(codec));
                assert!(!export.contains(&"-bf".into()));
            }
        }
    }
}
