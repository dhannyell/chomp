//! Hair colour. Two RBF documents define it: one names colours (four sRGB
//! stops and a curve), the other names presets of four of those colours. A
//! character's composition picks a preset per kind of hair (see
//! [`crate::characters::hair_presets`]). Both are keyed here by the JOAAT of
//! their names, which is how compositions refer to them.
//!
//! The game draws a preset as a row of four gradients of [`STEPS`] texels:
//! the curve remaps the position, then the four stops are blended evenly in
//! linear light. Its shaders give each strand one of the four (see
//! [`crate::groom::Strand::shade`]), run it root to tip by length and blend
//! the two nearest texels. They then change that colour further (textures
//! and other terms), which is not done here.
//!
//! Two more define what the strands are made of: materials (a fibre's
//! thickness and roughness) and presets of four of those, one per gradient.
//! Fur's are keyed like its colours, by the creature's name.
//!
//! The last names length maps: what an outfit trims hair by (see
//! [`crate::groom::LengthMap`]).

use std::collections::HashMap;

use crate::rbf;
use crate::rpf9::{hash64, joaat};

pub const STEPS: usize = 16;

const COLOURS: &str = "rage__crsmHairStrandColorDatabase";
const PRESETS: &str = "rage__crsmHairStrandColorPresetDatabase";
const MATERIALS: &str = "rage__crsmHairStrandMaterialDatabase";
const MATERIAL_PRESETS: &str = "rage__crsmHairStrandMaterialPresetDatabase";
const LENGTH_PRESETS: &str = "rage__crsmHairStrandLengthPresetDatabase";

/// What one kind of strand is made of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fibre {
    /// Its mean width along its length, in metres.
    pub thickness: f32,
    /// How thick it is along a strand, root to tip in even steps, as a
    /// share of `thickness`.
    pub taper: [f32; STEPS],
    /// How broad its highlights are, 0 (sharp) to 1, also the mean.
    pub roughness: f32,
}

/// A preset's four gradients, sRGB, and the fibres of the strands taking
/// each, when its material preset is known.
#[derive(Debug, Clone, PartialEq)]
pub struct Gradient(pub [[[u8; 3]; STEPS]; 4], pub Option<[Fibre; 4]>);

impl Gradient {
    /// The colour of gradient `shade`, `along` (0 to 1) of the way.
    pub fn at(&self, shade: u8, along: f32) -> [u8; 3] {
        let f = along.clamp(0.0, 1.0) * (STEPS - 1) as f32;
        let i = (f as usize).min(STEPS - 2);
        let row = &self.0[usize::from(shade & 3)];
        std::array::from_fn(|k| {
            let (a, b) = (to_linear(f32::from(row[i][k]) / 255.0), to_linear(f32::from(row[i + 1][k]) / 255.0));
            (to_srgb(a + (b - a) * (f - i as f32)) * 255.0).round() as u8
        })
    }

    /// One colour to stand for the whole preset.
    pub fn middle(&self) -> [u8; 3] {
        std::array::from_fn(|k| ((0..4).map(|i| u32::from(self.0[i][STEPS / 2][k])).sum::<u32>() / 4) as u8)
    }
}

struct Colour {
    stops: [[f32; 3]; 4],
    curve: Vec<[f32; 2]>,
}

#[derive(Default)]
pub struct HairColours {
    colours: HashMap<u32, Colour>,
    presets: HashMap<u32, [u32; 4]>,
    materials: HashMap<u32, Fibre>,
    material_presets: HashMap<u32, [u32; 4]>,
    /// The hash of each length preset's texture.
    length_maps: HashMap<u32, u64>,
}

impl HairColours {
    /// Takes in a document, when it is one of them.
    pub fn add(&mut self, data: &[u8]) -> bool {
        let head = &data[..data.len().min(96)];
        if !rbf::is_rbf(data) || !head.windows(20).any(|w| w == b"rage__crsmHairStrand") {
            return false;
        }
        let Ok(root) = rbf::tree(data) else { return false };
        match root.name.as_str() {
            COLOURS => {
                let Some(list) = root.child("Colors") else { return false };
                self.colours.extend(list.children.iter().filter_map(colour));
                true
            }
            PRESETS => {
                let Some(list) = root.child("Presets") else { return false };
                self.presets.extend(list.children.iter().filter_map(|i| preset(i, "Colors")));
                true
            }
            MATERIALS => {
                let Some(list) = root.child("Materials") else { return false };
                self.materials.extend(list.children.iter().filter_map(material));
                true
            }
            MATERIAL_PRESETS => {
                let Some(list) = root.child("Presets") else { return false };
                self.material_presets.extend(list.children.iter().filter_map(|i| preset(i, "Materials")));
                true
            }
            LENGTH_PRESETS => {
                let Some(list) = root.child("Presets") else { return false };
                self.length_maps.extend(list.children.iter().filter_map(|i| {
                    Some((joaat(i.attribute("key")?), hash64(&i.child("LengthMapName")?.text())))
                }));
                true
            }
            _ => false,
        }
    }

