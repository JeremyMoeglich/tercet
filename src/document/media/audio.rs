//! Sound decoded by the local FFmpeg. Playback keeps the time for the
//! picture, since a gap is easier to hear than a late frame is to see.
mod output;

use super::video;
use crate::process;
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    fs::File,
    io::Read,
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub fn detect(b: &[u8]) -> bool {
    let riff = |form: &[u8], kinds: &[&[u8]]| {
        b.starts_with(form) && b.get(8..12).is_some_and(|kind| kinds.contains(&kind))
    };
    let starts: [&[u8]; 8] = [
        b"ID3", b"fLaC", b"OggS", b"caff", b"wvpk", b"#!AMR", b"MAC ", b"ADIF",
    ];
    starts.iter().any(|s| b.starts_with(s))
        || riff(b"RIFF", &[b"WAVE"])
        || riff(b"RF64", &[b"WAVE"])
        || riff(b"FORM", &[b"AIFF", b"AIFC"])
        || b.get(4..8) == Some(b"ftyp") && matches!(b.get(8..11), Some(b"M4A" | b"M4B"))
        || frame(b).is_some_and(|len| b.get(len..).is_some_and(|rest| frame(rest).is_some()))
}

// MP3 and AAC streams have no signature. Two frames in a row are one.
fn frame(b: &[u8]) -> Option<usize> {
    let &[0xff, b1, b2, b3, b4, b5, ..] = b else {
        return None;
    };
    if b1 & 0xf6 == 0xf0 {
        let len = usize::from(b3 & 3) << 11 | usize::from(b4) << 3 | usize::from(b5 >> 5);
        return (len > 7 && b2 >> 2 & 15 < 13).then_some(len);
    }
    // Layer III only. The bit rates of version 1 differ from the others.
    if b1 & 0xe6 != 0xe2 || b1 & 0x18 == 8 {
        return None;
    }
    let first = b1 & 0x18 == 0x18;
    let rates: [usize; 16] = if first {
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
        ]
    } else {
        [
            0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
        ]
    };
    let hz = [44_100, 48_000, 32_000].get(usize::from(b2 >> 2 & 3))?;
    let hz = match b1 >> 3 & 3 {
        3 => *hz,
        2 => hz / 2,
        _ => hz / 4,
    };
    let rate = rates[usize::from(b2 >> 4)];
    let samples = if first { 144_000 } else { 72_000 };
    (rate > 0).then(|| samples * rate / hz + usize::from(b2 >> 1 & 1))
}

type Frame = [i16; 2];

/// The first sound track of a file. Its decoders share one descriptor, so
/// only one of them runs at a time.
#[derive(Clone)]
pub struct Sound {
    program: PathBuf,
    file: Arc<Mutex<File>>,
}

impl Sound {
    pub fn new(program: PathBuf, file: File) -> Self {
        Self {
            program,
            file: Arc::new(Mutex::new(file)),
        }
    }

    fn decode(
        &self,
        at: f64,
        rate: u32,
        cancel: &(dyn Fn() -> bool + Sync),
        each: &mut (dyn FnMut(Vec<Frame>) -> bool + Send),
    ) -> Result<()> {
        let mut file = self.file.lock().unwrap();
        ensure!(!cancel(), "Cancelled");
        let mut cmd = video::input(&self.program, &mut file)?;
        cmd.args(["-nostdin", "-ss", &format!("{at:.6}"), "-i", "fd:"]);
        cmd.args(["-map", "0:a:0", "-vn", "-sn", "-dn"]);
        // A track can start after the picture. Keep that silence.
        cmd.args(["-af", "aresample=async=1:first_pts=0"]);
        cmd.args(["-ac", "2", "-ar", &rate.to_string()]);
        cmd.args(["-f", "s16le", "pipe:1"]);
        let (any, stopped, status, err) = process::pipe(&mut cmd, None, cancel, |mut out| {
            let mut any = false;
            loop {
                let mut bytes = Vec::with_capacity(8192);
                out.by_ref().take(8192).read_to_end(&mut bytes)?;
                let (frames, _) = bytes.as_chunks::<4>();
                if frames.is_empty() {
                    return Ok((any, false));
                }
                any = true;
                let sample = |a, b| i16::from_le_bytes([a, b]);
                let frames = frames
                    .iter()
                    .map(|&[a, b, c, d]| [sample(a, b), sample(c, d)]);
                if !each(frames.collect()) {
                    return Ok((any, true));
                }
            }
        })?;
        // Seeking to the very end leaves nothing to decode.
        if !stopped && !status.success() && !any {
            return Err(video::failed(&err));
        }
        Ok(())
    }
}

