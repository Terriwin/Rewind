use crate::wasapi::{self, MIC, SYSTEM, Stream};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
pub const MIC_NAME: &str = "Микрофон";
pub const SYSTEM_NAME: &str = "Системный звук";
#[derive(Default, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Mode {
    #[default]
    Auto,
    Selected,
    Simple,
}
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    pub mode: Mode,
    pub mic: bool,
    pub mic_id: String,
    pub excluded: BTreeSet<String>,
    pub allowed: BTreeSet<String>,
    pub mix: bool,
    pub stems: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::Auto,
            mic: true,
            mic_id: String::new(),
            excluded: Default::default(),
            allowed: Default::default(),
            mix: true,
            stems: true,
        }
    }
}
impl Config {
    pub fn records(&self, name: &str) -> bool {
        if name == MIC_NAME {
            return self.mic;
        }
        if name == SYSTEM_NAME {
            return self.mode == Mode::Simple;
        }
        match self.mode {
            Mode::Simple => false,
            Mode::Auto => !self.excluded.contains(name),
            Mode::Selected => self.allowed.contains(name),
        }
    }
    pub fn set(&mut self, name: &str, yes: bool) {
        if name == MIC_NAME {
            self.mic = yes;
            return;
        }
        let (set, insert) = if self.mode == Mode::Selected {
            (&mut self.allowed, yes)
        } else {
            (&mut self.excluded, !yes)
        };
        if insert {
            set.insert(name.into());
        } else {
            set.remove(name);
        }
    }
}
#[derive(Clone)]
pub struct Packet {
    pub at: Instant,
    pub samples: crate::pcm::Samples,
}
// About -60 dBFS. Conversion noise and muted inputs stay below, speech and music do not.
pub const AUDIBLE: u16 = 32;
/// Whether a listener would hear anything between two moments. Packets are in time order.
pub fn audible(packets: &[Packet], from: Instant, to: Instant) -> bool {
    let first = packets.partition_point(|p| {
        p.at + Duration::from_secs_f64(p.samples.len() as f64 / 96000.) <= from
    });
    packets[first..]
        .iter()
        .take_while(|p| p.at < to)
        .any(|p| p.samples.peak() > AUDIBLE)
}
pub type Snapshot = BTreeMap<String, Vec<Packet>>;
#[derive(Default)]
pub struct State {
    pub active: BTreeSet<String>,
    pub errors: BTreeMap<String, String>,
    pub levels: BTreeMap<String, (Instant, u16)>,
    tracks: BTreeMap<String, VecDeque<Packet>>,
    pub bytes: usize,
    pub pcm_bytes: usize,
    pub seconds: Option<usize>,
    // Since when the open microphone has delivered only digital silence.
    pub mic_quiet: Option<Instant>,
    /// Receives every packet while a recording runs.
    pub tap: Option<mpsc::Sender<crate::record::Feed>>,
}
impl State {
    #[cfg(test)]
    pub(crate) fn packet_count(&self) -> usize {
        self.tracks.values().map(VecDeque::len).sum()
    }
    pub fn snapshot(&self) -> Snapshot {
        self.tracks
            .iter()
            .filter(|(_, t)| !t.is_empty())
            .map(|(k, t)| (k.clone(), t.iter().cloned().collect()))
            .collect()
    }
    pub(crate) fn push(&mut self, name: &str, at: Instant, data: &[i16]) {
        let Some((samples, peak)) = crate::pcm::Samples::non_silent(data) else {
            return;
        };
        if name == MIC_NAME {
            self.mic_quiet = Some(at);
        }
        if !self.levels.contains_key(name) {
            self.levels.insert(name.into(), (at, 0));
        }
        let entry = self.levels.get_mut(name).unwrap();
        if entry.0.elapsed() > Duration::from_millis(100) || peak > entry.1 {
            *entry = (at, peak)
        }

        self.bytes += samples.bytes();
        self.pcm_bytes += std::mem::size_of_val(data);
        if !self.tracks.contains_key(name) {
            self.tracks.insert(name.into(), VecDeque::new());
        }
        let packet = Packet { at, samples };
        if let Some(tap) = &self.tap {
            let _ = tap.send(crate::record::Feed::Audio(name.into(), packet.clone()));
        }
        self.tracks.get_mut(name).unwrap().push_back(packet);
    }
    fn prune(&mut self) {
        self.prune_at(Instant::now());
    }
    fn prune_at(&mut self, now: Instant) {
        self.evict_before(now - Duration::from_secs(self.seconds.unwrap_or(300) as u64 + 2));
    }
    pub fn oldest(&self) -> Option<Instant> {
        self.tracks
            .values()
            .filter_map(|t| t.front().map(|p| p.at))
            .min()
    }
    pub fn evict_before(&mut self, oldest: Instant) {
        for t in self.tracks.values_mut() {
            while t.front().is_some_and(|p| p.at < oldest) {
                let samples = t.pop_front().unwrap().samples;
                self.bytes -= samples.bytes();
                self.pcm_bytes -= samples.len() * 2;
            }
        }
        self.tracks.retain(|_, t| !t.is_empty());
        self.levels
            .retain(|name, _| self.active.contains(name) || self.tracks.contains_key(name));
    }
}
pub struct Engine {
    pub state: Arc<Mutex<State>>,
    tx: mpsc::Sender<Option<Config>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Engine {
    pub fn finished(&self) -> bool {
        self.worker.as_ref().is_none_or(|w| w.is_finished())
    }
    pub fn start(config: Config) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            if let Err(e) = run(&shared, rx, config) {
                crate::journal::write("WASAPI worker failed");
                shared
                    .lock()
                    .unwrap()
                    .errors
                    .insert("WASAPI".into(), e.to_string());
            }
        });
        Self {
            state,
            tx,
            worker: Some(worker),
        }
    }
    pub fn update(&self, cfg: Config) {
        let _ = self.tx.send(Some(cfg));
    }
    pub fn snapshot(&self) -> Snapshot {
        self.state.lock().unwrap().snapshot()
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.tx.send(None);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}
#[derive(Default)]
struct Endpoints {
    ids: [Option<String>; 2],
}
impl Endpoints {
    fn changed(&mut self, mic: bool, current: Option<String>) -> bool {
        let last = &mut self.ids[usize::from(mic)];
        if *last == current {
            return false;
        }
        *last = current;
        true
    }
}

