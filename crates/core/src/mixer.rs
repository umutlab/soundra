//! One output's set of playing sounds. The microphone feed and the user's own
//! speakers each own a `Bus`, so their device clocks never have to agree.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use soundra_shared::Limiter;

use crate::decode::Clip;

const MAX_VOICES: usize = 32;
const FADE_SECONDS: f32 = 0.012;

pub enum Command {
    Play {
        sound: u64,
        clip: Arc<Clip>,
        gain: f32,
    },
    SetGain {
        sound: u64,
        gain: f32,
    },
    Stop {
        sound: u64,
    },
    StopAll,
}

struct Voice {
    sound: u64,
    clip: Arc<Clip>,
    gain: f32,
    position: f64,
    fade: f32,
    stopping: bool,
}

pub struct Bus {
    commands: Receiver<Command>,
    volume: Arc<AtomicU32>,
    voices: Vec<Voice>,
    limiter: Limiter,
    rate: u32,
}

impl Bus {
    pub fn new(commands: Receiver<Command>, volume: Arc<AtomicU32>) -> Self {
        Self {
            commands,
            volume,
            voices: Vec::with_capacity(MAX_VOICES),
            limiter: Limiter::new(48_000),
            rate: 48_000,
        }
    }

    /// Forgets everything playing or waiting. Not for audio callbacks: may free memory.
    pub fn clear(&mut self) {
        while self.commands.try_recv().is_ok() {}
        self.voices.clear();
    }

    pub fn is_playing(&self) -> bool {
        !self.voices.is_empty()
    }

    /// `(sound, progress 0..1)` for every sound that is not fading out.
    pub fn progress(&self) -> impl Iterator<Item = (u64, f32)> + '_ {
        self.voices.iter().filter(|v| !v.stopping).map(|v| {
            let done = v.position / v.clip.frames.len().max(1) as f64;
            (v.sound, done.min(1.0) as f32)
        })
    }

    fn apply_commands(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            match command {
                Command::Play { sound, clip, gain } => {
                    if self.voices.len() == MAX_VOICES {
                        self.voices.remove(0);
                    }
                    self.voices.push(Voice {
                        sound,
                        clip,
                        gain,
                        position: 0.0,
                        fade: 1.0,
                        stopping: false,
                    });
                }
                Command::SetGain { sound, gain } => self
                    .voices
                    .iter_mut()
                    .filter(|v| v.sound == sound)
                    .for_each(|v| v.gain = gain),
                Command::Stop { sound } => self
                    .voices
                    .iter_mut()
                    .filter(|v| v.sound == sound)
                    .for_each(|v| v.stopping = true),
                Command::StopAll => self.voices.iter_mut().for_each(|v| v.stopping = true),
            }
        }
    }

    /// Overwrites `out` and returns its peak.
    pub fn render(&mut self, out: &mut [[f32; 2]], rate: u32) -> f32 {
        if rate != self.rate {
            self.rate = rate;
            self.limiter = Limiter::new(rate);
        }
        self.apply_commands();
        out.fill([0.0; 2]);
        let volume = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let fade_step = 1.0 / (FADE_SECONDS * rate as f32);

        for voice in &mut self.voices {
            let step = f64::from(voice.clip.rate) / f64::from(rate);
            for frame in out.iter_mut() {
                if voice.stopping {
                    voice.fade -= fade_step;
                }
                if voice.fade <= 0.0 || voice.position >= voice.clip.frames.len() as f64 {
                    break;
                }
                let sample = interpolate(&voice.clip.frames, voice.position);
                let gain = voice.gain * volume * voice.fade;
                frame[0] += sample[0] * gain;
                frame[1] += sample[1] * gain;
                voice.position += step;
            }
        }
        self.voices
            .retain(|v| v.fade > 0.0 && v.position < v.clip.frames.len() as f64);

        let mut peak = 0.0f32;
        for frame in out.iter_mut() {
            let gain = self.limiter.next(frame[0].abs().max(frame[1].abs()));
            frame[0] *= gain;
            frame[1] *= gain;
            peak = peak.max(frame[0].abs()).max(frame[1].abs());
        }
        peak
    }
}

