//! Audio pipeline.
//!
//! ```text
//! file -> decoder thread -> resampler -> ring buffer -> mixer (device callback)
//! microphone callback    -> resampler -> ring buffer ---^  (virtual mic output only)
//! ```
//!
//! The device callback only mixes samples that are already in a ring buffer, so
//! a slow disk or a damaged file can never stall or crash the output.

pub mod decode;
pub mod engine;
pub mod mixer;
pub mod resample;

use std::sync::atomic::{AtomicU32, Ordering};

/// One stereo sample.
pub type Frame = [f32; 2];

/// Lowest value of every level control; treated as complete silence.
pub const MIN_DB: f32 = -60.0;
/// Highest value of every level control.
pub const MAX_DB: f32 = 24.0;

pub fn db_to_gain(db: f32) -> f32 {
    if !db.is_finite() || db <= MIN_DB { 0.0 } else { 10f32.powf(db.min(MAX_DB) / 20.0) }
}

pub fn gain_to_db(gain: f32) -> f32 {
    (20.0 * gain.max(1e-6).log10()).max(MIN_DB)
}

/// An `f32` that can be shared with the audio thread without locking.
#[derive(Debug)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decibel_conversion() {
        assert_eq!(db_to_gain(0.0), 1.0);
        assert!((db_to_gain(6.0206) - 2.0).abs() < 1e-3);
        assert!((db_to_gain(-6.0206) - 0.5).abs() < 1e-3);
        assert_eq!(db_to_gain(MIN_DB), 0.0);
        assert_eq!(db_to_gain(f32::NAN), 0.0);
        assert_eq!(db_to_gain(500.0), db_to_gain(MAX_DB));
        assert!((gain_to_db(db_to_gain(-12.5)) + 12.5).abs() < 1e-3);
    }
}
