//! The output device the metronome plays on: a cpal stream of its own, both
//! natively and on the web. Natively the stream's callback says when each
//! buffer plays, so the chord MIDI is timed by the sound (see
//! [`MetronomeSource::buffer_playout`]). On the web the stream's `AudioContext`
//! tells when the browser takes the output away; the source gets no playout
//! times there. Without the `playback` feature there is no output: tests build
//! without the audio system's headers.

#[cfg(any(target_arch = "wasm32", feature = "playback"))]
use crate::MetronomeSource;
use crate::PlaybackState;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(all(not(target_arch = "wasm32"), feature = "playback"))]
pub(crate) struct Output {
    /// Samples the source rendered, see [`MetronomeSource::rendered`].
    rendered: Arc<AtomicU64>,
    _stream: cpal::Stream,
}

#[cfg(all(not(target_arch = "wasm32"), feature = "playback"))]
impl Output {
    pub(crate) fn open(shared: Arc<Mutex<PlaybackState>>) -> Result<Self, String> {
        let (rendered, stream) = open_stream(shared)?;
        Ok(Self { rendered, _stream: stream })
    }

    /// Whether the device plays: it asked for the first samples.
    pub(crate) fn started(&self) -> bool {
        self.rendered() > 0
    }

    /// Native devices give no sign of their own; the watchdog in
    /// [`crate::Audio`] notices when they stop.
    pub(crate) fn lost(&self) -> bool {
        false
    }
}

/// Built without the `playback` feature (tests on machines without the
/// audio system's headers): there is no device to play on.
#[cfg(all(not(target_arch = "wasm32"), not(feature = "playback")))]
pub(crate) struct Output {
    rendered: Arc<AtomicU64>,
}

#[cfg(all(not(target_arch = "wasm32"), not(feature = "playback")))]
impl Output {
    pub(crate) fn open(_shared: Arc<Mutex<PlaybackState>>) -> Result<Self, String> {
        Err("built without audio playback (feature `playback`)".into())
    }

    pub(crate) fn started(&self) -> bool {
        false
    }