/// Muting lasts until the window closes.
static MUTED: AtomicBool = AtomicBool::new(false);

/// In percent. The next file starts with the one that was last settled on.
static VOLUME: LazyLock<[AtomicU8; 2]> = LazyLock::new(|| {
    let saved = std::fs::read_to_string(volume_file()).ok();
    let saved = saved.and_then(|s| s.trim().parse().ok());
    let saved: u8 = saved.filter(|v| (1..=100).contains(v)).unwrap_or(100);
    [saved.into(), saved.into()]
});

fn volume_file() -> PathBuf {
    crate::marks::dir().with_file_name("volume")
}

pub fn muted() -> bool {
    MUTED.load(Ordering::Relaxed)
}
pub fn mute(muted: bool) {
    MUTED.store(muted, Ordering::Relaxed);
}

pub fn volume() -> u8 {
    if muted() {
        0
    } else {
        VOLUME[0].load(Ordering::Relaxed)
    }
}
pub fn set_volume(volume: u8) {
    mute(volume == 0);
    if volume > 0 {
        VOLUME[0].store(volume, Ordering::Relaxed);
    }
}
/// Keep this volume, now that the slider has been let go.
pub fn settle_volume() {
    let [current, settled] = &*VOLUME;
    if muted() {
        // Unmuting goes back to before the slider was dragged to the end.
        current.store(settled.load(Ordering::Relaxed), Ordering::Relaxed);
        return;
    }
    settled.store(volume(), Ordering::Relaxed);
    let file = volume_file();
    // Forgetting it is no reason to interrupt.
    let _ = file.parent().map(std::fs::create_dir_all);
    let _ = std::fs::write(file, volume().to_string());
}

// Loudness is heard in ratios, so an even slider needs a curve.
fn gain() -> f32 {
    (f32::from(volume()) / 100.).powi(3)
}

#[derive(Default)]
struct Clock {
    /// When the first frame was heard.
    start: Option<Instant>,
    /// How much has been handed to the device.
    end: Duration,
}

struct Shared {
    stop: AtomicBool,
    begun: OnceLock<Instant>,
    /// The version to listen to. Both keep playing, so switching is instant.
    side: Arc<AtomicUsize>,
    clock: Mutex<Clock>,
    error: OnceLock<String>,
}

pub struct Playback(Arc<Shared>);

impl Drop for Playback {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

impl Playback {
    /// Decode ahead and connect to the device, but stay silent until begun.
    pub fn start(sounds: [Option<Sound>; 2], side: Arc<AtomicUsize>, at: f64) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            begun: OnceLock::new(),
            side,
            clock: Default::default(),
            error: OnceLock::new(),
        });
        let run = shared.clone();
        std::thread::spawn(move || {
            let mixer = |rate| Mixer::new(sounds, run.clone(), at, rate);
            if let Err(error) = output::play(mixer, &run.stop) {
                let _ = run.error.set(format!("{error:#}"));
            }
        });
        Self(shared)
    }

    pub fn begin(&self) {
        self.0.begun.get_or_init(Instant::now);
    }

    pub fn error(&self) -> Option<&str> {
        self.0.error.get().map(String::as_str)
    }

    /// What has been heard since it began. None without a working device.
    pub fn elapsed(&self) -> Option<Duration> {
        if self.0.error.get().is_some() {
            return None;
        }
        let begun = self.0.begun.get()?;
        let clock = self.0.clock.lock().unwrap();
        if let Some(start) = clock.start {
            return Some(
                Instant::now()
                    .saturating_duration_since(start)
                    .min(clock.end),
            );
        }
        if begun.elapsed() > Duration::from_secs(3) {
            let _ = self.0.error.set("The sound device doesn't respond".into());
        }
        Some(Duration::ZERO)
    }
}

struct Input {
    stream: mpsc::Receiver<Vec<Frame>>,
    ready: VecDeque<Frame>,
    ended: bool,
}

/// Hands both tracks to the device in step and passes on one of them.
struct Mixer {
    inputs: [Option<Input>; 2],
    shared: Arc<Shared>,
    rate: u32,
    position: u64,
    gain: [f32; 2],
}

