use crate::{
    buffer::*,
    encoder::{Backend, Route},
};
pub enum Source {
    Desktop { adapter: u32, output: u32 },
    Synthetic,
    SoftwareTest,
}
use std::{
    io::{BufRead, BufReader, Read},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};
#[cfg(test)]
pub fn probe() -> Command {
    let mut command = Command::new("ffprobe");
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW, just like FFmpeg
    command
}
pub fn ff() -> Command {
    let ffmpeg = std::env::current_exe()
        .ok()
        .map(|p| p.with_file_name("ffmpeg.exe"))
        .filter(|p| crate::profile::portable_dir().is_some() || p.is_file())
        .unwrap_or_else(|| "ffmpeg.exe".into());
    let mut c = Command::new(ffmpeg);
    c.creation_flags(0x08000000)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    c
}
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub fps: f64,
    pub mbps: f64,
    pub drops: u64,
    pub duplicates: u64,
    pub at: Option<Instant>,
}
fn progress(stderr: impl Read, stats: Arc<Mutex<Stats>>, fault: Arc<Mutex<String>>) {
    let mut diagnostic = None;
    let mut current = Stats::default();
    let mut prev = None;
    let (mut frames, mut bytes) = (0u64, 0u64);
    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
        if let Some((key, value)) = line.split_once('=')
            && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            let num = value.trim().parse::<u64>().unwrap_or(0);
            match key {
                "frame" => frames = num,
                "total_size" => bytes = num,
                "drop_frames" => current.drops = num,
                "dup_frames" => current.duplicates = num,
                "progress" => {
                    let now = Instant::now();
                    if let Some((at, f, b)) = prev {
                        let dt = now.duration_since(at).as_secs_f64().max(0.001);
                        current.fps = frames.saturating_sub(f) as f64 / dt;
                        current.mbps = bytes.saturating_sub(b) as f64 * 8. / dt / 1e6;
                        current.at = Some(now);
                        *stats.lock().unwrap() = current;
                    }
                    prev = Some((now, frames, bytes));
                }
                _ => {}
            }
        } else if !line.is_empty() && diagnostic.is_none() {
            diagnostic = Some(line.chars().take(240).collect::<String>());
        }
    }
    if let Some(line) = diagnostic {
        *fault.lock().unwrap() = line;
    }
}
pub struct Recorder {
    pub stats: Arc<Mutex<Stats>>,
    pub route: Route,
    child: Child,
    pub ring: Arc<Mutex<Ring>>,
    reader: Option<thread::JoinHandle<()>>,
    progress_reader: Option<thread::JoinHandle<()>>,
    pub error: Arc<Mutex<String>>,
}
impl Recorder {
    #[cfg(test)]
    pub fn kill_for_test(&mut self) {
        self.child.kill().unwrap();
    }
    #[cfg(test)]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
    pub fn start(index: usize, fps: u32, qp: u32, synthetic: bool) -> Result<Self, String> {
        Self::with_rate(index, fps, qp, synthetic, None, Codec::H264)
    }
    pub fn with_rate(
        index: usize,
        fps: u32,
        qp: u32,
        synthetic: bool,
        mbps: Option<u32>,
        codec: Codec,
    ) -> Result<Self, String> {
        let source = if synthetic && codec == Codec::H264 {
            Source::SoftwareTest
        } else if synthetic {
            Source::Synthetic
        } else {
            let mode = crate::display::modes()[index].ok_or("Missing display")?;
            Source::Desktop {
                adapter: mode.adapter,
                output: mode.output,
            }
        };
        let adapter = match source {
            Source::Desktop { adapter, .. } => adapter,
            _ => 0,
        };
        let route = crate::encoder::for_adapter(None, adapter)[0];
        Self::routed(source, fps, qp, mbps, codec, route)
    }
    pub fn routed(
        source: Source,
        fps: u32,
        qp: u32,
        mbps: Option<u32>,
        codec: Codec,
        route: Route,
    ) -> Result<Self, String> {
        let mut c = ff();
        c.args(["-nostats", "-stats_period", "1", "-progress", "pipe:2"]);
        match source {
            Source::Desktop { adapter, output } => {
                let transfer = if route.download {
                    ",hwdownload,format=bgra,format=nv12"
                } else {
                    ""
                };
                let graph =
                    format!("ddagrab=output_idx={output}:framerate={fps}{transfer}[screen]");
                c.args([
                    "-init_hw_device",
                    &format!("d3d11va=dx:{adapter}"),
                    "-filter_hw_device",
                    "dx",
                    "-filter_complex",
                    &graph,
                    "-map",
                    "[screen]",
                ]);
            }
            _ => {
                c.args([
                    "-re",
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("testsrc2=size=480x270:rate={fps}"),
                ]);
            }
        }
        c.arg("-an");
        if matches!(source, Source::SoftwareTest) {
            c.args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-sc_threshold",
                "0",
                "-bf",
                "0",
                "-forced-idr",
                "1",
            ]);
        } else {
            if matches!(source, Source::Synthetic) {
                c.args(["-pix_fmt", "nv12"]);
            }
            c.args(route.backend.args(codec, qp, mbps, true));
        }
        c.args([
            "-r",
            &fps.to_string(),
            "-fps_mode",
            "cfr",
            "-g",
            &fps.to_string(),
            "-force_key_frames",
            "expr:gte(t,n_forced*1)",
            "-f",
            codec.format(),
        ]);
        if codec != Codec::Av1 {
            c.args([
                "-pat_period",
                "3600",
                "-sdt_period",
                "3600",
                "-muxdelay",
                "0",
            ]);
        }
        let mut child = c
            .args(["-flush_packets", "1", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut stream = BufReader::with_capacity(TS * 256, child.stdout.take().unwrap());
        let stderr = child.stderr.take().unwrap();
        let ring = Arc::new(Mutex::new(Ring::default()));
        {
            let mut r = ring.lock().unwrap();
            r.codec = codec;
            r.backend = route.backend;
            r.fps = fps;
        }
        let shared = ring.clone();
        let error = Arc::new(Mutex::new(String::new()));
        let fault = error.clone();
        let stats = Arc::new(Mutex::new(Stats::default()));
        let feed = stats.clone();
        let progress_reader = thread::spawn(move || progress(stderr, feed, fault));
        let fault = error.clone();
        let reader = thread::spawn(move || {
            let result = if codec == Codec::Av1 {
                drain_ivf(&mut stream, &shared, fps)
            } else {
                drain_transport(&mut stream, &shared)
            };
            if let Err(e) = result {
                *fault.lock().unwrap() = e.to_string();
            }
            let mut e = fault.lock().unwrap();
            if e.is_empty() {
                *e = "Capture ended".into()
            }
        });
        Ok(Self {
            route,
            stats,
            child,
            ring,
            reader: Some(reader),
            progress_reader: Some(progress_reader),
            error,
        })
    }
    pub fn clip(&self) -> Clip {
        self.ring.lock().unwrap().snapshot()
    }
}
// One lock and timestamp per pipe read. Reads can split a TS packet at any byte.
fn drain_transport(stream: &mut impl BufRead, shared: &Mutex<Ring>) -> std::io::Result<()> {
    loop {
        let bytes = stream.fill_buf()?;
        if bytes.is_empty() {
            return Ok(());
        }
        let (packets, _) = bytes.as_chunks::<TS>();
        if packets.is_empty() {
            let mut packet = [0u8; TS];
            stream.read_exact(&mut packet)?;
            shared.lock().unwrap().packet(&packet, Instant::now())?;
        } else {
            let now = Instant::now();
            let count = packets.len();
            {
                let mut ring = shared.lock().unwrap();
                for packet in packets {
                    ring.packet(packet, now)?;
                }
            }
            stream.consume(count * TS);
        }
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(t) = self.reader.take() {
            let _ = t.join();
        }
        if let Some(t) = self.progress_reader.take() {
            let _ = t.join();
        }
    }
}
/// Run FFmpeg on files below normal priority.
pub fn background(args: &[String]) -> Result<(), String> {
    let out = ff()
        .creation_flags(0x08004000)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}
