//! Owns the audio devices. Everything that can block or fail happens on the
//! engine thread or on decoder threads, never in the UI.

use super::{
    AtomicF32, Frame,
    decode::{Source, to_stereo},
    mixer::{MicSource, Mixer, MixerCommand, OutputControl, PlayControl, Voice, VoiceProgress},
    resample::Resampler,
};
use cpal::{
    Device, ErrorKind, FromSample, I24, Sample, SampleFormat, SizedSample, Stream, StreamConfig, U24,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rtrb::{Producer, RingBuffer};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(200);
const RETRY: Duration = Duration::from_secs(2);

/// A device as remembered in the settings. The name is only for display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRef {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceSetup {
    /// Where the user listens. `None` follows the system default.
    pub speakers: Option<DeviceRef>,
    /// Virtual cable that other programs use as a microphone. `None` = off.
    pub virtual_mic: Option<DeviceRef>,
    /// Real microphone mixed into the virtual one. `None` = off.
    pub microphone: Option<DeviceRef>,
}

#[derive(Clone, Debug)]
pub struct PlayRequest {
    pub sound_id: u64,
    pub path: PathBuf,
    pub start: f64,
    pub paused: bool,
    pub gain: Arc<AtomicF32>,
}

enum Command {
    Setup(DeviceSetup),
    Play(PlayRequest),
    StopAll,
    RefreshDevices,
    Quit,
}

/// One started sound, on all outputs it is playing on.
pub struct Playback {
    pub sound_id: u64,
    start: f64,
    control: Arc<PlayControl>,
    outputs: Vec<(u32, Arc<VoiceProgress>)>,
}

impl Playback {
    pub fn stop(&self) {
        self.control.stop.store(true, Relaxed);
    }
    pub fn set_paused(&self, paused: bool) {
        self.control.paused.store(paused, Relaxed);
    }
    pub fn paused(&self) -> bool {
        self.control.paused.load(Relaxed)
    }
    pub fn is_over(&self) -> bool {
        self.control.stop.load(Relaxed) || self.outputs.iter().all(|(_, p)| p.finished.load(Relaxed))
    }
    /// Seconds from the beginning of the file.
    pub fn position(&self) -> f64 {
        let played = self.outputs.iter().map(|(rate, p)| p.played_frames.load(Relaxed) as f64 / *rate as f64);
        self.start + played.fold(0.0, f64::max)
    }
}

/// What the UI shows about the engine.
#[derive(Default)]
pub struct Status {
    pub outputs: Vec<DeviceRef>,
    pub inputs: Vec<DeviceRef>,
    pub speakers_error: Option<String>,
    pub virtual_mic_error: Option<String>,
    pub microphone_error: Option<String>,
    /// Sounds that failed to play since the UI last looked.
    pub failed_sounds: Vec<(u64, String)>,
}

/// State shared between UI, hotkeys and the engine thread.
pub struct Shared {
    pub speakers: Arc<OutputControl>,
    pub virtual_mic: Arc<OutputControl>,
    pub microphone_gain: Arc<AtomicF32>,
    /// Let sounds play on top of each other instead of replacing one another.
    pub overlap: AtomicBool,
    playing: Mutex<Vec<Arc<Playback>>>,
    status: Mutex<Status>,
    wake: Box<dyn Fn() + Send + Sync>,
}

/// The data stays usable even if a thread panicked while holding the lock.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    pub fn status(&self) -> MutexGuard<'_, Status> {
        lock(&self.status)
    }
    /// Sounds that are still running, oldest first.
    pub fn playing(&self) -> Vec<Arc<Playback>> {
        let mut list = lock(&self.playing);
        list.retain(|p| !p.is_over());
        list.clone()
    }
}

/// Cheap handle for sending requests to the engine.
#[derive(Clone)]
pub struct Remote(mpsc::Sender<Command>);

impl Remote {
    pub fn play(&self, request: PlayRequest) {
        let _ = self.0.send(Command::Play(request));
    }
    pub fn stop_all(&self) {
        let _ = self.0.send(Command::StopAll);
    }
    pub fn setup(&self, setup: DeviceSetup) {
        let _ = self.0.send(Command::Setup(setup));
    }
    pub fn refresh_devices(&self) {
        let _ = self.0.send(Command::RefreshDevices);
    }
}

