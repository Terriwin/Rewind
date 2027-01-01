//! Feed just the selected PCM interval into FFmpeg over local Windows pipes.
// No temporary audio files. Single-screen cuts copy the video and encode at most its
// first second again.
use crate::{
    audio::{Packet, Snapshot},
    buffer::{Clip, Codec, Segment},
    capture,
};
use std::{
    fs::File,
    io::{self, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, RawHandle},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(
        name: *const u16,
        access: u32,
        mode: u32,
        instances: u32,
        outsize: u32,
        insize: u32,
        timeout: u32,
        security: *const std::ffi::c_void,
    ) -> RawHandle;
    fn ConnectNamedPipe(handle: RawHandle, overlap: *mut std::ffi::c_void) -> i32;
    fn FlushFileBuffers(handle: RawHandle) -> i32;
}
pub(crate) struct Pipe {
    pub path: String,
    handle: File,
}
impl Pipe {
    pub fn open() -> io::Result<Self> {
        let path = format!(
            r"\\.\pipe\rewind-{}",
            std::hash::RandomState::new().hash_one(std::process::id())
        );
        use std::hash::BuildHasher;
        let wide: Vec<_> = path.encode_utf16().chain([0]).collect();
        // PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE, reject remote clients, non-blocking.
        let h = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                0x80002,
                0x9,
                1,
                262144,
                0,
                0,
                std::ptr::null(),
            )
        };
        if h as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            path,
            handle: unsafe { File::from_raw_handle(h) },
        })
    }
    fn connect(&self, stop: &AtomicBool) -> io::Result<()> {
        while !stop.load(Ordering::Acquire) {
            if unsafe { ConnectNamedPipe(self.handle.as_raw_handle(), std::ptr::null_mut()) } != 0 {
                break;
            }
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(535) => break,
                Some(536) => thread::sleep(Duration::from_millis(2)),
                _ => return Err(e),
            }
        }
        Ok(())
    }
    pub fn video(mut self, stop: Arc<AtomicBool>, clip: Clip) -> io::Result<()> {
        self.connect(&stop)?;
        for bytes in clip.chunks() {
            for block in bytes.chunks(32768) {
                let mut remaining = block;
                while !remaining.is_empty() {
                    if stop.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    match self.handle.write(remaining)? {
                        0 => thread::sleep(Duration::from_millis(1)),
                        n => remaining = &remaining[n..],
                    }
                }
            }
        }
        unsafe {
            FlushFileBuffers(self.handle.as_raw_handle());
        }
        Ok(())
    }
    fn write_pcm(&mut self, stop: &AtomicBool, samples: &[i16]) -> io::Result<()> {
        // i16 is little endian on supported Windows targets.
        let mut bytes =
            unsafe { std::slice::from_raw_parts(samples.as_ptr().cast::<u8>(), samples.len() * 2) };
        while !bytes.is_empty() {
            if stop.load(Ordering::Acquire) {
                return Err(io::Error::other("Audio input closed early"));
            }
            match self.handle.write(&bytes[..bytes.len().min(32768)])? {
                0 => thread::sleep(Duration::from_millis(2)),
                n => bytes = &bytes[n..],
            }
        }
        Ok(())
    }
    fn feed(mut self, stop: &AtomicBool, mut fill: Fill) -> io::Result<()> {
        self.connect(stop)?;
        let mut samples = vec![0i16; 96000];
        loop {
            samples.fill(0);
            if !fill(&mut samples) {
                break;
            }
            self.write_pcm(stop, &samples)?;
        }
        if unsafe { FlushFileBuffers(self.handle.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    fn send(
        mut self,
        stop: Arc<AtomicBool>,
        mut packets: Vec<Packet>,
        start: Instant,
        tenths: usize,
    ) -> io::Result<()> {
        self.connect(&stop)?;
        packets.sort_by_key(|p| p.at);
        let mut samples = vec![0i16; 96000];
        let mut head = 0;
        for second in 0..tenths.div_ceil(10) {
            samples.truncate((tenths - second * 10).min(10) * 9600);
            let from = start + Duration::from_secs(second as u64);
            let to = from + Duration::from_secs(1);
            samples.fill(0);
            while head < packets.len()
                && packets[head].at
                    + Duration::from_secs_f64(packets[head].samples.len() as f64 / 96000.)
                    <= from
            {
                head += 1
            }
            for p in packets[head..].iter().take_while(|p| p.at < to) {
                place(&mut samples, p, from);
            }
            self.write_pcm(&stop, &samples)?;
        }
        if unsafe { FlushFileBuffers(self.handle.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
pub fn place(out: &mut [i16], p: &Packet, from: Instant) {
    let offset = if p.at >= from {
        p.at.duration_since(from).as_secs_f64()
    } else {
        -from.duration_since(p.at).as_secs_f64()
    };
    let i = (offset * 48000.).round() as isize * 2;
    let src = (-i).max(0) as usize;
    let dst = i.max(0) as usize;
    if let Some(output) = out.get_mut(dst..) {
        p.samples.mix(output, src);
    }
}
#[derive(Default, Clone)]
pub struct Edit {
    pub right: Option<Clip>,
    // Tenths of a second trimmed from the outer keyframe-aligned edges.
    pub leading: usize,
    pub trailing: usize,
    pub fps: u32,
    pub qp: u32,
    /// Constant bitrate of the capture, so that a new first second matches the rest.
    pub mbps: Option<u32>,
}
#[derive(Clone)]
enum Video {
    /// Starts with the first second encoded again. The rest is copied.
    Copy(Clip),
    Encode {
        gpu: bool,
    },
}
pub fn export(
    clip: Clip,
    path: &str,
    tracks: &Snapshot,
    mix: bool,
    stems: bool,
    edit: Edit,
) -> Result<(), String> {
    encode(clip, Some(path), tracks, mix, stems, edit).map(|_| ())
}
pub(crate) fn encode(
    clip: Clip,
    path: Option<&str>,
    tracks: &Snapshot,
    mix: bool,
    stems: bool,
    edit: Edit,
) -> Result<Vec<u8>, String> {
    if edit.right.is_none() && edit.leading + edit.trailing > 0 {
        match opening(&clip, &edit).and_then(|video| {
            let way = Video::Copy(video);
            attempt(clip.clone(), path, tracks, mix, stems, edit.clone(), way)
        }) {
            Ok(bytes) => return Ok(bytes),
            Err(_error) => {
                #[cfg(test)]
                eprintln!("Full export fallback: {_error}");
                crate::journal::write("fast cut unavailable, encoding the whole part");
                if let Some(path) = path {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
    let nvidia = |c: &Clip| c.backend() == crate::encoder::Backend::Nvenc;
    let reencodes = edit.right.is_some() || edit.leading + edit.trailing > 0;
    if reencodes && nvidia(&clip) && edit.right.as_ref().is_none_or(nvidia) {
        let way = Video::Encode { gpu: true };
        match attempt(clip.clone(), path, tracks, mix, stems, edit.clone(), way) {
            Ok(bytes) => return Ok(bytes),
            Err(_error) => {
                #[cfg(test)]
                eprintln!("CPU export fallback: {_error}");
                crate::journal::write("GPU decode unavailable for export, using CPU");
                if let Some(path) = path {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
    let way = Video::Encode { gpu: false };
    attempt(clip, path, tracks, mix, stems, edit, way)
}
/// The clip without its `leading` tenths. Only the first second is encoded again, with the
/// options of the capture. An error means the result could not be joined to the rest.
fn opening(clip: &Clip, edit: &Edit) -> Result<Clip, String> {
    let fps = clip.fps() as usize;
    if fps == 0 || !fps.is_multiple_of(10) || clip.0.iter().any(|s| s.frames() != fps) {
        return Err("Uneven seconds".into());
    }
    if edit.leading == 0 {
        return Ok(clip.clone());
    }
    let (codec, old) = (clip.codec(), clip.0.first().ok_or("Empty clip")?);
    let skip = edit.leading * fps / 10;
    let rate = fps.to_string();
    let mut args = vec![
        "-vf".into(),
        format!("trim=start_frame={skip},setpts=PTS-STARTPTS"),
        "-pix_fmt".into(),
        "nv12".into(),
    ];
    args.extend(clip.backend().args(codec, edit.qp, edit.mbps, true));
    args.extend(
        [
            "-r",
            &rate,
            "-fps_mode",
            "cfr",
            "-g",
            &rate,
            "-f",
            codec.format(),
        ]
        .map(String::from),
    );
    if codec != Codec::Av1 {
        args.extend(["-muxdelay", "0"].map(String::from));
    }
    args.push("pipe:1".into());
    let data = capture::convert(
        clip.range(0, 1),
        &[],
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let new = Segment {
        data: data.into(),
        ..old.clone()
    };
    if new.frames() != fps - skip {
        return Err("Unexpected first second".into());
    }
    // One MP4 track has one decoder configuration, so both parts must share it.
    if clip.0.len() > 1 {
        let [a, b] = thread::scope(|s| {
            [&new, &clip.0[1]]
                .map(|part| s.spawn(|| configuration(part)))
                .map(|t| t.join().unwrap())
        });
        if a? != b? {
            return Err("Different encoder configuration".into());
        }
    }
    let mut result = clip.clone();
    result.0[0] = new;
    Ok(result)
}
/// Parameter sets of a second of video, or its AV1 sequence header.
fn configuration(segment: &Segment) -> Result<Vec<u8>, String> {
    let (units, format) = match segment.codec {
        Codec::H264 => ("7-8", "h264"),
        Codec::Hevc => ("32-34", "hevc"),
        Codec::Av1 => ("1", "obu"),
    };
    let filter = format!("filter_units=pass_types={units}");
    let args = [
        "-frames:v",
        "1",
        "-c:v",
        "copy",
        "-bsf:v",
        &filter,
        "-f",
        format,
        "pipe:1",
    ];
    let bytes = capture::convert(Clip(vec![segment.clone()]), &[], &args)?;
    if bytes.is_empty() {
        return Err("Missing encoder configuration".into());
    }
    Ok(bytes)
}
fn pcm_input(pipe: &Pipe) -> [String; 12] {
    [
        "-f",
        "s16le",
        "-ar",
        "48000",
        "-ac",
        "2",
        "-probesize",
        "32",
        "-analyzeduration",
        "1",
        "-i",
        &pipe.path,
    ]
    .map(String::from)
}
fn title(name: &str) -> String {
    match name {
        crate::audio::MIC_NAME => crate::language::tr("Микрофон", "Microphone"),
        crate::audio::SYSTEM_NAME => crate::language::tr("Системный звук", "System audio"),
        other => other,
    }
    .to_owned()
}
/// Encoding, mixing and names of `count` audio inputs that follow the video input.
fn sound(count: usize, mut labels: Vec<String>, mix: bool, stems: bool) -> Vec<String> {
    let mut args: Vec<String> = vec![];
    if count > 0 {
        args.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from));
    }
    if mix {
        let inputs = (1..=count)
            .map(|i| format!("[{i}:a:0]"))
            .collect::<String>();
        args.extend([
            "-filter_complex".into(),
            format!(
                "{inputs}amix=inputs={count}:normalize=0,alimiter=limit=0.95:level=0:latency=1[mix]"
            ),
            "-map".into(),
            "[mix]".into(),
        ]);
    }
    if stems {
        for i in 1..=count {
            args.extend(["-map".into(), format!("{i}:a:0")]);
        }
    } else {
        labels.clear()
    }
    if mix {
        labels.insert(0, crate::language::tr("Общий микс", "Full mix").into());
    }
    for (i, name) in labels.iter().enumerate() {
        args.extend([
            format!("-metadata:s:a:{i}"),
            format!("handler_name={name}"),
            format!("-metadata:s:a:{i}"),
            format!("title={name}"),
            format!("-disposition:a:{i}"),
            if i == 0 { "default" } else { "0" }.into(),
        ]);
    }
    args
}
/// Writes one second of a source, false after the last one.
pub type Fill = Box<dyn FnMut(&mut [i16]) -> bool + Send>;
/// Assemble a recorded stream on disk with its sound. Video is never re-encoded.
pub fn join(
    video: &std::path::Path,
    codec: Codec,
    // Set when the stream was interrupted and its timestamps start over.
    restamp: Option<u32>,
    sources: Vec<(String, Fill)>,
    mix: bool,
    stems: bool,
    path: &str,
) -> Result<(), String> {
    let mut args: Vec<String> = vec!["-f".into(), codec.format().into(), "-i".into()];
    args.push(video.to_str().ok_or("Unsupported recording path")?.into());
    let mut labels = vec![];
    let mut pipes = vec![];
    for (name, fill) in sources {
        let pipe = Pipe::open().map_err(|e| e.to_string())?;
        args.extend(pcm_input(&pipe));
        labels.push(title(&name));
        pipes.push((pipe, fill));
    }
    args.extend(["-map", "0:v:0", "-c:v", "copy"].map(String::from));
    if let Some(fps) = restamp {
        args.extend(["-bsf:v".into(), format!("setts=ts=N/({fps}*TB_OUT)")]);
    }
    if codec == Codec::Hevc {
        args.extend(["-tag:v", "hvc1"].map(String::from));
    }
    if !pipes.is_empty() {
        args.extend(sound(pipes.len(), labels, mix, stems));
    }
    args.extend(["-n".into(), path.into()]);
    let stop = Arc::new(AtomicBool::new(false));
    let feeders: Vec<_> = pipes
        .into_iter()
        .map(|(pipe, fill)| {
            let token = stop.clone();
            thread::spawn(move || pipe.feed(&token, fill))
        })
        .collect();
    let result = capture::background(&args);
    stop.store(true, Ordering::Release);
    let mut fed = Ok(());
    for f in feeders {
        if let Err(e) = f.join().map_err(|_| "Pipe worker failed")? {
            fed = Err(e.to_string());
        }
    }
    result.and(fed)
}
fn attempt(
    clip: Clip,
    path: Option<&str>,
    tracks: &Snapshot,
    mut mix: bool,
    mut stems: bool,
    edit: Edit,
    way: Video,
) -> Result<Vec<u8>, String> {
    let gpu = matches!(way, Video::Encode { gpu: true });
    let secs = clip.0.len();
    let tenths = secs * 10 - edit.leading - edit.trailing;
    let start = clip.0.first().ok_or("Empty clip")?.end - Duration::from_secs(1);
    let end = start + Duration::from_secs(secs as u64);
    let selected: Vec<_> = tracks
        .iter()
        .filter_map(|(name, data)| {
            let frames: Vec<_> = clip
                .retime(data)
                .into_iter()
                .filter(|p| {
                    p.at < end
                        && p.at + Duration::from_secs_f64(p.samples.len() as f64 / 96000.) > start
                })
                .collect();
            // A track nobody can hear is left out of the file.
            let part = |tenths: usize| Duration::from_millis(tenths as u64 * 100);
            crate::audio::audible(
                &frames,
                start + part(edit.leading),
                end - part(edit.trailing),
            )
            .then_some((name, frames))
        })
        .collect();
    let precise = edit.leading + edit.trailing > 0;
    let wide = edit.right.is_some();
    if selected.is_empty() {
        mix = false;
        stems = false;
    }
    if !mix && !stems && !wide && !precise {
        return capture::export(clip, path.ok_or("Missing output")?).map(|_| Vec::new());
    }
    let selected = if mix || stems { selected } else { Vec::new() };
    let mut pipes = vec![];
    let mut args = vec![];
    let mut labels = vec![];
    for (name, data) in selected {
        let pipe = Pipe::open().map_err(|e| e.to_string())?;
        args.extend(pcm_input(&pipe));
        labels.push(title(name));
        pipes.push((pipe, data));
    }
    let count = pipes.len();
    let mut video = None;
    let mut input: &[&str] = if gpu { &["-hwaccel", "cuda"] } else { &[] };
    if let Some(right) = edit.right {
        let pipe = Pipe::open().map_err(|e| e.to_string())?;
        args.extend(input.iter().map(|s| s.to_string()));
        args.extend(["-f", right.codec().format(), "-i", &pipe.path].map(String::from));
        let clocks = [clip.clock(), right.clock()];
        video = Some((pipe, right));
        let fps = edit.fps;
        let filter = capture::panorama(1920, 1080, fps, count + 1, clocks);
        args.extend([
            "-filter_complex".into(),
            filter,
            "-map".into(),
            "[wide]".into(),
        ]);
    } else {
        args.extend(["-map".into(), "0:v:0".into()]);
    }
    if let Video::Copy(_) = way {
        let fps = clip.fps();
        args.extend(
            [
                "-c:v",
                "copy",
                "-bsf:v",
                &format!("setts=ts=N/({fps}*TB_OUT)"),
                "-frames:v",
                &(tenths * fps as usize / 10).to_string(),
            ]
            .map(String::from),
        );
    } else if wide || precise {
        let mut options = clip.backend().args(clip.codec(), edit.qp, None, false);
        if gpu && !wide {
            // Decoded frames stay in video memory, which only accepts its own format.
            input = &["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"];
            let at = options.iter().position(|a| a == "-pix_fmt").unwrap();
            options.drain(at..at + 2);
        }
        args.extend(options);
        if !wide && clip.joined() {
            args.extend(["-vf".into(), clip.clock()]);
        }
        if precise {
            args.extend([
                "-ss".into(),
                format!("{:.1}", edit.leading as f64 / 10.),
                "-t".into(),
                format!("{:.1}", tenths as f64 / 10.),
            ]);
        }
    } else {
        args.extend(["-c:v".into(), "copy".into()]);
        if let Some(filter) = capture::stamps(&clip) {
            args.extend(["-bsf:v".into(), filter]);
        }
    }
    if clip.codec() == Codec::Hevc {
        args.extend(["-tag:v".into(), "hvc1".into()]);
    }
    args.extend(sound(count, labels, mix, stems));
    if let Some(path) = path {
        args.extend(["-n".into(), path.into()]);
    } else {
        args.extend(
            [
                "-f",
                "mp4",
                "-movflags",
                "frag_keyframe+empty_moov",
                "pipe:1",
            ]
            .map(String::from),
        );
    }
    // A copied video already begins at the cut, so its sound has to as well.
    let (clip, from, length) = match way {
        Video::Copy(video) => {
            let skip = Duration::from_millis(edit.leading as u64 * 100);
            (video, start + skip, tenths)
        }
        Video::Encode { .. } => (clip, start, secs * 10),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let mut writers: Vec<_> = pipes
        .into_iter()
        .map(|(p, d)| {
            let token = stop.clone();
            thread::spawn(move || p.send(token, d, from, length))
        })
        .collect();
    if let Some((pipe, right)) = video {
        let token = stop.clone();
        writers.push(thread::spawn(move || pipe.video(token, right)));
    }
    let result = capture::convert(
        clip,
        input,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    stop.store(true, Ordering::Release);
    let mut audio_result = Ok(());
    for w in writers {
        if let Err(e) = w.join().map_err(|_| "Pipe worker failed")?
            && !(precise && matches!(e.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::Other))
        {
            audio_result = Err(e.to_string())
        }
    }
    let bytes = result?;
    audio_result?;
    Ok(bytes)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Live DXGI and WASAPI integration. Decoded only in RAM."]
    fn live_mux() {
        let audio = crate::audio::Engine::start(Default::default());
        let rec = capture::Recorder::start(0, 60, 21, false).unwrap();
        thread::sleep(Duration::from_millis(4400));
        let clip = rec.clip().last(3);
        assert_eq!(clip.0.len(), 3);
        let tracks = audio.snapshot();
        drop(rec);
        drop(audio);
        assert!(!tracks.is_empty(), "No audible source to test");
        let bytes = encode(clip, None, &tracks, true, true, Edit::default()).unwrap();
        let mut probe = capture::probe()
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,nb_read_packets",
                "-count_packets",
                "-of",
                "csv=p=0",
                "pipe:0",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = probe.stdin.take().unwrap();
        let send = thread::spawn(move || {
            let _ = input.write_all(&bytes);
        });
        let out = probe.wait_with_output().unwrap();
        send.join().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        println!("{text}");
        assert!(text.contains("h264,180"));
        for line in text.lines().filter(|l| l.starts_with("aac,")) {
            let packets = line.split_once(',').unwrap().1.parse::<usize>().unwrap();
            assert!((140..=143).contains(&packets));
        }
        assert!(text.matches("aac").count() >= 2);
    }
    #[test]
    fn trim_stereo() {
        let from = Instant::now();
        let p = Packet {
            at: from - Duration::from_nanos(20833),
            samples: vec![1, 2, 3, 4, 5, 6].into(),
        };
        let mut buf = [0; 6];
        place(&mut buf, &p, from);
        assert_eq!(buf, [3, 4, 5, 6, 0, 0]);
    }
    #[test]
    fn multi_track() {
        let r = capture::Recorder::start(0, 30, 21, true).unwrap();
        thread::sleep(Duration::from_millis(3650));
        let clip = r.clip().last(2);
        drop(r);
        assert_eq!(clip.0.len(), 2);
        let mut tracks = Snapshot::new();
        for (name, freq) in [("Game", 440.), ("Discord", 770.)] {
            let samples = (0..192000)
                .map(|n| {
                    (((n / 2) as f64 * freq * std::f64::consts::TAU / 48000.).sin() * 4000.) as i16
                })
                .collect::<Vec<_>>();
            tracks.insert(
                name.into(),
                vec![Packet {
                    at: clip.0[0].end - Duration::from_secs(1),
                    samples: samples.into(),
                }],
            );
        }
        let path = format!("target/mux-{}.mp4", std::process::id());
        export(clip.clone(), &path, &tracks, true, true, Edit::default()).unwrap();
        let out = capture::probe()
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,duration:stream_tags=handler_name",
                "-of",
                "csv=p=0",
                &path,
            ])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        println!("{text}");
        assert_eq!(text.matches("aac").count(), 3);
        assert!(text.contains("Discord") && text.contains("Game") && text.contains("Общий микс"));
        for (i, f) in [(1, 770.), (2, 440.)] {
            let out = capture::ff()
                .args([
                    "-i",
                    &path,
                    "-map",
                    &format!("0:a:{i}"),
                    "-ac",
                    "1",
                    "-f",
                    "s16le",
                    "pipe:1",
                ])
                .output()
                .unwrap();
            let samples = out
                .stdout
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect::<Vec<_>>();
            assert!((95000..98000).contains(&samples.len()));
            let crosses = samples.windows(2).filter(|s| s[0] <= 0 && s[1] > 0).count() as f64;
            assert!((crosses / 2. - f).abs() < 10., "{crosses}");
        }
        std::fs::remove_file(&path).unwrap();
        tracks.remove("Discord");
        // An open but silent source, and one heard only outside of the clip.
        let first = clip.0[0].end - Duration::from_secs(1);
        for (name, at, level) in [
            ("Muted", first, 3),
            ("Later", clip.0[1].end + Duration::from_secs(1), 9000),
        ] {
            tracks.insert(
                name.into(),
                vec![Packet {
                    at,
                    samples: vec![level; 96000].into(),
                }],
            );
        }
        for (mix, stems, labels) in [
            (true, false, "Общий микс"),
            (false, true, "Game"),
            (false, false, ""),
        ] {
            let path = format!("target/mux-{}-{mix}-{stems}.mp4", std::process::id());
            export(clip.clone(), &path, &tracks, mix, stems, Edit::default()).unwrap();
            let out = capture::probe()
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a",
                    "-show_entries",
                    "stream_tags=handler_name",
                    "-of",
                    "csv=p=0",
                    &path,
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{path} {:?}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), labels);
            std::fs::remove_file(&path).unwrap();
        }
    }
}
#[test]
#[ignore = "Uses NVENC to verify a 32:9 cut on synthetic inputs"]
fn panorama() {
    let rec = capture::Recorder::start(0, 30, 21, true).unwrap();
    thread::sleep(Duration::from_millis(3650));
    let clip = rec.clip().last(3);
    drop(rec);
    assert_eq!(clip.0.len(), 3);
    let path = format!("target/wide-{}.mp4", std::process::id());
    let mut audio = Snapshot::new();
    audio.insert(
        "Voice".into(),
        vec![Packet {
            at: clip.0[0].end - Duration::from_secs(1),
            samples: vec![50; 288000].into(),
        }],
    );
    for wide in [true, false] {
        export(
            clip.clone(),
            &path,
            &audio,
            true,
            true,
            Edit {
                right: wide.then(|| clip.clone()),
                leading: 3,
                trailing: 8,
                fps: 30,
                qp: 21,
                ..Default::default()
            },
        )
        .unwrap();
        let out = capture::probe()
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,width,height,duration,nb_frames",
                "-of",
                "csv=p=0",
                &path,
            ])
            .output()
            .unwrap();
        let info = String::from_utf8_lossy(&out.stdout);
        println!("{info}");
        assert!(info.contains(if wide {
            "3840,1080,1.900000,57"
        } else {
            "480,270,1.900000,57"
        }));
        assert_eq!(info.matches("aac,1.900000").count(), 2);
        std::fs::remove_file(&path).unwrap();
    }
}
#[test]
#[ignore = "Read both displays and WASAPI, inspect one fragmented MP4 in memory"]
fn live_panorama() {
    let [l, r] = crate::display::detect().order;
    let sound = crate::audio::Engine::start(Default::default());
    let left = capture::Recorder::start(l, 60, 21, false).unwrap();
    let right = capture::Recorder::start(r, 60, 21, false).unwrap();
    thread::sleep(Duration::from_millis(4400));
    let (mut a, mut b) = (left.clip(), right.clip());
    let cut = a.0.last().unwrap().end.min(b.0.last().unwrap().end);
    a.align(cut);
    b.align(cut);
    assert!(a.0.len() >= 3 && b.0.len() >= 3);
    let tracks = sound.snapshot();
    let bytes = encode(
        a.last(3),
        None,
        &tracks,
        true,
        true,
        Edit {
            right: Some(b.last(3)),
            leading: 3,
            trailing: 4,
            fps: 60,
            qp: 21,
            ..Default::default()
        },
    )
    .unwrap();
    drop((left, right, sound));
    let mut probe = capture::probe()
        .args([
            "-v",
            "error",
            "-count_packets",
            "-show_entries",
            "stream=codec_name,width,height,nb_read_packets",
            "-of",
            "csv=p=0",
            "pipe:0",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = probe.stdin.take().unwrap();
    let send = thread::spawn(move || {
        let _ = input.write_all(&bytes);
    });
    let out = probe.wait_with_output().unwrap();
    send.join().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    println!("{text}");
    assert!(text.contains("h264,3840,1080,138"));
    assert!(text.matches("aac").count() >= 2);
}

#[test]
#[ignore = "Uses NVENC to verify a 32:9 cut on synthetic inputs"]
fn nvenc_formats() {
    for (codec, name) in [(Codec::Hevc, "hevc"), (Codec::Av1, "av1")] {
        let rec = capture::Recorder::with_rate(0, 30, 21, true, None, codec).unwrap();
        thread::sleep(Duration::from_millis(4920));
        let clip = rec.clip().last(3);
        drop(rec);
        assert_eq!(clip.0.len(), 3, "{codec:?}");
        for i in 0..3 {
            assert_eq!(
                capture::preview(clip.range(i, i + 1)).unwrap().len(),
                480 * 270 * 3
            );
        }
        let path = format!("target/wide-{}.mp4", std::process::id());
        let mut audio = Snapshot::new();
        audio.insert(
            "Voice".into(),
            vec![Packet {
                at: clip.0[0].end - Duration::from_secs(1),
                samples: vec![50; 288000].into(),
            }],
        );
        for (wide, trim) in [(false, false), (true, true), (false, true)] {
            export(
                clip.clone(),
                &path,
                &audio,
                true,
                true,
                Edit {
                    right: wide.then(|| clip.clone()),
                    leading: if trim { 3 } else { 0 },
                    trailing: if trim { 8 } else { 0 },
                    fps: 30,
                    qp: 21,
                    ..Default::default()
                },
            )
            .unwrap();
            let out = capture::probe()
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_name,width,height,duration,nb_frames",
                    "-of",
                    "csv=p=0",
                    &path,
                ])
                .output()
                .unwrap();
            let info = String::from_utf8_lossy(&out.stdout);
            println!("{info}");
            assert!(info.starts_with(name));
            if !trim {
                assert!(info.contains("480,270,3.000000,90"));
            } else {
                assert!(info.contains(if wide {
                    "3840,1080,1.900000,57"
                } else {
                    "480,270,1.900000,57"
                }));
                assert_eq!(info.matches("aac,1.900000").count(), 2);
            }
            assert!(
                capture::ff()
                    .args(["-xerror", "-i", &path, "-f", "null", "-"])
                    .status()
                    .unwrap()
                    .success()
            );
            std::fs::remove_file(&path).unwrap();
        }
    }
}

#[test]
#[ignore = "Generate three synthetic MP4 fixtures under target for manual NLE checks"]
fn premiere_samples() {
    for codec in Codec::ALL {
        let rec = capture::Recorder::with_rate(0, 30, 21, true, None, codec).unwrap();
        thread::sleep(Duration::from_millis(5750));
        let clip = rec.clip().last(4);
        drop(rec);
        assert_eq!(clip.0.len(), 4);
        let mut audio = Snapshot::new();
        // Alternate soft, independently identifiable notes on the two stems.
        for (index, hz) in [330., 660.].into_iter().enumerate() {
            let samples: Vec<i16> = (0..144000)
                .flat_map(|i| {
                    let t = i as f64 / 48000.;
                    let phase = (2. * t).fract();
                    let sample = if i / 24000 % 2 == index {
                        (2400.
                            * (std::f64::consts::TAU * hz * t).sin()
                            * (std::f64::consts::PI * phase).sin()) as i16
                    } else {
                        0
                    };
                    [sample, sample]
                })
                .collect();
            audio.insert(
                format!("Tone {hz} Hz"),
                vec![Packet {
                    at: clip.0[0].end - Duration::from_secs(1),
                    samples: samples.into(),
                }],
            );
        }
        let path = format!(
            "target/Rewind-09-{}-{}.mp4",
            std::process::id(),
            codec.label()
        );
        println!("{path}");
        export(
            clip.range(0, 3),
            &path,
            &audio,
            true,
            true,
            Edit {
                right: Some(clip.range(1, 4)),
                fps: 30,
                qp: 21,
                ..Default::default()
            },
        )
        .unwrap();
        let out = capture::probe()
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,codec_tag_string,width,height,duration,nb_frames",
                "-of",
                "csv=p=0",
                &path,
            ])
            .output()
            .unwrap();
        let info = String::from_utf8_lossy(&out.stdout);
        println!("{info}");
        assert!(info.contains("3840,1080,3.000000,90"));
        assert_eq!(info.matches("aac,mp4a,3.000000").count(), 3);
        assert!(
            capture::ff()
                .args(["-xerror", "-i", &path, "-map", "0", "-f", "null", "-"])
                .status()
                .unwrap()
                .success()
        );
    }
}

#[cfg(test)]
fn interrupted(codec: Codec) {
    use std::process::Command;
    let start = || capture::Recorder::with_rate(0, 30, 21, true, None, codec).unwrap();
    let first = start();
    thread::sleep(Duration::from_millis(4300));
    let ring = first.ring.clone();
    drop(first);
    thread::sleep(Duration::from_millis(1500));
    let second = start();
    assert!(second.ring.lock().unwrap().resume(&ring.lock().unwrap()));
    thread::sleep(Duration::from_millis(4300));
    let all = second.clip();
    drop(second);
    let cut = all.0.iter().position(|s| s.run == 1).unwrap();
    assert!(cut >= 2 && all.0.len() >= cut + 2, "{codec:?}");
    let clip = all.range(cut - 2, cut + 2);
    assert!(clip.joined());
    // A tone recorded only after the interruption must start with that video.
    let after = clip.0[2].end - Duration::from_secs(1);
    let tone: Vec<_> = (0..200)
        .map(|n| Packet {
            at: after + Duration::from_millis(n * 10),
            samples: (0..960)
                .map(|i| if i / 48 % 2 == 0 { 6000 } else { -6000 })
                .collect::<Vec<i16>>()
                .into(),
        })
        .collect();
    let tracks = Snapshot::from([("Voice".to_string(), tone)]);
    let path = format!("target/joined-{}-{}.mp4", std::process::id(), codec.label());
    for (wide, trim, sound) in [
        (false, 0, false),
        (false, 0, true),
        (false, 2, true),
        (true, 2, true),
    ] {
        export(
            clip.clone(),
            &path,
            &tracks,
            sound,
            false,
            Edit {
                right: wide.then(|| clip.clone()),
                leading: trim,
                trailing: trim,
                fps: 30,
                qp: 21,
                ..Default::default()
            },
        )
        .unwrap();
        let read = |mut c: Command, args: &[&str]| {
            let out = c.args(args).output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        };
        let info = read(
            capture::probe(),
            &[
                "-v",
                "error",
                "-select_streams",
                "v",
                "-show_entries",
                "stream=width,height,nb_frames:packet=pts_time",
                "-of",
                "csv=p=0",
                &path,
            ],
        );
        let info = String::from_utf8_lossy(&info);
        let mut times: Vec<f64> = info
            .lines()
            .filter_map(|l| l.trim_matches(',').parse().ok())
            .collect();
        times.sort_by(f64::total_cmp);
        assert_eq!(
            times.len(),
            120 - trim * 6,
            "{codec:?} wide={wide} trim={trim}"
        );
        assert!(
            times
                .windows(2)
                .all(|t| (t[1] - t[0] - 1. / 30.).abs() < 0.002)
        );
        assert!(
            info.contains(if wide { "3840,1080," } else { "480,270," }),
            "{info}"
        );
        read(capture::ff(), &["-xerror", "-i", &path, "-f", "null", "-"]);
        if sound {
            let pcm = read(
                capture::ff(),
                &[
                    "-i", &path, "-map", "0:a:0", "-ac", "1", "-f", "s16le", "pipe:1",
                ],
            );
            let onset = pcm
                .as_chunks::<2>()
                .0
                .iter()
                .position(|b| i16::from_le_bytes(*b).unsigned_abs() > 2500)
                .unwrap() as f64
                / 48000.;
            let expected = 2. - trim as f64 / 10.;
            println!("{codec:?} wide={wide} trim={trim} onset={onset:.3}");
            assert!((onset - expected).abs() < 0.04, "{onset} {expected}");
        }
        std::fs::remove_file(&path).unwrap();
    }
    crate::player::tests::check(clip.range(1, 3));
}
#[test]
fn interrupted_h264() {
    interrupted(Codec::H264);
}
#[test]
#[ignore = "Uses NVENC to join HEVC and AV1 history after a restarted encoder"]
fn interrupted_nvenc() {
    thread::scope(|s| {
        for codec in [Codec::Hevc, Codec::Av1] {
            s.spawn(move || interrupted(codec));
        }
    });
}

/// Cuts must keep every frame, the sound in place and the copied picture untouched.
#[cfg(test)]
fn cut(codec: Codec, live: bool) {
    use crate::capture::Source;
    let fps = if live { 60 } else { 30 };
    let source = if live {
        let mode = crate::display::modes()[0].unwrap();
        Source::Desktop {
            adapter: mode.adapter,
            output: mode.output,
        }
    } else {
        Source::Synthetic
    };
    let route = crate::encoder::for_adapter(None, 0)[0];
    let rec = capture::Recorder::routed(source, fps, 21, None, codec, route).unwrap();
    thread::sleep(Duration::from_millis(6500));
    let clip = rec.clip().last(4);
    drop(rec);
    assert_eq!(clip.0.len(), 4);
    let start = clip.0[0].end - Duration::from_secs(1);
    let tone: Vec<i16> = (0..192000)
        .map(|i| if i / 96 % 2 == 0 { 6000 } else { -6000 })
        .collect();
    let tracks = Snapshot::from([(
        "Voice".to_string(),
        vec![Packet {
            at: start + Duration::from_millis(1500),
            samples: tone.into(),
        }],
    )]);
    let read = |args: &[&str]| {
        let out = capture::ff().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    let hashes = |path: &str| -> Vec<String> {
        String::from_utf8(read(&[
            "-xerror", "-i", path, "-map", "0:v", "-f", "framemd5", "pipe:1",
        ]))
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.rsplit(',').next().unwrap().trim().to_owned())
        .collect()
    };
    let name = |kind: &str| {
        format!(
            "target/cut-{}-{codec:?}-{live}-{kind}.mp4",
            std::process::id()
        )
    };
    let whole = name("whole");
    capture::export(clip.clone(), &whole).unwrap();
    let original = hashes(&whole);
    std::fs::remove_file(&whole).unwrap();
    let tenth = fps as usize / 10;
    assert_eq!(original.len(), tenth * 40);
    for (leading, trailing) in [(3, 8), (9, 9), (0, 4), (7, 0)] {
        let edit = Edit {
            leading,
            trailing,
            fps,
            qp: 21,
            ..Default::default()
        };
        let path = name("part");
        let way = Video::Copy(opening(&clip, &edit).unwrap());
        attempt(clip.clone(), Some(&path), &tracks, true, true, edit, way).unwrap();
        let part = hashes(&path);
        assert_eq!(part.len(), (40 - leading - trailing) * tenth);
        // Everything after the new first second is the recorded picture, bit for bit.
        let copied = if leading == 0 {
            0
        } else {
            (10 - leading) * tenth
        };
        let from = leading * tenth + copied;
        assert!(part[copied..] == original[from..from + part.len() - copied]);
        let pcm = read(&[
            "-i", &path, "-map", "0:a:0", "-ac", "1", "-f", "s16le", "pipe:1",
        ]);
        let onset = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .position(|b| i16::from_le_bytes(*b).unsigned_abs() > 2500)
            .unwrap() as f64
            / 48000.;
        let expected = 1.5 - leading as f64 / 10.;
        assert!((onset - expected).abs() < 0.03, "{onset} {expected}");
        let length = pcm.len() as f64 / 96000.;
        assert!(
            (length - (40 - leading - trailing) as f64 / 10.).abs() < 0.03,
            "{length}"
        );
        std::fs::remove_file(&path).unwrap();
    }
    // A five minute cut, the way it was saved before and now.
    if live {
        let mut long = Clip::default();
        for i in 0..300u32 {
            let mut s = clip.0[i as usize % 4].clone();
            s.end = start + Duration::from_secs(u64::from(i) + 1);
            s.run = i;
            long.0.push(s);
        }
        let noise: Vec<i16> = (0..96000 * 300u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 20) as i16)
            .collect();
        let packet = Packet {
            at: start,
            samples: noise.into(),
        };
        let tracks: Snapshot = ["A", "B", "C"]
            .map(|n| (n.to_string(), vec![packet.clone()]))
            .into();
        let edit = Edit {
            leading: 3,
            trailing: 4,
            fps,
            qp: 21,
            ..Default::default()
        };
        for fast in [false, true] {
            let path = name("long");
            let begun = Instant::now();
            let way = if fast {
                Video::Copy(opening(&long, &edit).unwrap())
            } else {
                Video::Encode { gpu: true }
            };
            println!("first second {:?}", begun.elapsed());
            attempt(
                long.clone(),
                Some(&path),
                &tracks,
                true,
                true,
                edit.clone(),
                way,
            )
            .unwrap();
            println!("fast={fast} {:?}", begun.elapsed());
            std::fs::remove_file(&path).unwrap();
        }
        let begun = Instant::now();
        let path = name("silent");
        let way = Video::Copy(opening(&long, &edit).unwrap());
        attempt(
            long.clone(),
            Some(&path),
            &Snapshot::new(),
            true,
            true,
            edit,
            way,
        )
        .unwrap();
        println!("without sound {:?}", begun.elapsed());
        std::fs::remove_file(&path).unwrap();
    }
}
#[test]
#[ignore = "Uses NVENC to cut synthetic video without encoding it whole"]
fn cut_formats() {
    thread::scope(|s| {
        for codec in Codec::ALL {
            s.spawn(move || cut(codec, false));
        }
    });
}
#[test]
#[ignore = "Records the desktop for a few seconds, cuts it and deletes the files"]
fn cut_live() {
    cut(Codec::H264, true);
}
