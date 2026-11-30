//! Saving a Bink 2 video as MP4: `bink2` decodes it, FFmpeg (found on the
//! PATH) encodes H.264 and AAC. Pictures go to FFmpeg's input as they are
//! decoded; each audio track goes first to a temporary WAV. MP4 has no alpha,
//! so a video's alpha plane is left out.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use crate::i18n::{tr, trf};
use crate::player::Source;

/// How far an export is, and the way to stop it.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU32,
    pub total: AtomicU32,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn percent(&self) -> u32 {
        (self.done.load(Relaxed) as u64 * 100 / self.total.load(Relaxed).max(1) as u64) as u32
    }

    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Relaxed) { Err(tr("canceled").into()) } else { Ok(()) }
    }
}

pub struct Exported {
    pub bytes: u64,
    /// Pictures that did not decode; the one before stands in for each.
    pub bad_frames: u32,
    /// Audio tracks left out or with parts that did not decode.
    pub bad_tracks: u32,
}

/// Files removed when the export ends, however it ends.
struct Temp(Vec<PathBuf>);

impl Drop for Temp {
    fn drop(&mut self) {
        for f in &self.0 {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// FFmpeg, killed unless it was waited for.
struct Encoder(Option<Child>);

impl Drop for Encoder {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

pub(crate) fn wav_header(rate: u32, channels: u16, data: u32) -> [u8; 44] {
    let block = channels * 2;
    let mut h = [0u8; 44];
    h[..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&data.saturating_add(36).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * block as u32).to_le_bytes());
    h[32..34].copy_from_slice(&block.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

/// Writes track `track` as a WAV; whether all of it decoded.
fn write_wav(file: &bink2::Container, track: usize, mut dec: bink2::AudioDecoder, to: &Path, p: &Progress) -> Result<bool, String> {
    let io = |e: std::io::Error| e.to_string();
    let (rate, channels) = (dec.sample_rate(), dec.channels());
    let mut w = BufWriter::new(File::create(to).map_err(io)?);
    w.write_all(&wav_header(rate, channels, 0)).map_err(io)?;
    let (mut len, mut whole) = (0u64, true);
    let mut pcm = Vec::new();
    let mut bytes = Vec::new();
    for i in 0..file.num_frames() {
        p.check()?;
        let pkt = file.frame(i).map_err(|e| e.to_string())?;
        let Some(payload) = pkt.audio.get(track) else { continue };
        pcm.clear();
        whole &= dec.decode(payload, &mut pcm).is_ok();
        bytes.clear();
        bytes.extend(pcm.iter().flat_map(|s: &i16| s.to_le_bytes()));
        w.write_all(&bytes).map_err(io)?;
        len += bytes.len() as u64;
    }
    w.seek(SeekFrom::Start(0)).map_err(io)?;
    w.write_all(&wav_header(rate, channels, u32::try_from(len).unwrap_or(u32::MAX))).map_err(io)?;
    w.flush().map_err(io)?;
    Ok(whole)
}

fn ffmpeg() -> Command {
    let mut c = Command::new("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// Writes the video as an MP4 at `dest`, which is only touched once the
/// whole of it is made.
pub fn export(source: &Source, dest: &Path, p: &Progress) -> Result<Exported, String> {
    let file = bink2::Container::parse(source.bytes()).map_err(|e| e.to_string())?;
    let h = &file.header;
    let mut dec = bink2::Decoder::new(h).map_err(|e| e.to_string())?;
    let n = file.num_frames();
    p.total.store(n as u32, Relaxed);
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }

    let sibling = |suffix: String| {
        let mut name = dest.file_name().unwrap_or_default().to_os_string();
        name.push(suffix);
        dest.with_file_name(name)
    };
    let id = std::process::id();
    let part = sibling(format!(".{id}.part"));
    let mut temp = Temp(vec![part.clone()]);

    let mut wavs = Vec::new();
    let mut bad_tracks = 0;
    for (t, track) in h.audio_tracks.iter().enumerate() {
        let Ok(adec) = bink2::AudioDecoder::new(track, h.revision) else {
            bad_tracks += 1;
            continue;
        };
        let wav = sibling(format!(".{id}.{t}.wav"));
        temp.0.push(wav.clone());
        bad_tracks += u32::from(!write_wav(&file, t, adec, &wav, p)?);
        wavs.push(wav);
    }

    let log = sibling(format!(".{id}.log"));
    temp.0.push(log.clone());
    let mut cmd = ffmpeg();
    cmd.args(["-y", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "yuv420p"])
        .arg("-video_size")
        .arg(format!("{}x{}", h.width, h.height))
        .arg("-framerate")
        .arg(format!("{}/{}", h.fps_num, h.fps_den.max(1)))
        .args(["-i", "pipe:0"]);
    for w in &wavs {
        cmd.arg("-i").arg(w);
    }
    cmd.args(["-map", "0:v"]);
    for i in 0..wavs.len() {
        cmd.arg("-map").arg(format!("{}:a", i + 1));
    }
    // 4:2:0 H.264 needs even sides. The pictures are BT.709, limited range.
    cmd.args(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2,setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"])
        .args(["-c:v", "libx264", "-crf", "17", "-pix_fmt", "yuv420p"])
        .args(["-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart", "-f", "mp4"])
        .arg(&part)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(File::create(&log).map_err(|e| e.to_string())?);
    let child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => tr("FFmpeg not found: install it and put it on the PATH").to_string(),
        _ => e.to_string(),
    })?;
    let mut encoder = Encoder(Some(child));
    let mut input = encoder.0.as_mut().and_then(|c| c.stdin.take()).ok_or("ffmpeg stdin")?;

    let (cw, ch) = (h.width.div_ceil(2) as usize, h.height.div_ceil(2) as usize);
    // The last good picture; black until there is one.
    let mut picture = vec![16u8; h.width as usize * h.height as usize];
    picture.resize(picture.len() + 2 * cw * ch, 128);
    let mut bad_frames = 0u32;
    let mut fed = true;
    for i in 0..n {
        p.check()?;
        let pkt = file.frame(i).map_err(|e| e.to_string())?;
        match dec.decode(pkt.video, pkt.keyframe) {
            Ok(f) => {
                picture.clear();
                picture.extend_from_slice(&f.y);
                picture.extend_from_slice(&f.u);
                picture.extend_from_slice(&f.v);
            }
            Err(e) => {
                bad_frames += 1;
                if bad_frames as usize == n {
                    return Err(e.to_string());
                }
            }
        }
        // A refused write means FFmpeg gave up; its log says why.
        if input.write_all(&picture).is_err() {
            fed = false;
            break;
        }
        p.done.store(i as u32 + 1, Relaxed);
    }
    drop(input);
    let status = encoder.0.take().ok_or("ffmpeg")?.wait().map_err(|e| e.to_string())?;
    if !fed || !status.success() {
        let mut text = Vec::new();
        let _ = File::open(&log).and_then(|mut f| f.read_to_end(&mut text));
        let text = String::from_utf8_lossy(&text);
        let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("?");
        return Err(trf("FFmpeg failed: {}", &[&last]));
    }
    p.check()?;
    std::fs::rename(&part, dest).map_err(|e| e.to_string())?;
    let bytes = std::fs::metadata(dest).map_err(|e| e.to_string())?.len();
    Ok(Exported { bytes, bad_frames, bad_tracks })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `CHOMP_BK2=<file.bk2> cargo test -p chomp-gui --release -- --ignored exports --nocapture`;
    /// the MP4 is left next to the video.
    #[test]
    #[ignore]
    fn exports() {
        let path = PathBuf::from(std::env::var("CHOMP_BK2").expect("CHOMP_BK2"));
        let dest = path.with_extension("mp4");
        let p = Progress::default();
        let t = std::time::Instant::now();
        let r = export(&Source::Owned(std::fs::read(&path).unwrap()), &dest, &p).unwrap();
        eprintln!(
            "{} · {} bytes · {} frames in {:.1?} · bad frames {} · bad tracks {}",
            dest.display(), r.bytes, p.done.load(Relaxed), t.elapsed(), r.bad_frames, r.bad_tracks
        );
        assert_eq!(p.percent(), 100);
    }
}