pub struct Engine {
    pub shared: Arc<Shared>,
    pub remote: Remote,
    thread: Option<thread::JoinHandle<()>>,
}

impl Engine {
    /// `wake` is called whenever the UI has something new to show.
    pub fn start(setup: DeviceSetup, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            speakers: Arc::new(OutputControl::new(1.0)),
            virtual_mic: Arc::new(OutputControl::new(1.0)),
            microphone_gain: Arc::new(AtomicF32::new(1.0)),
            overlap: AtomicBool::new(false),
            playing: Mutex::default(),
            status: Mutex::default(),
            wake: Box::new(wake),
        });
        let (tx, rx) = mpsc::channel();
        let for_thread = shared.clone();
        let thread = thread::Builder::new()
            .name("audio-engine".into())
            .spawn(move || Worker::new(for_thread, setup).run(rx))
            .ok();
        Self { shared, remote: Remote(tx), thread }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.remote.0.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Calls a generic stream constructor with the sample type a device uses.
macro_rules! for_sample_format {
    ($format:expr, $build:ident $args:tt) => {
        for_sample_format!(@ $format, $build $args, F32 f32, I16 i16, I24 I24, I32 i32, U8 u8, U16 u16,
                           I8 i8, U24 U24, U32 u32, F64 f64)
    };
    (@ $format:expr, $build:ident $args:tt, $($variant:ident $ty:ty),*) => {
        match $format {
            $(SampleFormat::$variant => $build::<$ty> $args.map_err(|e| e.to_string()),)*
            other => Err(format!("unsupported sample format {other}")),
        }
    };
}

struct Output {
    _stream: Stream,
    commands: Producer<MixerCommand>,
    rate: u32,
    failed: Arc<AtomicBool>,
}

struct Input {
    _stream: Stream,
    failed: Arc<AtomicBool>,
}

struct Worker {
    shared: Arc<Shared>,
    host: cpal::Host,
    /// Separate connection for the virtual microphone: PulseAudio puts all of
    /// cpal's streams on one connection into a sync group, and a group cannot
    /// span two devices.
    virtual_mic_host: cpal::Host,
    setup: DeviceSetup,
    speakers: Option<Output>,
    virtual_mic: Option<Output>,
    microphone: Option<Input>,
    retry_at: Instant,
}

impl Worker {
    fn new(shared: Arc<Shared>, setup: DeviceSetup) -> Self {
        Self {
            shared,
            host: cpal::default_host(),
            virtual_mic_host: cpal::default_host(),
            setup,
            speakers: None,
            virtual_mic: None,
            microphone: None,
            retry_at: Instant::now(),
        }
    }