    /// The texture of the length preset whose name hashes to `preset`.
    pub fn length_map(&self, preset: u32) -> Option<u64> {
        self.length_maps.get(&preset).copied()
    }

    /// Whether all five documents have been taken in.
    pub fn is_complete(&self) -> bool {
        !self.colours.is_empty() && !self.presets.is_empty() && !self.materials.is_empty() && !self.material_presets.is_empty() && !self.length_maps.is_empty()
    }

    /// The fibres of the material preset whose name hashes to `preset`.
    pub fn fibres(&self, preset: u32) -> Option<[Fibre; 4]> {
        let names = self.material_presets.get(&preset)?;
        let mut out = [Fibre { thickness: 0.0, taper: [1.0; STEPS], roughness: 0.0 }; 4];
        for (f, name) in out.iter_mut().zip(names) {
            *f = *self.materials.get(name)?;
        }
        Some(out)
    }

    /// The gradients of the preset whose name hashes to `preset`.
    pub fn gradient(&self, preset: u32) -> Option<Gradient> {
        let names = self.presets.get(&preset)?;
        let mut out = [[[0u8; 3]; STEPS]; 4];
        for (row, name) in out.iter_mut().zip(names) {
            let c = self.colours.get(name)?;
            for (i, texel) in row.iter_mut().enumerate() {
                *texel = sample(c, i as f32 / (STEPS - 1) as f32);
            }
        }
        Some(Gradient(out, self.fibres(preset)))
    }

    /// The preset a character or creature with no preset of its own wears,
    /// found by its asset's name: a preset of that very name, else its fur
    /// in its usual variant, `Fur_<name>_Standard_00`. The other variants
    /// (corpse, stray, dirt, ...) are picked by the game as it plays.
    pub fn named(&self, name: &str) -> Option<Gradient> {
        self.gradient(joaat(name)).or_else(|| self.gradient(joaat(&format!("{FUR}{name}{USUAL}"))))
    }
}

/// How the fur presets are named around the creature's own name.
const FUR: &str = "fur_";
const USUAL: &str = "_standard_00";

fn colour(item: &rbf::Node) -> Option<(u32, Colour)> {
    let mut stops = [[0.0; 3]; 4];
    for (i, stop) in stops.iter_mut().enumerate() {
        let text = item.child(&format!("Color{i}"))?.attribute("value")?;
        let mut parts = text.split(',').map(|v| v.trim().parse::<f32>());
        for channel in stop.iter_mut() {
            *channel = parts.next()?.ok()?;
        }
    }
    let curve = item.child("ColorBezierPoints").map_or_else(Vec::new, |n| {
        n.data
            .chunks_exact(8)
            .map(|p| [f32::from_le_bytes(p[..4].try_into().unwrap()), f32::from_le_bytes(p[4..].try_into().unwrap())])
            .collect()
    });
    Some((joaat(item.attribute("key")?), Colour { stops, curve }))
}

fn material(item: &rbf::Node) -> Option<(u32, Fibre)> {
    let value = |n: &str| item.child(n)?.attribute("value")?.trim().parse::<f32>().ok();
    // Each is scaled along the strand by a curve of cubic pieces.
    let mean = |n: &str| item.child(n).and_then(|c| curve_mean(&c.data)).unwrap_or(1.0);
    let mid = mean("ThicknessBezierPoints");
    let taper = item.child("ThicknessBezierPoints").and_then(|c| curve(&c.data)).filter(|_| mid > 0.0);
    Some((joaat(item.attribute("key")?), Fibre {
        taper: taper.map_or([1.0; STEPS], |line| std::array::from_fn(|k| height(&line, k as f32 / (STEPS - 1) as f32) / mid)),
        thickness: value("Thickness")? * mean("ThicknessBezierPoints"),
        roughness: value("Roughness")? * mean("RoughnessBezierPoints"),
    }))
}

/// The mean height of a curve given as Bezier pieces, each ending where the
/// next starts: (x, y) pairs of f32.
fn curve_mean(data: &[u8]) -> Option<f32> {
    let line = curve(data)?;
    let area: f32 = line.windows(2).map(|w| (w[1][0] - w[0][0]) * (w[0][1] + w[1][1]) * 0.5).sum();
    let width = line.last()?[0] - line[0][0];
    (width > 0.0 && area.is_finite()).then(|| area / width)
}

