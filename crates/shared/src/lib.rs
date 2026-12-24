//! Memory layout and real-time code shared by the microphone effect (which runs
//! inside `audiodg.exe`) and the desktop app.
//!
//! The effect treats everything in [`Shared`] as untrusted input: indices are
//! masked, samples are sanitised, and nothing read from it can cause a panic,
//! an allocation or an out-of-bounds access.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const MAGIC: u32 = 0x5352_4E44;
pub const VERSION: u32 = 1;
/// Sounds are queued at this rate; each microphone stream converts to its own.
pub const RING_RATE: u32 = 48_000;
/// Ring capacity in stereo frames. Must stay a power of two.
pub const RING_FRAMES: usize = 1 << 15;
pub const SECTION_NAME: &str = "Global\\SoundraMicLinkV1";

const CEILING: f32 = 0.97;
const MAX_GAIN: f32 = 4.0;
/// More than this waiting in the ring means a reader has fallen behind.
const MAX_QUEUED: u64 = RING_FRAMES as u64 / 2;

/// Lives in a named section. Every field is atomic, and all-zero bytes are valid.
#[repr(C)]
pub struct Shared {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    /// Written by the effect.
    pub effect_beat: AtomicU32,
    pub read_frames: AtomicU64,
    pub mic_peak: AtomicU32,
    pub out_peak: AtomicU32,
    /// Written by the app.
    pub write_frames: AtomicU64,
    pub app_beat: AtomicU32,
    pub mic_gain: AtomicU32,
    ring: [AtomicU32; RING_FRAMES * 2],
}

impl Shared {
    /// Heap-allocated zeroed instance, for tests and for running without the effect.
    pub fn boxed() -> Box<Self> {
        // SAFETY: every field is an atomic integer, for which all-zero is valid.
        unsafe { Box::<Self>::new_zeroed().assume_init() }
    }

    pub fn init(&self) {
        self.version.store(VERSION, Ordering::Relaxed);
        self.magic.store(MAGIC, Ordering::Release);
    }

    pub fn is_compatible(&self) -> bool {
        self.magic.load(Ordering::Acquire) == MAGIC
            && self.version.load(Ordering::Relaxed) == VERSION
    }

    fn sample(&self, frame: u64, channel: usize) -> f32 {
        let slot = (frame as usize & (RING_FRAMES - 1)) * 2 + (channel & 1);
        sanitize(f32::from_bits(self.ring[slot].load(Ordering::Relaxed)))
    }

    /// How many frames the app should write to keep `latency` frames queued.
    pub fn wanted(&self, latency: usize) -> usize {
        let queued = self
            .write_frames
            .load(Ordering::Relaxed)
            .wrapping_sub(self.read_frames.load(Ordering::Acquire));
        let latency = latency.min(RING_FRAMES / 4) as u64;
        if queued > MAX_QUEUED {
            return 0;
        }
        latency.saturating_sub(queued) as usize
    }

    /// Silences frames left over from an earlier run of the app.
    pub fn clear_pending(&self) {
        self.ring.iter().for_each(|s| s.store(0, Ordering::Relaxed));
    }

    /// Appends frames. Only one app instance may write.
    pub fn push(&self, frames: &[[f32; 2]]) {
        let start = self.write_frames.load(Ordering::Relaxed);
        for (i, frame) in frames.iter().enumerate() {
            let slot = (start.wrapping_add(i as u64) as usize & (RING_FRAMES - 1)) * 2;
            self.ring[slot].store(frame[0].to_bits(), Ordering::Relaxed);
            self.ring[slot + 1].store(frame[1].to_bits(), Ordering::Relaxed);
        }
        self.write_frames
            .store(start.wrapping_add(frames.len() as u64), Ordering::Release);
    }
}

fn sanitize(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-MAX_GAIN, MAX_GAIN)
    } else {
        0.0
    }
}

/// Instant-attack, slow-release peak limiter.
pub struct Limiter {
    gain: f32,
    release: f32,
}

impl Limiter {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            gain: 1.0,
            release: 1.0 - (-1.0 / (0.12 * sample_rate.max(1) as f32)).exp(),
        }
    }

    /// Returns the gain to apply to a frame whose absolute peak is `peak`.
    #[inline]
    pub fn next(&mut self, peak: f32) -> f32 {
        self.gain += (1.0 - self.gain) * self.release;
        if self.gain > 0.9999 {
            self.gain = 1.0;
        }
        if peak * self.gain > CEILING {
            self.gain = CEILING / peak;
        }
        self.gain
    }

    fn idle(&self) -> bool {
        self.gain == 1.0
    }
}

