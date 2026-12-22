//! File decoding on top of Symphonia.

use super::Frame;
use std::{fs::File, path::Path};
use symphonia::core::{
    codecs::audio::{AudioDecoder, AudioDecoderOptions},
    errors::Error as SymError,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
    units::{Time, TimeBase},
};

/// File name extensions offered in dialogs and picked up from folders.
pub const EXTENSIONS: &[&str] =
    &["mp3", "wav", "ogg", "oga", "flac", "m4a", "mp4", "aac", "aif", "aiff", "caf", "mka", "webm"];

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|known| known.eq_ignore_ascii_case(e)))
}

pub struct Source {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    duration: Option<f64>,
    /// Decoded samples before this timestamp are dropped (accurate seeking).
    skip_until: Option<i64>,
    samples: Vec<f32>,
}

impl Source {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let stream = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let format = symphonia::default::get_probe()
            .probe(&hint, stream, FormatOptions::default(), MetadataOptions::default())
            .map_err(|e| e.to_string())?;
        let track = format.default_track(TrackType::Audio).ok_or("no audio track")?;
        let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("unknown codec")?;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| e.to_string())?;
        let from_ticks = track.duration.zip(track.time_base).map(|(d, tb)| d.get() as f64 * f64::from(tb));
        let from_frames = track.num_frames.zip(params.sample_rate).map(|(n, r)| n as f64 / r as f64);
        Ok(Self {
            track_id: track.id,
            time_base: track.time_base,
            duration: from_ticks.or(from_frames).filter(|d| d.is_finite() && *d > 0.0),
            skip_until: None,
            samples: Vec::new(),
            decoder,
            format,
        })
    }

    /// Length in seconds, if the container knows it.
    pub fn duration(&self) -> Option<f64> {
        self.duration
    }

    pub fn seek(&mut self, seconds: f64) -> Result<(), String> {
        let time = Time::try_from_secs_f64(seconds.max(0.0)).ok_or("invalid position")?;
        let to = SeekTo::Time { time, track_id: Some(self.track_id) };
        let seeked = self.format.seek(SeekMode::Accurate, to).map_err(|e| e.to_string())?;
        self.decoder.reset();
        self.skip_until = Some(seeked.required_ts.get());
        Ok(())
    }

    /// Decodes the next block into `out` (replacing its contents) and returns its
    /// sample rate, or `None` at the end. Damaged packets are skipped.
    pub fn next_block(&mut self, out: &mut Vec<Frame>) -> Result<Option<u32>, String> {
        out.clear();
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                // Truncated files end with an I/O error; play what was there.
                Ok(None) | Err(SymError::ResetRequired | SymError::IoError(_)) => return Ok(None),
                Err(e) => return Err(e.to_string()),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                Err(SymError::DecodeError(_) | SymError::IoError(_)) => continue,
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            };
            let rate = decoded.spec().rate();
            let channels = decoded.num_planes();
            if decoded.frames() == 0 || channels == 0 || rate == 0 {
                continue;
            }
            decoded.copy_to_vec_interleaved(&mut self.samples);
            to_stereo(&self.samples, channels, out);

            if let Some(target) = self.skip_until {
                let tick = self.time_base.map_or(1.0 / rate as f64, f64::from);
                let behind = (target - packet.pts.get()) as f64 * tick * rate as f64;
                if behind >= out.len() as f64 {
                    out.clear();
                    continue;
                }
                self.skip_until = None;
                out.drain(..behind.max(0.0) as usize);
            }
            return Ok(Some(rate));
        }
    }
}

/// Appends interleaved samples as stereo. Surround keeps front left/right and
/// folds in the centre channel, where speech usually lives.
pub fn to_stereo(samples: &[f32], channels: usize, out: &mut Vec<Frame>) {
    match channels {
        0 => {}
        1 => out.extend(samples.iter().map(|&s| [s, s])),
        2 => out.extend(samples.chunks_exact(2).map(|f| [f[0], f[1]])),
        3 | 5.. => out.extend(samples.chunks_exact(channels).map(|f| {
            let centre = f[2] * std::f32::consts::FRAC_1_SQRT_2;
            [f[0] + centre, f[1] + centre]
        })),
        4 => out.extend(samples.chunks_exact(4).map(|f| [f[0], f[1]])),
    }
}

