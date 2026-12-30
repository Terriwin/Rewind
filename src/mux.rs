//! Feed just the selected PCM interval into FFmpeg over local Windows pipes.
// No temporary audio files. Video is copied without re-encoding.
use crate::{
    audio::{Packet, Snapshot},
    buffer::Clip,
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
struct Pipe {
    path: String,
    handle: File,
}
impl Pipe {
    fn open() -> io::Result<Self> {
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
    fn send(
        mut self,
        stop: Arc<AtomicBool>,
        mut packets: Vec<Packet>,
        start: Instant,
        secs: usize,
    ) -> io::Result<()> {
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
        packets.sort_by_key(|p| p.at);
        let mut samples = vec![0i16; 96000];
        let mut head = 0;
        for second in 0..secs {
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
            // i16 is little endian on supported Windows targets.
            let mut bytes = unsafe {
                std::slice::from_raw_parts(samples.as_ptr().cast::<u8>(), samples.len() * 2)
            };
            while !bytes.is_empty() {
                if stop.load(Ordering::Acquire) {
                    return Err(io::Error::other("Audio input closed early"));
                }
                match self.handle.write(&bytes[..bytes.len().min(32768)])? {
                    0 => thread::sleep(Duration::from_millis(2)),
                    n => bytes = &bytes[n..],
                }
            }
        }
        if unsafe { FlushFileBuffers(self.handle.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
fn place(out: &mut [i16], p: &Packet, from: Instant) {
    let offset = if p.at >= from {
        p.at.duration_since(from).as_secs_f64()
    } else {
        -from.duration_since(p.at).as_secs_f64()
    };
    let i = (offset * 48000.).round() as isize * 2;
    let src = (-i).max(0) as usize;
    let dst = i.max(0) as usize;
    for (o, s) in out.iter_mut().skip(dst).zip(p.samples.iter().skip(src)) {
        *o = o.saturating_add(*s);
    }
}
pub fn export(
    clip: Clip,
    path: &str,
    tracks: &Snapshot,
    mix: bool,
    stems: bool,
) -> Result<(), String> {
    encode(clip, Some(path), tracks, mix, stems).map(|_| ())
}
fn encode(
    clip: Clip,
    path: Option<&str>,
    tracks: &Snapshot,
    mix: bool,
    stems: bool,
) -> Result<Vec<u8>, String> {
    let secs = clip.0.len();
    let start = clip.0.first().ok_or("Empty clip")?.end - Duration::from_secs(1);
    let end = start + Duration::from_secs(secs as u64);
    let selected: Vec<_> = tracks
        .iter()
        .filter_map(|(name, data)| {
            let frames: Vec<_> = data
                .iter()
                .filter(|p| {
                    p.at < end
                        && p.at + Duration::from_secs_f64(p.samples.len() as f64 / 96000.) > start
                })
                .cloned()
                .collect();
            (!frames.is_empty()).then_some((name, frames))
        })
        .collect();
    if selected.is_empty() || (!mix && !stems) {
        return capture::export(clip, path.ok_or("No audio to verify")?).map(|_| Vec::new());
    }
    let mut pipes = vec![];
    let mut args = vec![];
    let mut labels = vec![];
    for (name, data) in selected {
        let pipe = Pipe::open().map_err(|e| e.to_string())?;
        args.extend(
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
            .map(String::from),
        );
        labels.push(name.clone());
        pipes.push((pipe, data));
    }
    let count = pipes.len();
    args.extend(
        [
            "-map", "0:v:0", "-c:v", "copy", "-c:a", "aac", "-b:a", "192k",
        ]
        .map(String::from),
    );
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
        labels.insert(0, "Общий микс".into());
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
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = pipes
        .into_iter()
        .map(|(p, d)| {
            let token = stop.clone();
            thread::spawn(move || p.send(token, d, start, secs))
        })
        .collect();
    let result = capture::convert(clip, &args.iter().map(String::as_str).collect::<Vec<_>>());
    stop.store(true, Ordering::Release);
    let mut audio_result = Ok(());
    for w in writers {
        if let Err(e) = w.join().map_err(|_| "Pipe worker failed")? {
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
        let bytes = encode(clip, None, &tracks, true, true).unwrap();
        let mut probe = std::process::Command::new("ffprobe")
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
        export(clip.clone(), &path, &tracks, true, true).unwrap();
        let out = std::process::Command::new("ffprobe")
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
        for (mix, stems, labels) in [
            (true, false, "Общий микс"),
            (false, true, "Game"),
            (false, false, ""),
        ] {
            export(clip.clone(), &path, &tracks, mix, stems).unwrap();
            let out = std::process::Command::new("ffprobe")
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
            assert!(out.status.success());
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), labels);
            std::fs::remove_file(&path).unwrap();
        }
    }
}
