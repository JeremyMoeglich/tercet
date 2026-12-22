//! Optional local video decoding. The decoder sees a seekable descriptor,
//! never a project path, URL, archive name or playlist.
use super::{Media, Picture, Pictures, Pixels, Side, Texture, texture, upload};
use crate::{
    pages::{FileInfo, Source},
    process::{self, command},
};
use anyhow::{Context, Result, ensure};
use eframe::egui_wgpu::RenderState;
use std::{
    fs::File,
    io::{Read, Seek},
    path::PathBuf,
    process::Command,
    sync::{Arc, Weak, mpsc},
    time::{Duration, Instant},
};

pub fn detect(b: &[u8]) -> bool {
    b.starts_with(b"\x1a\x45\xdf\xa3") // Matroska and WebM
        || b.starts_with(b"RIFF") && b.get(8..12) == Some(b"AVI ")
        || b.starts_with(b"FLV\x01")
        || b.starts_with(b"\x30\x26\xb2\x75\x8e\x66\xcf\x11") // ASF
        || b.starts_with(b"\0\0\x01\xba") // MPEG program stream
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
        f.write_str("Cannot preview video")
    }
}

fn program(name: &str) -> Result<PathBuf> {
    let path = process::on_path(name);
    #[cfg(target_os = "macos")]
    let path = path.or_else(|| {
        ["/opt/homebrew/bin", "/usr/local/bin"]
            .iter()
            .find_map(|dir| process::launcher(PathBuf::from(dir).join(name)))
    });
    path.context("Install FFmpeg with ffmpeg and ffprobe on PATH to play videos")
}

fn input(program: &std::path::Path, file: &mut File) -> Result<Command> {
    file.rewind()?;
    let mut cmd = command(program);
    cmd.env_remove("FFREPORT").stdin(file.try_clone()?).args([
        "-v",
        "error",
        "-protocol_whitelist",
        "fd",
        "-format_whitelist",
        "mov,matroska,webm,avi,mpeg,mpegts,asf,flv,ogg",
        "-threads",
        "2",
        "-max_pixels",
        "67108864",
        "-max_alloc",
        "134217728",
    ]);
    Ok(cmd)
}

fn failed(stderr: &[u8]) -> anyhow::Error {
    let msg = String::from_utf8_lossy(stderr);
    if msg.contains("Protocol not found") || msg.contains("Unrecognized option") {
        return anyhow::anyhow!("Update FFmpeg to a build with fd input support");
    }
    let detail = msg.lines().next().unwrap_or("No video frames decoded");
    let detail = detail.split_once("] ").map_or(detail, |(_, reason)| reason);
    let detail = detail.strip_prefix("fd:: ").unwrap_or(detail);
    anyhow::anyhow!("{}", detail.chars().take(240).collect::<String>())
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
}

pub struct Track {
    pub dimensions: String,
    pub audio: bool,
    pub detail: String,
}

fn probe(
    file: &mut File,
    ffprobe: &std::path::Path,
    cancel: &dyn Fn() -> bool,
) -> Result<(Info, Track)> {
    let mut cmd = input(ffprobe, file)?;
    cmd.args([
        "-show_entries",
        concat!(
            "stream=codec_type,codec_name,width,height,sample_aspect_ratio,",
            "avg_frame_rate,r_frame_rate,duration",
            ":stream_disposition=attached_pic,timed_thumbnails,still_image",
            ":format=duration:stream_side_data=rotation",
        ),
        "-of",
        "json",
        "-i",
        "fd:",
    ]);
    let deadline = Instant::now() + Duration::from_secs(12);
    let response = process::collect(&mut cmd, None, 65536, || {
        cancel() || Instant::now() > deadline
    })
    .context("Could not read video information")?;
    if !response.status.success() {
        return Err(failed(&response.stderr));
    }
    let data: serde_json::Value = serde_json::from_slice(&response.stdout)?;
    let streams = data["streams"].as_array().context("No tracks")?;
    let audio = streams.iter().any(|s| s["codec_type"] == "audio");
    // Match ffmpeg's V:0, excluding cover art, thumbnails and stills.
    let v = streams
        .iter()
        .find(|s| {
            s["codec_type"] == "video"
                && ["attached_pic", "timed_thumbnails", "still_image"]
                    .iter()
                    .all(|&k| s["disposition"][k].as_u64().unwrap_or_default() == 0)
        })
        .context("No playable video track")?;
    let dimension = |key: &str| {
        v[key]
            .as_u64()
            .filter(|n| (1..=32768).contains(n))
            .context("No playable video track")
    };
    let (width, height) = (dimension("width")?, dimension("height")?);
    let duration = [&v["duration"], &data["format"]["duration"]]
        .into_iter()
        .filter_map(|s| s.as_str()?.parse::<f64>().ok())
        .find(|d| *d > 0. && *d <= 31. * 86400.)
        .context("The video has no usable duration")?;
    let fps = ["avg_frame_rate", "r_frame_rate"]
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
    };
    let codec = v["codec_name"].as_str().unwrap_or("Video").to_uppercase();
    let dimensions = format!("{width} × {height}");
    let sound = if audio { "   ·   Audio muted" } else { "" };
    let detail = format!(
        "{codec}   ·   {dimensions}   ·   {fps:.2} fps   ·   {}{sound}",
        clock(duration)
    );
    Ok((
        meta,
        Track {
            dimensions,
            audio,
            detail,
        },
    ))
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
            "-ss",
            &format!("{at:.9}"),
            "-i",
            "fd:",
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

