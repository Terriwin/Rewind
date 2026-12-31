//! Windows audio endpoints and per-process loopback. Keep COM objects on the capture thread.
use std::{
    collections::BTreeMap,
    mem::{ManuallyDrop, size_of},
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::CloseHandle,
        Media::Audio::*,
        System::{
            Com::{StructuredStorage::*, *},
            Diagnostics::ToolHelp::*,
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Variant::VT_BLOB,
        },
    },
    core::{self as wc, HRESULT, Interface, Ref, implement},
};
pub struct Apartment;
impl Apartment {
    pub fn enter() -> wc::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Complete(mpsc::Sender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Complete_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> wc::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}
fn process_client(pid: u32) -> wc::Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // The PROPVARIANT borrows stack data until activation completes.
    let pv = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: std::ptr::from_mut(&mut params).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    });
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Complete(tx).into();
    unsafe {
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*pv),
            &handler,
        )?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| wc::Error::new(HRESULT(0x800705B4u32 as i32), "Activation timeout"))?;
        let (mut hr, mut obj) = (HRESULT(0), None);
        op.GetActivateResult(&mut hr, &mut obj)?;
        hr.ok()?;
        obj.ok_or_else(wc::Error::empty)?.cast()
    }
}
fn devices() -> wc::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}
// GetId allocates a COM task buffer owned by the caller.
pub fn endpoint_id(mic: bool) -> Option<String> {
    unsafe {
        let endpoint = devices()
            .ok()?
            .GetDefaultAudioEndpoint(if mic { eCapture } else { eRender }, eConsole)
            .ok()?;
        let id = endpoint.GetId().ok()?;
        let value = id.to_string().ok();
        CoTaskMemFree(Some(id.0.cast()));
        value
    }
}
pub fn microphones() -> wc::Result<Vec<(String, String)>> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    let _com = Apartment::enter()?;
    let mut list = Vec::new();
    unsafe {
        let collection = devices()?.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        for i in 0..collection.GetCount()? {
            let item = collection.Item(i)?;
            let id = item.GetId()?;
            let key = id.to_string();
            CoTaskMemFree(Some(id.0.cast()));
            let label = item
                .OpenPropertyStore(STGM_READ)
                .and_then(|props| props.GetValue(&PKEY_Device_FriendlyName))
                .and_then(|v| PropVariantToStringAlloc(&v))
                .and_then(|p| {
                    let name = p.to_string();
                    CoTaskMemFree(Some(p.0.cast()));
                    Ok(name?)
                })
                .unwrap_or_else(|_| {
                    format!(
                        "{} {}",
                        crate::language::tr("Микрофон", "Microphone"),
                        i + 1
                    )
                });
            list.push((key?, label));
        }
    }
    Ok(list)
}

#[test]
#[ignore = "Read active microphone IDs and open the selected device briefly without saving audio"]
fn selected_input() {
    let list = microphones().unwrap();
    assert!(!list.is_empty());
    let _com = Apartment::enter().unwrap();
    let input = Stream::open_input(MIC, &list[0].0).unwrap();
    drop(input);
    assert!(Stream::open_input(MIC, "missing-device-for-test").is_err());
}

