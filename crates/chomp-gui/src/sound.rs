//! The game's sound banks (AWC): decoding a sound to PCM and playing it.

use crate::i18n::{tr, tr_error, trf};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use chomp_vfs::awc;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// Banks bigger than this are not read whole.
pub const MAX_BANK: u64 = 256 << 20;

pub struct Bank {
    pub bytes: Vec<u8>,
    pub sounds: Vec<awc::Sound>,
}

impl Bank {
    pub fn open(file: &std::path::Path, offset: u64, stored: u64, size: u64) -> Result<Self, String> {
        if size > MAX_BANK {
            return Err(trf("sound bank too big to open ({} MB)", &[&(size >> 20)]));
        }
        let raw = chomp_vfs::read_stored(file, offset, stored).map_err(|e| tr_error(&e.to_string()))?;
        let bytes = chomp_vfs::decode(&raw, size).map_err(|e| tr_error(&e.0))?;
        let bank = awc::parse(&bytes).map_err(|e| tr_error(&e.0))?;
        if bank.sounds.is_empty() {
            return Err(trf("bank without sounds ({} streams)", &[&bank.streams.len()]));
        }
        Ok(Self { sounds: bank.sounds, bytes })
    }
}

pub fn codec_name(c: u8) -> String {
    match c {
        awc::OPUS => "Opus".into(),
        c => format!("codec {c}"),
    }
}

/// A decoded sound: interleaved samples.
pub struct Clip {
    pub rate: u32,
    pub channels: usize,
    pub pcm: Vec<f32>,
}

impl Clip {
    pub fn frames(&self) -> usize {
        self.pcm.len() / self.channels
    }
    pub fn secs(&self) -> f64 {
        self.frames() as f64 / self.rate.max(1) as f64
    }
    /// Lowest and highest sample of each of `n` equal slices.
    pub fn peaks(&self, n: usize) -> Vec<(f32, f32)> {
        let frames = self.frames();
        (0..n)
            .map(|i| {
                let (a, b) = (i * frames / n, ((i + 1) * frames / n).max(i * frames / n + 1).min(frames));
                let s = &self.pcm[a * self.channels..b * self.channels];
                s.iter().fold((0f32, 0f32), |(lo, hi), &v| (lo.min(v), hi.max(v)))
            })
            .collect()
    }
}

pub fn decode(b: &[u8], s: &awc::Sound) -> Result<Clip, String> {
    match s.codec {
        awc::OPUS => {
            let packets = awc::packets(b, s);
            let first = packets.first().ok_or(tr("no packets"))?;
            // The packet says mono or stereo; the bank counts both channels' samples.
            let channels = if first[0] & 4 != 0 { 2 } else { 1 };
            let mut dec = opus_pure::OpusDecoder::new(48000, channels).map_err(|e| e.to_string())?;
            let mut pcm = Vec::new();
            let mut buf = vec![0f32; 5760 * channels];
            for p in packets {
                let n = dec.decode(p, 5760, &mut buf).map_err(|e| format!("Opus: {e}"))?;
                pcm.extend_from_slice(&buf[..n * channels]);
            }
            let declared = s.samples as usize / channels * channels;
            if declared > 0 && declared < pcm.len() {
                pcm.truncate(declared);
            }
            Ok(Clip { rate: 48000, channels, pcm })
        }
        c => Err(trf("{} is not decoded yet", &[&codec_name(c)])),
    }
}

/// What a sound can be saved as.
#[derive(Clone, Copy, PartialEq)]
pub enum Format {
    Wav,
    /// The bank's own Opus packets, in Ogg.
    Ogg,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Wav => "wav",
            Format::Ogg => "opus",
        }
    }
}

/// The file for one sound of the bank `b`.
pub fn export(b: &[u8], s: &awc::Sound, format: Format) -> Result<Vec<u8>, String> {
    match format {
        Format::Wav => {
            let clip = decode(b, s)?;
            let data = clip.pcm.len() * 2;
            let size = u32::try_from(data).map_err(|_| tr("sound too long for WAV"))?;
            let mut out = Vec::with_capacity(44 + data);
            out.extend(crate::mp4::wav_header(clip.rate, clip.channels as u16, size));
            out.extend(clip.pcm.iter().flat_map(|v| ((v.clamp(-1., 1.) * 32767.).round() as i16).to_le_bytes()));
            Ok(out)
        }
        Format::Ogg => {
            if s.codec != awc::OPUS {
                return Err(trf("{} is not decoded yet", &[&codec_name(s.codec)]));
            }
            let packets = awc::packets(b, s);
            let channels = if packets.first().and_then(|p| p.first()).is_some_and(|toc| toc & 4 != 0) { 2 } else { 1 };
            // The bank counts both channels' samples; Ogg counts one channel's.
            chomp_vfs::ogg::opus(&packets, u64::from(s.samples / channels)).ok_or_else(|| tr("no packets").into())
        }
    }
}

