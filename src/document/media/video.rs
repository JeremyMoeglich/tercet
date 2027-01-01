//! Optional local playback of video and audio. The decoder sees a seekable
//! descriptor, never a project path, URL, archive name or playlist.
use super::{
    Bitmap, Media, Picture, Pictures, Pixels, Side, Textures,
    audio::{self, Playback, Sound, Wave},
};
use crate::{
    format::FileInfo,
    pages::{Input, Source},
    process::{self, command},
    work::caught,
};
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    hash::{DefaultHasher, Hasher},
    io::{Read, Seek},
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

pub fn detect(b: &[u8]) -> bool {
    b.starts_with(b"\x1a\x45\xdf\xa3") // Matroska and WebM
        || b.starts_with(b"RIFF") && b.get(8..12) == Some(b"AVI ")
        || b.starts_with(b"FLV\x01")
        || b.starts_with(b"\x30\x26\xb2\x75\x8e\x66\xcf\x11") // ASF
        || b.starts_with(b"\0\0\x01\xba") // MPEG program stream
        || b.starts_with(b"THP\0") // GameCube and Wii
        || mp4(b)
}
fn mp4(b: &[u8]) -> bool {
    b.get(4..8) == Some(b"ftyp")
        && b.get(8..12).is_some_and(|brand| {
            matches!(brand, b"qt  " | b"avc1" | b"dash" | b"M4V " | b"MSNV")
                || [b"iso", b"mp4", b"3gp", b"3g2"]
                    .iter()
                    .any(|prefix| brand.starts_with(*prefix))
        })
}

#[derive(Debug)]
pub struct Problem;
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Cannot play this file")
    }
}

fn program(name: &str) -> Result<PathBuf> {
    process::on_path(name)
        .context("Install FFmpeg with ffmpeg and ffprobe on PATH to play this file")
}

pub fn input(program: &std::path::Path, file: &mut File) -> Result<Command> {
    const FORMATS: &str = "mov,matroska,webm,avi,mpeg,mpegts,asf,flv,gif,ogg,mp3,aac,flac,wav,w64,aiff,caf,wv,amr,ape,thp,ast,brstm,bfstm";
    read(program, file, FORMATS, 128 << 20)
}

/// Let FFmpeg read a file as one of the formats and nothing else. The memory
/// is what a single frame may take.
pub fn read(
    program: &std::path::Path,
    file: &mut File,
    formats: &str,
    memory: u64,
) -> Result<Command> {
    file.rewind()?;
    let mut cmd = command(program);
    cmd.env_remove("FFREPORT").stdin(file.try_clone()?).args([
        "-v",
        "error",
        "-protocol_whitelist",
        "fd",
        "-format_whitelist",
        formats,
        "-threads",
        "2",
        "-max_pixels",
        &(memory / 2).to_string(),
        "-max_alloc",
        &memory.to_string(),
    ]);
    Ok(cmd)
}

/// Start reading at this time. FFmpeg can only jump to it in a format whose
/// parts can be decoded without those before them, and not in all of Nintendo's.
/// It reads these from the start, which is quick for what fits on a disc.
pub fn seek(cmd: &mut Command, file: &File, at: f64) -> Result<()> {
    let at = format!("{at:.9}");
    let mut start = vec![];
    Input::File(file.try_clone()?, 0)
        .take(4)
        .read_to_end(&mut start)?;
    match &start[..] {
        b"THP\0" | b"STRM" | b"RSTM" | b"CSTM" | b"FSTM" => cmd.args(["-i", "fd:", "-ss", &at]),
        _ => cmd.args(["-ss", &at, "-i", "fd:"]),
    };
    Ok(())
}

pub fn failed(stderr: &[u8]) -> anyhow::Error {
    let msg = String::from_utf8_lossy(stderr);
    if msg.contains("Protocol not found") || msg.contains("Unrecognized option") {
        return anyhow::anyhow!("Update FFmpeg to a build with fd input support");
    }
    let detail = msg.lines().next().unwrap_or("Nothing could be decoded");
    // The parts of FFmpeg that pass on a problem all put their name in front.
    let detail = detail
        .rsplit_once("] ")
        .map_or(detail, |(_, reason)| reason);
    let detail = detail.strip_prefix("Decoding error: ").unwrap_or(detail);
    let detail = detail.strip_prefix("fd:: ").unwrap_or(detail);
    let detail = detail.trim_end_matches(", patches welcome");
    anyhow::anyhow!("{detail}")
}

