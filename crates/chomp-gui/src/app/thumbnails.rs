use super::{Asset, AssetKind, Chomp};
use chomp_vfs::texture;
use gpui::{Context, RenderImage};
use image::RgbaImage;
use std::{collections::VecDeque, fs::File, io::Read, path::Path, sync::Arc, time::Duration};

const SIDE: u32 = 128;
const INPUT: u64 = 4 << 20;
const PAYLOAD: usize = 8 << 20;
const CACHE: usize = 48;

#[derive(Default)]
pub(super) struct Thumbnails {
    visible: Vec<u32>,
    entries: VecDeque<(u32, Option<Arc<RenderImage>>)>,
    running: bool,
}

impl Thumbnails {
    pub(super) fn image(&self, id: u32) -> Option<Arc<RenderImage>> {
        self.entries.iter().find(|entry| entry.0 == id)?.1.clone()
    }
}

impl Chomp {
    pub(super) fn clear_thumbnails(&mut self) {
        self.thumbnails.visible.clear();
        self.stale.extend(
            self.thumbnails
                .entries
                .drain(..)
                .filter_map(|(_, image)| image),
        );
    }

    pub(super) fn visible_thumbnails(
        &mut self,
        range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(lib) = &self.lib else { return };
        let visible = self.hits[range.start.min(self.hits.len())..range.end.min(self.hits.len())]
            .iter()
            .copied()
            .filter(|&id| {
                let a = &lib.assets[id as usize];
                a.kind == AssetKind::Texture || a.format.as_ref() == "Bink 2"
            })
            .take(CACHE)
            .collect::<Vec<_>>();
        self.thumbnails.visible = visible;
        if self.thumbnails.running
            || self
                .thumbnails
                .visible
                .iter()
                .all(|id| self.thumbnails.entries.iter().any(|entry| entry.0 == *id))
        {
            return;
        }
        self.thumbnails.running = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(140))
                    .await;
                let job = this
                    .update(cx, |this, _| {
                        if this.screen == super::Screen::Browser
                            && let Some(lib) = &this.lib
                            && let Some(&id) = this.thumbnails.visible.iter().find(|id| {
                                !this.thumbnails.entries.iter().any(|entry| entry.0 == **id)
                            })
                        {
                            let asset = lib.assets[id as usize].clone();
                            return Some((lib.clone(), id, lib.file_path(&asset), asset));
                        }
                        this.thumbnails.running = false;
                        None
                    })
                    .ok()
                    .flatten();
                let Some((lib, id, path, asset)) = job else {
                    break;
                };
                let image = cx
                    .background_executor()
                    .spawn(async move {
                        let image = if asset.format.as_ref() == "Bink 2" {
                            small_video(&path, &asset)
                        } else {
                            small_texture(&path, &asset)
                        }?;
                        Some(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        if !this
                            .lib
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &lib))
                            || !this.thumbnails.visible.contains(&id)
                        {
                            return;
                        }
                        let thumbs = &mut this.thumbnails;
                        if thumbs.entries.len() == CACHE {
                            let evict = thumbs
                                .entries
                                .iter()
                                .position(|entry| !thumbs.visible.contains(&entry.0))
                                .unwrap_or(0);
                            if let Some((_, Some(image))) = thumbs.entries.remove(evict) {
                                this.stale.push(image);
                            }
                        }
                        thumbs.entries.push_back((id, image));
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
}

fn small_video(path: &Path, asset: &Asset) -> Option<RgbaImage> {
    let len = usize::try_from(asset.size).ok()?;
    let file = File::open(path).ok()?;
    if asset.stored < asset.size
        || asset.offset.checked_add(asset.size)? > file.metadata().ok()?.len()
    {
        return None;
    }
    // The source file stays unchanged during the probe.
    let bytes = unsafe {
        memmap2::MmapOptions::new()
            .offset(asset.offset)
            .len(len)
            .map(&file)
    }
    .ok()?;
    let u32_at = |at| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let (w, h, frames) = (u32_at(20)?, u32_at(24)?, u32_at(8)?);
    if bytes.get(..3)? != b"KB2"
        || !(1..=1920).contains(&w.max(h))
        || !(1..=1080).contains(&w.min(h))
        || !(1..=65536).contains(&frames)
    {
        return None;
    }
    let file = bink2::Container::parse(&bytes).ok()?;
    let packet = file.frame(0).ok()?;
    let frame = bink2::Decoder::new(&file.header)
        .ok()?
        .decode(packet.video, packet.keyframe)
        .ok()?;
    let (w, h) = (frame.width, frame.height);
    let out_w = (w * SIDE as usize / w.max(h)).max(1) as u32;
    let out_h = (h * SIDE as usize / w.max(h)).max(1) as u32;
    let stride = w.div_ceil(2);
    Some(RgbaImage::from_fn(out_w, out_h, |x, y| {
        let (x, y) = (
            x as usize * w / out_w as usize,
            y as usize * h / out_h as usize,
        );
        let c = (frame.y[y * w + x] as i32 - 16) * 298;
        let d = frame.u[(y / 2) * stride + x / 2] as i32 - 128;
        let e = frame.v[(y / 2) * stride + x / 2] as i32 - 128;
        let a = frame.alpha.as_ref().map_or(255, |data| data[y * w + x]);
        image::Rgba([
            ((c + 459 * e + 128) >> 8).clamp(0, 255) as u8,
            ((c - 55 * d - 136 * e + 128) >> 8).clamp(0, 255) as u8,
            ((c + 541 * d + 128) >> 8).clamp(0, 255) as u8,
            a,
        ])
    }))
}

fn small_texture_payload(path: &Path, asset: &Asset) -> Option<Vec<u8>> {
    let raw = chomp_vfs::read_stored(path, asset.offset, asset.stored).ok()?;
    if raw.len() >= 18 && raw[..16] == [0; 16] && raw[16] == 0x78 {
        let mut out = Vec::new();
        let mut at = 16;
        while out.len() < PAYLOAD && raw.get(at) == Some(&0x78) {
            let mut z = flate2::bufread::ZlibDecoder::new(&raw[at..]);
            (&mut z)
                .take((PAYLOAD - out.len()) as u64)
                .read_to_end(&mut out)
                .ok()?;
            let used = z.total_in() as usize;
            if used == 0 {
                break;
            }
            at += used.next_multiple_of(16);
        }
        Some(out)
    } else {
        chomp_vfs::decode(&raw, asset.size).ok()
    }
}

fn small_texture(path: &Path, asset: &Asset) -> Option<RgbaImage> {
    if asset.size > PAYLOAD as u64 || asset.stored > INPUT {
        return None;
    }
    let data = if asset.encoding.is_some() {
        asset.read(path).ok()?
    } else {
        small_texture_payload(path, asset)?
    };
    for tex in texture::dictionary(&data, asset.size as usize)
        .ok()?
        .into_iter()
        .take(8)
    {
        if tex.mips > 16 {
            continue;
        }
        let Some(codec) = texture::Codec::of(tex.format) else {
            continue;
        };
        let level = (0..tex.mips).find(|&i| (tex.width >> i).max(tex.height >> i) <= SIDE * 2);
        let Some(level) = level else { continue };
        let mip = texture::mip(&tex, level);
        let Ok(layout) = texture::Layout::level(&tex, codec, level) else {
            continue;
        };
        let Some(pixels) = data.get(mip.data..) else {
            continue;
        };
        let Ok(rgba) = texture::picture(pixels, &mip, codec, &layout) else {
            continue;
        };
        let Some(img) = RgbaImage::from_raw(mip.width, mip.height, rgba) else {
            continue;
        };
        let scale = SIDE as f32 / img.width().max(img.height()) as f32;
        return Some(if scale >= 1.0 {
            img
        } else {
            image::imageops::resize(
                &img,
                ((img.width() as f32 * scale) as u32).max(1),
                ((img.height() as f32 * scale) as u32).max(1),
                image::imageops::FilterType::Triangle,
            )
        });
    }
    None
}
