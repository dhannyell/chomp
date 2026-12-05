//! Bink 2 playback: a thread decodes video and the first audio track, keeps
//! the picture in step with the audio actually played (or the wall clock when
//! there is none) and leaves the latest picture, as BGRA, for the UI.

use crate::i18n::{tr, tr_error, trf};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// The video's bytes: mapped from the archive when stored as is, else decoded.
pub enum Source {
    Mapped(memmap2::Mmap),
    Owned(Vec<u8>),
}

impl Source {
    /// Maps `len` bytes at `offset` of `file`; plain stored payloads only.
    pub fn open(file: &std::path::Path, offset: u64, stored: u64, size: u64) -> Result<Self, String> {
        if stored >= size && size >= 3 && let Ok(len) = usize::try_from(size) {
            let f = std::fs::File::open(file).map_err(|e| e.to_string())?;
            let in_file = offset.checked_add(size).is_some_and(|end| f.metadata().is_ok_and(|m| end <= m.len()));
            if in_file {
                // SAFETY: the game files are read-only for us; nothing truncates them while mapped.
                let mapped = unsafe { memmap2::MmapOptions::new().offset(offset).len(len).map(&f) };
                if let Ok(map) = mapped && map.starts_with(b"KB2") {
                    return Ok(Self::Mapped(map));
                }
            }
        }
        let raw = chomp_vfs::read_stored(file, offset, stored).map_err(|e| tr_error(&e.to_string()))?;
        chomp_vfs::decode(&raw, size).map(Self::Owned).map_err(|e| tr_error(&e.0))
    }

    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Mapped(map) => map,
            Self::Owned(v) => v,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub frames: u32,
    pub audio: Option<(u32, u16)>,
}

pub struct Picture {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Default)]
struct Shared {
    info: Mutex<Option<Info>>,
    picture: Mutex<Option<Picture>>,
    error: Mutex<Option<String>>,
    paused: Arc<AtomicBool>,
    stop: AtomicBool,
    /// Frame shown now.
    position: AtomicU64,
    /// Frame to jump to, or -1.
    seek: AtomicI64,
    ended: AtomicBool,
    /// Volume, a gain (1 = as recorded), as f32 bits.
    gain: Arc<AtomicU32>,
    /// Playback speed (1 = as recorded), as f32 bits. Off 1, the audio is
    /// muted: it would need resampling to keep its pitch.
    speed: AtomicU32,
}

pub struct Player {
    shared: Arc<Shared>,
    seen: u64,
}

impl Player {
    pub fn start(source: Source) -> Self {
        // Opens paused on the first picture; playing is the user's call.
        let shared = Arc::new(Shared {
            seek: AtomicI64::new(-1),
            paused: Arc::new(AtomicBool::new(true)),
            gain: Arc::new(AtomicU32::new(1f32.to_bits())),
            speed: AtomicU32::new(1f32.to_bits()),
            ..Default::default()
        });
        let s = shared.clone();
        std::thread::Builder::new()
            .name("chomp-bink".into())
            .spawn(move || {
                if let Err(e) = run(&source, &s) {
                    *s.error.lock().unwrap() = Some(e);
                }
            })
            .expect("thread");
        Self { shared, seen: 0 }
    }

    pub fn info(&self) -> Option<Info> {
        self.shared.info.lock().unwrap().clone()
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap().clone()
    }

    pub fn position(&self) -> u32 {
        self.shared.position.load(Relaxed) as u32
    }

    pub fn paused(&self) -> bool {
        self.shared.paused.load(Relaxed)
    }

    pub fn ended(&self) -> bool {
        self.shared.ended.load(Relaxed)
    }

    pub fn toggle(&self) {
        if self.ended() {
            self.seek(0);
            self.shared.paused.store(false, Relaxed);
        } else {
            self.shared.paused.fetch_xor(true, Relaxed);
        }
    }

    /// The volume: 0 is silent, 1 as recorded.
    pub fn set_gain(&self, gain: f32) {
        self.shared.gain.store(gain.clamp(0., 2.).to_bits(), Relaxed);
    }