/// Checks that a file is playable and returns its length in seconds.
pub fn probe(path: &Path) -> Result<Option<f64>, String> {
    // A malformed file must not take the program down with it.
    std::panic::catch_unwind(|| {
        let mut source = Source::open(path)?;
        let mut block = Vec::new();
        if source.next_block(&mut block)?.is_none() {
            return Err("no audio data".into());
        }
        Ok(source.duration())
    })
    .unwrap_or_else(|_| Err("damaged file".into()))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Writes a 16-bit WAV whose left channel ramps up over its whole length.
    pub fn ramp_wav(name: &str, rate: u32, channels: u16, seconds: f64) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("soundra-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let frames = (rate as f64 * seconds) as u32;
        let data_len = frames * channels as u32 * 2;
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((36 + data_len).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(channels.to_le_bytes());
        b.extend(rate.to_le_bytes());
        b.extend((rate * channels as u32 * 2).to_le_bytes());
        b.extend((channels * 2).to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend(data_len.to_le_bytes());
        for i in 0..frames {
            let v = (i as f64 / frames as f64 * 32767.0) as i16;
            for _ in 0..channels {
                b.extend(v.to_le_bytes());
            }
        }
        std::fs::write(&path, b).unwrap();
        path
    }

    fn read_all(s: &mut Source) -> Vec<Frame> {
        let (mut all, mut block) = (Vec::new(), Vec::new());
        while s.next_block(&mut block).unwrap().is_some() {
            all.extend_from_slice(&block);
        }
        all
    }

    #[test]
    fn decodes_wav_completely() {
        let path = ramp_wav("full.wav", 44100, 1, 1.0);
        let mut s = Source::open(&path).unwrap();
        assert!((s.duration().unwrap() - 1.0).abs() < 1e-3);
        let all = read_all(&mut s);
        assert_eq!(all.len(), 44100);
        assert!((all[22050][0] - 0.5).abs() < 1e-3);
        assert_eq!(all[22050][0], all[22050][1]);
    }

    #[test]
    fn seeks_to_the_exact_sample() {
        let path = ramp_wav("seek.wav", 48000, 2, 2.0);
        let mut s = Source::open(&path).unwrap();
        s.seek(1.5).unwrap();
        let all = read_all(&mut s);
        assert_eq!(all.len(), 24000);
        assert!((all[0][0] - 0.75).abs() < 1e-3);
    }

    #[test]
    fn rejects_garbage_and_missing_files() {
        let path = ramp_wav("garbage.mp3", 8000, 1, 0.1);
        std::fs::write(&path, vec![0x5au8; 5000]).unwrap();
        assert!(probe(&path).is_err());
        std::fs::write(&path, b"").unwrap();
        assert!(probe(&path).is_err());
        assert!(probe(Path::new("/does/not/exist.wav")).is_err());
    }

    #[test]
    fn truncated_file_plays_what_is_left() {
        let path = ramp_wav("cut.wav", 44100, 1, 1.0);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        let n = read_all(&mut Source::open(&path).unwrap()).len();
        assert!((20000..=22050).contains(&n), "{n}");
    }

    #[test]
    fn extension_filter_ignores_case() {
        assert!(is_audio_file(Path::new("a/B.MP3")));
        assert!(!is_audio_file(Path::new("a/notes.txt")));
        assert!(!is_audio_file(Path::new("mp3")));
    }

    #[test]
    fn surround_keeps_the_centre_channel() {
        let mut out = Vec::new();
        to_stereo(&[0.1, 0.2, 1.0, 0.0, 0.0, 0.0], 6, &mut out);
        assert!((out[0][0] - 0.807).abs() < 1e-3 && (out[0][1] - 0.907).abs() < 1e-3);
    }

    /// Real encoder output, generated by `tests/fixtures/make.sh`.
    #[test]
    fn decodes_every_advertised_format() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for name in ["tone.mp3", "tone.ogg", "tone.flac", "tone.m4a", "tone.aac", "tone.aiff", "tone.caf", "tone.mka"] {
            let path = dir.join(name);
            probe(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
            let mut s = Source::open(&path).unwrap();
            let all = read_all(&mut s);
            assert!((all.len() as f64 / 44100.0 - 1.0).abs() < 0.1, "{name}: {} frames", all.len());
            // The AAC encoder overshoots where the tone is cut off, so look at the middle.
            let peak = all[10_000..30_000].iter().fold(0f32, |m, f| m.max(f[0].abs()));
            assert!((0.4..0.65).contains(&peak), "{name}: peak {peak}");
            s = Source::open(&path).unwrap();
            if s.seek(0.5).is_ok() {
                let rest = read_all(&mut s).len() as f64 / 44100.0;
                assert!((rest - 0.5).abs() < 0.1, "{name}: {rest} s after seek");
            }
        }
    }
}