fn run(
    shared: &Mutex<State>,
    rx: mpsc::Receiver<Option<Config>>,
    mut cfg: Config,
) -> windows::core::Result<()> {
    let _com = wasapi::Apartment::enter()?;
    let mut streams = BTreeMap::<u32, (String, Stream)>::new();
    let mut scan = Instant::now();
    let mut endpoints = Endpoints::default();
    let mut degraded = false;
    'capture: loop {
        if Instant::now() >= scan {
            let mut errors = BTreeMap::new();
            for (id, mic, enabled) in [
                (MIC, true, cfg.mic),
                (SYSTEM, false, cfg.mode == Mode::Simple),
            ] {
                if enabled
                    && endpoints.changed(
                        mic,
                        if mic && !cfg.mic_id.is_empty() {
                            Some(cfg.mic_id.clone())
                        } else {
                            wasapi::endpoint_id(mic)
                        },
                    )
                    && streams.remove(&id).is_some()
                {
                    crate::journal::write(if mic {
                        "default microphone changed"
                    } else {
                        "default output changed"
                    });
                }
            }
            let mut sources = if cfg.mode == Mode::Simple {
                BTreeMap::from([(SYSTEM, SYSTEM_NAME.into())])
            } else {
                match wasapi::sessions() {
                    Ok(s) => s,
                    Err(error) => {
                        errors.insert("WASAPI".into(), error.to_string());
                        // A failed enumeration must not tear down healthy inputs.
                        streams
                            .iter()
                            .filter(|(id, _)| **id != SYSTEM && **id != MIC)
                            .map(|(id, (name, _))| (*id, name.clone()))
                            .collect()
                    }
                }
            };
            sources.insert(MIC, MIC_NAME.into());
            streams.retain(|id, (name, _)| sources.get(id) == Some(name) && cfg.records(name));
            for (&id, name) in &sources {
                if !cfg.records(name) || streams.contains_key(&id) {
                    continue;
                }
                if streams.len() >= 16 {
                    errors.insert(
                        name.clone(),
                        crate::language::tr("Лимит 16 источников", "16 source limit").into(),
                    );
                    continue;
                }
                match rx.try_recv() {
                    Ok(None) | Err(mpsc::TryRecvError::Disconnected) => break 'capture,
                    Ok(Some(next)) => {
                        cfg = next;
                        continue 'capture;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                match Stream::open_input(id, &cfg.mic_id) {
                    Ok(s) => {
                        streams.insert(id, (name.clone(), s));
                    }
                    Err(e) => {
                        errors.insert(name.clone(), e.to_string());
                    }
                }
            }
            if degraded == errors.is_empty() {
                degraded = !errors.is_empty();
                crate::journal::write(if degraded {
                    "audio input unavailable"
                } else {
                    "audio inputs restored"
                });
            }
            let mut state = shared.lock().unwrap();
            if !streams.contains_key(&MIC) {
                state.mic_quiet = None;
            } else if state.mic_quiet.is_none() {
                state.mic_quiet = Some(Instant::now());
            }
            state.active = sources.into_values().collect();
            state.errors = errors;
            state.prune();
            scan = Instant::now() + Duration::from_millis(850);
        }
        streams.retain(|_, (name, stream)| {
            let res = stream.read(|at, samples| shared.lock().unwrap().push(name, at, samples));
            if let Err(e) = res {
                if !degraded {
                    crate::journal::write("audio stream interrupted");
                    degraded = true;
                }
                scan = Instant::now() + Duration::from_millis(250);
                shared
                    .lock()
                    .unwrap()
                    .errors
                    .insert(name.clone(), e.to_string());
                false
            } else {
                true
            }
        });
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Some(c)) => {
                cfg = c;
                scan = Instant::now();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_devices_reconnect_independently() {
        let mut endpoints = Endpoints::default();
        assert!(endpoints.changed(true, Some("mic".into())));
        assert!(endpoints.changed(false, Some("headphones".into())));
        assert!(!endpoints.changed(true, Some("mic".into())));
        assert!(endpoints.changed(false, Some("speakers".into())));
        assert!(endpoints.changed(true, None));
        assert!(!endpoints.changed(true, None));
        assert!(endpoints.changed(true, Some("mic".into())));
    }
    #[test]
    fn routing() {
        let mut cfg = Config::default();
        assert!(cfg.records(MIC_NAME));
        cfg.set("game", false);
        assert!(!cfg.records("game"));
        assert!(cfg.records("chat"));
        assert!(!cfg.records(SYSTEM_NAME));
        cfg.mode = Mode::Selected;
        assert!(!cfg.records("chat"));
        cfg.set("chat", true);
        assert!(cfg.records("chat"));
        cfg.mode = Mode::Simple;
        assert!(!cfg.records("chat"));
        assert!(cfg.records(SYSTEM_NAME));
    }
    #[test]
    fn history() {
        let mut s = State::default();
        s.push("x", Instant::now() - Duration::from_secs(305), &[12, 12]);
        let pin = s.snapshot();
        s.prune();
        assert_eq!(s.bytes, 0);
        let mut decoded = [0; 2];
        pin["x"][0].samples.mix(&mut decoded, 0);
        assert_eq!(decoded, [12, 12]);
    }
    #[test]
    #[ignore = "Brief local WASAPI checks. No recordings written."]
    fn live_inputs() {
        let engine = Engine::start(Config::default());
        thread::sleep(Duration::from_millis(1400));
        {
            let s = engine.state.lock().unwrap();
            println!(
                "automatic: {} sources, {} errors, {} non-silent tracks",
                s.active.len(),
                s.errors.len(),
                s.tracks.len()
            );
            assert!(s.errors.is_empty(), "{:?}", s.errors.values());
            assert!(s.active.contains(MIC_NAME));
        }
        engine.update(Config {
            mode: Mode::Simple,
            mic: false,
            ..Config::default()
        });
        thread::sleep(Duration::from_millis(550));
        let s = engine.state.lock().unwrap();
        assert!(s.active.contains(SYSTEM_NAME));
        assert!(s.errors.is_empty(), "{:?}", s.errors.values());
    }
}
#[test]
fn only_audible_sources_count() {
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    let packet = |ms, level: i16| Packet {
        at: at(ms),
        samples: vec![level; 960].into(),
    };
    let list = [
        packet(0, 1),
        packet(10, -20),
        packet(500, -900),
        packet(510, 1),
    ];
    assert!(!audible(&list, at(0), at(500)));
    assert!(audible(&list, at(0), at(501)) && audible(&list, at(505), at(600)));
    assert!(!audible(&list, at(510), at(600)) && !audible(&[], at(0), at(9)));
}
#[test]
fn old_audio_and_levels_are_released() {
    let mut state = State::default();
    let now = Instant::now();
    for i in 0..1000 {
        state.push(
            &format!("old-{i}"),
            now - Duration::from_secs(340),
            &[1; 960],
        );
    }
    let pinned = state.snapshot();
    let weak = pinned["old-0"][0].samples.weak();
    state.prune();
    assert!(state.levels.is_empty() && state.tracks.is_empty());
    assert_eq!(state.pcm_bytes, 0);
    assert_eq!(state.bytes, 0);
    assert!(weak.upgrade().is_some());
    drop(pinned);
    assert!(weak.upgrade().is_none());
}

#[test]
#[ignore = "Accelerated half-hour with six synthetic stereo tracks. Around 350 MiB of RAM."]
fn audio_soak() {
    let mut state = State::default();
    let origin = Instant::now();
    let names = ["1", "2", "3", "4", "5", "mic"];
    let mut pinned = None;
    let mut checks = 0;
    let frame = [1i16; 960];
    for second in 0..1800 {
        let time = origin + Duration::from_secs(second);
        for n in 0..100 {
            let at = time + Duration::from_millis(n * 10);
            for name in names {
                state.push(name, at, &frame);
            }
        }
        state.prune_at(time + Duration::from_secs(1));
        let expected = (second + 1).min(302) as usize * 6 * 192000;
        assert_eq!(state.pcm_bytes, expected);
        assert_eq!(state.bytes, expected / 16);
        if second >= 302 && second % 60 == 0 {
            let snapshot = state.snapshot();
            let oldest = snapshot["1"][0].samples.weak();
            if let Some((weak, old)) = pinned.take() {
                let weak: std::sync::Weak<[i16]> = weak;
                assert_eq!(weak.strong_count(), 1);
                drop(old);
                assert!(weak.upgrade().is_none());
                checks += 1;
            }
            pinned = Some((oldest, snapshot));
        }
    }
    println!(
        "{} bytes in six tracks. {checks} pinned intervals released",
        state.bytes
    );
    drop(pinned);
    state.prune_at(origin + Duration::from_secs(2200));
    assert_eq!(state.pcm_bytes, 0);
    assert_eq!(state.bytes, 0);
    assert!(state.tracks.is_empty());
}

#[test]
#[ignore = "Two accelerated hours of nine stereo tracks with a repeating mixture of quiet and loud packets"]
fn variable_audio_history() {
    use crate::soak::usage;
    let mut state = State::default();
    let mut file = std::fs::File::create("target/variable-audio.csv").unwrap();
    use std::io::Write;
    writeln!(file, "sec,audio,pcm,packets,private_app,extra").unwrap();
    let pid = std::process::id();
    let origin = Instant::now();
    let names = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
    let quiet = std::array::from_fn::<_, 960, _>(|i| if i % 3 == 0 { -1i16 } else { 1 });
    let loud = std::array::from_fn::<_, 960, _>(|i| (i as i16 - 480) * 60);
    let mut warm = Vec::new();
    let mut expected = None;
    for sec in 0..7200 {
        let start = origin + Duration::from_secs(sec);
        for n in 0..100 {
            let at = start + Duration::from_millis(n * 10);
            for (i, name) in names.iter().enumerate() {
                let frame = if (sec + n) % 9 == i as u64 {
                    &loud
                } else {
                    &quiet
                };
                state.push(name, at, frame);
            }
        }
        let elapsed = sec + 1;
        state.prune_at(start + Duration::from_secs(1));
        if elapsed % 300 == 0 {
            let live = state.bytes;
            let packets = state.packet_count();
            let raw = state.pcm_bytes;
            let private = usage(pid).0;
            let extra = private.saturating_sub(live);
            writeln!(file, "{elapsed},{live},{raw},{packets},{private},{extra}").unwrap();
            if elapsed > 300 {
                assert_eq!(packets, 302 * 900);
                assert_eq!(raw, 302 * 9 * 192000);
                assert_eq!(live, *expected.get_or_insert(live));
            }
            if elapsed >= 1800 {
                warm.push(extra);
            }
        }
    }
    drop(state);
    println!("Memory after release {:?}", usage(pid));
    assert!(warm.iter().max().unwrap() - warm.iter().min().unwrap() < 32 * 1024 * 1024);
}
