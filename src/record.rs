//! A recording without a length limit, beside the replay history. The encoder already
//! runs for replays, so its finished seconds are simply written to disk as they come.
//!
//! While recording, a hidden folder next to the clips holds the video stream of every
//! screen, one file per audio source and an index. MP4 files are assembled from it after
//! stopping, or at the next launch if the computer or the program went down.
use crate::{
    audio::Packet,
    buffer::{Codec, Segment},
    language::tr,
    options::{Options, Stamp},
    pcm::Samples,
    publication,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
const PREFIX: &str = ".rewind-rec-";
const RATE: i64 = 48000;
/// Kept free for the finished file and for the system.
const RESERVE: u64 = 1 << 30;
const ATTEMPTS: usize = 3;

pub enum Feed {
    Video(usize, u32, Segment),
    Audio(String, Packet),
    Stop(Instant),
}
/// Attached to a replay buffer. A new part means the picture cannot continue the old file.
#[derive(Clone)]
pub struct Tap {
    pub screen: usize,
    pub part: u32,
    pub tx: Sender<Feed>,
}
impl Tap {
    pub fn send(&self, segment: &Segment) {
        let _ = self
            .tx
            .send(Feed::Video(self.screen, self.part, segment.clone()));
    }
    pub fn next_part(mut self) -> Self {
        self.part += 1;
        self
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Plan {
    pub options: Options,
    pub stamp: Stamp,
    pub mix: bool,
    pub stems: bool,
    pub screens: Vec<usize>,
}
#[derive(Serialize, Deserialize)]
enum Line {
    Plan(Box<Plan>),
    /// Uninterrupted seconds begin here. Times count audio frames from the start.
    Run {
        screen: usize,
        part: u32,
        codec: Codec,
        fps: u32,
        start: i64,
    },
    Second {
        screen: usize,
        bytes: u64,
    },
    Track {
        id: usize,
        name: String,
    },
    Attempt,
}
/// Why writing ended.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ending {
    Asked,
    DiskFull,
    Failed,
}
pub struct Recording {
    tx: Sender<Feed>,
    pub since: Instant,
    pub bytes: Arc<AtomicU64>,
    pub stopping: bool,
    pub screens: Vec<usize>,
    // Number of the next file of each screen, counted when a buffer is attached.
    parts: [u32; 2],
}
impl Recording {
    /// `closed` runs when capture is no longer needed, `finished` when the files are ready.
    pub fn start(
        plan: Plan,
        closed: impl FnOnce(Ending) + Send + 'static,
        finished: impl FnOnce(Result<u64, String>) + Send + 'static,
    ) -> Result<Self, String> {
        let since = Instant::now();
        let screens = plan.screens.clone();
        let mut writer = Writer::new(plan, since).map_err(|e| e.to_string())?;
        let bytes = writer.bytes.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let ending = writer.run(&rx);
            // Nothing may keep sending into a recording that has ended.
            drop(rx);
            closed(ending);
            let (dir, lock) = writer.close();
            finished(assemble(&dir, lock));
        });
        Ok(Self {
            tx,
            since,
            bytes,
            stopping: false,
            screens,
            parts: [0; 2],
        })
    }
    pub fn stop(&mut self) {
        if !self.stopping {
            self.stopping = true;
            let _ = self.tx.send(Feed::Stop(Instant::now()));
        }
    }
    pub fn tap(&mut self, screen: usize) -> Tap {
        // Leaves room for parts that a buffer starts on its own.
        let part = self.parts[screen] * 1000;
        self.parts[screen] += 1;
        Tap {
            screen,
            part,
            tx: self.tx.clone(),
        }
    }
    pub fn sound(&self) -> Sender<Feed> {
        self.tx.clone()
    }
}
struct Track {
    id: usize,
    file: BufWriter<File>,
}
struct Video {
    part: u32,
    run: u32,
    file: File,
}
struct Writer {
    dir: PathBuf,
    lock: File,
    index: File,
    origin: Instant,
    screens: Vec<usize>,
    videos: BTreeMap<usize, Video>,
    tracks: BTreeMap<String, Track>,
    ends: BTreeMap<usize, Instant>,
    bytes: Arc<AtomicU64>,
}
fn locked(dir: &Path) -> io::Result<File> {
    // Nobody else can open it while this handle lives.
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(dir.join("lock"))
}
fn video_name(screen: usize, part: u32) -> String {
    format!("video-{screen}-{part}")
}
impl Writer {
    fn new(plan: Plan, origin: Instant) -> io::Result<Self> {
        let folder = plan.options.folder();
        fs::create_dir_all(&folder)?;
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let dir = folder.join(format!("{PREFIX}{}-{id}", std::process::id()));
        fs::create_dir(&dir)?;
        publication::hide(&dir);
        let lock = locked(&dir)?;
        let index = File::create_new(dir.join("index.log"))?;
        let mut writer = Self {
            dir,
            lock,
            index,
            origin,
            screens: plan.screens.clone(),
            videos: BTreeMap::new(),
            tracks: BTreeMap::new(),
            ends: BTreeMap::new(),
            bytes: Default::default(),
        };
        writer.note(&Line::Plan(Box::new(plan)))?;
        Ok(writer)
    }
    fn note(&mut self, line: &Line) -> io::Result<()> {
        let mut text = serde_json::to_vec(line)?;
        text.push(b'\n');
        self.index.write_all(&text)
    }
    fn frame(&self, at: Instant) -> i64 {
        let frames = |d: Duration| (d.as_secs_f64() * RATE as f64).round() as i64;
        match at.checked_duration_since(self.origin) {
            Some(later) => frames(later),
            None => -frames(self.origin.duration_since(at)),
        }
    }
    fn run(&mut self, rx: &mpsc::Receiver<Feed>) -> Ending {
        let mut stop: Option<Instant> = None;
        let mut check = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Feed::Stop(at)) => stop = Some(at),
                Ok(feed) => {
                    if self.take(feed).is_err() {
                        crate::journal::write("recording could not be written");
                        return Ending::Failed;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ending::Asked,
            }
            if let Some(at) = stop {
                // The second in which the key was pressed still belongs to the recording.
                let complete = self
                    .screens
                    .iter()
                    .all(|s| self.ends.get(s).is_some_and(|end| *end >= at));
                if complete || at.elapsed() > Duration::from_millis(2500) {
                    return Ending::Asked;
                }
            }
            if check.elapsed() > Duration::from_secs(5) {
                check = Instant::now();
                for t in self.tracks.values_mut() {
                    let _ = t.file.flush();
                }
                // Assembling needs about as much space again.
                let need = self.bytes.load(Ordering::Relaxed) + RESERVE;
                if publication::free_space(&self.dir).is_some_and(|free| free < need) {
                    return Ending::DiskFull;
                }
            }
        }
    }
    fn take(&mut self, feed: Feed) -> io::Result<()> {
        match feed {
            Feed::Video(screen, part, segment) => self.video(screen, part, &segment),
            Feed::Audio(name, packet) => self.audio(name, &packet),
            Feed::Stop(_) => Ok(()),
        }
    }
    fn video(&mut self, screen: usize, part: u32, s: &Segment) -> io::Result<()> {
        let known = self.videos.get(&screen).map(|v| (v.part, v.run));
        let first = known.is_none_or(|(p, _)| p != part);
        if first {
            let file = File::create(self.dir.join(video_name(screen, part)))?;
            let run = s.run;
            self.videos.insert(screen, Video { part, run, file });
        }
        if known != Some((part, s.run)) {
            let start = self.frame(s.end) - RATE;
            self.note(&Line::Run {
                screen,
                part,
                codec: s.codec,
                fps: s.fps,
                start,
            })?;
        }
        let video = self.videos.get_mut(&screen).unwrap();
        video.run = s.run;
        // Every AV1 second carries a file header, but a stream has only one.
        let data = if !first && s.codec == Codec::Av1 {
            &s.data[32..]
        } else {
            &s.data[..]
        };
        video.file.write_all(data)?;
        let bytes = data.len() as u64;
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        self.ends.insert(screen, s.end);
        self.note(&Line::Second { screen, bytes })
    }
    fn audio(&mut self, name: String, p: &Packet) -> io::Result<()> {
        if !self.tracks.contains_key(&name) {
            let id = self.tracks.len();
            self.note(&Line::Track {
                id,
                name: name.clone(),
            })?;
            let file = BufWriter::with_capacity(
                1 << 16,
                File::create(self.dir.join(format!("audio-{id}")))?,
            );
            self.tracks.insert(name.clone(), Track { id, file });
        }
        let at = self.frame(p.at);
        let track = self.tracks.get_mut(&name).unwrap();
        debug_assert!(track.id < 1000);
        track.file.write_all(&at.to_le_bytes())?;
        let bytes = 8 + p.samples.store(&mut track.file)?;
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        Ok(())
    }
    fn close(mut self) -> (PathBuf, File) {
        for t in self.tracks.values_mut() {
            let _ = t.file.flush();
        }
        (self.dir, self.lock)
    }
}

