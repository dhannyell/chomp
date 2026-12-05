//! The game's sound banks (AWC): decoding a sound to PCM and playing it.

use crate::i18n::{tr, tr_error, trf};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU32, AtomicU64};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use chomp_vfs::awc;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// Banks bigger than this are not read whole.
pub const MAX_BANK: u64 = 256 << 20;

pub struct Bank {
    pub bytes: Vec<u8>,
    pub sounds: Vec<awc::Sound>,
    /// The sounds are tracks of one recording, played together. The bank does
    /// not say which speaker each is for, and some are separate layers.
    pub channels: bool,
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
        let channels = bank.flags & 4 != 0 && are_channels(&bank.sounds);
        Ok(Self { channels, sounds: bank.sounds, bytes })
    }
}

fn are_channels(sounds: &[awc::Sound]) -> bool {
    sounds.len() > 1 && sounds.windows(2).all(|w| w[0].samples == w[1].samples && w[0].rate == w[1].rate)
}

pub fn codec_name(c: u8) -> String {
    match c {
        awc::OPUS => "Opus".into(),
        awc::SPECTRUM => "FFT".into(),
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

/// A sound's channels and length in seconds, without decoding it.
pub fn shape(b: &[u8], s: &awc::Sound) -> (usize, f64) {
    let rate = f64::from(s.rate.max(1));
    match s.codec {
        awc::OPUS => {
            // The first packet says mono or stereo; its length comes before it.
            let toc = s.pages.first().and_then(|&(at, len)| (len > 2).then(|| b.get(at + 2)).flatten());
            let channels = if toc.is_some_and(|toc| toc & 4 != 0) { 2 } else { 1 };
            (channels, f64::from(s.samples) / channels as f64 / rate)
        }
        // Half the floats are samples, less the block that ends them.
        awc::SPECTRUM => (1, f64::from((s.samples / 2).saturating_sub(1024)) / rate),
        _ => (1, f64::from(s.samples) / rate),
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
        awc::SPECTRUM => {
            let pcm = awc::spectrum(b, s).ok_or_else(|| trf("{} is not decoded yet", &[&codec_name(s.codec)]))?;
            Ok(Clip { rate: s.rate, channels: 1, pcm })
        }
        c => Err(trf("{} is not decoded yet", &[&codec_name(c)])),
    }
}

/// The sounds side by side, in the bank's order, as one clip.
pub fn decode_channels(b: &[u8], sounds: &[awc::Sound]) -> Result<Clip, String> {
    let clips = sounds.iter().map(|s| decode(b, s)).collect::<Result<Vec<_>, _>>()?;
    join(clips).ok_or_else(|| tr("these sounds cannot be put together").into())
}

/// Clips of one rate with their channels side by side; as long as the
/// shortest. A track may itself be stereo.
fn join(clips: Vec<Clip>) -> Option<Clip> {
    let rate = clips.first()?.rate;
    if clips.iter().any(|c| c.rate != rate) {
        return None;
    }
    let frames = clips.iter().map(Clip::frames).min()?;
    let channels = clips.iter().map(|c| c.channels).sum();
    let pcm = (0..frames).flat_map(|i| clips.iter().flat_map(move |c| &c.pcm[i * c.channels..(i + 1) * c.channels]).copied()).collect();
    Some(Clip { rate, channels, pcm })
}

/// What to play for a clip of channels. Two are left and right; more, whose
/// speakers are unknown, are all heard in both.
pub fn for_listening(clip: Clip) -> Clip {
    let n = clip.channels;
    if n <= 2 {
        return clip;
    }
    // Between a sum, which clips, and a mean, which is faint for separate layers.
    let gain = 1. / (n as f32).sqrt();
    let pcm = clip.pcm.chunks_exact(n).map(|f| f.iter().sum::<f32>() * gain).collect();
    Clip { rate: clip.rate, channels: 1, pcm }
}

/// What a sound can be saved as.
#[derive(Clone, Copy, PartialEq)]
pub enum Format {
    Wav,
    /// The bank's own Opus packets, in Ogg.
    Ogg,
}

impl Format {
    /// What a sound of codec `c` can be saved as.
    pub fn of(c: u8) -> &'static [Format] {
        match c {
            awc::OPUS => &[Format::Wav, Format::Ogg],
            awc::SPECTRUM => &[Format::Wav],
            _ => &[],
        }
    }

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
        Format::Wav => wav(&decode(b, s)?),
        Format::Ogg => {
            if s.codec != awc::OPUS {
                return Err(tr("Ogg Opus holds only Opus sounds").into());
            }
            let packets = awc::packets(b, s);
            let channels = if packets.first().and_then(|p| p.first()).is_some_and(|toc| toc & 4 != 0) { 2 } else { 1 };
            // The bank counts both channels' samples; Ogg counts one channel's.
            chomp_vfs::ogg::opus(&packets, u64::from(s.samples / channels)).ok_or_else(|| tr("no packets").into())
        }
    }
}