fn ratio(text: &str) -> Option<f64> {
    let (a, b) = text.split_once(['/', ':'])?;
    let x = a.parse::<f64>().ok()? / b.parse::<f64>().ok()?;
    (x.is_finite() && x > 0.).then_some(x)
}

#[derive(Clone, Copy)]
struct Info {
    width: u32,
    height: u32,
    fps: f64,
    duration: f64,
    animation: bool,
}

pub struct Track {
    /// The size of the picture, or the codec without one.
    pub summary: String,
    pub detail: String,
    pub tags: Vec<[String; 2]>,
}

struct Probe {
    video: Option<Info>,
    audio: bool,
    duration: f64,
    track: Track,
}

fn probe(file: &mut File, ffprobe: &std::path::Path, cancel: &dyn Fn() -> bool) -> Result<Probe> {
    let mut cmd = input(ffprobe, file)?;
    cmd.args([
        "-show_entries",
        concat!(
            "stream=codec_type,codec_name,width,height,sample_aspect_ratio,",
            "avg_frame_rate,r_frame_rate,duration,sample_rate,channels,bit_rate",
            ":stream_disposition=attached_pic,timed_thumbnails,still_image",
            ":stream_tags:format=duration,bit_rate:format_tags",
            ":stream_side_data=rotation",
        ),
        "-of",
        "json",
        "-i",
        "fd:",
    ]);
    let response =
        process::collect(&mut cmd, None, 1 << 20, cancel).context("Could not read the tracks")?;
    if !response.status.success() {
        return Err(failed(&response.stderr));
    }
    let data: serde_json::Value = serde_json::from_slice(&response.stdout)?;
    let streams = data["streams"].as_array().context("No tracks")?;
    let audio = streams.iter().find(|s| s["codec_type"] == "audio");
    let duration = |track: &serde_json::Value| {
        [&track["duration"], &data["format"]["duration"]]
            .into_iter()
            .filter_map(|s| s.as_str()?.parse::<f64>().ok())
            .find(|d| *d > 0. && *d <= 31. * 86400.)
            .context("The file has no usable duration")
    };
    // Match ffmpeg's V:0, excluding cover art, thumbnails and stills.
    let video = streams.iter().find(|s| {
        s["codec_type"] == "video"
            && ["attached_pic", "timed_thumbnails", "still_image"]
                .iter()
                .all(|&k| s["disposition"][k].as_u64().unwrap_or_default() == 0)
    });
    let Some(v) = video else {
        let track = audio.context("No playable track")?;
        let duration = duration(track)?;
        return Ok(Probe {
            video: None,
            audio: true,
            duration,
            track: describe(track, &data["format"], duration),
        });
    };
    let dimension = |key: &str| {
        v[key]
            .as_u64()
            .filter(|n| (1..=32768).contains(n))
            .context("No playable video track")
    };
    let (width, height) = (dimension("width")?, dimension("height")?);
    let duration = duration(v)?;
    let animation = v["codec_name"] == "gif";
    let mut rates = ["avg_frame_rate", "r_frame_rate"];
    if animation {
        // Its frames can last for seconds or for a moment. Take the rate that
        // shows them all.
        rates.reverse();
    }
    let fps = rates
        .iter()
        .find_map(|k| ratio(v[k].as_str()?))
        .unwrap_or(30.);
    let sar = v["sample_aspect_ratio"]
        .as_str()
        .and_then(ratio)
        .unwrap_or(1.)
        .clamp(0.01, 100.);
    let (mut w, mut h) = (width as f64 * sar, height as f64);
    if v["side_data_list"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| {
            m["rotation"]
                .as_i64()
                .is_some_and(|a| a.rem_euclid(180) == 90)
        })
    {
        std::mem::swap(&mut w, &mut h);
    }
    let scale = (1920. / w.max(h)).min(1080. / w.min(h)).min(1.);
    let meta = Info {
        width: (w * scale).round().max(1.) as u32,
        height: (h * scale).round().max(1.) as u32,
        fps: fps.clamp(1., 60.),
        duration,
        animation,
    };
    let codec = v["codec_name"].as_str().unwrap_or("Video").to_uppercase();
    let dimensions = format!("{width} × {height}");
    let sound = if audio.is_some() { "   ·   Sound" } else { "" };
    let detail = format!(
        "{codec}   ·   {dimensions}   ·   {fps:.2} fps   ·   {}{sound}",
        clock(duration)
    );
    Ok(Probe {
        video: Some(meta),
        audio: audio.is_some(),
        duration,
        track: Track {
            summary: dimensions,
            detail,
            tags: vec![],
        },
    })
}

