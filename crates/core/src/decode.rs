//! Audio file decoding.

use std::fs::File;
use std::path::Path;
use std::sync::LazyLock;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia_adapter_libopus::OpusDecoder;

use crate::windows_media;

/// Sound files, then videos whose sound can be used.
#[rustfmt::skip]
pub const EXTENSIONS: [&str; 36] = [
    "mp3", "mp2", "mp1", "mpga", "wav", "wave", "ogg", "oga", "opus", "flac", "m4a", "m4b",
    "m4r", "aac", "aif", "aiff", "aifc", "caf", "wma", "asf", "amr", "ac3", "ec3", "mka", "weba",
    "mp4", "m4v", "mov", "webm", "mkv", "avi", "wmv", "3gp", "3g2", "3gpp", "ogx",
];
const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;
const MAX_SECONDS: usize = 10 * 60;
/// Bounds memory even for files that claim a very high sample rate.
const MAX_FRAMES: usize = MAX_SECONDS * 48_000;

/// A fully decoded stereo sound at its original sample rate.
pub struct Clip {
    pub frames: Vec<[f32; 2]>,
    pub rate: u32,
}

impl Clip {
    pub fn seconds(&self) -> f32 {
        self.frames.len() as f32 / self.rate as f32
    }

    /// Peak of each of up to 48 equal slices, scaled so the loudest is 255.
    pub fn outline(&self) -> Vec<u8> {
        let slice = self.frames.len().div_ceil(48).max(1);
        let peaks: Vec<f32> = self
            .frames
            .chunks(slice)
            .map(|c| c.iter().flatten().fold(0.0, |m: f32, s| m.max(s.abs())))
            .collect();
        let top = peaks.iter().fold(1e-6f32, |m, p| m.max(*p));
        peaks.iter().map(|p| (p / top * 255.0) as u8).collect()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("Dosya açılamadı: {0}")]
    Io(#[from] std::io::Error),
    #[error("Dosya çok büyük (en fazla 200 MB).")]
    TooBig,
    #[error("Ses çok uzun (en fazla 10 dakika).")]
    TooLong,
    #[error("Bu ses biçimi desteklenmiyor ya da dosya bozuk.")]
    Unsupported,
    #[error("Dosyada çalınacak ses yok.")]
    Empty,
}

/// Gathers decoded blocks into one stereo clip, within the limits above.
#[derive(Default)]
pub(crate) struct Collector {
    frames: Vec<[f32; 2]>,
    rate: u32,
    failure: Option<DecodeError>,
}

impl Collector {
    /// Returns false once there is no point in decoding further.
    pub(crate) fn push(&mut self, interleaved: &[f32], channels: usize, rate: u32) -> bool {
        if channels == 0 || !(4_000..=384_000).contains(&rate) {
            self.failure = Some(DecodeError::Unsupported);
            return false;
        }
        if self.rate == 0 {
            self.rate = rate;
        } else if self.rate != rate {
            return false;
        }
        let clean = |s: f32| {
            if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        };
        self.frames.extend(
            interleaved
                .chunks_exact(channels)
                .map(|f| [clean(f[0]), clean(f[channels.min(2) - 1])]),
        );
        if self.frames.len() > MAX_FRAMES.min(MAX_SECONDS * rate as usize) {
            self.failure = Some(DecodeError::TooLong);
            return false;
        }
        true
    }

    pub(crate) fn finish(mut self) -> Result<Clip, DecodeError> {
        if let Some(failure) = self.failure {
            return Err(failure);
        }
        if self.frames.is_empty() {
            return Err(DecodeError::Empty);
        }
        self.frames.shrink_to_fit();
        Ok(Clip {
            frames: self.frames,
            rate: self.rate,
        })
    }
}

static CODECS: LazyLock<CodecRegistry> = LazyLock::new(|| {
    let mut codecs = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut codecs);
    // Voice messages from WhatsApp, Telegram and Discord are Opus.
    codecs.register_audio_decoder::<OpusDecoder>();
    codecs
});

pub fn decode(path: &Path) -> Result<Clip, DecodeError> {
    let file = File::open(path)?;
    let info = file.metadata()?;
    if !info.is_file() {
        return Err(DecodeError::Unsupported);
    }
    if info.len() > MAX_FILE_BYTES {
        return Err(DecodeError::TooBig);
    }
    match decode_portable(path, file) {
        // Windows knows formats that the built-in decoders do not.
        Err(first @ (DecodeError::Unsupported | DecodeError::Empty)) => windows_media::decode(path)
            .map_err(|second| match second {
                DecodeError::TooLong => second,
                _ => first,
            }),
        result => result,
    }
}

