//! Windows counters sampled off the UI thread, only while the overlay is visible.
use std::{
    collections::{HashMap, HashSet},
    ptr::{null, null_mut},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{Performance::*, ProcessStatus::*, Threading::*},
    },
    core::w,
};
#[derive(Default, Debug, Clone, Copy)]
pub struct Sample {
    pub cpu: Option<f64>,
    pub ram: usize,
    pub gpu: Option<f64>,
    pub enc: Option<f64>,
    pub vram: Option<f64>,
    pub processes: usize,
}
pub struct Monitor {
    pub latest: Arc<Mutex<Sample>>,
    _keep: mpsc::Sender<()>,
}
impl Monitor {
    pub fn start() -> Self {
        Self::for_pid(std::process::id())
    }
    fn for_pid(root: u32) -> Self {
        let latest = Arc::new(Mutex::new(Sample::default()));
        let dest = latest.clone();
        let (tx, rx) = mpsc::channel::<()>();
        thread::spawn(move || {
            let mut query = Gpu::new();
            let mut prev = HashMap::new();
            let mut last = Instant::now();
            loop {
                let now = Instant::now();
                let ids = children(root);
                let mut s = Sample::default();
                let mut next = HashMap::new();
                let mut delta = 0u64;
                for &pid in &ids {
                    if let Some((ticks, ram)) = process(pid) {
                        s.processes += 1;
                        s.ram += ram;
                        if let Some(old) = prev.get(&pid) {
                            delta += ticks.saturating_sub(*old)
                        }
                        next.insert(pid, ticks);
                    }
                }
                if !prev.is_empty() {
                    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
                    s.cpu = Some(
                        (delta as f64
                            / 100000.
                            / now.duration_since(last).as_secs_f64()
                            / cpus as f64)
                            .min(100.),
                    );
                }
                last = now;
                prev = next;
                if let Some(q) = &mut query {
                    q.collect(&ids, &mut s)
                }
                *dest.lock().unwrap() = s;
                if rx.recv_timeout(Duration::from_secs(1)) != Err(mpsc::RecvTimeoutError::Timeout) {
                    break;
                }
            }
        });
        Self { latest, _keep: tx }
    }
}
fn children(id: u32) -> HashSet<u32> {
    let mut ids = HashSet::from([id]);
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return ids;
        };
        let mut ent = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut ent);
        while ok.is_ok() {
            if ent.th32ParentProcessID == id
                && matches!(
                    String::from_utf16_lossy(&ent.szExeFile)
                        .trim_end_matches('\0')
                        .to_lowercase()
                        .as_str(),
                    "ffmpeg.exe" | "obs-browser-page.exe" | "obs-ffmpeg-mux.exe"
                )
            {
                ids.insert(ent.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut ent);
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
    }
    ids
}
fn process(pid: u32) -> Option<(u64, usize)> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut mem = PROCESS_MEMORY_COUNTERS::default();
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0
            && K32GetProcessMemoryInfo(h, &mut mem, size_of::<PROCESS_MEMORY_COUNTERS>() as u32)
                != 0;
        CloseHandle(h);
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        ok.then(|| (ticks(k) + ticks(u), mem.WorkingSetSize))
    }
}
struct Gpu {
    query: PDH_HQUERY,
    engines: PDH_HCOUNTER,
    memory: PDH_HCOUNTER,
    warm: bool,
}
impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}
impl Gpu {
    fn new() -> Option<Self> {
        unsafe {
            let mut query = null_mut();
            if PdhOpenQueryW(null(), 0, &mut query) != 0 {
                return None;
            }
            let mut engines = null_mut();
            let mut memory = null_mut();
            PdhAddEnglishCounterW(
                query,
                w!("\\GPU Engine(*)\\Utilization Percentage"),
                0,
                &mut engines,
            );
            PdhAddEnglishCounterW(
                query,
                w!("\\GPU Process Memory(*)\\Dedicated Usage"),
                0,
                &mut memory,
            );
            Some(Self {
                query,
                engines,
                memory,
                warm: false,
            })
        }
    }
    fn collect(&mut self, ids: &HashSet<u32>, s: &mut Sample) {
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return;
        }
        let mut total = HashMap::<String, f64>::new();
        if self.warm {
            values(self.engines, ids, |label, value| {
                *total.entry(label.to_lowercase()).or_default() += value;
            });
            for (name, value) in total {
                let out = if name.contains("engtype_videoencode") {
                    &mut s.enc
                } else {
                    &mut s.gpu
                };
                *out = Some(out.unwrap_or(0.).max(value).min(100.));
            }
        }
        self.warm = true;
        values(self.memory, ids, |_, v| *s.vram.get_or_insert(0.) += v);
    }
}
fn values(counter: PDH_HCOUNTER, ids: &HashSet<u32>, mut add: impl FnMut(&str, f64)) {
    if counter.is_null() {
        return;
    }
    unsafe {
        let (mut bytes, mut count) = (0, 0);
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, null_mut())
            != PDH_MORE_DATA
            || bytes > 64 * 1024 * 1024
        {
            return;
        }
        let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
        let p = buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, p) != 0 {
            return;
        }
        for v in std::slice::from_raw_parts(p, count as usize) {
            if v.FmtValue.CStatus > 1 || v.szName.is_null() {
                continue;
            }
            let label = windows::core::PCWSTR(v.szName)
                .to_string()
                .unwrap_or_default();
            if let Some((pid, name)) = label.strip_prefix("pid_").and_then(|s| s.split_once('_'))
                && pid.parse().is_ok_and(|n: u32| ids.contains(&n))
            {
                add(name, v.FmtValue.Anonymous.doubleValue);
            }
        }
    }
}
#[test]
#[ignore = "Read GPU performance counters while encoding synthetic video"]
fn counters() {
    let mut p = crate::capture::ff()
        .args([
            "-re",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=60",
            "-t",
            "6",
            "-c:v",
            "h264_nvenc",
            "-f",
            "null",
            "-",
        ])
        .spawn()
        .unwrap();
    let m = Monitor::start();
    thread::sleep(Duration::from_millis(3300));
    let sample = *m.latest.lock().unwrap();
    println!("{sample:?}");
    let _ = p.kill();
    let _ = p.wait();
    assert_eq!(sample.processes, 2);
    assert!(
        sample.ram > 0 && sample.cpu.is_some() && sample.enc.is_some() && sample.vram.is_some()
    );
}
#[test]
#[ignore = "Live desktop benchmark, no video output. Set REWIND_BENCH_PID for an external reference process."]
fn desktop_benchmark() {
    let other = std::env::var("REWIND_BENCH_PID")
        .ok()
        .map(|x| x.parse::<u32>().unwrap());
    let rec = other.is_none().then(|| {
        crate::capture::Recorder::start(crate::display::detect().primary, 60, 23, false).unwrap()
    });
    let monitor = Monitor::for_pid(other.unwrap_or_else(std::process::id));
    thread::sleep(Duration::from_secs(3));
    let mut stats = Vec::new();
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(1030));
        let s = *monitor.latest.lock().unwrap();
        assert!(s.processes > 0);
        stats.push(s);
    }
    let mean = |f: fn(&Sample) -> Option<f64>| {
        let samples: Vec<_> = stats.iter().filter_map(f).collect();
        samples.iter().sum::<f64>() / samples.len() as f64
    };
    println!(
        "cpu={:.2} gpu={:.2} enc={:.2} RAM_MiB={:.1} VRAM_MiB={:.1} processes={}",
        mean(|s| s.cpu),
        mean(|s| s.gpu),
        mean(|s| s.enc),
        mean(|s| Some(s.ram as f64)) / 1048576.,
        mean(|s| s.vram) / 1048576.,
        stats.last().unwrap().processes
    );
    if let Some(r) = rec {
        let frames = *r.stats.lock().unwrap();
        println!("FFmpeg {frames:?}");
        assert!(r.clip().0.len() >= 8 && r.error.lock().unwrap().is_empty());
    }
    assert!(mean(|s| s.enc) > 0.0, "Encoder activity missing");
}