impl Mixer {
    fn new(sounds: [Option<Sound>; 2], shared: Arc<Shared>, at: f64, rate: u32) -> Self {
        let side = shared.side.load(Ordering::Relaxed);
        let inputs = sounds.map(|sound| {
            let sound = sound?;
            // Less than a second ahead, so that seeking wastes little.
            let (send, stream) = mpsc::sync_channel(16);
            let shared = shared.clone();
            std::thread::spawn(move || {
                let stop = || shared.stop.load(Ordering::Relaxed);
                // A broken track ends early, as it does for the picture.
                let _ = sound.decode(at, rate, &stop, &mut |frames| send.send(frames).is_ok());
            });
            Some(Input {
                stream,
                ready: VecDeque::new(),
                ended: false,
            })
        });
        Self {
            inputs,
            shared,
            rate,
            position: 0,
            gain: [0, 1].map(|i| if i == side { gain() } else { 0. }),
        }
    }

    /// The next frames, given when the first of them will be heard.
    fn fill(&mut self, out: &mut [Frame], heard: Instant) {
        out.fill([0; 2]);
        if self.shared.begun.get().is_none() || self.shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let mut count = out.len();
        for input in self.inputs.iter_mut().flatten() {
            while !input.ended && input.ready.len() < out.len() {
                match input.stream.try_recv() {
                    Ok(frames) => input.ready.extend(frames),
                    Err(mpsc::TryRecvError::Disconnected) => input.ended = true,
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            // The clock waits for a slow decoder, but not after its end.
            if !input.ended {
                count = count.min(input.ready.len());
            }
        }
        if count == 0 {
            return;
        }
        let side = self.shared.side.load(Ordering::Relaxed);
        for (i, input) in self.inputs.iter_mut().enumerate() {
            let Some(input) = input else { continue };
            let taken = input.ready.drain(..count.min(input.ready.len()));
            // Every change fades within these frames. A jump would click.
            let to = if i == side { gain() } else { 0. };
            let from = std::mem::replace(&mut self.gain[i], to);
            for (n, (out, frame)) in out.iter_mut().zip(taken).enumerate() {
                let gain = from + (to - from) * n as f32 / count as f32;
                for (out, sample) in out.iter_mut().zip(frame) {
                    *out = out.saturating_add((f32::from(sample) * gain) as i16);
                }
            }
        }
        let time = |frames: u64| Duration::from_secs_f64(frames as f64 / f64::from(self.rate));
        let mut clock = self.shared.clock.lock().unwrap();
        if let Some(start) = heard.checked_sub(time(self.position)) {
            // Requests for sound come unevenly. Follow them gradually, so
            // that the picture moves at a steady pace.
            clock.start = Some(match clock.start {
                Some(old) if start > old && start - old < Duration::from_millis(80) => {
                    old + (start - old) / 16
                }
                Some(old) if start <= old && old - start < Duration::from_millis(80) => {
                    old - (old - start) / 16
                }
                _ => start,
            });
        }
        self.position += count as u64;
        clock.end = time(self.position);
    }
}

/// How loud a short stretch is, and a checksum to compare it.
#[derive(Clone, Copy, PartialEq)]
pub struct Bucket {
    pub peak: u8,
    pub level: u8,
    sum: u32,
}

/// The shape of a whole track, filled in while it's decoded.
pub struct Wave {
    /// Seconds in each bucket.
    pub step: f64,
    state: Mutex<Reading>,
}

#[derive(Default)]
struct Reading {
    buckets: Vec<Bucket>,
    finished: Option<Result<(), String>>,
}

const RATE: u32 = 48_000;

impl Wave {
    pub fn read(sound: Sound, duration: f64) -> Arc<Self> {
        // A hundredth of a second, or more in a file of many hours.
        let size = 480 * (duration / 10_000.).ceil().max(1.) as usize;
        let wave = Arc::new(Self {
            step: size as f64 / f64::from(RATE),
            state: Default::default(),
        });
        let target = Arc::downgrade(&wave);
        std::thread::spawn(move || {
            let mut rest = vec![];
            let result = sound.decode(0., RATE, &|| target.strong_count() == 0, &mut |frames| {
                rest.extend(frames);
                let whole = rest.len() / size * size;
                let buckets: Vec<_> = rest[..whole].chunks(size).map(bucket).collect();
                rest.drain(..whole);
                let Some(wave) = target.upgrade() else {
                    return false;
                };
                wave.state.lock().unwrap().buckets.extend(buckets);
                true
            });
            if let Some(wave) = target.upgrade() {
                let mut state = wave.state.lock().unwrap();
                state.buckets.extend(rest.chunks(size).map(bucket));
                state.finished = Some(result.map_err(|e| format!("{e:#}")));
            }
        });
        wave
    }

    pub fn with<T>(&self, view: impl FnOnce(&[Bucket]) -> T) -> T {
        view(&self.state.lock().unwrap().buckets)
    }

    pub fn finished(&self) -> Option<Result<(), String>> {
        self.state.lock().unwrap().finished.clone()
    }
}

fn bucket(frames: &[Frame]) -> Bucket {
    let mut hash = crc32fast::Hasher::new();
    let (mut peak, mut power) = (0, 0f64);
    for frame in frames {
        for sample in frame {
            hash.update(&sample.to_le_bytes());
            peak = peak.max(sample.unsigned_abs());
            power += f64::from(*sample).powi(2);
        }
    }
    let level = (power / (frames.len() * 2) as f64).sqrt();
    Bucket {
        peak: (peak >> 7).min(255) as u8,
        level: (level / 128.).min(255.) as u8,
        sum: hash.finalize(),
    }
}

/// The first bucket that sounds different, up to what both have decoded.
pub fn difference(a: &Wave, b: &Wave) -> Option<usize> {
    if a.step != b.step {
        return Some(0);
    }
    let done = a.finished().is_some() && b.finished().is_some();
    a.with(|a| {
        b.with(|b| {
            let first = a.iter().zip(b).position(|(a, b)| a != b);
            first.or((done && a.len() != b.len()).then(|| a.len().min(b.len())))
        })
    })
}

/// Another cursor over a file that a decoder already uses.
pub fn reopen(file: &File, path: Option<&std::path::Path>) -> Result<File> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let _ = path;
        let own = format!("/proc/self/fd/{}", file.as_raw_fd());
        File::open(own).context("Cannot read the sound track")
    }
    #[cfg(not(target_os = "linux"))]
    {
        let copy = || {
            let mut file = file.try_clone()?;
            std::io::Seek::rewind(&mut file)?;
            let mut out = crate::pages::scratch()?;
            std::io::copy(&mut file, &mut out)?;
            anyhow::Ok(out)
        };
        // The path could name a newer file by now.
        let same = |other: &File| -> Result<bool> {
            let (a, b) = (file.metadata()?, other.metadata()?);
            Ok(a.len() == b.len() && a.modified()? == b.modified()?)
        };
        match path.map(File::open) {
            Some(Ok(other)) if same(&other)? => Ok(other),
            _ => copy().context("Cannot read the sound track"),
        }
    }
}