fn describe(track: &serde_json::Value, file: &serde_json::Value, duration: f64) -> Track {
    let number = |v: &serde_json::Value| v.as_str()?.parse::<f64>().ok().filter(|n| *n > 0.);
    let codec = track["codec_name"].as_str().unwrap_or("Audio");
    let codec = if codec.starts_with("pcm") {
        "PCM".into()
    } else {
        codec.to_uppercase()
    };
    let mut detail = codec.clone();
    let mut add = |text: String| detail.push_str(&format!("   ·   {text}"));
    if let Some(hz) = number(&track["sample_rate"]) {
        add(format!("{} kHz", hz / 1000.));
    }
    match track["channels"].as_u64() {
        Some(1) => add("Mono".into()),
        Some(2) => add("Stereo".into()),
        Some(n) => add(format!("{n} channels")),
        None => (),
    }
    if let Some(bits) = number(&track["bit_rate"]).or_else(|| number(&file["bit_rate"])) {
        add(format!("{:.0} kb/s", bits / 1000.));
    }
    add(clock(duration));
    // Ogg keeps its tags with the track. The case of a name is up to the format.
    let mut tags = vec![];
    for name in ["title", "artist", "album", "track", "date", "genre"] {
        let tag = [&file["tags"], &track["tags"]]
            .into_iter()
            .filter_map(|tags| tags.as_object())
            .flatten()
            .find(|(key, _)| key.eq_ignore_ascii_case(name));
        if let Some(text) = tag.and_then(|(_, value)| value.as_str()) {
            tags.push([name.into(), text.into()]);
        }
    }
    Track {
        summary: codec,
        detail,
        tags,
    }
}

type PixelsRx = mpsc::Receiver<Result<Vec<u8>>>;
struct Decode {
    at: f64,
    fps: f64,
    play: bool,
    live: Weak<()>,
    output: mpsc::SyncSender<Result<Vec<u8>>>,
}

impl Decode {
    fn run(&self, program: &std::path::Path, file: &mut File, meta: Info) -> Result<()> {
        let mut cmd = input(program, file)?;
        let last = ((meta.duration * self.fps).round() - 1.).max(0.);
        let at = self.at.min(last / self.fps);
        let (w, h) = (meta.width, meta.height);
        let filter = format!("fps={:.9}:start_time=0,scale={w}:{h},setsar=1", self.fps);
        cmd.args([
            "-nostdin",
            // Give the fps filter the frame *before* a seek too. Dropping
            // it would show the next sample when the two rates differ.
            "-noaccurate_seek",
        ]);
        seek(&mut cmd, file, at)?;
        cmd.args([
            "-map",
            "0:V:0",
            "-an",
            "-sn",
            "-dn",
            "-threads",
            "1",
            "-filter_threads",
            "1",
            "-vf",
            &filter,
        ]);
        if !self.play || self.at >= meta.duration {
            cmd.args(["-frames:v", "1"]);
        }
        cmd.args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"]);
        let (any, stopped, status, err) = process::pipe(
            &mut cmd,
            None,
            || self.live.strong_count() == 0,
            |mut out| {
                let mut any = false;
                loop {
                    let mut pixels = vec![0; (w * h * 4) as usize];
                    let n = out.read(&mut pixels)?;
                    if n == 0 {
                        break;
                    }
                    out.read_exact(&mut pixels[n..])?;
                    any = true;
                    if self.output.send(Ok(pixels)).is_err() {
                        return Ok((any, true));
                    }
                }
                Ok((any, false))
            },
        )?;
        if !stopped && (!any || !status.success()) {
            return Err(failed(&err));
        }
        Ok(())
    }
}

/// What tells after a refresh whether a file is still the one that is open. One
/// on disk can be too large to read again for that.
#[derive(PartialEq)]
enum Content {
    Disk(PathBuf, u64, SystemTime),
    Hash(u64),
}