pub fn sessions() -> wc::Result<BTreeMap<u32, String>> {
    let mut names = BTreeMap::new();
    let mut result = BTreeMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut item = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut item);
        while ok.is_ok() {
            let name = String::from_utf16_lossy(&item.szExeFile)
                .trim_end_matches('\0')
                .to_lowercase();
            names.insert(item.th32ProcessID, (name, item.th32ParentProcessID));
            ok = Process32NextW(snap, &mut item);
        }
        let _ = CloseHandle(snap);
        let all = devices()?.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..all.GetCount()? {
            let Ok(list) = all
                .Item(i)
                .and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
                .and_then(|m| m.GetSessionEnumerator())
            else {
                continue;
            };
            for j in 0..list.GetCount()? {
                let Ok(session) = list.GetSession(j) else {
                    continue;
                };
                if session.GetState()? == AudioSessionStateExpired {
                    continue;
                }
                let Ok(mut pid) = session
                    .cast::<IAudioSessionControl2>()
                    .and_then(|s| s.GetProcessId())
                else {
                    continue;
                };
                let Some((name, _)) = names.get(&pid) else {
                    continue;
                };
                // Collapse Chromium subprocesses to avoid recording a process tree twice.
                for _ in 0..32 {
                    let parent = names[&pid].1;
                    if !names.get(&parent).is_some_and(|(n, _)| n == name) {
                        break;
                    }
                    pid = parent;
                }
                if pid != std::process::id() && pid != 0 {
                    result.insert(pid, name.clone());
                }
            }
        }
    }
    Ok(result)
}
pub const MIC: u32 = u32::MAX;
pub const SYSTEM: u32 = 0;
pub struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    frequency: i64,
    next: std::cell::Cell<Option<Instant>>,
}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
impl Stream {
    #[cfg(test)]
    pub fn open(pid: u32) -> wc::Result<Self> {
        Self::open_input(pid, "")
    }
    pub fn open_input(pid: u32, mic_id: &str) -> wc::Result<Self> {
        unsafe {
            let client: IAudioClient = match pid {
                MIC if !mic_id.is_empty() => devices()?
                    .GetDevice(&wc::HSTRING::from(mic_id))?
                    .Activate(CLSCTX_ALL, None)?,
                MIC | SYSTEM => devices()?
                    .GetDefaultAudioEndpoint(if pid == MIC { eCapture } else { eRender }, eConsole)?
                    .Activate(CLSCTX_ALL, None)?,
                _ => process_client(pid)?,
            };
            let format = WAVEFORMATEX {
                wFormatTag: 1,
                nChannels: 2,
                nSamplesPerSec: 48000,
                nAvgBytesPerSec: 192000,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                | if pid == MIC {
                    0
                } else {
                    AUDCLNT_STREAMFLAGS_LOOPBACK
                };
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
            let capture = client.GetService::<IAudioCaptureClient>()?;
            let mut frequency = 0;
            QueryPerformanceFrequency(&mut frequency)?;
            client.Start()?;
            Ok(Self {
                client,
                capture,
                frequency,
                next: Default::default(),
            })
        }
    }
    pub fn read(&self, mut push: impl FnMut(Instant, &[i16])) -> wc::Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags, mut pos) = (std::ptr::null_mut(), 0, 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut n, &mut flags, None, Some(&mut pos))?;
                if n > 0 && !data.is_null() && flags & 2 == 0 {
                    let mut now = 0;
                    let _ = QueryPerformanceCounter(&mut now);
                    let delta = (now as i128 * 10_000_000 / self.frequency as i128) - pos as i128;
                    let age = if flags & 4 == 0 && (0..5_000_000).contains(&delta) {
                        Duration::from_nanos(delta as u64 * 100)
                    } else {
                        Duration::from_secs_f64(n as f64 / 48000.)
                    };
                    let samples = std::slice::from_raw_parts(data.cast::<i16>(), n as usize * 2);
                    // Keep packet boundaries sample-contiguous despite small QPC jitter.
                    let stamp = Instant::now() - age;
                    let at = self
                        .next
                        .get()
                        .filter(|t| {
                            flags & 1 == 0
                                && t.duration_since(stamp).max(stamp.duration_since(*t))
                                    < Duration::from_millis(1)
                        })
                        .unwrap_or(stamp);
                    self.next
                        .set(Some(at + Duration::from_secs_f64(n as f64 / 48000.)));
                    push(at, samples);
                }
                self.capture.ReleaseBuffer(n)?;
            }
        }
        Ok(())
    }
}
#[test]
#[ignore = "Initializes local process loopback only"]
fn activate() {
    let _a = Apartment::enter().unwrap();
    let s = Stream::open(std::process::id()).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    s.read(|_, _| {}).unwrap();
    println!("Detected {} sessions", sessions().unwrap().len());
}

// Playback uses the default endpoint, with the same stereo format as the history.
pub struct Speaker {
    client: IAudioClient,
    render: IAudioRenderClient,
    capacity: u32,
    submitted: u64,
    _apt: Apartment,
}
impl Speaker {
    pub fn open() -> wc::Result<Self> {
        let apt = Apartment::enter()?;
        unsafe {
            let client: IAudioClient = devices()?
                .GetDefaultAudioEndpoint(eRender, eConsole)?
                .Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: 1,
                nChannels: 2,
                nSamplesPerSec: 48000,
                nAvgBytesPerSec: 192000,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                1_200_000,
                0,
                &format,
                None,
            )?;
            let render = client.GetService::<IAudioRenderClient>()?;
            Ok(Self {
                capacity: client.GetBufferSize()?,
                client,
                render,
                submitted: 0,
                _apt: apt,
            })
        }
    }
    pub fn pump(&mut self, total: u64, mut mix: impl FnMut(u64, &mut [i16])) -> wc::Result<u64> {
        unsafe {
            let padding = self.client.GetCurrentPadding()?;
            let played = self.submitted.saturating_sub(padding as u64);
            let n = (self.capacity - padding).min(total.saturating_sub(self.submitted) as u32);
            if n > 0 {
                let p = self.render.GetBuffer(n)?;
                let pcm = std::slice::from_raw_parts_mut(p.cast::<i16>(), n as usize * 2);
                pcm.fill(0);
                mix(self.submitted, pcm);
                self.render.ReleaseBuffer(n, 0)?;
                if self.submitted == 0 {
                    self.client.Start()?
                }
                self.submitted += n as u64;
            }
            Ok(played)
        }
    }
}
impl Drop for Speaker {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
#[test]
#[ignore = "Opens the default output with silent samples"]
fn silent_render() {
    let mut s = Speaker::open().unwrap();
    for _ in 0..50 {
        if s.pump(9600, |_, _| {}).unwrap() == 9600 {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("Output clock stalled");
}
