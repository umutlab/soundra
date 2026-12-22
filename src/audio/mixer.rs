//! Sums playing sounds and the microphone. Runs inside the device callback, so
//! nothing here locks, blocks or does I/O.

use super::{AtomicF32, Frame};
use rtrb::Consumer;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
};

/// Sounds that can be audible at once on one output.
pub const MAX_VOICES: usize = 64;
/// Output level the limiter holds peaks at (about -0.2 dBFS).
const CEILING: f32 = 0.98;

/// Controls shared by every output a sound is playing on.
#[derive(Debug)]
pub struct PlayControl {
    pub stop: AtomicBool,
    pub paused: AtomicBool,
    pub gain: Arc<AtomicF32>,
}

/// Progress of a sound on one output.
#[derive(Debug, Default)]
pub struct VoiceProgress {
    /// The decoder has delivered everything it is going to deliver.
    pub decoded: AtomicBool,
    /// The voice has left the mixer.
    pub finished: AtomicBool,
    pub played_frames: AtomicU64,
}

/// Level controls and metering of one output.
#[derive(Debug)]
pub struct OutputControl {
    pub gain: AtomicF32,
    pub limiter: AtomicBool,
    /// Highest output sample since the meter was last read.
    pub peak: AtomicF32,
}

impl OutputControl {
    pub fn new(gain: f32) -> Self {
        Self { gain: AtomicF32::new(gain), limiter: AtomicBool::new(true), peak: AtomicF32::new(0.0) }
    }
}

pub struct Voice {
    rx: Consumer<Frame>,
    control: Arc<PlayControl>,
    progress: Arc<VoiceProgress>,
    /// Smoothed gain, avoids zipper noise while a slider moves.
    gain: f32,
    /// 0..1 envelope that hides clicks on stop and pause.
    fade: f32,
    started: bool,
}

impl Voice {
    pub fn new(rx: Consumer<Frame>, control: Arc<PlayControl>, progress: Arc<VoiceProgress>) -> Self {
        let gain = control.gain.get();
        // A sound that starts paused (seeking while paused) must stay silent.
        let fade = if control.paused.load(Relaxed) { 0.0 } else { 1.0 };
        Self { rx, control, progress, gain, fade, started: false }
    }

    /// Adds this voice to `out`. Returns false once it is over.
    fn mix(&mut self, out: &mut [Frame], fade_step: f32, smooth: f32) -> bool {
        let decoded = self.progress.decoded.load(Relaxed) || self.rx.is_abandoned();
        let available = self.rx.slots();
        let stop = self.control.stop.load(Relaxed);
        if !self.started {
            if stop {
                return false;
            }
            // Wait for a little cushion so the first milliseconds do not stutter.
            if !decoded && available < self.rx.buffer().capacity().min(1024) {
                return true;
            }
            self.started = true;
        }
        let target_fade = if stop || self.control.paused.load(Relaxed) { 0.0 } else { 1.0 };
        let target_gain = self.control.gain.get();
        let mut played = 0u64;
        for frame in out.iter_mut() {
            if self.fade < target_fade {
                self.fade = (self.fade + fade_step).min(1.0);
            } else if self.fade > target_fade {
                self.fade = (self.fade - fade_step).max(0.0);
            }
            if self.fade == 0.0 && target_fade == 0.0 {
                break;
            }
            let Ok(sample) = self.rx.pop() else { break };
            self.gain += (target_gain - self.gain) * smooth;
            let g = self.gain * self.fade;
            frame[0] += sample[0] * g;
            frame[1] += sample[1] * g;
            played += 1;
        }
        self.progress.played_frames.fetch_add(played, Relaxed);
        let faded_out = stop && self.fade == 0.0;
        let drained = decoded && self.rx.is_empty();
        !(faded_out || drained)
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.progress.finished.store(true, Relaxed);
    }
}

/// Live microphone signal, already converted to the output sample rate.
pub struct MicSource {
    pub rx: Consumer<Frame>,
    pub gain: Arc<AtomicF32>,
    /// Frames to collect before starting, absorbs callback jitter.
    pub cushion: usize,
    pub running: bool,
}

impl MicSource {
    fn mix(&mut self, out: &mut [Frame]) {
        if !self.running {
            if self.rx.slots() < self.cushion.max(out.len()) {
                return;
            }
            self.running = true;
        }
        let gain = self.gain.get();
        for frame in out.iter_mut() {
            let Ok(sample) = self.rx.pop() else {
                self.running = false;
                return;
            };
            frame[0] += sample[0] * gain;
            frame[1] += sample[1] * gain;
        }
    }
}