#[test]
fn mp3_and_aac_need_two_frames_in_a_row() {
    let mut mp3 = vec![0; 1000];
    mp3[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
    assert!(!detect(&mp3));
    mp3[417..421].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
    assert!(detect(&mp3));
    // UTF-16 text starts with a similar mark.
    assert!(!detect(&[0xff, 0xfe].repeat(500)));
}

#[test]
fn clock_waits_for_the_decoder_and_outlasts_a_short_track() {
    set_volume(100);
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        begun: OnceLock::new(),
        side: Arc::new(AtomicUsize::new(1)),
        clock: Default::default(),
        error: OnceLock::new(),
    });
    let mut mixer = Mixer::new([None, None], shared.clone(), 0., 1000);
    let mut inputs = [1, 2].map(|_| mpsc::sync_channel(4));
    mixer.inputs = [0, 1].map(|i| {
        Some(Input {
            stream: std::mem::replace(&mut inputs[i].1, mpsc::channel().1),
            ready: VecDeque::new(),
            ended: false,
        })
    });
    let [(old, _), (new, _)] = inputs;
    let mut out = [[9; 2]; 100];
    let now = Instant::now();
    let end = || shared.clock.lock().unwrap().end.as_millis();
    old.send(vec![[1000; 2]; 100]).unwrap();
    new.send(vec![[2; 2]; 60]).unwrap();
    mixer.fill(&mut out, now);
    assert_eq!((out[0], end()), ([0; 2], 0));
    shared.begun.set(now).unwrap();
    mixer.fill(&mut out, now);
    assert_eq!((out[59], out[60], end()), ([2; 2], [0; 2], 60));
    mixer.fill(&mut out, now);
    assert_eq!(end(), 60);
    drop(new);
    shared.side.store(0, Ordering::Relaxed);
    mixer.fill(&mut out, now);
    // The other version fades in.
    assert_eq!((out[0], out[20], end()), ([0; 2], [500; 2], 100));
    drop(old);
    mixer.fill(&mut out, now);
    assert_eq!((out[0], end()), ([0; 2], 200));
}