    /// How fast it plays; the sound is muted off 1.
    pub fn set_speed(&self, speed: f32) {
        self.shared.speed.store(speed.clamp(0.25, 4.).to_bits(), Relaxed);
    }

    pub fn seek(&self, frame: u32) {
        // The position is the target from now on, so a second step or jump
        // made before the decoder gets there counts from it.
        self.shared.position.store(frame as u64, Relaxed);
        self.shared.seek.store(frame as i64, Relaxed);
    }

    /// The picture, when it changed since the last call.
    pub fn take_new(&mut self) -> Option<Picture> {
        let mut p = self.shared.picture.lock().unwrap();
        if p.as_ref().is_some_and(|p| p.seq != self.seen) {
            let p = p.take()?;
            self.seen = p.seq;
            return Some(p);
        }
        None
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
    }
}

/// Samples waiting for the device, and how many source frames it has played.
#[derive(Default)]
struct Ring {
    queue: VecDeque<i16>,
    played: u64,
}

/// Fills `out` (interleaved, `out_ch` channels) from the ring, resampling
/// linearly from the track's rate; silence when paused or starved.
struct Mixer {
    ring: Arc<Mutex<Ring>>,
    paused: Arc<AtomicBool>,
    gain: Arc<AtomicU32>,
    src_ch: usize,
    out_ch: usize,
    step: f64,
    frac: f64,
}

impl Mixer {
    fn fill(&mut self, out: &mut [f32]) {
        out.fill(0.);
        if self.paused.load(Relaxed) {
            return;
        }
        let mut ring = self.ring.lock().unwrap();
        let (sc, oc) = (self.src_ch, self.out_ch);
        let gain = f32::from_bits(self.gain.load(Relaxed)) / 32768.;
        for frame in out.chunks_exact_mut(oc) {
            if ring.queue.len() < 2 * sc {
                break;
            }
            let t = self.frac as f32;
            for (c, o) in frame.iter_mut().enumerate() {
                let c = c.min(sc - 1);
                let a = ring.queue[c] as f32;
                let b = ring.queue[sc + c] as f32;
                *o = ((a + (b - a) * t) * gain).clamp(-1., 1.);
            }
            self.frac += self.step;
            while self.frac >= 1. {
                self.frac -= 1.;
                ring.queue.drain(..sc);
                ring.played += 1;
            }
        }
    }
}

struct Audio {
    ring: Arc<Mutex<Ring>>,
    channels: u16,
    rate: u32,
    _stream: cpal::Stream,
}