/// Plays a clip on the default output, from a position that can move.
pub struct Voice {
    pub clip: Arc<Clip>,
    /// Source frame being played, in 1/65536ths.
    at: Arc<AtomicU64>,
    pub paused: Arc<AtomicBool>,
    _stream: cpal::Stream,
}

impl Voice {
    pub fn start(clip: Arc<Clip>) -> Result<Self, String> {
        let device = cpal::default_host().default_output_device().ok_or(tr("no audio output"))?;
        let cfg = device.default_output_config().map_err(|e| e.to_string())?;
        let at = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let out_ch = cfg.channels().max(1) as usize;
        let step = ((clip.rate as f64 / cfg.sample_rate().0 as f64) * 65536.) as u64;
        let fill = {
            let (clip, at, paused) = (clip.clone(), at.clone(), paused.clone());
            move |out: &mut [f32]| {
                out.fill(0.);
                if paused.load(Relaxed) {
                    return;
                }
                let (sc, frames) = (clip.channels, clip.frames());
                let mut pos = at.load(Relaxed);
                for frame in out.chunks_exact_mut(out_ch) {
                    let i = (pos >> 16) as usize;
                    if i + 1 >= frames {
                        paused.store(true, Relaxed);
                        pos = (frames as u64) << 16;
                        break;
                    }
                    let t = (pos & 0xffff) as f32 / 65536.;
                    for (c, o) in frame.iter_mut().enumerate() {
                        let c = c.min(sc - 1);
                        let (a, b) = (clip.pcm[i * sc + c], clip.pcm[(i + 1) * sc + c]);
                        *o = (a + (b - a) * t).clamp(-1., 1.);
                    }
                    pos += step;
                }
                at.store(pos, Relaxed);
            }
        };
        let config: cpal::StreamConfig = cfg.config();
        let err = |e| eprintln!("audio: {e}");
        let stream = match cfg.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(&config, move |d: &mut [f32], _: &cpal::OutputCallbackInfo| fill(d), err, None),
            cpal::SampleFormat::I16 => {
                let mut tmp = Vec::new();
                device.build_output_stream(
                    &config,
                    move |d: &mut [i16], _: &cpal::OutputCallbackInfo| {
                        tmp.resize(d.len(), 0.);
                        fill(&mut tmp);
                        for (o, v) in d.iter_mut().zip(&tmp) {
                            *o = (v * 32767.) as i16;
                        }
                    },
                    err,
                    None,
                )
            }
            f => return Err(trf("audio format {} not supported", &[&format!("{f:?}")])),
        }
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self { clip, at, paused, _stream: stream })
    }

    pub fn secs(&self) -> f64 {
        (self.at.load(Relaxed) >> 16) as f64 / self.clip.rate.max(1) as f64
    }

    pub fn ended(&self) -> bool {
        (self.at.load(Relaxed) >> 16) as usize + 1 >= self.clip.frames()
    }

    pub fn toggle(&self) {
        if self.ended() {
            self.at.store(0, Relaxed);
            self.paused.store(false, Relaxed);
        } else {
            self.paused.fetch_xor(true, Relaxed);
        }
    }

    /// Moves to `frac` of the clip.
    pub fn seek(&self, frac: f32) {
        let f = (frac.clamp(0., 1.) as f64 * self.clip.frames().saturating_sub(1) as f64) as u64;
        self.at.store(f << 16, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_opus() {
        // Silent CELT frames, mono, as the banks store them.
        let mut b = vec![0u8; 16];
        let mut page = Vec::new();
        for _ in 0..3 {
            page.extend([3, 0, 0xf8, 0xff, 0xfe]);
        }
        page.resize(2048, 0);
        b.extend(&page);
        let s = chomp_vfs::awc::Sound { id: 1, samples: 2000, rate: 48000, codec: chomp_vfs::awc::OPUS, pages: vec![(16, 2048)] };
        let c = super::decode(&b, &s).unwrap();
        assert_eq!((c.channels, c.frames(), c.rate), (1, 2000, 48000));
        assert!(c.pcm.iter().all(|v| v.abs() < 1e-3));
        assert_eq!(c.peaks(4).len(), 4);
        let wav = super::export(&b, &s, super::Format::Wav).unwrap();
        assert_eq!((wav.len(), &wav[..4]), (44 + 4000, &b"RIFF"[..]));
        let ogg = super::export(&b, &s, super::Format::Ogg).unwrap();
        assert_eq!(&ogg[..4], b"OggS");
    }
}