impl Content {
    fn of(file: &File, path: Option<PathBuf>, cancel: &dyn Fn() -> bool) -> Result<Self> {
        if let Some(path) = path {
            let info = file.metadata()?;
            return Ok(Self::Disk(path, info.len(), info.modified()?));
        }
        let mut hash = DefaultHasher::new();
        let mut file = Input::File(file.try_clone()?, 0);
        let mut buffer = vec![0; 1 << 20];
        loop {
            ensure!(!cancel(), "Cancelled");
            let n = file.read(&mut buffer)?;
            if n == 0 {
                return Ok(Self::Hash(hash.finish()));
            }
            hash.write(&buffer[..n]);
        }
    }
}

/// The two versions that a player has open. A refresh hands them to the reader,
/// so that whatever is still the same plays on.
pub type Clips = [Option<Arc<Clip>>; 2];

pub struct Clip {
    content: Content,
    film: Option<Film>,
    sound: Option<Sound>,
    /// Only drawn when there is no picture.
    wave: Option<Arc<Wave>>,
    duration: f64,
    track: Track,
}

struct Film {
    commands: Option<mpsc::Sender<Decode>>,
    worker: Option<std::thread::JoinHandle<()>>,
    bitmap: Arc<Bitmap>,
    picture: Arc<Picture>,
    info: Info,
}