// Exports yield to the game. `input` holds decoder options for the piped clip.
pub fn convert(clip: Clip, input: &[&str], args: &[&str]) -> Result<Vec<u8>, String> {
    run(clip, input, args, true)
}
fn run(clip: Clip, input: &[&str], args: &[&str], background: bool) -> Result<Vec<u8>, String> {
    if clip.0.is_empty() {
        return Err("Empty buffer".into());
    }
    let mut command = ff();
    if background {
        command.creation_flags(0x08004000); // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
    }
    let mut child = command
        .args(input)
        .args(["-f", clip.codec().format(), "-i", "pipe:0"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdin = child.stdin.take().unwrap();
    let writer = thread::spawn(move || clip.write(stdin));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let result = writer.join().unwrap();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    // With a fixed number of frames the rest of the input may stay unread.
    let enough = |e: &std::io::Error| {
        e.kind() == std::io::ErrorKind::BrokenPipe && args.contains(&"-frames:v")
    };
    if args.contains(&"copy")
        && let Err(e) = result
        && !enough(&e)
    {
        return Err(e.to_string());
    }
    Ok(out.stdout)
}
pub fn export(clip: Clip, path: &str) -> Result<(), String> {
    let mut args = vec!["-map", "0:v:0", "-c:v", "copy"];
    if clip.codec() == Codec::Hevc {
        args.extend(["-tag:v", "hvc1"]);
    }
    let timing = stamps(&clip);
    if let Some(filter) = &timing {
        args.extend(["-bsf:v", filter]);
    }
    args.extend(["-n", path]);
    convert(clip, &[], &args).map(|_| ())
}
// Rewrite timestamps of joined runs without decoding. Captured frames are never reordered.
pub fn stamps(clip: &Clip) -> Option<String> {
    clip.joined()
        .then(|| format!("setts=ts=N/({}*TB_OUT)", clip.fps()))
}
// Desktop pixels are square. Use the same fit for thumbnails, playback and export.
pub fn fit(width: u32, height: u32) -> String {
    format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:black,setsar=1"
    )
}
pub fn panorama(width: u32, height: u32, fps: u32, right: usize, clocks: [String; 2]) -> String {
    let tile = fit(width, height);
    let [a, b] = clocks;
    format!(
        "[0:v]{a},fps={fps},{tile}[l];[{right}:v]{b},fps={fps},{tile}[r];[l][r]hstack=inputs=2:shortest=1[wide]"
    )
}
pub fn preview(clip: Clip) -> Result<Vec<u8>, String> {
    run(
        clip,
        &[],
        &[
            "-frames:v",
            "1",
            "-vf",
            &fit(480, 270),
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ],
        false,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_roundtrip() {
        let rec = Recorder::start(0, 30, 22, true).unwrap();
        thread::sleep(std::time::Duration::from_millis(3750));
        let stats = *rec.stats.lock().unwrap();
        println!("{stats:?}");
        assert!(stats.fps > 15. && stats.mbps > 0.);
        let clip = rec.clip();
        assert_eq!(clip.0.len(), 3, "{}", rec.error.lock().unwrap());
        drop(rec);
        assert_eq!(preview(clip.last(1)).unwrap().len(), 480 * 270 * 3);
        let path = format!("target/test-{}.mp4", std::process::id());
        export(clip.last(2), &path).unwrap();
        let output = probe()
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=nb_frames",
                "-of",
                "csv=p=0",
                &path,
            ])
            .output()
            .unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "60");
    }
}
#[test]
#[ignore = "Reads both local displays for five seconds, decodes in memory only"]
fn two_displays() {
    let a = Recorder::start(0, 60, 21, false).unwrap();
    let b = Recorder::start(1, 60, 21, false).unwrap();
    thread::sleep(std::time::Duration::from_millis(5500));
    for r in [&a, &b] {
        let c = r.clip();
        println!(
            "segments / bytes {:?}, errors {}",
            r.ring.lock().unwrap().stats(),
            r.error.lock().unwrap()
        );
        assert!((3..=6).contains(&c.0.len()));
        assert_eq!(preview(c.last(1)).unwrap().len(), 480 * 270 * 3);
    }
}
#[test]
fn packet_batches_preserve_gops() {
    let mut data = Vec::new();
    for n in 0..15 {
        for pid in [0, 1, 1, 1] {
            let mut p = [0u8; TS];
            p[..4].copy_from_slice(&[0x47, 0x40, pid, n]);
            data.extend_from_slice(&p);
        }
    }
    for cap in [1, 177, 188, 189, 1024, 48128] {
        let ring = Mutex::new(Ring::default());
        drain_transport(&mut BufReader::with_capacity(cap, &data[..]), &ring).unwrap();
        let clip = ring.lock().unwrap().snapshot();
        let mut result = Vec::new();
        clip.write(&mut result).unwrap();
        assert_eq!(result, &data[..14 * 4 * TS]);
    }
}
#[test]
#[ignore = "One live DXGI stream encoded to memory at 12 Mbps"]
fn live_cbr() {
    let r = Recorder::with_rate(0, 60, 21, false, Some(12), Codec::H264).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(5));
    let clip = r.clip();
    assert!(clip.0.len() >= 3, "{}", r.error.lock().unwrap());
    println!(
        "{} segments, {:.2} Mbps",
        clip.0.len(),
        r.stats.lock().unwrap().mbps
    );
    assert_eq!(preview(clip.last(1)).unwrap().len(), 480 * 270 * 3);
}