    fn run(mut self, commands: mpsc::Receiver<Command>) {
        self.open_missing();
        self.refresh_devices();
        loop {
            match commands.recv_timeout(TICK) {
                Ok(Command::Setup(setup)) => self.apply(setup),
                Ok(Command::Play(request)) => self.play(request),
                Ok(Command::StopAll) => self.stop_all(),
                Ok(Command::RefreshDevices) => self.refresh_devices(),
                Err(mpsc::RecvTimeoutError::Timeout) => self.supervise(),
                Ok(Command::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        self.stop_all();
    }

    fn stop_all(&self) {
        for playback in lock(&self.shared.playing).drain(..) {
            playback.stop();
        }
        (self.shared.wake)();
    }

    fn apply(&mut self, setup: DeviceSetup) {
        if setup.speakers != self.setup.speakers {
            self.speakers = None;
        }
        if setup.virtual_mic != self.setup.virtual_mic {
            self.microphone = None;
            self.virtual_mic = None;
        }
        if setup.microphone != self.setup.microphone {
            self.close_microphone();
        }
        self.setup = setup;
        self.open_missing();
    }

    fn close_microphone(&mut self) {
        self.microphone = None;
        if let Some(out) = &mut self.virtual_mic {
            let _ = out.commands.push(MixerCommand::Microphone(None));
        }
    }

    /// Drops devices that reported a failure and reopens whatever is missing.
    fn supervise(&mut self) {
        let failed = |flag: &Arc<AtomicBool>| flag.load(Relaxed);
        if self.speakers.as_ref().is_some_and(|o| failed(&o.failed)) {
            self.speakers = None;
        }
        if self.virtual_mic.as_ref().is_some_and(|o| failed(&o.failed)) {
            self.microphone = None;
            self.virtual_mic = None;
        }
        if self.microphone.as_ref().is_some_and(|i| failed(&i.failed)) {
            self.close_microphone();
        }
        if Instant::now() >= self.retry_at {
            self.release_moved_streams();
            // A restarted sound server needs a new connection.
            if self.speakers.is_none() {
                self.host = cpal::default_host();
            }
            if self.virtual_mic.is_none() && self.setup.virtual_mic.is_some() {
                self.virtual_mic_host = cpal::default_host();
            }
            self.open_missing();
        }
    }

    /// PulseAudio silently moves a stream to the default device when its own one
    /// disappears, which would send the virtual microphone to the speakers.
    fn release_moved_streams(&mut self) {
        if !cfg!(target_os = "linux") {
            return;
        }
        let gone = |device: &Option<DeviceRef>| device.as_ref().is_some_and(|d| find_device(&self.host, d).is_none());
        let speakers = self.speakers.is_some() && gone(&self.setup.speakers);
        let virtual_mic = self.virtual_mic.is_some() && gone(&self.setup.virtual_mic);
        let microphone = self.microphone.is_some() && gone(&self.setup.microphone);
        if speakers {
            self.speakers = None;
        }
        if virtual_mic {
            self.virtual_mic = None;
        }
        if microphone || virtual_mic {
            self.close_microphone();
        }
    }

    fn open_missing(&mut self) {
        let mut changed = false;
        if self.speakers.is_none() {
            let opened = open_output(&self.host, self.setup.speakers.as_ref(), self.shared.speakers.clone());
            changed |= settle(opened, &mut self.speakers, &mut self.shared.status().speakers_error);
        }
        if self.virtual_mic.is_none() {
            if let Some(device) = &self.setup.virtual_mic {
                let opened = open_output(&self.virtual_mic_host, Some(device), self.shared.virtual_mic.clone());
                changed |= settle(opened, &mut self.virtual_mic, &mut self.shared.status().virtual_mic_error);
            } else {
                changed |= self.shared.status().virtual_mic_error.take().is_some();
            }
        }
        if self.microphone.is_none() {
            match (&self.setup.microphone, &mut self.virtual_mic) {
                (Some(device), Some(out)) => {
                    let opened = open_microphone(&self.host, device, out, self.shared.microphone_gain.clone());
                    changed |= settle(opened, &mut self.microphone, &mut self.shared.status().microphone_error);
                }
                _ => changed |= self.shared.status().microphone_error.take().is_some(),
            }
        }
        self.retry_at = Instant::now() + RETRY;
        if changed {
            (self.shared.wake)();
        }
    }

    fn refresh_devices(&self) {
        let outputs = self.host.output_devices().map(describe_all).unwrap_or_default();
        let inputs = self.host.input_devices().map(describe_all).unwrap_or_default();
        {
            let mut status = self.shared.status();
            status.outputs = outputs;
            status.inputs = inputs;
        }
        (self.shared.wake)();
    }

    fn play(&mut self, request: PlayRequest) {
        if !self.shared.overlap.load(Relaxed) {
            self.stop_all();
        }
        let control = Arc::new(PlayControl {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(request.paused),
            gain: request.gain.clone(),
        });
        let mut outputs = Vec::new();
        for (index, out) in [&mut self.speakers, &mut self.virtual_mic].into_iter().enumerate() {
            let Some(out) = out else { continue };
            let progress = Arc::new(VoiceProgress::default());
            // Half a second of audio in memory, no matter how long the file is.
            let (tx, rx) = RingBuffer::new(out.rate as usize / 2);
            let voice = Voice::new(rx, control.clone(), progress.clone());
            if out.commands.push(MixerCommand::Play(voice)).is_err() {
                continue;
            }
            let job = DecodeJob {
                path: request.path.clone(),
                start: request.start,
                rate: out.rate,
                tx,
                control: control.clone(),
                progress: progress.clone(),
            };
            let shared = self.shared.clone();
            let sound_id = request.sound_id;
            let spawned = thread::Builder::new().name("decoder".into()).spawn(move || {
                // Report a problem once, not once per output.
                if let Err(e) = job.run()
                    && index == 0
                {
                    shared.status().failed_sounds.push((sound_id, e));
                }
                (shared.wake)();
            });
            if spawned.is_ok() {
                outputs.push((out.rate, progress));
            }
        }
        if outputs.is_empty() {
            self.shared.status().failed_sounds.push((request.sound_id, "no audio device".into()));
        } else {
            let playback = Playback { sound_id: request.sound_id, start: request.start, control, outputs };
            lock(&self.shared.playing).push(Arc::new(playback));
        }
        (self.shared.wake)();
    }
}

/// Stores the outcome of opening a device; returns whether the UI must update.
fn settle<T>(opened: Result<T, String>, slot: &mut Option<T>, error: &mut Option<String>) -> bool {
    let new_error = match opened {
        Ok(device) => {
            *slot = Some(device);
            None
        }
        Err(e) => Some(e),
    };
    let changed = slot.is_some() || *error != new_error;
    *error = new_error;
    changed
}

fn open_output(host: &cpal::Host, wanted: Option<&DeviceRef>, control: Arc<OutputControl>) -> Result<Output, String> {
    let device = match wanted {
        Some(wanted) => find_device(host, wanted),
        None => host.default_output_device(),
    }
    .ok_or("device not found")?;
    let supported = device.default_output_config().map_err(|e| e.to_string())?;
    let format = supported.sample_format();
    let rate = supported.sample_rate();
    let failed = Arc::new(AtomicBool::new(false));
    let (stream, commands) = with_low_latency(supported.into(), |config| {
        let (commands, rx) = RingBuffer::new(256);
        let mixer = Mixer::new(rate, control.clone(), rx);
        let stream = for_sample_format!(format, output_stream(&device, config, mixer, failed.clone()))?;
        stream.play().map_err(|e| e.to_string())?;
        Ok((stream, commands))
    })?;
    Ok(Output { _stream: stream, commands, rate, failed })
}

/// Opens a stream with a short buffer where the system default is too long to
/// be usable (PulseAudio: two seconds), else with the default one.
fn with_low_latency<T>(config: StreamConfig, open: impl Fn(StreamConfig) -> Result<T, String>) -> Result<T, String> {
    if cfg!(target_os = "linux") {
        let buffer_size = cpal::BufferSize::Fixed(config.sample_rate / 50);
        if let Ok(opened) = open(StreamConfig { buffer_size, ..config }) {
            return Ok(opened);
        }
    }
    open(config)
}

fn find_device(host: &cpal::Host, wanted: &DeviceRef) -> Option<Device> {
    host.device_by_id(&wanted.id.parse().ok()?)
}

fn describe_all(devices: impl Iterator<Item = Device>) -> Vec<DeviceRef> {
    devices
        .filter_map(|d| Some(DeviceRef { id: d.id().ok()?.to_string(), name: d.description().ok()?.name().to_owned() }))
        .collect()
}

fn error_handler(failed: Arc<AtomicBool>) -> impl FnMut(cpal::Error) + Send + 'static {
    move |error| match error.kind() {
        // The stream keeps running after these.
        ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied => {}
        _ => failed.store(true, Relaxed),
    }
}

fn output_stream<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: StreamConfig,
    mut mixer: Mixer,
    failed: Arc<AtomicBool>,
) -> Result<Stream, cpal::Error> {
    let channels = config.channels as usize;
    let mut block: Vec<Frame> = Vec::with_capacity(8192);
    device.build_output_stream(
        config,
        move |data: &mut [T], _: &_| {
            block.resize(data.len() / channels, [0.0; 2]);
            mixer.render(&mut block);
            for (out, frame) in data.chunks_mut(channels).zip(&block) {
                if let [mono] = out {
                    *mono = T::from_sample((frame[0] + frame[1]) * 0.5);
                    continue;
                }
                out[0] = T::from_sample(frame[0]);
                out[1] = T::from_sample(frame[1]);
                out[2..].fill(T::EQUILIBRIUM);
            }
        },
        error_handler(failed),
        None,
    )
}

fn open_microphone(
    host: &cpal::Host,
    wanted: &DeviceRef,
    out: &mut Output,
    gain: Arc<AtomicF32>,
) -> Result<Input, String> {
    let device = find_device(host, wanted).ok_or("device not found")?;
    let supported = device.default_input_config().map_err(|e| e.to_string())?;
    let format = supported.sample_format();
    let cushion = out.rate as usize * 30 / 1000;
    let failed = Arc::new(AtomicBool::new(false));
    let (stream, rx) = with_low_latency(supported.into(), |config| {
        let (tx, rx) = RingBuffer::new(out.rate as usize / 2);
        let feed = MicFeed::new(config, out.rate, cushion, tx);
        let stream = for_sample_format!(format, input_stream(&device, config, feed, failed.clone()))?;
        stream.play().map_err(|e| e.to_string())?;
        Ok((stream, rx))
    })?;
    let source = MicSource { rx, gain, cushion, running: false };
    out.commands.push(MixerCommand::Microphone(Some(source))).map_err(|_| "mixer is busy")?;
    Ok(Input { _stream: stream, failed })
}

fn input_stream<T>(
    device: &Device,
    config: StreamConfig,
    mut feed: MicFeed,
    failed: Arc<AtomicBool>,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut samples: Vec<f32> = Vec::with_capacity(16384);
    device.build_input_stream(
        config,
        move |data: &[T], _: &_| {
            samples.clear();
            samples.extend(data.iter().map(|s| f32::from_sample(*s)));
            feed.push(&samples);
        },
        error_handler(failed),
        None,
    )
}

/// Converts microphone samples to the output rate. The two sound cards run on
/// different clocks, so the ratio is steered to keep the buffer level steady.
struct MicFeed {
    channels: usize,
    resampler: Resampler,
    tx: Producer<Frame>,
    target: f64,
    level: f64,
    frames: Vec<Frame>,
    converted: Vec<Frame>,
}

impl MicFeed {
    fn new(config: StreamConfig, out_rate: u32, cushion: usize, tx: Producer<Frame>) -> Self {
        let target = cushion as f64 * 1.5;
        Self {
            channels: config.channels as usize,
            resampler: Resampler::new(config.sample_rate, out_rate),
            tx,
            target,
            level: target,
            frames: Vec::with_capacity(8192),
            converted: Vec::with_capacity(16384),
        }
    }

