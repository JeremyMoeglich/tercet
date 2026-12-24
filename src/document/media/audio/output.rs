//! The system's sound output. On Linux this speaks to PulseAudio or PipeWire
//! over their socket, since linking a sound library would make it required.
use super::{Frame, Mixer};
use anyhow::{Context, Result};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
pub fn play(mixer: impl FnOnce(u32) -> Mixer, stop: &AtomicBool) -> Result<()> {
    use pulseaudio::protocol::{self, Command};
    use std::{io::BufReader, os::unix::net::UnixStream, time::SystemTime};
    const RATE: u32 = 48_000;
    // Short enough to follow a pause, long enough to not run dry.
    const BUFFER: u32 = RATE * 4 * 60 / 1000;
    const TIMING: u32 = 3;

    let mut mixer = mixer(RATE);
    let path = pulseaudio::socket_path_from_env().context("No sound server is running")?;
    let mut sock = BufReader::new(UnixStream::connect(path).context("No sound server is running")?);
    sock.get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))?;
    // PipeWire doesn't check the cookie, but refuses one of another length.
    let cookie = pulseaudio::cookie_path_from_env().and_then(|path| std::fs::read(path).ok());
    let auth = Command::Auth(protocol::AuthParams {
        version: protocol::MAX_VERSION,
        supports_shm: false,
        supports_memfd: false,
        cookie: cookie.unwrap_or_else(|| vec![0; 256]),
    });
    protocol::write_command_message(sock.get_mut(), 0, &auth, protocol::MAX_VERSION)?;
    let (_, reply) =
        protocol::read_reply_message::<protocol::AuthReply>(&mut sock, protocol::MAX_VERSION)?;
    let version = reply.version.min(protocol::MAX_VERSION);
    let mut props = protocol::Props::new();
    props.set(protocol::Prop::ApplicationName, c"Tercet");
    let name = Command::SetClientName(props);
    protocol::write_command_message(sock.get_mut(), 1, &name, version)?;
    protocol::read_reply_message::<protocol::SetClientNameReply>(&mut sock, version)?;

    let create = Command::CreatePlaybackStream(protocol::PlaybackStreamParams {
        sample_spec: protocol::SampleSpec {
            format: protocol::SampleFormat::S16Le,
            channels: 2,
            sample_rate: RATE,
        },
        channel_map: protocol::ChannelMap::stereo(),
        sink_name: Some(protocol::DEFAULT_SINK.to_owned()),
        buffer_attr: protocol::stream::BufferAttr {
            target_length: BUFFER,
            ..Default::default()
        },
        flags: protocol::stream::StreamFlags {
            adjust_latency: true,
            ..Default::default()
        },
        ..Default::default()
    });
    protocol::write_command_message(sock.get_mut(), 2, &create, version)?;
    let (_, stream) =
        protocol::read_reply_message::<protocol::CreatePlaybackStreamReply>(&mut sock, version)
            .context("The sound server refused to play")?;

    let time = |bytes: i64| Duration::from_micros(bytes.max(0) as u64 * 250 / 48);
    let mut frames: Vec<Frame> = vec![];
    let mut written = 0i64;
    // When everything sent so far will have been heard.
    let mut heard = Instant::now() + time(BUFFER.into());
    let mut request = stream.requested_bytes;
    while !stop.load(Ordering::Relaxed) {
        if request >= 4 {
            frames.resize(request as usize / 4, [0; 2]);
            mixer.fill(&mut frames, heard);
            let samples = frames.iter().flatten();
            let bytes: Vec<u8> = samples.flat_map(|s| s.to_le_bytes()).collect();
            protocol::write_memblock(sock.get_mut(), stream.channel, &bytes, 0)?;
            written += bytes.len() as i64;
            heard += time(bytes.len() as i64);
            let timing = Command::GetPlaybackLatency(protocol::LatencyParams {
                channel: stream.channel,
                now: SystemTime::now(),
            });
            protocol::write_command_message(sock.get_mut(), TIMING, &timing, version)?;
        }
        request = 0;
        let message = protocol::read_command_message(&mut sock, version);
        match message.context("The sound server stopped")? {
            (_, Command::Request(more)) => request = more.length,
            (TIMING, Command::Reply) => {
                let mut reply = protocol::TagStructReader::new(&mut sock, version);
                let timing = reply.read::<protocol::PlaybackLatency>()?;
                let device = Duration::from_micros(timing.sink_usec);
                heard = Instant::now() + time(written - timing.read_offset) + device;
            }
            (_, Command::Error(error)) => anyhow::bail!("Sound server: {error}"),
            (_, Command::PlaybackStreamKilled(_)) => anyhow::bail!("The sound device is gone"),
            _ => (),
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn play(mixer: impl FnOnce(u32) -> Mixer, stop: &AtomicBool) -> Result<()> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let device = cpal::default_host().default_output_device();
    let device = device.context("No sound device")?;
    let config = device.default_output_config()?.config();
    let channels = usize::from(config.channels);
    let mut mixer = mixer(config.sample_rate);
    let mut frames: Vec<Frame> = vec![];
    let (failed, failure) = std::sync::mpsc::channel();
    let fill = move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
        let times = info.timestamp();
        let delay = times.playback.saturating_duration_since(times.callback);
        frames.resize(data.len() / channels, [0; 2]);
        mixer.fill(&mut frames, Instant::now() + delay);
        for (out, frame) in data.chunks_mut(channels).zip(&frames) {
            out.fill(0.);
            let [left, right] = frame.map(|s| f32::from(s) / 32768.);
            if let [a, b, ..] = out {
                (*a, *b) = (left, right);
            } else {
                out[0] = (left + right) / 2.;
            }
        }
    };
    let report = move |error: cpal::Error| {
        use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
        // Playback goes on after these.
        if !matches!(error.kind(), DeviceChanged | RealtimeDenied | Xrun) {
            let _ = failed.send(error);
        }
    };
    let stream = device.build_output_stream(config, fill, report, None)?;
    stream.play()?;
    while !stop.load(Ordering::Relaxed) {
        if let Ok(error) = failure.recv_timeout(Duration::from_millis(20)) {
            return Err(error.into());
        }
    }
    Ok(())
}
