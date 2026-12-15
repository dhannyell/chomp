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

use std::collections::HashMap;

use crate::rbf;
use crate::rpf9::joaat;

pub const STEPS: usize = 16;

const COLOURS: &str = "rage__crsmHairStrandColorDatabase";
const PRESETS: &str = "rage__crsmHairStrandColorPresetDatabase";
const MATERIALS: &str = "rage__crsmHairStrandMaterialDatabase";
const MATERIAL_PRESETS: &str = "rage__crsmHairStrandMaterialPresetDatabase";

/// What one kind of strand is made of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fibre {
    /// Its width at the root, in metres.
    pub thickness: f32,
    /// How broad its highlights are, 0 (sharp) to 1.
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
}

impl HairColours {
    /// Takes in a document, when it is one of the two.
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
            _ => false,
        }
    }

    /// Whether all four documents have been taken in.
    pub fn is_complete(&self) -> bool {
        !self.colours.is_empty() && !self.presets.is_empty() && !self.materials.is_empty() && !self.material_presets.is_empty()
    }

    /// The fibres of the material preset whose name hashes to `preset`.
    pub fn fibres(&self, preset: u32) -> Option<[Fibre; 4]> {
        let names = self.material_presets.get(&preset)?;
        let mut out = [Fibre { thickness: 0.0, roughness: 0.0 }; 4];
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
    Some((joaat(item.attribute("key")?), Fibre { thickness: value("Thickness")?, roughness: value("Roughness")? }))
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
}