    fn push(&mut self, samples: &[f32]) {
        self.frames.clear();
        self.converted.clear();
        to_stereo(samples, self.channels, &mut self.frames);
        let filled = (self.tx.buffer().capacity() - self.tx.slots()) as f64;
        self.level += (filled - self.level) * 0.02;
        // At most 0.5 % faster or slower, which is inaudible.
        let speed = 1.0 + ((self.level - self.target) / self.target * 0.01).clamp(-0.005, 0.005);
        self.resampler.process(&self.frames, speed, &mut self.converted);
        for frame in &self.converted {
            if self.tx.push(*frame).is_err() {
                break;
            }
        }
    }
}

struct DecodeJob {
    path: PathBuf,
    start: f64,
    rate: u32,
    tx: Producer<Frame>,
    control: Arc<PlayControl>,
    progress: Arc<VoiceProgress>,
}

/// Marks the voice as complete even if decoding fails or panics.
struct MarkDecoded(Arc<VoiceProgress>);

impl Drop for MarkDecoded {
    fn drop(&mut self) {
        self.0.decoded.store(true, Relaxed);
    }
}

impl DecodeJob {
    fn run(mut self) -> Result<(), String> {
        let _guard = MarkDecoded(self.progress.clone());
        let mut source = Source::open(&self.path)?;
        let mut skip = 0f64;
        if self.start > 0.0 && source.seek(self.start).is_err() {
            // Not every container can seek: read up to the position instead.
            source = Source::open(&self.path)?;
            skip = self.start;
        }
        let mut resampler: Option<(u32, Resampler)> = None;
        let (mut block, mut converted) = (Vec::new(), Vec::new());
        while let Some(rate) = source.next_block(&mut block)? {
            if skip > 0.0 {
                let drop = ((skip * rate as f64).ceil() as usize).min(block.len());
                block.drain(..drop);
                skip -= drop as f64 / rate as f64;
                if self.cancelled() {
                    return Ok(());
                }
                if block.is_empty() {
                    continue;
                }
            }
            let ready = if rate == self.rate {
                &block
            } else {
                if resampler.as_ref().is_none_or(|(r, _)| *r != rate) {
                    resampler = Some((rate, Resampler::new(rate, self.rate)));
                }
                converted.clear();
                if let Some((_, r)) = &mut resampler {
                    r.process(&block, 1.0, &mut converted);
                }
                &converted
            };
            if !deliver(&mut self.tx, &self.control, ready) {
                return Ok(());
            }
        }
        if let Some((_, r)) = &mut resampler {
            converted.clear();
            r.flush(&mut converted);
            deliver(&mut self.tx, &self.control, &converted);
        }
        Ok(())
    }