/// Cubic Hermite interpolation; exact on whole positions.
fn interpolate(frames: &[[f32; 2]], position: f64) -> [f32; 2] {
    let index = position as usize;
    let t = (position - index as f64) as f32;
    let at = |i: usize| frames[i.min(frames.len() - 1)];
    let (a, b, c, d) = (
        at(index.saturating_sub(1)),
        at(index),
        at(index + 1),
        at(index + 2),
    );
    std::array::from_fn(|ch| {
        let (a, b, c, d) = (a[ch], b[ch], c[ch], d[ch]);
        let c1 = 0.5 * (c - a);
        let c2 = a - 2.5 * b + 2.0 * c - 0.5 * d;
        let c3 = 0.5 * (d - a) + 1.5 * (b - c);
        ((c3 * t + c2) * t + c1) * t + b
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Sender};

    fn bus(volume: f32) -> (Sender<Command>, Bus) {
        let (tx, rx) = channel();
        (tx, Bus::new(rx, Arc::new(AtomicU32::new(volume.to_bits()))))
    }

    fn clip(len: usize, value: f32, rate: u32) -> Arc<Clip> {
        Arc::new(Clip {
            frames: vec![[value; 2]; len],
            rate,
        })
    }

    fn play(tx: &Sender<Command>, sound: u64, clip: Arc<Clip>) {
        tx.send(Command::Play {
            sound,
            clip,
            gain: 1.0,
        })
        .unwrap();
    }

    #[test]
    fn applies_volume_and_ends() {
        let (tx, mut bus) = bus(0.5);
        play(&tx, 1, clip(100, 0.8, 48_000));
        let mut out = vec![[0.0; 2]; 150];
        bus.render(&mut out, 48_000);
        assert!((out[50][0] - 0.4).abs() < 1e-5);
        assert_eq!(out[120], [0.0; 2]);
        assert!(!bus.is_playing());
    }

    #[test]
    fn resampling_keeps_pitch_and_length() {
        let (tx, mut bus) = bus(1.0);
        let tone =
            |i: usize, rate: f32| (i as f32 * 440.0 * std::f32::consts::TAU / rate).sin() * 0.5;
        let frames = (0..44_100).map(|i| [tone(i, 44_100.0); 2]).collect();
        play(
            &tx,
            1,
            Arc::new(Clip {
                frames,
                rate: 44_100,
            }),
        );
        let mut out = vec![[0.0; 2]; 47_000];
        bus.render(&mut out, 48_000);
        for (i, frame) in out.iter().enumerate().skip(10) {
            assert!((frame[0] - tone(i, 48_000.0)).abs() < 5e-3, "frame {i}");
        }
        assert!(bus.is_playing());
        bus.render(&mut out[..1100], 48_000);
        assert!(!bus.is_playing());
    }

    #[test]
    fn stacked_sounds_do_not_clip() {
        let (tx, mut bus) = bus(1.0);
        (0..50).for_each(|i| play(&tx, i, clip(1000, 1.0, 48_000)));
        let mut out = vec![[0.0; 2]; 500];
        assert!(bus.render(&mut out, 48_000) <= 1.0);
        assert_eq!(bus.voices.len(), MAX_VOICES);
    }

    #[test]
    fn stop_fades_only_the_chosen_sound() {
        let (tx, mut bus) = bus(1.0);
        play(&tx, 1, clip(48_000, 0.3, 48_000));
        play(&tx, 2, clip(48_000, 0.2, 48_000));
        let mut out = vec![[0.0; 2]; 1000];
        bus.render(&mut out, 48_000);
        tx.send(Command::Stop { sound: 1 }).unwrap();
        bus.render(&mut out, 48_000);
        assert!(out[1][0] > 0.45, "no click at the start of the fade");
        assert!((out[999][0] - 0.2).abs() < 1e-3);
        assert_eq!(bus.progress().map(|p| p.0).collect::<Vec<_>>(), [2]);
        tx.send(Command::StopAll).unwrap();
        bus.render(&mut out, 48_000);
        assert!(!bus.is_playing());
    }
}