impl Audio {
    fn open(rate: u32, channels: u16, paused: Arc<AtomicBool>, gain: Arc<AtomicU32>) -> Result<Self, String> {
        let device = cpal::default_host().default_output_device().ok_or(tr("no audio output"))?;
        let cfg = device.default_output_config().map_err(|e| e.to_string())?;
        let ring = Arc::new(Mutex::new(Ring::default()));
        let mut mixer = Mixer {
            ring: ring.clone(),
            paused,
            gain,
            src_ch: channels.max(1) as usize,
            out_ch: cfg.channels().max(1) as usize,
            step: rate as f64 / cfg.sample_rate().0 as f64,
            frac: 0.,
        };
        let config: cpal::StreamConfig = cfg.config();
        let err = |e| eprintln!("audio: {e}");
        let stream = match cfg.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(&config, move |d: &mut [f32], _: &cpal::OutputCallbackInfo| mixer.fill(d), err, None),
            cpal::SampleFormat::I16 => {
                let mut tmp = Vec::new();
                device.build_output_stream(
                    &config,
                    move |d: &mut [i16], _: &cpal::OutputCallbackInfo| {
                        tmp.resize(d.len(), 0.);
                        mixer.fill(&mut tmp);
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
        Ok(Self { ring, channels: channels.max(1), rate, _stream: stream })
    }

    /// Seconds of audio the device has played.
    fn clock(&self) -> f64 {
        self.ring.lock().unwrap().played as f64 / self.rate as f64
    }

    fn queued(&self) -> f64 {
        self.ring.lock().unwrap().queue.len() as f64 / self.channels as f64 / self.rate as f64
    }

    fn push(&self, s: &[i16]) {
        self.ring.lock().unwrap().queue.extend(s);
    }

    /// Empties the queue and sets the clock to `secs`.
    fn reset(&self, secs: f64) {
        let mut r = self.ring.lock().unwrap();
        r.queue.clear();
        r.played = (secs * self.rate as f64) as u64;
    }
}

fn run(source: &Source, s: &Arc<Shared>) -> Result<(), String> {
    let file = bink2::Container::parse(source.bytes()).map_err(|e| e.to_string())?;
    let h = &file.header;
    let fps = h.fps_num as f64 / h.fps_den.max(1) as f64;
    let mut dec = bink2::Decoder::new(h).map_err(|e| e.to_string())?;
    let track = h.audio_tracks.first();
    let mut adec = track.and_then(|t| bink2::AudioDecoder::new(t, h.revision).ok());
    let audio_info = adec.as_ref().map(|a| (a.sample_rate(), a.channels()));
    *s.info.lock().unwrap() = Some(Info { width: h.width, height: h.height, fps, frames: file.num_frames() as u32, audio: audio_info });
    let audio = audio_info.and_then(|(rate, ch)| Audio::open(rate, ch, s.paused.clone(), s.gain.clone()).ok());
    let n = file.num_frames();
    let mut pcm = Vec::new();
    let mut seq = 0u64;
    // The media clock, for when there is no audio, or it is muted at another
    // speed: seconds of the video, moved on by the real time passed times the speed.
    let mut clock = 0f64;
    let mut ticked = Instant::now();
    let mut i = 0usize;
    // Frames before this are decoded without being shown (after a seek).
    let mut show_from = 0usize;
    while !s.stop.load(Relaxed) {
        let target = s.seek.swap(-1, Relaxed);
        if target >= 0 {
            let t = (target as usize).min(n.saturating_sub(1));
            // Back to the keyframe at or before the target.
            let k = (0..=t).rev().find(|&k| h.frames[k].keyframe).unwrap_or(0);
            i = k;
            show_from = t;
            s.ended.store(false, Relaxed);
            if let Some(a) = &mut adec {
                a.reset();
            }
            if let Some(a) = &audio {
                a.reset(t as f64 / fps);
            }
            clock = t as f64 / fps;
            ticked = Instant::now();
        }
        let speed = f64::from(f32::from_bits(s.speed.load(Relaxed)));
        let slow = (speed - 1.).abs() > 1e-3;
        if i >= n {
            s.ended.store(true, Relaxed);
            s.paused.store(true, Relaxed);
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        let pkt = file.frame(i).map_err(|e| e.to_string())?;
        let frame = dec.decode(pkt.video, pkt.keyframe);
        let skipping = i < show_from;
        if let (Some(a), Some(p)) = (&mut adec, pkt.audio.first()) {
            pcm.clear();
            if a.decode(p, &mut pcm).is_ok() && !skipping {
                if let Some(out) = &audio {
                    // Off 1x the sound is not played; its clock follows the picture
                    // so that it is in step again when the speed comes back.
                    if slow {
                        out.reset(i as f64 / fps);
                    } else {
                        out.push(&pcm);
                    }
                }
            }
        }
        if skipping {
            i += 1;
            continue;
        }
        // Wait for this frame's time on the clock.
        let due = i as f64 / fps;
        loop {
            if s.stop.load(Relaxed) || s.seek.load(Relaxed) >= 0 {
                break;
            }
            let paused = s.paused.load(Relaxed);
            let passed = ticked.elapsed().as_secs_f64();
            ticked = Instant::now();
            let speed = f64::from(f32::from_bits(s.speed.load(Relaxed)));
            let slow = (speed - 1.).abs() > 1e-3;
            if !paused {
                clock += passed * speed;
            }
            let now = match &audio {
                // The audio clock, unless the queue ran dry (audio shorter than the video).
                Some(a) if !slow && a.queued() > 0.0 => {
                    clock = a.clock();
                    clock
                }
                _ if paused => due - 1.,
                _ => clock,
            };
            // The first picture after opening or a jump shows even when paused.
            if (!paused && now + 0.002 >= due) || i == show_from {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if s.stop.load(Relaxed) {
            break;
        }
        if s.seek.load(Relaxed) >= 0 {
            continue;
        }
        if let Some(a) = &audio {
            if a.queued() == 0.0 {
                // Keep the clock in step for when the audio is over.
                clock = due;
            }
        }
        if let Ok(f) = frame {
            seq += 1;
            *s.picture.lock().unwrap() = Some(Picture { seq, width: f.width as u32, height: f.height as u32, bgra: to_bgra(&f) });
        }
        s.position.store(i as u64, Relaxed);
        i += 1;
    }
    Ok(())
}

/// BT.709 limited range to BGRA. Videos with alpha (effects: lights, blood,
/// smoke) are laid over a checkerboard so the transparent parts show.
fn to_bgra(f: &bink2::VideoFrame) -> Vec<u8> {
    let (w, h) = (f.width, f.height);
    let cw = w.div_ceil(2);
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let yr = &f.y[y * w..y * w + w];
        let ur = &f.u[(y / 2) * cw..(y / 2) * cw + cw];
        let vr = &f.v[(y / 2) * cw..(y / 2) * cw + cw];
        let o = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let c = (yr[x] as i32 - 16) * 298;
            let d = ur[x / 2] as i32 - 128;
            let e = vr[x / 2] as i32 - 128;
            let r = (c + 459 * e + 128) >> 8;
            let g = (c - 55 * d - 136 * e + 128) >> 8;
            let b = (c + 541 * d + 128) >> 8;
            let (mut b, mut g, mut r) = (b.clamp(0, 255), g.clamp(0, 255), r.clamp(0, 255));
            if let Some(a) = &f.alpha {
                let a = a[y * w + x] as i32;
                let bg = if ((x / 16) + (y / 16)) % 2 == 0 { 96 } else { 64 };
                b = (b * a + bg * (255 - a)) / 255;
                g = (g * a + bg * (255 - a)) / 255;
                r = (r * a + bg * (255 - a)) / 255;
            }
            o[x * 4] = r as u8;
            o[x * 4 + 1] = g as u8;
            o[x * 4 + 2] = b as u8;
            o[x * 4 + 3] = 255;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `CHOMP_BK2=<file.bk2> cargo test -p chomp-gui -- --ignored plays`
    #[test]
    #[ignore]
    fn plays() {
        let path = std::env::var("CHOMP_BK2").expect("CHOMP_BK2");
        let mut p = Player::start(Source::Owned(std::fs::read(path).unwrap()));
        let t = Instant::now();
        let first = loop {
            if let Some(pic) = p.take_new() {
                break pic;
            }
            assert!(p.error().is_none(), "{:?}", p.error());
            assert!(t.elapsed() < Duration::from_secs(10), "no first picture");
            std::thread::sleep(Duration::from_millis(5));
        };
        let info = p.info().unwrap();
        assert_eq!((first.width, first.height), (info.width, info.height));
        assert_eq!(first.bgra.len(), (info.width * info.height * 4) as usize);
        // Paused: stays on the first picture.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(p.position(), 0);
        p.toggle();
        std::thread::sleep(Duration::from_secs(2));
        let pos = p.position();
        let expect = 2. * info.fps;
        eprintln!("{info:?}: {pos} frames in 2 s (expected ~{expect:.0})");
        assert!((pos as f64) > expect * 0.7 && (pos as f64) < expect * 1.2, "pos {pos}");
        p.seek(info.frames / 2);
        std::thread::sleep(Duration::from_millis(1500));
        assert!(p.position() >= info.frames / 2, "seek: {}", p.position());
        assert!(p.error().is_none());
    }
}