/// The part of `clip` from `from` to `to` (fractions of its length) as a WAV file.
pub fn export_part(clip: &Clip, from: f32, to: f32) -> Result<Vec<u8>, String> {
    let frames = clip.frames();
    let (a, b) = (((from.clamp(0., 1.) as f64) * frames as f64) as usize, ((to.clamp(0., 1.) as f64) * frames as f64) as usize);
    if b <= a {
        return Err(tr("the segment is empty").into());
    }
    wav(&Clip { rate: clip.rate, channels: clip.channels, pcm: clip.pcm[a * clip.channels..b * clip.channels].to_vec() })
}

/// All the tracks' channels in one WAV file.
pub fn export_channels(b: &[u8], sounds: &[awc::Sound]) -> Result<Vec<u8>, String> {
    wav(&decode_channels(b, sounds)?)
}

/// A 16-bit WAV file. Past two channels it takes the extensible header, with
/// no speaker assigned to any of them.
fn wav(clip: &Clip) -> Result<Vec<u8>, String> {
    let data = clip.pcm.len() * 2;
    let size = u32::try_from(data).ok().filter(|n| *n < u32::MAX - 60).ok_or(tr("sound too long for WAV"))?;
    let channels = clip.channels as u16;
    let plain = crate::mp4::wav_header(clip.rate, channels, size);
    let mut out = Vec::with_capacity(68 + data);
    if channels <= 2 {
        out.extend(plain);
    } else {
        out.extend(b"RIFF");
        out.extend((size + 60).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(40u32.to_le_bytes());
        out.extend(0xfffeu16.to_le_bytes());
        out.extend(&plain[22..36]);
        // The extension: its size, the bits in use, no speakers, and PCM.
        out.extend([22u16, 16].iter().flat_map(|v| v.to_le_bytes()));
        out.extend(0u32.to_le_bytes());
        out.extend([1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]);
        out.extend(&plain[36..]);
    }
    out.extend(clip.pcm.iter().flat_map(|v| ((v.clamp(-1., 1.) * 32767.).round() as i16).to_le_bytes()));
    Ok(out)
}

/// Plays a clip on the default output, from a position that can move.
pub struct Voice {
    pub clip: Arc<Clip>,
    /// Source frame being played, in 1/65536ths.
    at: Arc<AtomicU64>,
    pub paused: Arc<AtomicBool>,
    /// Volume (a gain, 1 = as recorded), speed (1 = as recorded; the pitch
    /// follows) and whether the sound starts over at its end; as f32 bits.
    gain: Arc<AtomicU32>,
    speed: Arc<AtomicU32>,
    looping: Arc<AtomicBool>,
    _stream: cpal::Stream,
}

impl Voice {
    pub fn start(clip: Arc<Clip>) -> Result<Self, String> {
        let device = cpal::default_host().default_output_device().ok_or(tr("no audio output"))?;
        let cfg = device.default_output_config().map_err(|e| e.to_string())?;
        let at = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let (gain, speed, looping) = (Arc::new(AtomicU32::new(1f32.to_bits())), Arc::new(AtomicU32::new(1f32.to_bits())), Arc::new(AtomicBool::new(false)));
        let out_ch = cfg.channels().max(1) as usize;
        let step = ((clip.rate as f64 / cfg.sample_rate().0 as f64) * 65536.) as u64;
        let fill = {
            let (clip, at, paused) = (clip.clone(), at.clone(), paused.clone());
            let (gain, speed, looping) = (gain.clone(), speed.clone(), looping.clone());
            move |out: &mut [f32]| {
                out.fill(0.);
                if paused.load(Relaxed) {
                    return;
                }
                let (sc, frames) = (clip.channels, clip.frames());
                let gain = f32::from_bits(gain.load(Relaxed));
                let step = (step as f64 * f64::from(f32::from_bits(speed.load(Relaxed)))) as u64;
                let looping = looping.load(Relaxed);
                let mut pos = at.load(Relaxed);
                for frame in out.chunks_exact_mut(out_ch) {
                    let mut i = (pos >> 16) as usize;
                    if i + 1 >= frames {
                        if looping && frames > 1 {
                            pos = 0;
                            i = 0;
                        } else {
                            paused.store(true, Relaxed);
                            pos = (frames as u64) << 16;
                            break;
                        }
                    }
                    let t = (pos & 0xffff) as f32 / 65536.;
                    for (c, o) in frame.iter_mut().enumerate() {
                        let c = c.min(sc - 1);
                        let (a, b) = (clip.pcm[i * sc + c], clip.pcm[(i + 1) * sc + c]);
                        *o = ((a + (b - a) * t) * gain).clamp(-1., 1.);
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
        Ok(Self { clip, at, paused, gain, speed, looping, _stream: stream })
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

    /// The volume: 0 is silent, 1 as recorded.
    pub fn set_gain(&self, gain: f32) {
        self.gain.store(gain.clamp(0., 2.).to_bits(), Relaxed);
    }

    /// How fast it plays, 1 as recorded; it speeds the pitch with it.
    pub fn set_speed(&self, speed: f32) {
        self.speed.store(speed.clamp(0.25, 4.).to_bits(), Relaxed);
    }

    /// Whether it starts over when it ends.
    pub fn set_loop(&self, on: bool) {
        self.looping.store(on, Relaxed);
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
    fn joins_channels() {
        let mono = |v: f32| super::Clip { rate: 32000, channels: 1, pcm: vec![v; 4] };
        let all = super::join(vec![mono(0.1), mono(0.2), mono(0.3)]).unwrap();
        assert_eq!((all.channels, all.frames(), &all.pcm[..4]), (3, 4, &[0.1, 0.2, 0.3, 0.1][..]));
        let wav = super::wav(&all).unwrap();
        assert_eq!((wav.len(), &wav[20..24], &wav[60..64]), (68 + 24, &[0xfe, 0xff, 3, 0][..], &b"data"[..]));
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize, wav.len() - 8);
        let heard = super::for_listening(all);
        assert_eq!((heard.channels, heard.frames()), (1, 4));
        assert!((heard.pcm[0] - 0.6 / 3f32.sqrt()).abs() < 1e-6);
        assert_eq!(super::for_listening(super::join(vec![mono(0.1), mono(0.2)]).unwrap()).channels, 2);
        let stereo = super::Clip { rate: 32000, channels: 2, pcm: [0.4, 0.5].repeat(6) };
        let mixed = super::join(vec![stereo, mono(0.1)]).unwrap();
        assert_eq!((mixed.channels, mixed.frames(), &mixed.pcm[..4]), (3, 4, &[0.4, 0.5, 0.1, 0.4][..]));
    }

    #[test]
    fn exports_a_part() {
        let clip = super::Clip { rate: 8000, channels: 2, pcm: (0..40).map(|v| v as f32 / 100.).collect() };
        let wav = super::export_part(&clip, 0.25, 0.75).unwrap();
        // 10 of the 20 frames, two channels, 16 bits each.
        assert_eq!(wav.len(), 44 + 10 * 2 * 2);
        assert_eq!(i16::from_le_bytes([wav[44], wav[45]]), (0.1f32 * 32767.).round() as i16);
        assert!(super::export_part(&clip, 0.5, 0.5).is_err());
    }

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
        assert_eq!(super::shape(&b, &s), (1, c.secs()));
        assert!(c.pcm.iter().all(|v| v.abs() < 1e-3));
        assert_eq!(c.peaks(4).len(), 4);
        let wav = super::export(&b, &s, super::Format::Wav).unwrap();
        assert_eq!((wav.len(), &wav[..4]), (44 + 4000, &b"RIFF"[..]));
        let ogg = super::export(&b, &s, super::Format::Ogg).unwrap();
        assert_eq!(&ogg[..4], b"OggS");
    }
}