    pub(crate) fn lost(&self) -> bool {
        false
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct Output {
    /// Samples the source rendered, see [`MetronomeSource::rendered`].
    rendered: Arc<AtomicU64>,
    stream: cpal::Stream,
    /// The context was seen running.
    ran: std::cell::Cell<bool>,
}

#[cfg(target_arch = "wasm32")]
impl Output {
    pub(crate) fn open(shared: Arc<Mutex<PlaybackState>>) -> Result<Self, String> {
        let (rendered, stream) = open_stream(shared)?;
        Ok(Self { rendered, stream, ran: std::cell::Cell::new(false) })
    }

    /// The stream's `AudioContext`, which cpal keeps behind its web stream.
    fn audio_context(&self) -> &web_sys::AudioContext {
        match self.stream.as_inner() {
            cpal::platform::StreamInner::WebAudio(stream) => stream.audio_context(),
        }
    }

    /// Whether the context plays. It starts suspended, and cpal renders its
    /// first buffers before it runs, so the samples alone do not tell.
    pub(crate) fn started(&self) -> bool {
        let ctx = self.audio_context();
        ctx.state() == web_sys::AudioContextState::Running && ctx.current_time() > 0.0
    }

    /// The context stopped running after it ran: the browser suspended or
    /// interrupted it, as iOS does when the Bluetooth device goes away. It
    /// does not come back without a tap, and cpal never resumes it.
    pub(crate) fn lost(&self) -> bool {
        let running = self.audio_context().state() == web_sys::AudioContextState::Running;
        if running {
            self.ran.set(true);
        }
        !running && self.ran.get()
    }
}

/// The default output's stream, playing, with the counter of the samples its
/// source renders. The callback gives the source the playout time of each
/// buffer natively; the web keeps to the samples alone.
#[cfg(any(target_arch = "wasm32", feature = "playback"))]
fn open_stream(
    shared: Arc<Mutex<PlaybackState>>,
) -> Result<(Arc<AtomicU64>, cpal::Stream), String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("no output device")?;
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    let channels = usize::from(config.channels()).max(1);
    let source = MetronomeSource::with_sample_rate(shared, config.sample_rate());
    let rendered = source.rendered();
    // The web's output is 32-bit float; a native device takes the format it
    // has, as rodio did.
    let stream = match config.sample_format() {
        #[cfg(target_arch = "wasm32")]
        cpal::SampleFormat::F32 => build_stream::<f32>(&device, &config, source, channels),
        #[cfg(not(target_arch = "wasm32"))]
        cpal::SampleFormat::F32 => build_stream::<f32>(&device, &config, source, channels),
        #[cfg(not(target_arch = "wasm32"))]
        cpal::SampleFormat::F64 => build_stream::<f64>(&device, &config, source, channels),
        #[cfg(not(target_arch = "wasm32"))]
        cpal::SampleFormat::I8 => build_stream::<i8>(&device, &config, source, channels),
        #[cfg(not(target_arch = "wasm32"))]
        cpal::SampleFormat::I16 => build_stream::<i16>(&device, &config, source, channels),
        #[cfg(not(target_arch = "wasm32"))]
        cpal::SampleFormat::I32 => build_stream::<i32>(&device, &config, source, channels),
        #[cfg(not(target_arch = "wasm32"))]
        cpal::SampleFormat::U8 => build_stream::<u8>(&device, &config, source, channels),
        #[cfg(not(target_arch = "wasm32"))]
        cpal::SampleFormat::U16 => build_stream::<u16>(&device, &config, source, channels),
        format => Err(format!("unsupported sample format {format:?}")),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((rendered, stream))
}

/// A stream of samples `T`, each frame the source's sample on every channel.
#[cfg(any(target_arch = "wasm32", feature = "playback"))]
fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    mut source: MetronomeSource,
    channels: usize,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    use cpal::traits::DeviceTrait;
    device
        .build_output_stream(
            config.config(),
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                #[cfg(all(not(target_arch = "wasm32"), feature = "playback"))]
                source.buffer_playout(playout_of(grooph_clock::now_seconds(), info));
                #[cfg(target_arch = "wasm32")]
                let _ = info;
                for frame in data.chunks_mut(channels) {
                    frame.fill(T::from_sample(source.next().unwrap_or(0.0)));
                }
            },
            |e| log::error!("Audio output: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}

/// The app-clock time at which the first frame of a buffer plays, given the
/// app clock `now` at the callback that gets the buffer.
#[cfg(all(not(target_arch = "wasm32"), feature = "playback"))]
fn playout_of(now: f64, info: &cpal::OutputCallbackInfo) -> f64 {
    let timestamp = info.timestamp();
    playout_clock(now, timestamp.callback, timestamp.playback)
}

/// `now` (the app clock at the callback instant `callback`) moved by the
/// distance from `callback` to `playback` (the instant the buffer plays).
#[cfg(all(not(target_arch = "wasm32"), feature = "playback"))]
fn playout_clock(now: f64, callback: cpal::StreamInstant, playback: cpal::StreamInstant) -> f64 {
    let ahead_ns = playback.as_nanos() as i128 - callback.as_nanos() as i128;
    now + ahead_ns as f64 / 1e9
}

impl Output {
    /// Samples rendered so far; it stops moving when the device stops
    /// asking for more.
    pub(crate) fn rendered(&self) -> u64 {
        self.rendered.load(Ordering::Relaxed)
    }
}

#[cfg(all(test, not(target_arch = "wasm32"), feature = "playback"))]
mod tests {
    use super::*;
    use cpal::{OutputCallbackInfo, OutputStreamTimestamp, StreamInstant};

    /// The callback info cpal gives a callback: invoked at `callback_ns`,
    /// its buffer plays at `playback_ns` (both nanoseconds of the stream).
    fn info(callback_ns: u64, playback_ns: u64) -> OutputCallbackInfo {
        OutputCallbackInfo::new(OutputStreamTimestamp {
            callback: StreamInstant::from_nanos(callback_ns),
            playback: StreamInstant::from_nanos(playback_ns),
        })
    }

    #[test]
    fn a_buffer_plays_its_playback_instant_after_the_callback() {
        // Called at app time 10 s, the buffer plays 50 ms after the callback.
        let at = playout_of(10.0, &info(2_000_000_000, 2_050_000_000));
        assert!((at - 10.05).abs() < 1e-9, "{at}");
    }

    #[test]
    fn a_buffer_playing_before_its_callback_is_earlier() {
        // Playback 10 ms before the callback, which is then at app time 10 s.
        let at = playout_of(10.0, &info(2_000_000_000, 1_990_000_000));
        assert!((at - 9.99).abs() < 1e-9, "{at}");
    }

    #[test]
    fn a_buffer_playing_at_its_callback_plays_at_the_app_clock_now() {
        let at = playout_of(3.25, &info(7, 7));
        assert_eq!(at, 3.25);
    }
}