    fn cancelled(&self) -> bool {
        self.control.stop.load(Relaxed) || self.tx.is_abandoned()
    }
}

/// Queues all frames, waiting for room. Returns false if nobody listens anymore.
fn deliver(tx: &mut Producer<Frame>, control: &PlayControl, frames: &[Frame]) -> bool {
    for frame in frames {
        while tx.is_full() {
            if control.stop.load(Relaxed) || tx.is_abandoned() {
                return false;
            }
            thread::sleep(Duration::from_millis(15));
        }
        let _ = tx.push(*frame);
    }
    !(control.stop.load(Relaxed) || tx.is_abandoned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::decode::tests::ramp_wav;

    fn decode(path: PathBuf, start: f64, rate: u32) -> (Result<(), String>, Vec<Frame>) {
        let (tx, mut rx) = RingBuffer::new(1_000_000);
        let progress = Arc::new(VoiceProgress::default());
        let control = Arc::new(PlayControl {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            gain: Arc::new(AtomicF32::new(1.0)),
        });
        let result = DecodeJob { path, start, rate, tx, control, progress: progress.clone() }.run();
        assert!(progress.decoded.load(Relaxed));
        (result, std::iter::from_fn(|| rx.pop().ok()).collect())
    }

    #[test]
    fn decode_job_resamples_and_seeks() {
        let path = ramp_wav("job.wav", 44100, 2, 2.0);
        let (result, frames) = decode(path, 1.0, 48000);
        result.unwrap();
        assert!((frames.len() as i64 - 48000).abs() < 5, "{}", frames.len());
        assert!((frames[24000][0] - 0.75).abs() < 2e-3);
    }

    #[test]
    fn missing_file_reports_an_error_and_ends() {
        let (result, frames) = decode("/no/such/file.mp3".into(), 0.0, 48000);
        assert!(result.is_err() && frames.is_empty());
    }

    #[test]
    fn decoder_stops_when_the_output_disappears() {
        let path = ramp_wav("gone.wav", 48000, 1, 3.0);
        let (tx, rx) = RingBuffer::new(100);
        let control = Arc::new(PlayControl {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            gain: Arc::new(AtomicF32::new(1.0)),
        });
        let job = DecodeJob { path, start: 0.0, rate: 48000, tx, control, progress: Default::default() };
        let thread = thread::spawn(move || job.run());
        thread::sleep(Duration::from_millis(50));
        drop(rx);
        thread.join().unwrap().unwrap();
    }

    #[test]
    fn microphone_feed_follows_clock_drift() {
        // The microphone clock runs 0.1 % fast. Without steering the buffer would
        // grow by 48 frames every second and overflow.
        let config = StreamConfig { channels: 1, sample_rate: 48000, buffer_size: Default::default() };
        let (tx, mut rx) = RingBuffer::new(24000);
        let mut feed = MicFeed::new(config, 48000, 1440, tx);
        let mut owed = 0.0;
        let mut underruns = 0;
        for i in 0..60_000 {
            owed += 480.0 * 1.001;
            let n = owed as usize;
            owed -= n as f64;
            feed.push(&vec![0.1; n]);
            if i > 4 {
                underruns += (0..480).filter(|_| rx.pop().is_err()).count();
            }
        }
        assert_eq!(underruns, 0);
        assert!(rx.slots() < 4800, "buffer grew to {}", rx.slots());
    }
}