fn decode_portable(path: &Path, file: File) -> Result<Clip, DecodeError> {
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|_| DecodeError::Unsupported)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or(DecodeError::Unsupported)?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or(DecodeError::Unsupported)?;
    let mut decoder = CODECS
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|_| DecodeError::Unsupported)?;

    let mut collector = Collector::default();
    let mut block: Vec<f32> = Vec::new();
    // A truncated file ends with an error; keep what was decoded before it.
    while let Ok(Some(packet)) = format.next_packet() {
        if packet.track_id != track_id {
            continue;
        }
        let audio = match decoder.decode(&packet) {
            Ok(audio) => audio,
            Err(SymphoniaError::DecodeError(_) | SymphoniaError::IoError(_)) => continue,
            Err(_) => break,
        };
        let (channels, rate) = (audio.spec().channels().count(), audio.spec().rate());
        audio.copy_to_vec_interleaved(&mut block);
        if !collector.push(&block, channels, rate) {
            break;
        }
    }
    collector.finish()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Minimal 16-bit PCM WAV file.
    pub(crate) fn wav(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
        let data = samples.len() as u32 * 2;
        let mut out = Vec::new();
        out.extend(b"RIFF");
        out.extend((36 + data).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(channels.to_le_bytes());
        out.extend(rate.to_le_bytes());
        out.extend((rate * u32::from(channels) * 2).to_le_bytes());
        out.extend((channels * 2).to_le_bytes());
        out.extend(16u16.to_le_bytes());
        out.extend(b"data");
        out.extend(data.to_le_bytes());
        samples.iter().for_each(|s| out.extend(s.to_le_bytes()));
        out
    }

    #[test]
    fn decodes_mono_and_stereo_wav() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        std::fs::write(&path, wav(44_100, 1, &[16_384; 4410])).unwrap();
        let clip = decode(&path).unwrap();
        assert_eq!((clip.rate, clip.frames.len()), (44_100, 4410));
        assert!((clip.frames[100][0] - 0.5).abs() < 1e-3);
        assert_eq!(clip.frames[100][0], clip.frames[100][1]);
        assert!(clip.outline().len() <= 48 && clip.outline().iter().all(|p| *p == 255));

        std::fs::write(&path, wav(48_000, 2, &[16_384, -16_384].repeat(480))).unwrap();
        let clip = decode(&path).unwrap();
        assert_eq!(clip.frames.len(), 480);
        assert!((clip.frames[5][1] + 0.5).abs() < 1e-3);
    }

    fn tone(clip: &Clip, hz: f64) -> f64 {
        let step = hz * std::f64::consts::TAU / f64::from(clip.rate);
        let (s, c) = clip
            .frames
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |a, (i, f)| {
                let (sin, cos) = (i as f64 * step).sin_cos();
                (a.0 + f64::from(f[0]) * sin, a.1 + f64::from(f[0]) * cos)
            });
        2.0 * f64::hypot(s, c) / clip.frames.len() as f64
    }

    /// WhatsApp and Discord voice messages are Opus inside a `.ogg` file.
    #[test]
    fn decodes_opus_voice_messages() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/voice.ogg");
        let clip = decode(&path).unwrap();
        assert!((clip.seconds() - 0.3).abs() < 0.03, "{}", clip.seconds());
        assert!((tone(&clip, 440.0) - 0.3).abs() < 0.03);
    }

    #[test]
    fn windows_decoder_reads_the_same_sound() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ses ğüş.wav");
        std::fs::write(&path, wav(44_100, 2, &[16_384, -16_384].repeat(4410))).unwrap();
        let clip = windows_media::decode(&path).unwrap();
        assert_eq!((clip.rate, clip.frames.len()), (44_100, 4410));
        assert!((clip.frames[9][0] - 0.5).abs() < 1e-3 && (clip.frames[9][1] + 0.5).abs() < 1e-3);
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("a.mp3", vec![0u8; 5000]),
            ("b.wav", b"RIFF\xff\xff\xff\xffWAVEfmt ".to_vec()),
            ("c.ogg", b"OggS".repeat(300)),
            ("d.flac", Vec::new()),
            ("e.wav", wav(48_000, 2, &[])),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            assert!(decode(&path).is_err(), "{name}");
        }
        assert!(decode(dir.path()).is_err());
    }
}
