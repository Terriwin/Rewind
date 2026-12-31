use crate::buffer::*;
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
        .filter(|p| p.is_file())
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
        if let Some((key, value)) = line.split_once('=') {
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
        } else if !line.is_empty() {
            diagnostic = Some(line);
        }
    }
    if let Some(line) = diagnostic {
        *fault.lock().unwrap() = line;
    }
}
pub struct Recorder {
    pub stats: Arc<Mutex<Stats>>,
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
        Self::with_rate(index, fps, qp, synthetic, None)
    }
    pub fn with_rate(
        index: usize,
        fps: u32,
        qp: u32,
        synthetic: bool,
        mbps: Option<u32>,
    ) -> Result<Self, String> {
        let input = if synthetic {
            format!("testsrc2=size=480x270:rate={fps}")
        } else {
            format!("ddagrab=output_idx={index}:framerate={fps}")
        };
        let mut c = ff();
        if synthetic {
            c.arg("-re");
        }
        c.args([
            "-nostats",
            "-stats_period",
            "1",
            "-progress",
            "pipe:2",
            "-f",
            "lavfi",
            "-i",
            &input,
            "-an",
            "-c:v",
            if synthetic { "libx264" } else { "h264_nvenc" },
        ]);
        if synthetic {
            c.args(["-preset", "ultrafast", "-sc_threshold", "0"]);
        } else {
            c.args(["-preset", "p4", "-tune", "ll", "-no-scenecut", "1"]);
            if let Some(rate) = mbps {
                let b = format!("{rate}M");
                c.args(["-rc", "cbr", "-b:v", &b, "-maxrate", &b, "-bufsize", &b]);
            } else {
                c.args(["-rc", "constqp", "-qp", &qp.to_string()]);
            }
        }
        let mut child = c
            .args([
                "-r",
                &fps.to_string(),
                "-fps_mode",
                "cfr",
                "-bf",
                "0",
                "-g",
                &fps.to_string(),
                "-forced-idr",
                "1",
                "-force_key_frames",
                "expr:gte(t,n_forced*1)",
                "-f",
                "mpegts",
                "-pat_period",
                "3600",
                "-sdt_period",
                "3600",
                "-muxdelay",
                "0",
                "-flush_packets",
                "1",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut stream = BufReader::with_capacity(TS * 256, child.stdout.take().unwrap());
        let stderr = child.stderr.take().unwrap();
        let ring = Arc::new(Mutex::new(Ring::default()));
        let shared = ring.clone();
        let error = Arc::new(Mutex::new(String::new()));
        let fault = error.clone();
        let stats = Arc::new(Mutex::new(Stats::default()));
        let feed = stats.clone();
        let progress_reader = thread::spawn(move || progress(stderr, feed, fault));
        let fault = error.clone();
        let reader = thread::spawn(move || {
            if let Err(e) = drain_transport(&mut stream, &shared) {
                *fault.lock().unwrap() = e.to_string();
            }
            let mut e = fault.lock().unwrap();
            if e.is_empty() {
                *e = "Capture ended".into()
            }
        });
        Ok(Self {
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
pub fn convert(clip: Clip, args: &[&str]) -> Result<Vec<u8>, String> {
    if clip.0.is_empty() {
        return Err("Empty buffer".into());
    }
    let mut child = ff()
        .args(["-f", "mpegts", "-i", "pipe:0"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let input = child.stdin.take().unwrap();
    let writer = thread::spawn(move || clip.write(input));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let result = writer.join().unwrap();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    if args.contains(&"copy") {
        result.map_err(|e| e.to_string())?
    }
    Ok(out.stdout)
}
pub fn export(clip: Clip, path: &str) -> Result<(), String> {
    convert(clip, &["-map", "0:v:0", "-c:v", "copy", "-n", path]).map(|_| ())
}
pub fn preview(clip: Clip) -> Result<Vec<u8>, String> {
    convert(
        clip,
        &[
            "-frames:v",
            "1",
            "-vf",
            "scale=480:270",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ],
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
    let r = Recorder::with_rate(0, 60, 21, false, Some(12)).unwrap();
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
