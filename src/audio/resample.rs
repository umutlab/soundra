//! Windowed-sinc sample rate converter for stereo streams.

use super::Frame;

const PHASES: usize = 256;

pub struct Resampler {
    /// Distance between two output samples, measured in input samples.
    step: f64,
    /// Position of the next output sample inside `buf`.
    pos: f64,
    /// Number of filter taps on each side of the output position.
    half: usize,
    /// `(PHASES + 1)` filters of `2 * half` taps each.
    table: Vec<f32>,
    buf: Vec<Frame>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let ratio = to as f64 / from as f64;
        // When downsampling, the filter has to cut at the *output* Nyquist.
        let cutoff = ratio.min(1.0) * 0.94;
        let half = ((16.0 / ratio.min(1.0)).ceil() as usize).min(128);
        let taps = half * 2;
        let mut table = Vec::with_capacity((PHASES + 1) * taps);
        for phase in 0..=PHASES {
            let frac = phase as f64 / PHASES as f64;
            let row: Vec<f64> = (0..taps)
                .map(|t| {
                    let x = t as f64 - (half as f64 - 1.0) - frac;
                    sinc(cutoff * x) * blackman(x / half as f64)
                })
                .collect();
            let sum: f64 = row.iter().sum();
            table.extend(row.iter().map(|v| (v / sum) as f32));
        }
        Self { step: from as f64 / to as f64, pos: half as f64, half, table, buf: vec![[0.0; 2]; half] }
    }

    /// Converts `input`, appending to `out`. `speed` nudges the ratio (1.0 = nominal)
    /// and is used to follow the clock drift between two sound cards.
    pub fn process(&mut self, input: &[Frame], speed: f64, out: &mut Vec<Frame>) {
        self.buf.extend_from_slice(input);
        let taps = self.half * 2;
        let step = self.step * speed;
        while self.pos as usize + self.half < self.buf.len() {
            let base = self.pos as usize;
            let phase = (self.pos - base as f64) * PHASES as f64;
            let row = phase as usize;
            let mix = (phase - row as f64) as f32;
            let a = &self.table[row * taps..(row + 1) * taps];
            let b = &self.table[(row + 1) * taps..(row + 2) * taps];
            let window = &self.buf[base + 1 - self.half..=base + self.half];
            let mut acc = [0.0f32; 2];
            for ((frame, a), b) in window.iter().zip(a).zip(b) {
                let h = a + (b - a) * mix;
                acc[0] += frame[0] * h;
                acc[1] += frame[1] * h;
            }
            out.push(acc);
            self.pos += step;
        }
        let used = (self.pos as usize).saturating_sub(self.half).min(self.buf.len());
        self.buf.drain(..used);
        self.pos -= used as f64;
    }

    /// Pushes out the samples still held back by the filter delay.
    pub fn flush(&mut self, out: &mut Vec<Frame>) {
        let pad = vec![[0.0; 2]; self.half];
        self.process(&pad, 1.0, out);
    }
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

/// Blackman window over `-1..=1`.
fn blackman(x: f64) -> f64 {
    if x.abs() >= 1.0 {
        return 0.0;
    }
    let px = std::f64::consts::PI * x;
    0.42 + 0.5 * px.cos() + 0.08 * (2.0 * px).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, rate: u32, n: usize) -> Vec<Frame> {
        (0..n)
            .map(|i| {
                let v = (std::f64::consts::TAU * freq * i as f64 / rate as f64).sin() as f32;
                [v, -v]
            })
            .collect()
    }

    fn convert(input: &[Frame], from: u32, to: u32, chunk: usize) -> Vec<Frame> {
        let mut r = Resampler::new(from, to);
        let mut out = Vec::new();
        for c in input.chunks(chunk) {
            r.process(c, 1.0, &mut out);
        }
        r.flush(&mut out);
        out
    }

    #[test]
    fn keeps_a_sine_intact_up_and_down() {
        for (from, to) in [(44100, 48000), (48000, 44100), (22050, 48000), (96000, 48000)] {
            let out = convert(&sine(1000.0, from, from as usize), from, to, 777);
            assert!((out.len() as i64 - to as i64).abs() <= 2, "{from}->{to}: {}", out.len());
            let want = sine(1000.0, to, to as usize);
            for i in 200..out.len() - 200 {
                assert!((out[i][0] - want[i][0]).abs() < 2e-3, "{from}->{to} at {i}");
                assert!((out[i][1] - want[i][1]).abs() < 2e-3);
            }
        }
    }

    #[test]
    fn removes_content_above_the_output_nyquist() {
        let out = convert(&sine(30000.0, 96000, 96000), 96000, 48000, 1024);
        let peak = out[200..out.len() - 200].iter().fold(0f32, |m, f| m.max(f[0].abs()));
        assert!(peak < 0.01, "aliasing at {peak}");
    }

    #[test]
    fn chunk_size_does_not_change_the_result() {
        let input = sine(440.0, 44100, 5000);
        let (small, large) = (convert(&input, 44100, 48000, 1), convert(&input, 44100, 48000, 5000));
        assert_eq!(small.len(), large.len());
        assert!(small.iter().zip(&large).all(|(a, b)| (a[0] - b[0]).abs() < 1e-5));
    }
}