impl Drop for Film {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Clip {
    fn open(
        textures: &Textures,
        source: Source,
        program: PathBuf,
        ffprobe: &std::path::Path,
        known: Option<&Arc<Self>>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Arc<Self>> {
        let path = source.path.clone();
        let mut file = source.into_file(cancel)?;
        let content = Content::of(&file, path.clone(), cancel)?;
        if let Some(known) = known.filter(|known| known.content == content) {
            return Ok(known.clone());
        }
        let probe = probe(&mut file, ffprobe, cancel)?;
        let track = |program| {
            let file = audio::reopen(&file, path.as_deref())?;
            anyhow::Ok(Sound::new(program, file))
        };
        let sound = probe.audio.then(|| track(program.clone())).transpose()?;
        let wave = if probe.video.is_none() {
            Some(Wave::read(track(program.clone())?, probe.duration))
        } else {
            None
        };
        let film = probe
            .video
            .map(|info| Film::open(textures, file, program, info));
        Ok(Arc::new(Self {
            content,
            film,
            sound,
            wave,
            duration: probe.duration,
            track: probe.track,
        }))
    }
}

impl Film {
    fn open(textures: &Textures, mut file: File, program: PathBuf, info: Info) -> Self {
        let bitmap = Arc::new(textures.blank(info.width, info.height, !info.animation));
        let picture = Arc::new(Picture {
            // Match the framing when a revision only changes resolution.
            size: eframe::egui::vec2(info.width as f32, info.height as f32)
                * (1920. / info.width.max(info.height) as f32),
            pixels: Pixels::Bitmap(bitmap.clone()),
            lossy: true,
            animated: false,
        });
        // A cloned descriptor shares a cursor. Finish reaping the previous
        // decoder before rewinding the same file for the next seek.
        let (tx, rx) = mpsc::channel::<Decode>();
        let worker = std::thread::spawn(move || {
            for request in rx {
                if request.live.strong_count() > 0
                    && let Err(e) = caught(|| request.run(&program, &mut file, info)).flatten()
                {
                    let _ = request.output.send(Err(e));
                }
            }
        });
        Self {
            commands: Some(tx),
            worker: Some(worker),
            bitmap,
            picture,
            info,
        }
    }
}

struct Frames {
    stream: PixelsRx,
    ready: Option<Vec<u8>>,
}
struct Session {
    _live: Arc<()>,
    sound: Option<Playback>,
    frames: [Option<Frames>; 2],
    play: bool,
    next: usize,
    pending: Option<usize>,
    started: Option<(Instant, usize)>,
    waiting: Instant,
    // What an animated image goes on with. Its decoder starts once the one
    // before has nothing left to do, so nobody waits for it.
    again: Option<Box<Session>>,
}

impl Session {
    // Time that passed since playback started. Follow the sound, or the
    // system's clock when there is none.
    fn elapsed(&self) -> f64 {
        let heard = self.sound.as_ref().and_then(Playback::elapsed);
        let start = self.started.map(|(start, _)| start.elapsed());
        heard.or(start).unwrap_or_default().as_secs_f64()
    }
}

pub struct Player {
    // Drop the receivers before joining the workers, including on exit.
    session: Option<Session>,
    clips: Clips,
    textures: Textures,
    frame: usize,
    fps: f64,
    last: usize,
    duration: f64,
    /// Whether any version has a picture.
    pub visual: bool,
    /// An animated image repeats and can be transparent.
    pub animation: bool,
    /// The version whose sound plays.
    side: Arc<AtomicUsize>,
    problem: Option<String>,
}

impl Player {
    pub fn open(
        textures: &Textures,
        sources: [Option<Source>; 2],
        file_info: FileInfo,
        ms: usize,
        known: &Clips,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Pictures> {
        let (ffmpeg, ffprobe) = (program("ffmpeg")?, program("ffprobe")?);
        let mut clips = Clips::default();
        let (mut duration, mut fps) = (0f64, 0f64);
        for (i, src) in sources.into_iter().enumerate() {
            let Some(src) = src.filter(|s| s.size > 0) else {
                continue;
            };
            let known = known[i].as_ref();
            let clip = Clip::open(textures, src, ffmpeg.clone(), &ffprobe, known, cancel)
                .context(Side(i))?;
            duration = duration.max(clip.duration);
            fps = fps.max(clip.film.as_ref().map_or(0., |film| film.info.fps));
            clips[i] = Some(clip);
        }
        ensure!(duration > 0., "Empty file");
        let visual = fps > 0.;
        if !visual {
            // Without a picture, steps only need to look smooth.
            fps = 100.;
        }
        let audible = clips[1].as_ref().is_some_and(|clip| clip.sound.is_some());
        let side = usize::from(audible);
        let last = ((duration * fps).round() as usize).saturating_sub(1);
        let mut films = clips.iter().flatten().filter_map(|c| c.film.as_ref());
        let animation = last > 0 && films.any(|film| film.info.animation);
        let mut player = Self {
            session: None,
            clips,
            textures: textures.clone(),
            frame: 0,
            fps,
            last,
            duration,
            visual,
            animation,
            side: Arc::new(AtomicUsize::new(side)),
            problem: None,
        };
        player.seek((ms as f64 * fps / 1000.).round() as usize, false);
        let film = |clip: &Option<Arc<Clip>>| Some(clip.as_ref()?.film.as_ref()?.picture.clone());
        Ok(Pictures {
            pics: player.clips.each_ref().map(film),
            file_info,
            media: Media::Video(Box::new(player)),
        })
    }

    pub fn clips(&self) -> Clips {
        self.clips.clone()
    }

    /// Take over from the player that was open before a refresh.
    pub fn follow(&mut self, old: &mut Self) {
        let same = |(a, b): (&Option<Arc<Clip>>, &Option<Arc<Clip>>)| match (a, b) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if self.clips.iter().zip(&old.clips).all(same) {
            std::mem::swap(self, old);
            return;
        }
        let side = old.side.load(Ordering::Relaxed);
        if self.clips[side].as_ref().is_some_and(|c| c.sound.is_some()) {
            self.side.store(side, Ordering::Relaxed);
        }
        let play = old.session.as_ref().is_some_and(|s| s.play);
        self.seek((old.time() * self.fps).round() as usize, play);
    }

    /// The versions that have something to show by now.
    pub fn pictures(&self) -> [Option<&Arc<Picture>>; 2] {
        self.clips.each_ref().map(|clip| {
            let film = clip.as_ref()?.film.as_ref()?;
            film.bitmap.written().then_some(&film.picture)
        })
    }

    fn target(&self) -> usize {
        self.session
            .as_ref()
            .filter(|s| s.started.is_none())
            .map_or(self.frame, |s| s.pending.unwrap_or(s.next))
    }

    pub fn position(&self) -> usize {
        (self.target() as f64 * 1000. / self.fps).round() as usize
    }

    pub fn tracks(&self) -> [Option<&Track>; 2] {
        self.clips.each_ref().map(|c| c.as_ref().map(|c| &c.track))
    }

    pub fn waves(&self) -> [Option<&Wave>; 2] {
        self.clips
            .each_ref()
            .map(|c| c.as_ref().and_then(|c| c.wave.as_deref()))
    }

    /// Whether this version has sound, and whether it's the one to hear.
    pub fn sound(&self, side: usize) -> Option<bool> {
        self.clips[side].as_ref()?.sound.as_ref()?;
        Some(self.side.load(Ordering::Relaxed) == side && !audio::muted())
    }

    /// Hear this version, or nothing if it was already playing.
    pub fn listen(&self, side: usize) {
        let on = self.sound(side) == Some(true);
        self.side.store(side, Ordering::Relaxed);
        audio::mute(on);
    }

    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    pub fn duration(&self) -> f64 {
        self.duration
    }

    pub fn time(&self) -> f64 {
        self.target() as f64 / self.fps
    }

    /// Move to a time in seconds without stopping.
    pub fn jump(&mut self, time: f64) {
        let frame = self.at(time);
        if frame != self.target() {
            self.seek(frame, self.playing());
        }
    }

    fn at(&self, time: f64) -> usize {
        ((time * self.fps).round() as usize).min(self.last)
    }

    fn seek(&mut self, frame: usize, play: bool) {
        let frame = frame.min(self.last);
        // Keep the first pair in flight. Rapid drags or repeated arrow keys
        // replace only the destination, so decoding can still make progress.
        if let Some(s) = &mut self.session
            && s.started.is_none()
            && s.play == play
        {
            s.pending = (s.next != frame).then_some(frame);
            return;
        }
        if !self.visual && !play {
            self.session = None;
            self.frame = frame;
            return;
        }
        // Stop the old sound before the new one starts.
        self.session = None;
        let mut session = self.start(frame, play);
        if play && self.animation {
            session.again = Some(Box::new(self.start(0, true)));
        }
        self.session = Some(session);
    }

    fn start(&self, frame: usize, play: bool) -> Session {
        let sounds = self
            .clips
            .each_ref()
            .map(|c| c.as_ref().and_then(|c| c.sound.clone()));
        let sound = (play && sounds.iter().any(Option::is_some))
            .then(|| Playback::start(sounds, self.side.clone(), frame as f64 / self.fps));
        if let Some(sound) = sound.as_ref().filter(|_| !self.visual) {
            sound.begin();
        }
        let live = Arc::new(());
        let frames = self.clips.each_ref().map(|clip| {
            let clip = clip.as_ref()?.film.as_ref()?;
            // Backpressure keeps prefetched frames bounded. Dropping this
            // session also releases a decoder blocked on a full channel.
            let (output, stream) = mpsc::sync_channel(2);
            let _ = clip.commands.as_ref()?.send(Decode {
                at: frame as f64 / self.fps,
                fps: self.fps,
                play,
                live: Arc::downgrade(&live),
                output,
            });
            Some(Frames {
                stream,
                ready: None,
            })
        });
        Session {
            _live: live,
            sound,
            frames,
            play,
            next: frame,
            pending: None,
            started: None,
            waiting: Instant::now(),
            again: None,
        }
    }

    pub fn ended(&self, side: usize) -> bool {
        self.clips[side]
            .as_ref()
            .is_some_and(|clip| self.frame as f64 / self.fps >= clip.duration)
    }

    /// Go on to the frame that is due.
    pub fn advance(&mut self, ctx: &eframe::egui::Context) -> Result<()> {
        if let Some(delay) = self.tick().context(Problem)? {
            ctx.request_repaint_after(delay);
        }
        Ok(())
    }

    fn tick(&mut self) -> Result<Option<Duration>> {
        let Some(s) = &mut self.session else {
            return Ok(None);
        };
        let now = Instant::now();
        if let Some(error) = s.sound.as_ref().and_then(Playback::error) {
            self.problem = Some(error.into());
        }
        let elapsed = s.elapsed();
        if !self.visual {
            // Until something is heard, only remember the latest position.
            if s.started.is_none() && (elapsed > 0. || self.problem.is_some()) {
                s.started = Some((now, s.next));
            }
            let Some((_, base)) = s.started else {
                return Ok(Some(Duration::from_millis(6)));
            };
            if let Some(frame) = s.pending {
                self.session = None;
                self.seek(frame, true);
                return Ok(Some(Duration::ZERO));
            }
            self.frame = (base + (elapsed * self.fps) as usize).min(self.last);
            if self.frame == self.last {
                self.session = None;
                return Ok(None);
            }
            return Ok(Some(Duration::from_millis(16)));
        }
        let target = s
            .started
            .map_or(s.next, |(_, base)| base + (elapsed * self.fps) as usize)
            .min(self.last);
        // Keep real time on a slower display. Present only the newest
        // complete pair due on this paint, holding a shorter clip at its end.
        let mut latest = [None, None];
        let mut done = false;
        'advance: while s.next <= target {
            for (i, slot) in s.frames.iter_mut().enumerate() {
                if let Some(f) = slot
                    && f.ready.is_none()
                {
                    match f.stream.try_recv() {
                        Ok(v) => f.ready = Some(v.context(Side(i))?),
                        Err(mpsc::TryRecvError::Disconnected) => *slot = None,
                        Err(mpsc::TryRecvError::Empty) => {
                            if s.waiting.elapsed() >= Duration::from_secs(15) {
                                return Err(anyhow::anyhow!("Video decoder stalled"))
                                    .context(Side(i));
                            }
                            break 'advance;
                        }
                    }
                }
            }
            if s.frames.iter().all(Option::is_none) {
                done = true;
                break;
            }
            for (dst, slot) in latest.iter_mut().zip(&mut s.frames) {
                if let Some(f) = slot {
                    *dst = f.ready.take();
                }
            }
            self.frame = s.next;
            let ended = self.frame >= self.last && !self.animation;
            if s.pending.is_some() || !s.play || ended {
                done = true;
                break;
            }
            s.next += 1;
            s.waiting = now;
            if s.started.is_none() {
                s.started = Some((now, self.frame));
                if let Some(sound) = &s.sound {
                    sound.begin();
                }
            }
        }
        for (clip, pixels) in self.clips.iter().zip(latest) {
            let film = clip.as_ref().and_then(|c| c.film.as_ref());
            if let (Some(film), Some(data)) = (film, pixels) {
                self.textures
                    .write(&film.bitmap, &data, !film.info.animation);
            }
        }
        if done {
            let (pending, play) = (s.pending, s.play);
            self.session = None;
            if let Some(frame) = pending {
                self.seek(frame, play);
                return Ok(Some(Duration::ZERO));
            }
            return Ok(None);
        }
        if s.next <= target {
            return Ok(Some(Duration::from_millis(6)));
        }
        let (_, base) = s.started.unwrap();
        let due = (s.next - base) as f64 / self.fps - s.elapsed();
        if due <= 0.
            && s.next > self.last
            && let Some(mut session) = s.again.take()
        {
            session.waiting = now;
            session.again = Some(Box::new(self.start(0, true)));
            self.session = Some(*session);
            return Ok(Some(Duration::ZERO));
        }
        Ok(Some(Duration::from_secs_f64(due.max(0.))))
    }
}

pub fn clock(time: f64) -> String {
    let ms = (time * 1000.).round() as u64;
    let (minutes, seconds) = (ms / 60_000, ms / 1000 % 60);
    if minutes >= 60 {
        format!(
            "{}:{:02}:{seconds:02}.{:03}",
            minutes / 60,
            minutes % 60,
            ms % 1000
        )
    } else {
        format!("{minutes}:{seconds:02}.{:03}", ms % 1000)
    }
}

impl Player {
    pub fn playing(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.play)
    }