/// The effect's side: mixes queued frames into the microphone buffer.
pub struct Reader {
    cursor: u64,
    /// Position between two ring frames, for streams that do not run at `RING_RATE`.
    fraction: f64,
    app_beat: u32,
    stale_frames: u32,
    rate: u32,
    gain: f32,
    limiter: Limiter,
}

impl Reader {
    pub fn new(shared: &Shared, sample_rate: u32) -> Self {
        Self {
            // Join wherever the other streams currently are.
            cursor: shared.read_frames.load(Ordering::Acquire),
            fraction: 0.0,
            app_beat: shared.app_beat.load(Ordering::Relaxed),
            // Until the app proves it is alive, leave the microphone untouched.
            stale_frames: sample_rate,
            rate: sample_rate.max(1),
            gain: 1.0,
            limiter: Limiter::new(sample_rate),
        }
    }

    /// Mixes in place and returns the output peak.
    /// Real-time safe: no allocation, lock, system call or panic.
    pub fn process(&mut self, shared: &Shared, buffer: &mut [f32], channels: usize) -> f32 {
        if channels == 0 {
            return 0.0;
        }
        let frames = buffer.len() / channels;

        let beat = shared.app_beat.load(Ordering::Relaxed);
        if beat != self.app_beat {
            self.app_beat = beat;
            self.stale_frames = 0;
        } else {
            self.stale_frames = self.stale_frames.saturating_add(frames as u32);
        }
        let app_alive = self.stale_frames < self.rate / 2;

        let written = shared.write_frames.load(Ordering::Acquire);
        let mut queued = written.wrapping_sub(self.cursor);
        if !app_alive {
            // Consume nothing, but stay level with any stream that already does.
            self.cursor = shared.read_frames.load(Ordering::Relaxed);
            queued = 0;
        } else if queued > MAX_QUEUED {
            // Fell behind another stream, or the counters are corrupt.
            let published = shared.read_frames.load(Ordering::Relaxed);
            let fallback = written.wrapping_sub(published);
            queued = if fallback <= MAX_QUEUED { fallback } else { 0 };
            self.cursor = written.wrapping_sub(queued);
        }
        let pace = f64::from(RING_RATE) / f64::from(self.rate);
        // Averaging when slowing down keeps high notes from folding into noise.
        let width = (pace as usize).max(1);
        let needed = width as f64 + if pace == 1.0 { 0.0 } else { 1.0 };
        let spare = queued as f64 - needed - self.fraction;
        let ready = if spare < 0.0 {
            0
        } else {
            ((spare / pace) as usize + 1).min(frames)
        };

        let target = if app_alive {
            sanitize(f32::from_bits(shared.mic_gain.load(Ordering::Relaxed))).max(0.0)
        } else {
            1.0
        };
        let step = 1.0 / (0.01 * self.rate as f32);

        let (mut mic_peak, mut out_peak) = (0.0f32, 0.0f32);
        for (i, frame) in buffer.chunks_exact_mut(channels).enumerate() {
            self.gain += (target - self.gain).clamp(-step, step);
            let (left, right) = if i < ready {
                let position = self.fraction + i as f64 * pace;
                let at = self.cursor.wrapping_add(position as u64);
                let between = position.fract() as f32;
                let read = |channel| {
                    if pace == 1.0 {
                        return shared.sample(at, channel);
                    }
                    let sum: f32 = (0..width as u64)
                        .map(|n| {
                            let a = shared.sample(at.wrapping_add(n), channel);
                            let b = shared.sample(at.wrapping_add(n + 1), channel);
                            a + (b - a) * between
                        })
                        .sum();
                    sum / width as f32
                };
                (read(0), read(1))
            } else {
                (0.0, 0.0)
            };
            let mut peak = 0.0f32;
            for (c, s) in frame.iter_mut().enumerate() {
                mic_peak = mic_peak.max(s.abs());
                let add = match (channels, c & 1) {
                    (1, _) => (left + right) * 0.5,
                    (_, 0) => left,
                    _ => right,
                };
                // Skipping the arithmetic keeps an idle microphone bit-exact.
                if self.gain != 1.0 || add != 0.0 {
                    *s = *s * self.gain + add;
                }
                peak = peak.max(s.abs());
            }
            // Only police peaks we could have caused.
            if i < ready || !self.limiter.idle() {
                let g = self.limiter.next(peak);
                if g != 1.0 {
                    frame.iter_mut().for_each(|s| *s *= g);
                    peak *= g;
                }
            }
            out_peak = out_peak.max(peak);
        }

        let moved = self.fraction + ready as f64 * pace;
        self.cursor = self.cursor.wrapping_add(moved as u64);
        self.fraction = moved.fract();
        // Several streams may read at once; the one furthest ahead drives the app.
        let published = shared.read_frames.load(Ordering::Relaxed);
        if self.cursor.wrapping_sub(published) <= MAX_QUEUED
            || written.wrapping_sub(published) > MAX_QUEUED
        {
            shared.read_frames.store(self.cursor, Ordering::Release);
        }
        shared.mic_peak.store(mic_peak.to_bits(), Ordering::Relaxed);
        shared.out_peak.store(out_peak.to_bits(), Ordering::Relaxed);
        shared.effect_beat.fetch_add(1, Ordering::Relaxed);
        out_peak
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn alive(shared: &Shared, mic_gain: f32) {
        shared.mic_gain.store(mic_gain.to_bits(), Ordering::Relaxed);
        shared.app_beat.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn microphone_is_bit_exact_when_app_is_absent() {
        let shared = Shared::boxed();
        let mut reader = Reader::new(&shared, RATE);
        let input: Vec<f32> = (0..960).map(|i| (i as f32 * 0.1).sin() * 1.3).collect();
        let mut buf = input.clone();
        reader.process(&shared, &mut buf, 2);
        assert_eq!(buf, input);
    }

    #[test]
    fn queued_sound_is_added_to_the_microphone() {
        let shared = Shared::boxed();
        let mut reader = Reader::new(&shared, RATE);
        alive(&shared, 1.0);
        shared.push(&[[0.25, -0.25]; 100]);
        let mut buf = vec![0.1; 400];
        reader.process(&shared, &mut buf, 2);
        assert!((buf[0] - 0.35).abs() < 1e-6 && (buf[1] + 0.15).abs() < 1e-6);
        assert_eq!(
            buf[200], 0.1,
            "after the queue runs out only the mic remains"
        );
        assert_eq!(shared.read_frames.load(Ordering::Relaxed), 100);
    }

    #[test]
    fn mono_microphone_gets_the_average() {
        let shared = Shared::boxed();
        let mut reader = Reader::new(&shared, RATE);
        alive(&shared, 1.0);
        shared.push(&[[0.4, 0.2]; 10]);
        let mut buf = vec![0.0; 10];
        reader.process(&shared, &mut buf, 1);
        assert!((buf[5] - 0.3).abs() < 1e-6);
    }

    #[test]
    fn output_never_exceeds_the_ceiling() {
        let shared = Shared::boxed();
        let mut reader = Reader::new(&shared, RATE);
        alive(&shared, 1.0);
        shared.push(&[[3.5, -3.5]; 480]);
        let mut buf = vec![0.9; 960];
        reader.process(&shared, &mut buf, 2);
        assert!(buf.iter().all(|s| s.abs() <= CEILING + 1e-5));
    }

    #[test]
    fn hostile_values_are_neutralised() {
        let shared = Shared::boxed();
        let mut reader = Reader::new(&shared, RATE);
        alive(&shared, f32::NAN);
        shared.push(&[[f32::NAN, f32::INFINITY]; 64]);
        let mut buf = vec![0.1; 128];
        reader.process(&shared, &mut buf, 2);
        assert!(buf.iter().all(|s| s.is_finite()));

        for bogus in [u64::MAX, u64::MAX / 2, 1 << 40, 0] {
            alive(&shared, 1.0);
            shared.write_frames.store(bogus, Ordering::Relaxed);
            let mut buf = vec![0.1; 4096];
            reader.process(&shared, &mut buf, 2);
            assert!(buf.iter().all(|s| s.is_finite()));
        }
        reader.process(&shared, &mut [0.0; 7], 0);
        reader.process(&shared, &mut [0.0; 7], 3);
    }

    #[test]
    fn dead_app_cannot_leave_the_microphone_ducked() {
        let shared = Shared::boxed();
        let mut reader = Reader::new(&shared, RATE);
        alive(&shared, 0.0);
        let mut buf = vec![0.5; 4800];
        reader.process(&shared, &mut buf, 1);
        assert!(buf[4799].abs() < 1e-6, "ducked while the app is alive");
        for _ in 0..10 {
            buf.fill(0.5);
            reader.process(&shared, &mut buf, 1);
        }
        assert_eq!(buf[4799], 0.5, "restored once the app stops responding");
    }

    #[test]
    fn writer_keeps_the_requested_latency_and_wraps() {
        let shared = Shared::boxed();
        let mut reader = Reader::new(&shared, RATE);
        let mut buf = vec![0.0; 480];
        for _ in 0..500 {
            alive(&shared, 1.0);
            let want = shared.wanted(1440);
            shared.push(&vec![[0.5, 0.5]; want]);
            assert_eq!(shared.wanted(1440), 0);
            buf.fill(0.0);
            reader.process(&shared, &mut buf, 1);
            assert!(buf.iter().all(|s| (*s - 0.5).abs() < 1e-6));
        }
        assert!(shared.read_frames.load(Ordering::Relaxed) > RING_FRAMES as u64);
    }

    #[test]
    fn two_streams_both_hear_the_sound_without_drifting_apart() {
        let shared = Shared::boxed();
        let mut discord = Reader::new(&shared, RATE);
        let mut whatsapp = None;
        let mut buf = vec![0.0; 480];
        for round in 0..400 {
            alive(&shared, 1.0);
            shared.push(&vec![[0.5, 0.5]; shared.wanted(1440)]);
            if round == 100 {
                whatsapp = Some(Reader::new(&shared, RATE));
            }
            for reader in std::iter::once(&mut discord).chain(whatsapp.as_mut()) {
                buf.fill(0.0);
                let joining = round == 100 && reader.stale_frames >= RATE;
                reader.process(&shared, &mut buf, 1);
                // A new stream stays untouched until it sees the app's next beat.
                let expected = if joining { 0.0 } else { 0.5 };
                assert!(
                    buf.iter().all(|s| (*s - expected).abs() < 1e-6),
                    "round {round}"
                );
            }
            assert!(
                shared.wanted(1440) <= 480,
                "latency must not grow or shrink"
            );
        }
        let other = whatsapp.unwrap();
        assert!(discord.cursor.abs_diff(other.cursor) <= 1440);
    }

    #[test]
    fn streams_with_different_rates_hear_the_same_pitch() {
        let shared = Shared::boxed();
        let mut readers = [48_000, 16_000, 44_100].map(|rate| Reader::new(&shared, rate));
        let mut heard = [const { Vec::new() }; 3];
        let mut phase = 0.0f32;
        for _ in 0..200 {
            alive(&shared, 1.0);
            let tone: Vec<_> = (0..shared.wanted(1680))
                .map(|_| {
                    phase = (phase + 440.0 / RING_RATE as f32).fract();
                    [(phase * std::f32::consts::TAU).sin() * 0.5; 2]
                })
                .collect();
            shared.push(&tone);
            for (reader, heard) in readers.iter_mut().zip(&mut heard) {
                let mut buf = vec![0.0; reader.rate as usize / 100];
                reader.process(&shared, &mut buf, 1);
                heard.extend(buf);
            }
        }
        for (reader, heard) in readers.iter().zip(&heard) {
            // Skips the start, where a stream waits for the app's first beat.
            let second = &heard[reader.rate as usize / 2..][..reader.rate as usize];
            let rising = second
                .windows(2)
                .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
                .count();
            assert!(
                rising.abs_diff(440) <= 1,
                "{} Hz gave {rising}",
                reader.rate
            );
            let jump = second
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0, f32::max);
            assert!(jump < 0.1, "{} Hz has a gap: {jump}", reader.rate);
        }
    }

    #[test]
    fn link_recovers_after_corrupt_counters() {
        let shared = Shared::boxed();
        let mut reader = Reader::new(&shared, RATE);
        shared.read_frames.store(u64::MAX - 5, Ordering::Relaxed);
        shared.write_frames.store(77, Ordering::Relaxed);
        let mut buf = vec![0.0; 480];
        for _ in 0..5 {
            alive(&shared, 1.0);
            shared.push(&vec![[0.5, 0.5]; shared.wanted(1440)]);
            buf.fill(0.0);
            reader.process(&shared, &mut buf, 1);
        }
        assert!(buf.iter().all(|s| (*s - 0.5).abs() < 1e-6));
    }
}