// Capture requests a closed GOP each second, with no reordered frames. Never hold
// the history lock during pipe I/O. Reject broken framing before allocating.
fn drain_ivf(stream: &mut impl Read, shared: &Mutex<Ring>, fps: u32) -> std::io::Result<()> {
    use std::io::Error;
    let mut header = [0; 32];
    stream.read_exact(&mut header)?;
    if &header[..12] != b"DKIF\0\0\x20\0AV01"
        || u32::from_le_bytes(header[16..20].try_into().unwrap()) != fps
        || header[20..24] != 1u32.to_le_bytes()
        || fps == 0
    {
        return Err(Error::other("Unexpected AV1 IVF header"));
    }
    let mut group = Vec::new();
    let mut last = None;
    loop {
        group.extend_from_slice(&header);
        for _ in 0..fps {
            let mut frame = [0; 12];
            stream.read_exact(&mut frame)?;
            let len = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
            let pts = u64::from_le_bytes(frame[4..].try_into().unwrap());
            if len == 0
                || group.len() + 12 + len > 64 * 1024 * 1024
                || last.is_some_and(|p: u64| p.checked_add(1) != Some(pts))
            {
                return Err(Error::other("Invalid AV1 frame size or timestamp"));
            }
            last = Some(pts);
            group.extend_from_slice(&frame);
            let start = group.len();
            group.resize(start + len, 0);
            stream.read_exact(&mut group[start..])?;
        }
        let bytes = Arc::from(group.as_slice());
        shared.lock().unwrap().complete(bytes, Instant::now());
        group.clear();
        if group.capacity() > 2 * 1024 * 1024 {
            group = Vec::new();
        }
    }
}

