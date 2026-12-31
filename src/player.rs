//! Decode from the keyframe preceding the playhead. Keep at most three frames
//! ahead and present according to the audio endpoint clock.
use crate::{audio::Packet, buffer::Clip, capture, mux, wasapi::Speaker};
use eframe::egui;
use std::{
    io::Read,
    process::{Child, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
pub const WIDTH: usize = 960;
pub struct Request {
    pub left: Clip,
    pub right: Option<Clip>,
    pub audio: Vec<Packet>,
    pub offset: usize,
    pub ticks: usize,
    pub play: bool,
}
#[derive(Default)]
pub struct View {
    pub frame: Option<Vec<u8>>,
    pub elapsed: usize,
    pub done: bool,
    pub error: Option<String>,
}
pub struct Player {
    pub view: Arc<Mutex<View>>,
    stop: Arc<AtomicBool>,
    pub height: usize,
    pub origin: usize,
    pub playing: bool,
}
impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release)
    }
}
struct Decoder(Child);
impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Player {
    pub fn spawn(ctx: egui::Context, req: Request, origin: usize) -> Self {
        let view = Arc::new(Mutex::new(View::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let height = if req.right.is_some() { 270 } else { 540 };
        let player = Self {
            view: view.clone(),
            stop: stop.clone(),
            height,
            origin,
            playing: req.play,
        };
        thread::spawn(move || {
            let result = run(&ctx, req, height, &stop, &view);
            stop.store(true, Ordering::Release);
            let mut v = view.lock().unwrap();
            v.done = true;
            if let Err(e) = result {
                v.error = Some(e)
            }
            drop(v);
            ctx.request_repaint();
        });
        player
    }
}
fn run(
    ctx: &egui::Context,
    req: Request,
    height: usize,
    stop: &Arc<AtomicBool>,
    view: &Mutex<View>,
) -> Result<(), String> {
    let start = req
        .left
        .0
        .first()
        .ok_or(crate::language::tr("Нет видео", "No video"))?
        .end
        - Duration::from_secs(1)
        + Duration::from_millis(req.offset as u64 * 100);
    let mut cmd = capture::ff();
    cmd.args([
        "-threads",
        "2",
        "-probesize",
        "65536",
        "-analyzeduration",
        "1",
        "-f",
        req.left.codec().format(),
        "-i",
        "pipe:0",
    ]);
    let mut pipe = None;
    if let Some(right) = req.right {
        let p = mux::Pipe::open().map_err(|e| e.to_string())?;
        cmd.args([
            "-threads",
            "2",
            "-probesize",
            "65536",
            "-analyzeduration",
            "1",
            "-f",
            right.codec().format(),
            "-i",
            &p.path,
            "-filter_complex",
            &capture::panorama(480, 270, 30, 1, [req.left.clock(), right.clock()]),
            "-map",
            "[wide]",
        ]);
        pipe = Some((p, right));
    } else {
        let clock = if req.left.joined() {
            req.left.clock() + ","
        } else {
            String::new()
        };
        cmd.args([
            "-vf",
            &format!("{clock}fps=30,{}", capture::fit(WIDTH as u32, 540)),
        ]);
    }
    let frames = if req.play { req.ticks * 3 } else { 1 };
    let mut child = Decoder(
        cmd.args([
            "-ss",
            &format!("{:.1}", req.offset as f64 / 10.),
            "-frames:v",
            &frames.to_string(),
            "-an",
            "-threads",
            "2",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?,
    );
    if let Some((p, right)) = pipe {
        let token = stop.clone();
        thread::spawn(move || {
            let _ = p.video(token, right);
        });
    }
    let input = child.0.stdin.take().unwrap();
    thread::spawn(move || {
        let _ = req.left.write(input);
    });
    let mut output = child.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(3);
    thread::spawn(move || {
        loop {
            let mut frame = vec![0; WIDTH * height * 3];
            if output.read_exact(&mut frame).is_err() || tx.send(frame).is_err() {
                break;
            }
        }
    });
    let mut audio = req.audio;
    audio.sort_by_key(|p| p.at);
    let mut head = 0;
    let deadline = Instant::now() + Duration::from_secs(8);
    let first = loop {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(v) => break v,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            _ => {
                return Err(crate::language::tr(
                    "Не удалось декодировать видео",
                    "Unable to decode video",
                )
                .into());
            }
        }
    };
    view.lock().unwrap().frame = Some(first);
    ctx.request_repaint();
    if !req.play {
        return Ok(());
    }
    let mut speaker = if audio.is_empty() {
        None
    } else {
        match Speaker::open() {
            Ok(s) => Some(s),
            Err(e) => {
                view.lock().unwrap().error =
                    Some(tr_format!("Вывод звука: {e}", "Audio output: {e}"));
                None
            }
        }
    };
    let clock = Instant::now();
    let mut presented = 1;
    let total = req.ticks as u64 * 4800;
    while !stop.load(Ordering::Acquire) {
        let played = if let Some(s) = &mut speaker {
            s.pump(total, |cursor, samples| {
                render_chunk(&audio, &mut head, start, cursor, samples);
            })
            .map_err(|e| tr_format!("Вывод звука: {e}", "Audio output: {e}"))?
        } else {
            (clock.elapsed().as_secs_f64() * 48000.) as u64
        };
        let target = ((played / 1600) as usize + 1).min(frames);
        let mut next = None;
        while presented < target {
            match rx.try_recv() {
                Ok(frame) => {
                    next = Some(frame);
                    presented += 1
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => {
                    return Err(crate::language::tr(
                        "Поток кадров прерван",
                        "Video stream interrupted",
                    )
                    .into());
                }
            }
        }
        if let Some(f) = next {
            let mut v = view.lock().unwrap();
            v.frame = Some(f);
            v.elapsed = played as usize / 4800;
            drop(v);
            ctx.request_repaint();
        }
        if played >= total {
            view.lock().unwrap().elapsed = req.ticks;
            break;
        }
        if clock.elapsed().as_secs_f64() > req.ticks as f64 / 10. + 2. {
            return Err(
                crate::language::tr("Остановился вывод звука", "Audio output stalled").into(),
            );
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}
fn render_chunk(
    audio: &[Packet],
    head: &mut usize,
    start: Instant,
    cursor: u64,
    samples: &mut [i16],
) {
    let from = start + Duration::from_secs_f64(cursor as f64 / 48000.);
    let to = from + Duration::from_secs_f64(samples.len() as f64 / 96000.);
    while *head < audio.len()
        && audio[*head].at + Duration::from_secs_f64(audio[*head].samples.len() as f64 / 96000.)
            <= from
    {
        *head += 1;
    }
    for p in audio[*head..].iter().take_while(|p| p.at < to) {
        mux::place(samples, p, from)
    }
}
#[test]
fn seek_audio_and_mix() {
    let at = Instant::now();
    let packets = [
        Packet {
            at,
            samples: vec![100; 9600].into(),
        },
        Packet {
            at: at + Duration::from_millis(100),
            samples: vec![300; 9600].into(),
        },
        Packet {
            at: at + Duration::from_millis(150),
            samples: vec![700; 4800].into(),
        },
    ];
    let mut pcm = [0; 4800];
    let mut head = 0;
    let seek = at + Duration::from_millis(100);
    render_chunk(&packets, &mut head, seek, 0, &mut pcm);
    assert!(pcm.iter().all(|v| *v == 300));
    pcm.fill(0);
    render_chunk(&packets, &mut head, seek, 2400, &mut pcm);
    assert!(pcm.iter().all(|v| *v == 1000));
    pcm.fill(0);
    render_chunk(&packets, &mut head, seek, 4800, &mut pcm);
    assert!(pcm.iter().all(|v| *v == 0));
}
#[cfg(test)]
pub mod tests {
    use super::*;
    #[test]
    fn playback_and_seek() {
        let r = capture::Recorder::start(0, 30, 20, true).unwrap();
        thread::sleep(Duration::from_millis(3650));
        check(r.clip().last(2));
    }
    #[test]
    #[ignore = "Seek HEVC and AV1 in single and dual preview with NVENC"]
    fn nvenc_seek() {
        use crate::buffer::Codec;
        for codec in [Codec::Hevc, Codec::Av1] {
            let r = capture::Recorder::with_rate(0, 30, 21, true, None, codec).unwrap();
            thread::sleep(Duration::from_millis(3650));
            let clip = r.clip().last(2);
            drop(r);
            check(clip);
        }
    }
    pub fn check(clip: crate::buffer::Clip) {
        assert_eq!(clip.0.len(), 2);
        for dual in [false, true] {
            let player = Player::spawn(
                Default::default(),
                Request {
                    left: clip.clone(),
                    right: dual.then(|| clip.clone()),
                    audio: vec![],
                    offset: 4,
                    ticks: 12,
                    play: true,
                },
                4,
            );
            let time = Instant::now();
            let mut frames = 0;
            loop {
                let mut v = player.view.lock().unwrap();
                if let Some(f) = v.frame.take() {
                    assert_eq!(f.len(), WIDTH * player.height * 3);
                    frames += 1;
                }
                if v.done {
                    assert!(v.error.is_none(), "{:?}", v.error);
                    assert_eq!(v.elapsed, 12);
                    break;
                }
                drop(v);
                assert!(time.elapsed().as_secs() < 5);
                thread::sleep(Duration::from_millis(5));
            }
            assert!(frames > 20, "frames={frames}");
        }
    }
}
