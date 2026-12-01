//! Vehicles, found in the game's own data: nothing here names one.
//!
//! Vehicles come in categories, each a PSO whose root lists records keyed
//! by a model's 64-bit name hash (field `e6e17f14`):
//! - model records give, in `b7d899b8` → `2cb469c7`, the entries of the
//!   model's levels of detail, finest first;
//! - vehicle records give, in `ec2ac8cc`, the vehicle's wheels, each named
//!   by the JOAAT of its bone ("wheel_lf").
//!
//! A vehicle is a name with both. The other model records are parts
//! (bonnets, spoilers, exhausts) and shared pieces (rims, tyres), which are
//! chosen elsewhere.

use crate::pso::{Document, Value};
use crate::{Index, Kind};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

const NAME: u32 = 0xe6e1_7f14;
const MODELS: u32 = 0xb7d8_99b8;
const LODS: u32 = 0x2cb4_69c7;
const WHEELS: u32 = 0xec2a_c8cc;
const WHEEL_BONE: u32 = 0xce19_7274;

/// Catalogs read, at most (the categories are well under it).
const LIMIT: u64 = 16 << 20;

#[derive(Debug, Clone)]
pub struct Vehicle {
    pub name: String,
    /// The entries (index items) of its body's levels of detail, finest first.
    pub lods: Vec<u32>,
    /// Its wheels' bones, by the JOAATs of their names.
    pub wheels: Vec<u32>,
    /// The category PSO that lists it.
    pub catalog: u32,
}

/// The models a PSO's root lists: (name hash, levels of detail), and the
/// names that have wheels.
fn records(root: &Value) -> (Vec<(u64, Vec<u64>)>, HashMap<u64, Vec<u32>>) {
    let (mut models, mut wheeled) = (Vec::new(), HashMap::new());
    let Value::Struct(_, fields) = root else { return (models, wheeled) };
    for r in fields.iter().flat_map(|(_, v)| v.list()) {
        let Some(name) = r.get(NAME).and_then(Value::int) else { continue };
        if let Some(lods) = r.get(MODELS).and_then(|m| m.get(LODS)) {
            models.push((name, lods.list().iter().filter_map(Value::int).collect()));
        }
        if let Some(w) = r.get(WHEELS) {
            wheeled.insert(name, w.list().iter().filter_map(|w| w.get(WHEEL_BONE)?.int().map(|b| b as u32)).collect());
        }
    }
    (models, wheeled)
}

/// Reads every category of the installation.
pub fn find(ix: &Index) -> Vec<Vehicle> {
    let models: HashMap<u64, u32> = ix.items.iter().enumerate().filter(|(_, i)| i.format.contains("fragment") || i.format.contains("drawable")).filter_map(|(k, i)| Some((i.hash64?, k as u32))).collect();
    let mut out: Vec<Vehicle> = ix
        .items
        .par_iter()
        .enumerate()
        .filter(|(_, i)| matches!(i.kind, Kind::Data) && i.format.contains("PSO") && i.size <= LIMIT)
        .flat_map_iter(|(k, i)| {
            let file = ix.root.join(&ix.files[i.file as usize]);
            let data = crate::read_stored(&file, i.offset, i.stored).ok().and_then(|raw| crate::decode(&raw, i.size).ok());
            let (list, wheeled) = data.as_deref().and_then(Document::parse).and_then(|d| d.root()).map(|r| records(&r)).unwrap_or_default();
            let mut found = Vec::new();
            for (name, lods) in list {
                let Some(wheels) = wheeled.get(&name) else { continue };
                let lods: Vec<u32> = lods.iter().filter_map(|h| models.get(h).copied()).collect();
                // Named after its plainest level of detail ("dominator", not "dominator_hi").
                let Some(&base) = models.get(&name).or(lods.last()) else { continue };
                found.push(Vehicle { name: ix.items[base as usize].name.clone(), lods, wheels: wheels.clone(), catalog: k as u32 });
            }
            found
        })
        .filter(|v| !v.lods.is_empty())
        .collect();
    let mut seen = HashSet::new();
    out.retain(|v| seen.insert(v.lods[0]));
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(fields: Vec<(u32, Value)>) -> Value {
        Value::Struct(1, fields)
    }

    #[test]
    fn a_vehicle_has_models_and_wheels() {
        let model = |name: u64| record(vec![(NAME, Value::Int(name)), (MODELS, record(vec![(LODS, Value::List(vec![Value::Int(name + 1), Value::Int(name)]))]))]);
        let wheels = record(vec![(NAME, Value::Int(10)), (WHEELS, Value::List(vec![record(vec![(WHEEL_BONE, Value::Int(0xc563_2281))])]))]);
        let root = record(vec![(2, Value::List(vec![model(10), model(20), wheels]))]);
        let (models, wheeled) = records(&root);
        assert_eq!(models, vec![(10, vec![11, 10]), (20, vec![21, 20])]);
        assert_eq!(wheeled.get(&10), Some(&vec![0xc563_2281]));
        assert!(!wheeled.contains_key(&20));
    }
}