/// One continuous picture of one screen.
#[derive(Debug)]
struct Part {
    screen: usize,
    part: u32,
    codec: Codec,
    fps: u32,
    bytes: u64,
    // Start frame and whole seconds of every uninterrupted run.
    spans: Vec<(i64, i64)>,
}
impl Part {
    fn seconds(&self) -> i64 {
        self.spans.iter().map(|s| s.1).sum()
    }
}
struct Found {
    plan: Plan,
    parts: Vec<Part>,
    tracks: Vec<(usize, String)>,
    attempts: usize,
}
fn read_index(dir: &Path) -> Result<Found, String> {
    let file = File::open(dir.join("index.log")).map_err(|e| e.to_string())?;
    let mut plan = None;
    let mut parts: Vec<Part> = Vec::new();
    let mut tracks = Vec::new();
    let mut attempts = 0;
    for line in BufReader::new(file).split(b'\n').map_while(Result::ok) {
        // The last line may be cut off by a crash.
        let Ok(line) = serde_json::from_slice::<Line>(&line) else {
            continue;
        };
        match line {
            Line::Plan(p) => plan = Some(*p),
            Line::Run {
                screen,
                part,
                codec,
                fps,
                start,
            } => {
                let current = parts.iter_mut().rfind(|p| p.screen == screen);
                match current {
                    Some(p) if p.part == part => p.spans.push((start, 0)),
                    _ => parts.push(Part {
                        screen,
                        part,
                        codec,
                        fps,
                        bytes: 0,
                        spans: vec![(start, 0)],
                    }),
                }
            }
            Line::Second { screen, bytes } => {
                if let Some(p) = parts.iter_mut().rfind(|p| p.screen == screen) {
                    p.bytes += bytes;
                    p.spans.last_mut().unwrap().1 += 1;
                }
            }
            Line::Track { id, name } => tracks.push((id, name)),
            Line::Attempt => attempts += 1,
        }
    }
    for p in &mut parts {
        p.spans.retain(|s| s.1 > 0);
    }
    parts.retain(|p| !p.spans.is_empty());
    Ok(Found {
        plan: plan.ok_or("Recording index is damaged")?,
        parts,
        tracks,
        attempts,
    })
}
struct Reader {
    file: BufReader<File>,
    held: VecDeque<(i64, Samples)>,
    ended: bool,
}
impl Reader {
    fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            file: BufReader::with_capacity(1 << 16, File::open(path)?),
            held: VecDeque::new(),
            ended: false,
        })
    }
    fn next(&mut self) -> Option<(i64, Samples)> {
        let mut at = [0; 8];
        // A record cut off by a crash ends the track.
        self.file.read_exact(&mut at).ok()?;
        let samples = Samples::restore(&mut self.file).ok()?;
        Some((i64::from_le_bytes(at), samples))
    }
    /// Mix everything between `from` and the end of `out`. Windows only move forward.
    fn fill(&mut self, from: i64, out: &mut [i16]) {
        let to = from + out.len() as i64 / 2;
        while !self.ended && self.held.back().is_none_or(|(at, _)| *at < to) {
            match self.next() {
                Some(p) => self.held.push_back(p),
                None => self.ended = true,
            }
        }
        while self
            .held
            .front()
            .is_some_and(|(at, s)| at + s.len() as i64 / 2 <= from)
        {
            self.held.pop_front();
        }
        for (at, s) in self.held.iter().take_while(|(at, _)| *at < to) {
            let shift = (at - from) * 2;
            s.mix(&mut out[shift.max(0) as usize..], (-shift).max(0) as usize);
        }
    }
}
fn heard(path: &Path, spans: &[(i64, i64)]) -> bool {
    let Ok(mut reader) = Reader::open(path) else {
        return false;
    };
    while let Some((at, s)) = reader.next() {
        let end = at + s.len() as i64 / 2;
        if s.peak() > crate::audio::AUDIBLE
            && spans
                .iter()
                .any(|(start, seconds)| at < start + seconds * RATE && end > *start)
        {
            return true;
        }
    }
    false
}
/// Build the MP4 files and remove the working folder. Returns the longest duration.
fn assemble(dir: &Path, lock: File) -> Result<u64, String> {
    let found = read_index(dir)?;
    if found.parts.is_empty() {
        drop(lock);
        let _ = fs::remove_dir_all(dir);
        return Err(tr("Запись пустая", "The recording is empty").into());
    }
    if let Ok(mut index) = OpenOptions::new().append(true).open(dir.join("index.log")) {
        let _ = index.write_all(b"\n\"Attempt\"\n");
    }
    let Plan {
        options,
        stamp,
        mix,
        stems,
        ..
    } = &found.plan;
    let total: u64 = found.parts.iter().map(|p| p.bytes).sum();
    let seconds: i64 = found.parts.iter().map(Part::seconds).sum();
    let lanes = usize::from(*mix) + usize::from(*stems) * found.tracks.len();
    let id = std::process::id().into();
    let mut batch = publication::Batch::new(
        &options.target(stamp),
        id,
        total + seconds as u64 * 24_000 * lanes as u64,
    )?;
    let several = found.parts.len() > 1;
    let mut numbers = BTreeMap::new();
    for part in &found.parts {
        let source = dir.join(video_name(part.screen, part.part));
        // Anything after the last noted second is an unfinished write.
        let file = OpenOptions::new()
            .write(true)
            .open(&source)
            .map_err(|e| e.to_string())?;
        file.set_len(part.bytes).map_err(|e| e.to_string())?;
        drop(file);
        let n: &mut usize = numbers.entry(part.screen).or_default();
        *n += 1;
        let same = found.parts.iter().filter(|p| p.screen == part.screen);
        let label = if same.count() > 1 {
            format!("{}-part{n}", part.screen + 1)
        } else {
            (part.screen + 1).to_string()
        };
        let path = batch.path(options.available(stamp, &label, several)?)?;
        let mut sources: Vec<(String, crate::mux::Fill)> = Vec::new();
        if *mix || *stems {
            for (id, name) in &found.tracks {
                let track = dir.join(format!("audio-{id}"));
                if !heard(&track, &part.spans) {
                    continue;
                }
                let mut reader = Reader::open(&track).map_err(|e| e.to_string())?;
                let spans = part.spans.clone();
                let mut windows = spans
                    .into_iter()
                    .flat_map(|(start, n)| (0..n).map(move |i| start + i * RATE));
                sources.push((
                    name.clone(),
                    Box::new(move |out| match windows.next() {
                        Some(from) => {
                            reader.fill(from, out);
                            true
                        }
                        None => false,
                    }),
                ));
            }
        }
        crate::mux::join(
            &source,
            part.codec,
            (part.spans.len() > 1).then_some(part.fps),
            sources,
            *mix,
            *stems,
            &path,
        )?;
    }
    batch.publish()?;
    drop(lock);
    fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
    let longest = found.parts.iter().map(Part::seconds).max().unwrap_or(0);
    Ok(longest as u64)
}
/// Recordings of a program that ended before assembling them.
pub struct Abandoned {
    dir: PathBuf,
    lock: File,
}
pub fn abandoned(folder: &Path) -> Vec<Abandoned> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|i| i.file_name().to_string_lossy().starts_with(PREFIX))
        .filter_map(|i| {
            let dir = i.path();
            // A folder in use by another Rewind stays alone.
            let lock = locked(&dir).ok()?;
            let found = read_index(&dir).ok()?;
            (found.attempts < ATTEMPTS).then_some(Abandoned { dir, lock })
        })
        .collect()
}
impl Abandoned {
    pub fn rescue(self) -> Result<u64, String> {
        assemble(&self.dir, self.lock)
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)] // The track list is private.
mod tests {
    use super::*;
    use crate::{audio::State, capture};
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::current_dir()
            .unwrap()
            .join(format!("target/record-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn plan(dir: &Path) -> Plan {
        let options = Options {
            folder: dir.to_string_lossy().into(),
            template: "{game}".into(),
            ..Default::default()
        };
        Plan {
            options: options.for_recording(),
            stamp: Stamp::now("Игра".into()),
            mix: false,
            stems: true,
            screens: vec![0],
        }
    }
    fn tone(state: &mut State, name: &str, at: Instant, ms: u64) {
        let wave: Vec<i16> = (0..960)
            .map(|i| if i / 48 % 2 == 0 { 6000 } else { -6000 })
            .collect();
        for n in 0..ms / 10 {
            state.push(name, at + Duration::from_millis(n * 10), &wave);
        }
    }
    fn probe(path: &Path) -> String {
        let out = capture::probe()
            .args(["-v", "error", "-show_entries"])
            .arg("stream=codec_name,nb_frames,duration:stream_tags=handler_name")
            .args(["-of", "csv=p=0"])
            .arg(path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
    fn onset(path: &Path) -> f64 {
        let out = capture::ff()
            .arg("-i")
            .arg(path)
            .args(["-map", "0:a:0", "-ac", "1", "-f", "s16le", "pipe:1"])
            .output()
            .unwrap();
        let pcm = out.stdout.as_chunks::<2>().0;
        let first = pcm
            .iter()
            .position(|b| i16::from_le_bytes(*b).unsigned_abs() > 2500);
        first.unwrap() as f64 / 48000.
    }
    fn through_interruption(codec: Codec) {
        let dir = folder(codec.label());
        let start = || capture::Recorder::with_rate(0, 30, 21, true, None, codec).unwrap();
        let first = start();
        let (tx, rx) = mpsc::channel();
        let (closed, late) = (tx.clone(), tx);
        let mut rec = Recording::start(
            plan(&dir),
            move |e| closed.send(Err(format!("{e:?}"))).unwrap(),
            move |r| late.send(r.map_err(|e| e + " failed")).unwrap(),
        )
        .unwrap();
        first.ring.lock().unwrap().tap = Some(rec.tap(0));
        let mut state = State::default();
        state.tap = Some(rec.sound());
        // Silence and one-bit noise must not become tracks.
        state.push("Muted", Instant::now(), &[1; 960]);
        thread::sleep(Duration::from_millis(3400));
        let old = first.ring.clone();
        drop(first);
        thread::sleep(Duration::from_millis(1200));
        let second = start();
        {
            let (mut new, old) = (second.ring.lock().unwrap(), old.lock().unwrap());
            assert!(new.resume(&old));
            new.tap = old.tap.clone();
        }
        // The tone begins exactly with the first second after the interruption.
        while second.ring.lock().unwrap().last_complete().is_none() {
            thread::sleep(Duration::from_millis(5));
        }
        let resumed = second.ring.lock().unwrap().last_complete().unwrap() - Duration::from_secs(1);
        let before = old.lock().unwrap().snapshot().0.len();
        tone(&mut state, "Voice", resumed, 1500);
        thread::sleep(Duration::from_millis(1300));
        let pressed = Instant::now();
        rec.stop();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(4)).unwrap(),
            Err("Asked".into())
        );
        assert!(second.ring.lock().unwrap().last_complete().unwrap() >= pressed);
        let seconds = rx.recv_timeout(Duration::from_secs(20)).unwrap().unwrap();
        let file = dir.join("Игра/Игра REC.mp4");
        let info = probe(&file);
        println!("{codec:?} {seconds}s, {before} before the gap\n{info}");
        assert!(seconds as usize >= before + 2);
        assert!(info.contains(&format!("{}", seconds * 30)), "{info}");
        assert!(info.contains("Voice") && !info.contains("Muted"));
        assert!(
            (onset(&file) - before as f64).abs() < 0.05,
            "{}",
            onset(&file)
        );
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "working folder removed"
        );
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn records_through_an_interruption() {
        through_interruption(Codec::H264);
    }
    #[test]
    #[ignore = "Uses NVENC to record AV1 through a restarted encoder"]
    fn records_av1() {
        through_interruption(Codec::Av1);
    }
    #[test]
    fn rescued_after_a_crash() {
        let dir = folder("crash");
        let source = capture::Recorder::start(0, 30, 21, true).unwrap();
        thread::sleep(Duration::from_millis(4300));
        let clip = source.clip();
        drop(source);
        assert!(clip.0.len() >= 3);
        let origin = clip.0[0].end - Duration::from_secs(1);
        let mut w = Writer::new(plan(&dir), origin).unwrap();
        for s in &clip.0 {
            w.video(0, 0, s).unwrap();
        }
        let samples: Samples = vec![9000i16; 96000].into();
        let at = origin + Duration::from_secs(1);
        w.audio("Voice".into(), &Packet { at, samples }).unwrap();
        // Cut off in the middle of every kind of write.
        let track = w.tracks.get_mut("Voice").unwrap();
        track.file.write_all(&[1, 2, 3, 4, 5, 6, 7, 8, 9]).unwrap();
        track.file.flush().unwrap();
        w.videos
            .get_mut(&0)
            .unwrap()
            .file
            .write_all(&[0x47; 500])
            .unwrap();
        w.index.write_all(b"{\"Second\":{\"scr").unwrap();
        assert!(abandoned(&dir).is_empty(), "still in use");
        drop(w);
        let mut found = abandoned(&dir);
        assert_eq!(found.len(), 1);
        assert!(abandoned(&dir).is_empty(), "taken only once");
        let seconds = found.pop().unwrap().rescue().unwrap();
        assert_eq!(seconds as usize, clip.0.len());
        let file = dir.join("Игра/Игра REC.mp4");
        assert!(probe(&file).contains(&format!("{}", clip.0.len() * 30)));
        assert!((onset(&file) - 1.).abs() < 0.05);
        assert!(abandoned(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