pub enum MixerCommand {
    Play(Voice),
    Microphone(Option<MicSource>),
}

pub struct Mixer {
    commands: Consumer<MixerCommand>,
    control: Arc<OutputControl>,
    voices: Vec<Voice>,
    mic: Option<MicSource>,
    gain: f32,
    fade_step: f32,
    smooth: f32,
    envelope: f32,
    release: f32,
}

impl Mixer {
    pub fn new(rate: u32, control: Arc<OutputControl>, commands: Consumer<MixerCommand>) -> Self {
        let rate = rate as f32;
        Self {
            commands,
            gain: control.gain.get(),
            control,
            voices: Vec::with_capacity(MAX_VOICES),
            mic: None,
            fade_step: 1.0 / (rate * 0.005),
            smooth: 1.0 - (-1.0 / (rate * 0.010)).exp(),
            envelope: 0.0,
            release: (-1.0 / (rate * 0.150)).exp(),
        }
    }

    pub fn render(&mut self, out: &mut [Frame]) {
        out.fill([0.0; 2]);
        while let Ok(command) = self.commands.pop() {
            match command {
                MixerCommand::Play(voice) => {
                    if self.voices.len() == MAX_VOICES {
                        self.voices.remove(0);
                    }
                    self.voices.push(voice);
                }
                MixerCommand::Microphone(mic) => self.mic = mic,
            }
        }
        let (fade_step, smooth) = (self.fade_step, self.smooth);
        self.voices.retain_mut(|v| v.mix(out, fade_step, smooth));

        // The output level belongs to the sounds; the microphone has its own.
        let target = self.control.gain.get();
        for frame in out.iter_mut() {
            self.gain += (target - self.gain) * smooth;
            frame[0] *= self.gain;
            frame[1] *= self.gain;
        }
        if let Some(mic) = &mut self.mic {
            mic.mix(out);
        }

        let limit = self.control.limiter.load(Relaxed);
        let mut peak = 0f32;
        for frame in out.iter_mut() {
            // A broken file can decode to NaN, which must never reach a device.
            if !(frame[0].is_finite() && frame[1].is_finite()) {
                *frame = [0.0; 2];
            }
            if limit {
                let level = frame[0].abs().max(frame[1].abs());
                self.envelope = level.max(self.envelope * self.release);
                if self.envelope > CEILING {
                    let g = CEILING / self.envelope;
                    frame[0] *= g;
                    frame[1] *= g;
                }
            }
            frame[0] = frame[0].clamp(-1.0, 1.0);
            frame[1] = frame[1].clamp(-1.0, 1.0);
            peak = peak.max(frame[0].abs()).max(frame[1].abs());
        }
        self.control.peak.set(self.control.peak.get().max(peak));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtrb::{Producer, RingBuffer};

    struct Rig {
        mixer: Mixer,
        tx: Producer<MixerCommand>,
        out: Arc<OutputControl>,
    }

    fn rig() -> Rig {
        let out = Arc::new(OutputControl::new(1.0));
        let (tx, rx) = RingBuffer::new(128);
        Rig { mixer: Mixer::new(48000, out.clone(), rx), tx, out }
    }

    fn voice(rig: &mut Rig, value: f32, len: usize, gain: f32) -> (Arc<PlayControl>, Arc<VoiceProgress>) {
        let control = Arc::new(PlayControl {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            gain: Arc::new(AtomicF32::new(gain)),
        });
        let progress = Arc::new(VoiceProgress::default());
        let (mut tx, rx) = RingBuffer::new(len.max(1));
        for _ in 0..len {
            tx.push([value, value]).unwrap();
        }
        progress.decoded.store(true, Relaxed);
        let voice = Voice::new(rx, control.clone(), progress.clone());
        assert!(rig.tx.push(MixerCommand::Play(voice)).is_ok());
        (control, progress)
    }

    fn render(rig: &mut Rig, n: usize) -> Vec<Frame> {
        let mut buf = vec![[9.0; 2]; n];
        rig.mixer.render(&mut buf);
        buf
    }

    #[test]
    fn silence_when_nothing_plays() {
        assert!(render(&mut rig(), 64).iter().all(|f| *f == [0.0; 2]));
    }

    #[test]
    fn sums_voices_and_reports_the_end() {
        let mut r = rig();
        let (_, a) = voice(&mut r, 0.25, 100, 1.0);
        let (_, b) = voice(&mut r, 0.25, 50, 2.0);
        let out = render(&mut r, 120);
        assert!((out[10][0] - 0.75).abs() < 1e-5);
        assert!((out[80][0] - 0.25).abs() < 1e-5);
        assert_eq!(out[110], [0.0; 2]);
        assert!(a.finished.load(Relaxed) && b.finished.load(Relaxed));
        assert_eq!(a.played_frames.load(Relaxed), 100);
    }

    #[test]
    fn boost_is_applied_and_limited_without_overshoot() {
        let mut r = rig();
        voice(&mut r, 0.5, 4000, 8.0);
        let out = render(&mut r, 4000);
        let peak = out.iter().fold(0f32, |m, f| m.max(f[0].abs()));
        assert!((0.9..=CEILING + 1e-4).contains(&peak), "{peak}");

        r.out.limiter.store(false, Relaxed);
        voice(&mut r, 0.5, 100, 8.0);
        assert_eq!(render(&mut r, 100)[50], [1.0, 1.0]);
    }

    #[test]
    fn pause_holds_position_and_resume_continues() {
        let mut r = rig();
        let (c, p) = voice(&mut r, 0.5, 10_000, 1.0);
        render(&mut r, 1000);
        c.paused.store(true, Relaxed);
        render(&mut r, 1000);
        let at = p.played_frames.load(Relaxed);
        assert!(at < 1300, "fade out should be short: {at}");
        assert!(render(&mut r, 500).iter().all(|f| *f == [0.0; 2]));
        assert_eq!(p.played_frames.load(Relaxed), at);
        c.paused.store(false, Relaxed);
        assert!(render(&mut r, 1000)[900][0] > 0.49);
        assert!(!p.finished.load(Relaxed));
    }

    #[test]
    fn a_sound_started_paused_is_silent() {
        let mut r = rig();
        let control = Arc::new(PlayControl {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(true),
            gain: Arc::new(AtomicF32::new(1.0)),
        });
        let (mut tx, rx) = RingBuffer::new(2000);
        while tx.push([0.5; 2]).is_ok() {}
        let voice = Voice::new(rx, control.clone(), Arc::default());
        assert!(r.tx.push(MixerCommand::Play(voice)).is_ok());
        assert!(render(&mut r, 500).iter().all(|f| *f == [0.0; 2]));
        control.paused.store(false, Relaxed);
        assert!(render(&mut r, 1000)[900][0] > 0.49);
    }

    #[test]
    fn stop_fades_out_and_removes_the_voice() {
        let mut r = rig();
        let (c, p) = voice(&mut r, 0.5, 10_000, 1.0);
        render(&mut r, 100);
        c.stop.store(true, Relaxed);
        let out = render(&mut r, 1000);
        assert!(out[0][0] > 0.4 && out[999][0] == 0.0);
        assert!(p.finished.load(Relaxed));
    }

    #[test]
    fn stopping_a_paused_sound_removes_it() {
        let mut r = rig();
        let (c, p) = voice(&mut r, 0.5, 10_000, 1.0);
        c.paused.store(true, Relaxed);
        render(&mut r, 1000);
        c.stop.store(true, Relaxed);
        render(&mut r, 10);
        assert!(p.finished.load(Relaxed));
    }

    #[test]
    fn invalid_samples_never_reach_the_device() {
        let mut r = rig();
        voice(&mut r, f32::NAN, 100, 1.0);
        assert!(render(&mut r, 100).iter().all(|f| *f == [0.0; 2]));
        voice(&mut r, 0.5, 100, 1.0);
        assert!(render(&mut r, 100)[50][0] > 0.49);
    }

    #[test]
    fn microphone_ignores_the_sound_level() {
        let mut r = rig();
        r.out.gain.set(0.0);
        render(&mut r, 48000);
        let (mut tx, rx) = RingBuffer::new(1000);
        for _ in 0..500 {
            tx.push([0.3, 0.3]).unwrap();
        }
        let mic = MicSource { rx, gain: Arc::new(AtomicF32::new(1.0)), cushion: 200, running: false };
        assert!(r.tx.push(MixerCommand::Microphone(Some(mic))).is_ok());
        assert!((render(&mut r, 100)[50][0] - 0.3).abs() < 1e-5);
    }

    #[test]
    fn many_voices_drop_the_oldest() {
        let mut r = rig();
        let (_, first) = voice(&mut r, 0.001, 9000, 1.0);
        for _ in 0..MAX_VOICES {
            voice(&mut r, 0.001, 9000, 1.0);
        }
        render(&mut r, 10);
        assert!(first.finished.load(Relaxed));
        assert_eq!(r.mixer.voices.len(), MAX_VOICES);
    }
}