/// How high `line` is at `x`.
fn height(line: &[[f32; 2]], x: f32) -> f32 {
    let Some(next) = line.iter().position(|p| p[0] >= x) else { return line.last().map_or(0.0, |p| p[1]) };
    let (a, b) = (line[next.saturating_sub(1)], line[next]);
    let span = b[0] - a[0];
    if span > 0.0 { a[1] + (b[1] - a[1]) * (x - a[0]) / span } else { b[1] }
}

/// Points along such a curve.
fn curve(data: &[u8]) -> Option<Vec<[f32; 2]>> {
    let at = |k: usize| Some(f32::from_le_bytes(data.get(4 * k..4 * k + 4)?.try_into().ok()?));
    let points = data.len() / 8;
    let mut line = Vec::new();
    for piece in (0..points.saturating_sub(3)).step_by(3) {
        let p = |t: f32| -> Option<[f32; 2]> {
            let s = 1.0 - t;
            let share = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
            let mut out = [0.0; 2];
            for (k, w) in share.iter().enumerate() {
                out[0] += w * at(2 * (piece + k))?;
                out[1] += w * at(2 * (piece + k) + 1)?;
            }
            Some(out)
        };
        for k in 0..=16 {
            line.push(p(k as f32 / 16.0)?);
        }
    }
    (!line.is_empty()).then_some(line)
}

fn preset(item: &rbf::Node, list: &str) -> Option<(u32, [u32; 4])> {
    let mut names = item.child(list)?.children.iter().map(|c| joaat(&c.text()));
    let four = [names.next()?, names.next()?, names.next()?, names.next()?];
    Some((joaat(item.attribute("key")?), four))
}

/// The curve's height at `x`: cubic Bezier segments sharing their ends
/// (points 0 to 3, 3 to 6, ...). A straight line when there is none.
fn remap(points: &[[f32; 2]], x: f32) -> f32 {
    let mut first = 0;
    while let Some(s) = points.get(first..first + 4) {
        if x <= s[3][0] + 1e-6 {
            let at = |t: f32, k: usize| {
                let u = 1.0 - t;
                u * u * u * s[0][k] + 3.0 * u * u * t * s[1][k] + 3.0 * u * t * t * s[2][k] + t * t * t * s[3][k]
            };
            let (mut low, mut high) = (0.0, 1.0);
            for _ in 0..24 {
                let middle = (low + high) * 0.5;
                if at(middle, 0) < x { low = middle } else { high = middle }
            }
            return at(low, 1);
        }
        first += 3;
    }
    x
}

fn sample(c: &Colour, x: f32) -> [u8; 3] {
    let t = remap(&c.curve, x).clamp(0.0, 1.0) * 3.0;
    let i = (t as usize).min(2);
    let f = t - i as f32;
    std::array::from_fn(|k| {
        let (a, b) = (to_linear(c.stops[i][k]), to_linear(c.stops[i + 1][k]));
        (to_srgb(a + (b - a) * f) * 255.0).round().clamp(0.0, 255.0) as u8
    })
}

fn to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn to_srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_and_curve() {
        let grey = |v: u8| [f32::from(v) / 255.0; 3];
        let plain = Colour { stops: [grey(10), grey(20), grey(30), grey(40)], curve: Vec::new() };
        assert_eq!(sample(&plain, 0.0), [10; 3]);
        assert_eq!(sample(&plain, 1.0 / 3.0), [20; 3]);
        assert_eq!(sample(&plain, 1.0), [40; 3]);
        // An ease in and out keeps the ends and the middle.
        let ease = [[0.0, 0.0], [0.5, 0.0], [0.5, 1.0], [1.0, 1.0]];
        assert!((remap(&ease, 0.0)).abs() < 1e-3);
        assert!((remap(&ease, 0.5) - 0.5).abs() < 1e-3);
        assert!((remap(&ease, 1.0) - 1.0).abs() < 1e-3);
        assert!(remap(&ease, 0.2) < 0.2);
    }

    #[test]
    fn a_curve_means_its_area_over_its_width() {
        let bytes = |points: &[[f32; 2]]| points.iter().flatten().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>();
        // Flat, then straight down to nothing: 1 over half, 0.5 over the rest.
        let flat = [[0.0, 1.0], [0.2, 1.0], [0.3, 1.0], [0.5, 1.0]];
        let down = [[0.5 + 0.5 / 3.0, 2.0 / 3.0], [0.5 + 1.0 / 3.0, 1.0 / 3.0], [1.0, 0.0]];
        assert!((curve_mean(&bytes(&flat)).unwrap() - 1.0).abs() < 1e-4);
        assert!((curve_mean(&bytes(&[&flat[..], &down].concat())).unwrap() - 0.75).abs() < 1e-3);
        assert_eq!(curve_mean(&[]), None);
    }
}