    pub fn toggle_title(&self) -> &'static str {
        if self.playing() { "Pause" } else { "Play" }
    }

    /// Play or pause. At the end, it starts over.
    pub fn toggle(&mut self) {
        self.toggle_at(self.target());
    }

    fn toggle_at(&mut self, target: usize) {
        let play = !self.playing();
        let over = play && target == self.last;
        self.go(if over { 0 } else { target }, play);
    }

    /// Play from a time in seconds.
    pub fn play_from(&mut self, time: f64) {
        self.go(self.at(time), true);
    }

    fn go(&mut self, target: usize, play: bool) {
        if target == self.target() && play == self.playing() {
            return;
        }
        if target == self.frame
            && !play
            && self.session.as_ref().is_some_and(|s| s.started.is_some())
        {
            self.session = None;
        } else {
            self.seek(target, play)
        }
    }

    pub fn controls(
        &mut self,
        ui: &mut eframe::egui::Ui,
        bar: eframe::egui::Rect,
        icons: &crate::icons::Icons,
        settled: &mut u8,
        active: bool,
    ) {
        use crate::{
            icons::Icon,
            theme::{ACCENT, BORDER, DIM, label},
        };
        use eframe::egui::*;
        let playing = self.playing();
        let mut toggle = false;
        let before = self.target();
        let mut target = before;
        let mut play = playing;
        // Without a picture there is nothing to see in a single step.
        let [step, skip] = if self.visual {
            [1., self.fps * 5.]
        } else {
            [500., 3000.]
        };
        if active && !ui.ctx().egui_wants_keyboard_input() && !Popup::is_any_open(ui.ctx()) {
            ui.input(|i| {
                for (key, m, repeat) in crate::keys::presses(i) {
                    if m.command || m.ctrl || m.alt {
                        continue;
                    }
                    let louder = match key {
                        Key::ArrowUp => 5,
                        Key::ArrowDown => -5,
                        _ => 0,
                    };
                    if louder != 0 {
                        let volume = audio::volume().saturating_add_signed(louder).min(100);
                        audio::set_volume(volume);
                        audio::settle_volume(settled);
                        continue;
                    }
                    let by = if m.shift { skip } else { step }.round() as usize;
                    target = match key {
                        Key::Space if !repeat => {
                            toggle = true;
                            continue;
                        }
                        Key::M if !repeat => {
                            audio::mute(!audio::muted());
                            continue;
                        }
                        Key::ArrowLeft => target.saturating_sub(by),
                        Key::ArrowRight => (target + by).min(self.last),
                        Key::Home => 0,
                        Key::End => self.last,
                        _ => continue,
                    };
                    play &= !self.visual;
                }
            });
        }
        let row = UiBuilder::new()
            .max_rect(bar.shrink2(vec2(8., 0.)))
            .layout(Layout::left_to_right(Align::Center));
        let help = if self.visual {
            "← / →   Step through frames\nShift+← / →   Skip five seconds\nHome / End   First or last frame"
        } else {
            "← / →   Skip five seconds\nShift+← / →   Skip half a minute\nHome / End   Start or end"
        };
        ui.scope_builder(row, |ui| {
            let icon = if playing { Icon::Pause } else { Icon::Play };
            toggle |= icons
                .button(ui, icon, "", false)
                .on_hover_text(format!("{}   Space", self.toggle_title()))
                .clicked();
            let time = clock(self.frame as f64 / self.fps);
            ui.label(label(time, ACCENT).monospace())
                .on_hover_text(help);
            let duration = clock(self.duration);
            let width = (ui.available_width() - duration.len() as f32 * 8.6 - 12.).max(40.);
            let (rect, seek) = ui.allocate_exact_size(vec2(width, 28.), Sense::click_and_drag());
            let track = rect.shrink2(vec2(6., 12.));
            let frame = |at: Pos2| {
                (remap_clamp(at.x, track.x_range(), 0.0..=1.) * self.last as f32).round() as usize
            };
            if (seek.dragged() || seek.drag_stopped() || seek.clicked())
                && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
            {
                target = frame(pos);
            }
            if let Some(pos) = seek.hover_pos() {
                seek.on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(clock(frame(pos) as f64 / self.fps));
            }
            let x = track.left() + track.width() * target as f32 / self.last.max(1) as f32;
            ui.painter().rect_filled(track, 2, BORDER);
            ui.painter().rect_filled(
                Rect::from_min_max(track.min, pos2(x, track.bottom())),
                2,
                ACCENT,
            );
            ui.painter()
                .circle_filled(pos2(x, track.center().y), 5., ACCENT);
            ui.label(label(duration, DIM).monospace());
        });
        if toggle {
            self.toggle_at(target);
        } else {
            self.go(target, play);
        }
        if toggle || target != before {
            ui.ctx().request_repaint();
        }
    }
}

#[test]
fn a_refresh_only_replaces_a_file_that_was_written_to() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("clip.mp4");
    let on_disk = || Content::of(&File::open(&path)?, Some(path.clone()), &|| false);
    std::fs::write(&path, "first")?;
    let open = on_disk()?;
    assert!(open == on_disk()?);
    // As long as before, and maybe within the same tick of the clock.
    std::fs::write(&path, "other")?;
    let later = SystemTime::now() + Duration::from_secs(1);
    File::options()
        .write(true)
        .open(&path)?
        .set_modified(later)?;
    assert!(open != on_disk()?);

    // What Git has stored is copied again for every refresh.
    let stored = |data: &[u8]| Content::of(&crate::pages::unnamed(data, false)?, None, &|| false);
    assert!(stored(b"first")? == stored(b"first")?);
    assert!(stored(b"first")? != stored(b"other")?);
    Ok(())
}