#[test]
#[ignore = "Live DXGI for both displays. Only counters and decoded sizes leave RAM."]
fn dual_codecs() {
    use std::time::Duration;
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let rec = [0, 1].map(|i| Recorder::with_rate(i, 60, 21, false, Some(12), codec).unwrap());
        let monitor = crate::metrics::Monitor::start();
        thread::sleep(Duration::from_secs(6));
        println!("{codec:?} {:?}", monitor.latest.lock().unwrap());
        for r in &rec {
            let stats = *r.stats.lock().unwrap();
            let clip = r.clip();
            println!("{codec:?} {}s {stats:?}", clip.0.len());
            assert!(clip.0.len() >= 4, "{}", r.error.lock().unwrap());
            // Static screens can undershoot the target. Check the complete seconds, not one progress tick.
            let avg = clip.0.iter().map(|s| s.data.len()).sum::<usize>() as f64 * 8e-6
                / clip.0.len() as f64;
            println!("mean={avg:.2} Mbps");
            assert!(stats.fps > 50. && avg > 0. && avg < 18. && stats.drops == 0);
            assert_eq!(preview(clip.last(1)).unwrap().len(), 480 * 270 * 3);
        }
    }
}

// Probe a real hardware session, not the list of encoders compiled into FFmpeg.
pub fn available(backend: Backend, codec: Codec, mbps: Option<u32>) -> bool {
    use std::time::Duration;
    let Ok(mut child) = ff()
        .args([
            "-f",
            "lavfi",
            "-i",
            "color=size=640x360:rate=30",
            "-abort_on",
            "empty_output",
            "-frames:v",
            "2",
            "-pix_fmt",
            "nv12",
        ])
        .args(backend.args(codec, 21, mbps, true))
        .args([
            "-g",
            "30",
            "-force_key_frames",
            "expr:gte(t,n_forced*1)",
            "-f",
            codec.format(),
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return s.success(),
            Ok(None) if start.elapsed() < Duration::from_secs(5) => {
                thread::sleep(Duration::from_millis(40))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[test]
#[ignore = "Probe the three hardware encoders on an AV1-capable NVIDIA GPU"]
fn all_encoders() {
    for codec in Codec::ALL {
        assert!(available(Backend::Nvenc, codec, None), "{codec:?}");
    }
}

#[test]
fn ivf_rejects_broken_groups() {
    let mut bytes = Vec::from(*b"DKIF\0\0\x20\0AV01");
    bytes.resize(32, 0);
    bytes[16] = 2;
    bytes[20] = 1;
    let ring = Mutex::new(Ring::default());
    ring.lock().unwrap().codec = Codec::Av1;
    for pts in [0u64, 1, 2, 3, 4, 6] {
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(pts.to_le_bytes());
        bytes.push(42);
    }
    assert!(drain_ivf(&mut bytes.as_slice(), &ring, 2).is_err());
    let clip = ring.lock().unwrap().snapshot();
    assert_eq!(clip.0.len(), 2);
    let mut all = Vec::new();
    clip.write(&mut all).unwrap();
    assert_eq!(all, bytes[..32 + 4 * 13]);
    let mut tail = Vec::new();
    clip.last(1).write(&mut tail).unwrap();
    assert_eq!(tail[..32], bytes[..32]);
    assert_eq!(tail[32..], bytes[58..84]);
    bytes[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(drain_ivf(&mut bytes.as_slice(), &ring, 2).is_err());
    assert_eq!(ring.lock().unwrap().stats().0, 2);
}

#[test]
fn mixed_aspect_and_fps() {
    let result = ff()
        .args([
            "-f",
            "lavfi",
            "-i",
            "color=red:s=180x320:r=30:d=1",
            "-f",
            "lavfi",
            "-i",
            "color=blue:s=420x180:r=60:d=1",
            "-filter_complex",
            &panorama(320, 180, 60, 1, [(); 2].map(|_| Clip::default().clock())),
            "-map",
            "[wide]",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout.len(), 640 * 180 * 3 * 60);
    for frame in result.stdout.as_chunks::<{ 640 * 180 * 3 }>().0 {
        let pixel = |x: usize, y: usize| {
            let p = (y * 640 + x) * 3;
            &frame[p..p + 3]
        };
        assert_eq!(pixel(80, 90), [0; 3]);
        assert!(pixel(160, 90)[0] > 240);
        assert_eq!(pixel(480, 4), [0; 3]);
        assert!(pixel(480, 90)[2] > 240);
    }
}

#[test]
#[ignore = "Inspect FFmpeg hardware runtime support for all vendors, no desktop"]
fn encoder_matrix() {
    let devices = crate::encoder::adapters();
    println!("DXGI: {devices:?}");
    for b in Backend::ALL {
        for codec in Codec::ALL {
            let quality = available(b, codec, None);
            let rate = available(b, codec, Some(12));
            println!("{b:?} {codec:?}: quality={quality}, CBR={rate}");
        }
    }
}
#[test]
#[ignore = "One live DXGI stream via NV12 in RAM, no audio or file"]
fn nv12_bridge() {
    let mut route = crate::encoder::for_adapter(None, 0)[0];
    route.download = true;
    let rec = Recorder::routed(
        Source::Desktop {
            adapter: 0,
            output: 0,
        },
        30,
        21,
        Some(12),
        Codec::H264,
        route,
    )
    .unwrap();
    thread::sleep(std::time::Duration::from_millis(3300));
    let clip = rec.clip();
    assert!(clip.0.len() >= 2, "{}", rec.error.lock().unwrap());
    assert_eq!(preview(clip.last(1)).unwrap().len(), 480 * 270 * 3);
}