struct Clip {
    commands: Option<mpsc::Sender<Decode>>,
    worker: Option<std::thread::JoinHandle<()>>,
    texture: wgpu::Texture,
    info: Info,
    track: Track,
}

impl Drop for Clip {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Clip {
    fn open(
        gpu: &RenderState,
        source: Source,
        program: PathBuf,
        ffprobe: &std::path::Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(Self, Arc<Picture>)> {
        let mut file = source.into_file(cancel)?;
        let (info, track) = probe(&mut file, ffprobe, cancel)?;
        let texture = texture(gpu, info.width, info.height, wgpu::TextureUsages::COPY_DST);
        let picture = Arc::new(Picture {
            // Match the framing when a revision only changes resolution.
            size: eframe::egui::vec2(info.width as f32, info.height as f32)
                * (1920. / info.width.max(info.height) as f32),
            pixels: Pixels::Bitmap(Texture::register(
                gpu,
                &texture.create_view(&Default::default()),
            )),
        });
        // A cloned descriptor shares a cursor. Finish reaping the previous
        // decoder before rewinding the same file for the next seek.
        let (tx, rx) = mpsc::channel::<Decode>();
        let worker = std::thread::spawn(move || {
            for request in rx {
                if request.live.strong_count() > 0
                    && let Err(e) = request.run(&program, &mut file, info)
                {
                    let _ = request.output.send(Err(e));
                }
            }
        });
        Ok((
            Self {
                commands: Some(tx),
                worker: Some(worker),
                texture,
                info,
                track,
            },
            picture,
        ))
    }
}

struct Frames {
    stream: PixelsRx,
    ready: Option<Vec<u8>>,
}
struct Session {
    _live: Arc<()>,
    frames: [Option<Frames>; 2],
    play: bool,
    next: usize,
    pending: Option<usize>,
    started: Option<(Instant, usize)>,
    waiting: Instant,
}

pub struct Player {
    // Drop the receivers before joining the workers, including on exit.
    session: Option<Session>,
    clips: [Option<Clip>; 2],
    queue: wgpu::Queue,
    frame: usize,
    fps: f64,
    last: usize,
    duration: f64,
}

impl Player {
    pub fn open(
        gpu: &RenderState,
        sources: [Option<Source>; 2],
        file_info: FileInfo,
        ms: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Pictures> {
        let (ffmpeg, ffprobe) = (program("ffmpeg")?, program("ffprobe")?);
        let mut pics = [None, None];
        let mut clips = [None, None];
        let (mut duration, mut fps) = (0f64, 0f64);
        for (i, src) in sources.into_iter().enumerate() {
            let Some(src) = src.filter(|s| s.size > 0) else {
                continue;
            };
            let (clip, picture) =
                Clip::open(gpu, src, ffmpeg.clone(), &ffprobe, cancel).context(Side(i))?;
            duration = duration.max(clip.info.duration);
            fps = fps.max(clip.info.fps);
            clips[i] = Some(clip);
            pics[i] = Some(picture);
        }
        ensure!(duration > 0., "Empty video");
        let last = ((duration * fps).round() as usize).saturating_sub(1);
        let mut player = Self {
            session: None,
            clips,
            queue: gpu.queue.clone(),
            frame: 0,
            fps,
            last,
            duration,
        };
        player.seek((ms as f64 * fps / 1000.).round() as usize, false);
        Ok(Pictures {
            pics,
            file_info,
            media: Media::Video(Box::new(player)),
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
        let live = Arc::new(());
        let frames = self.clips.each_ref().map(|clip| {
            let clip = clip.as_ref()?;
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
        self.session = Some(Session {
            _live: live,
            frames,
            play,
            next: frame,
            pending: None,
            started: None,
            waiting: Instant::now(),
        });
    }

    pub fn ended(&self, side: usize) -> bool {
        self.clips[side]
            .as_ref()
            .is_some_and(|clip| self.frame as f64 / self.fps >= clip.info.duration)
    }

    fn tick(&mut self) -> Result<Option<Duration>> {
        let Some(s) = &mut self.session else {
            return Ok(None);
        };
        let now = Instant::now();
        let target = s
            .started
            .map_or(s.next, |(start, base)| {
                base + (now.duration_since(start).as_secs_f64() * self.fps) as usize
            })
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
            if s.pending.is_some() || !s.play || self.frame >= self.last {
                done = true;
                break;
            }
            s.next += 1;
            s.waiting = now;
            s.started.get_or_insert((now, self.frame));
        }
        for (clip, pixels) in self.clips.iter().zip(latest) {
            if let (Some(c), Some(data)) = (clip, pixels) {
                upload(&self.queue, &c.texture, &data);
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
        let (start, base) = s.started.unwrap();
        let due = (s.next - base) as f64 / self.fps - start.elapsed().as_secs_f64();
        Ok(Some(Duration::from_secs_f64(due.max(0.))))
    }
}

fn clock(time: f64) -> String {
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
    pub fn controls(
        &mut self,
        ui: &mut eframe::egui::Ui,
        bar: eframe::egui::Rect,
        icons: &crate::icons::Icons,
        active: bool,
    ) -> Result<()> {
        use crate::{
            icons::Icon,
            theme::{ACCENT, BORDER, DIM, label},
        };
        use eframe::egui::*;
        if let Some(delay) = self.tick().context(Problem)? {
            ui.ctx().request_repaint_after(delay);
        }
        let playing = self.session.as_ref().is_some_and(|s| s.play);
        let mut toggle = false;
        let mut target = self.target();
        let mut play = playing;
        if active && !ui.ctx().egui_wants_keyboard_input() && !Popup::is_any_open(ui.ctx()) {
            ui.input(|i| {
                for (key, m, repeat) in crate::keys::presses(i) {
                    if m.command || m.ctrl || m.alt {
                        continue;
                    }
                    let by = if m.shift {
                        (self.fps * 5.).round() as usize
                    } else {
                        1
                    };
                    target = match key {
                        Key::Space if !repeat => {
                            toggle = true;
                            continue;
                        }
                        Key::ArrowLeft => target.saturating_sub(by),
                        Key::ArrowRight => (target + by).min(self.last),
                        Key::Home => 0,
                        Key::End => self.last,
                        _ => continue,
                    };
                    play = false;
                }
            });
        }
        let row = UiBuilder::new()
            .max_rect(bar.shrink2(vec2(8., 0.)))
            .layout(Layout::left_to_right(Align::Center));
        const STEP_HELP: &str = "← / →   Step through frames\nShift+← / →   Skip five seconds\nHome / End   First or last frame";
        ui.scope_builder(row, |ui| {
            let (icon, text) = if playing {
                (Icon::Pause, "Pause")
            } else {
                (Icon::Play, "Play")
            };
            toggle |= icons
                .button(ui, icon, "", false)
                .on_hover_text(format!("{text}   Space"))
                .clicked();
            let time = clock(self.frame as f64 / self.fps);
            ui.label(label(time, ACCENT).monospace())
                .on_hover_text(STEP_HELP);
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
            play = !playing;
            if play && target == self.last {
                target = 0;
            }
        }
        if target != self.target() || play != playing {
            if target == self.frame
                && !play
                && self.session.as_ref().is_some_and(|s| s.started.is_some())
            {
                self.session = None;
            } else {
                self.seek(target, play)
            }
            ui.ctx().request_repaint();
        }
        Ok(())
    }
}
