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

use crate::pso::Value;
use crate::{Index, Kind};
use std::collections::{HashMap, HashSet};

const NAME: u32 = 0xe6e1_7f14;
const MODELS: u32 = 0xb7d8_99b8;
const LODS: u32 = 0x2cb4_69c7;
const WHEELS: u32 = 0xec2a_c8cc;
const WHEEL_BONE: u32 = 0xce19_7274;
const WHEEL_WIDTH: u32 = 0x8cfe_49ff;
const WHEEL_RADIUS: u32 = 0xf19c_f45e;
const WHEEL_RIM_RADIUS: u32 = 0x639f_5e8f;
const WHEEL_RIM_WIDTH: u32 = 0x90cf_ec85;
const WHEEL_BRAKE_RADIUS: u32 = 0xd6dd_74db;

/// Catalogs read, at most (the categories are well under it).
const LIMIT: u64 = 16 << 20;

#[derive(Debug, Clone, Copy)]
pub struct WheelSpec {
    /// JOAAT of the skeleton bone (`wheel_lf`, `wheel_rf`, `wheel_lr`, `wheel_rr`, ...).
    pub bone: u32,
    /// Tyre width in metres (`0x8cfe49ff`).
    pub width: f32,
    /// Outer tyre radius in metres (`0xf19cf45e`).
    pub radius: f32,
    /// Rim radius in metres (`0x639f5e8f`).
    pub rim_radius: f32,
    /// Rim width in metres (`0x90cfec85`).
    pub rim_width: f32,
    /// Brake disc radius in metres (`0xd6dd74db`), where it has one.
    pub brake_radius: Option<f32>,
}

/// High-level vehicle family derived from the catalog PSO name (`vehicles_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VehicleFamily {
    Cars,
    Boats,
    Trailers,
    Flyers,
    Motorbikes,
    Bicycles,
    Trains,
    Emergency,
    Bus,
    Military,
    Quads,
}

impl VehicleFamily {
    pub const ALL: [Self; 11] = [
        Self::Cars,
        Self::Boats,
        Self::Trailers,
        Self::Flyers,
        Self::Motorbikes,
        Self::Bicycles,
        Self::Trains,
        Self::Emergency,
        Self::Bus,
        Self::Military,
        Self::Quads,
    ];

    /// Classifies a vehicle by its catalog PSO name (never by hardcoded model names).
    pub fn from_catalog(catalog: &str) -> Self {
        let l = catalog.to_ascii_lowercase();
        if l.contains("boat") {
            Self::Boats
        } else if l.contains("trailer") {
            Self::Trailers
        } else if l.contains("flyer") || l.contains("plane") || l.contains("heli") {
            Self::Flyers
        } else if l.contains("motorbike") {
            Self::Motorbikes
        } else if l.contains("bicycle") || l.contains("scooter") || l.contains("mobility") {
            Self::Bicycles
        } else if l.contains("train") {
            Self::Trains
        } else if l.contains("police") || l.contains("ambulance") || l.contains("fire") || l.contains("coastguard") {
            Self::Emergency
        } else if l.contains("bus") {
            Self::Bus
        } else if l.contains("military") {
            Self::Military
        } else if l.contains("quad") {
            Self::Quads
        } else {
            Self::Cars
        }
    }

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Cars => "cars",
            Self::Boats => "boats",
            Self::Trailers => "trailers",
            Self::Flyers => "flyers",
            Self::Motorbikes => "motorbikes",
            Self::Bicycles => "bicycles",
            Self::Trains => "trains",
            Self::Emergency => "emergency",
            Self::Bus => "bus",
            Self::Military => "military",
            Self::Quads => "quads",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Cars => "Cars",
            Self::Boats => "Boats",
            Self::Trailers => "Trailers",
            Self::Flyers => "Flyers",
            Self::Motorbikes => "Motorbikes",
            Self::Bicycles => "Bicycles & scooters",
            Self::Trains => "Trains",
            Self::Emergency => "Emergency",
            Self::Bus => "Bus",
            Self::Military => "Military",
            Self::Quads => "Quads",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Vehicle {
    pub name: String,
    /// The entries (index items) of its body's levels of detail, finest first.
    pub lods: Vec<u32>,
    /// Its wheels' bones, by the JOAATs of their names.
    pub wheels: Vec<u32>,
    /// Native wheel dimensions (width, tyre radius, rim radius) per wheel bone.
    pub wheel_specs: Vec<WheelSpec>,
    /// The category PSO that lists it.
    pub catalog: u32,
}

fn value_f32(v: &Value) -> Option<f32> {
    let f = match *v {
        Value::Float(f) => f,
        Value::Int(u) => f32::from_bits(u as u32),
        _ => return None,
    };
    (f.is_finite() && f > 0.01 && f < 4.0).then_some(f)
}

/// The models a PSO's root lists: (name hash, levels of detail), and the
/// names that have wheels.
fn records(root: &Value) -> (Vec<(u64, Vec<u64>)>, HashMap<u64, Vec<WheelSpec>>) {
    let (mut models, mut wheeled) = (Vec::new(), HashMap::new());
    let Value::Struct(_, fields) = root else { return (models, wheeled) };
    for r in fields.iter().flat_map(|(_, v)| v.list()) {
        let Some(name) = r.get(NAME).and_then(Value::int) else { continue };
        if let Some(lods) = r.get(MODELS).and_then(|m| m.get(LODS)) {
            models.push((name, lods.list().iter().filter_map(Value::int).collect()));
        }
        if let Some(w) = r.get(WHEELS) {
            let specs: Vec<WheelSpec> = w
                .list()
                .iter()
                .filter_map(|w| {
                    let bone = w.get(WHEEL_BONE)?.int()? as u32;
                    let radius = w.get(WHEEL_RADIUS).and_then(value_f32).unwrap_or(0.36);
                    let width = w.get(WHEEL_WIDTH).and_then(value_f32).unwrap_or(0.26);
                    let rim_radius = w
                        .get(WHEEL_RIM_RADIUS)
                        .and_then(value_f32)
                        .unwrap_or(radius * 0.68);
                    let brake_radius = w.get(WHEEL_BRAKE_RADIUS).and_then(value_f32);
                    let rim_width = w.get(WHEEL_RIM_WIDTH).and_then(value_f32).unwrap_or(width);
                    Some(WheelSpec { bone, width, radius, rim_radius, rim_width, brake_radius })
                })
                .collect();
            wheeled.insert(name, specs);
        }
    }
    (models, wheeled)
}

/// The models a catalog lists by their plainest level of detail, each with
/// its finest (path hashes).
pub fn finest(data: &[u8]) -> Vec<(u64, u64)> {
    let Some(root) = crate::pso::Document::parse(data).and_then(|d| d.root()) else { return Vec::new() };
    records(&root).0.into_iter().filter_map(|(name, lods)| Some((name, *lods.first()?))).collect()
}

/// Whether [`find`] looks at this entry.
pub(crate) fn reads(i: &crate::Item) -> bool {
    matches!(i.kind, Kind::Data) && i.format.contains("PSO") && i.size <= LIMIT
}

/// Reads every category of the installation.
pub fn find(ix: &Index) -> Vec<Vehicle> {
    let scan = Scan::new(ix);
    let found = crate::catalogs::each(ix, &crate::Count::default(), |k, root| scan.file(ix, k, root));
    finish(found.into_iter().flatten().collect())
}

/// What finding vehicles needs while the catalogs are read.
pub(crate) struct Scan {
    models: HashMap<u64, u32>,
}

impl Scan {
    pub(crate) fn new(ix: &Index) -> Self {
        Self { models: ix.items.iter().enumerate().filter(|(_, i)| i.format.contains("fragment") || i.format.contains("drawable")).filter_map(|(k, i)| Some((i.hash64?, k as u32))).collect() }
    }

    /// The vehicles catalog `k`, whose root is `root`, lists.
    pub(crate) fn file(&self, ix: &Index, k: u32, root: &Value) -> Vec<Vehicle> {
        if !reads(&ix.items[k as usize]) {
            return Vec::new();
        }
        let (list, wheeled) = records(root);
        let mut found = Vec::new();
        for (name, lods) in list {
            let Some(wheel_specs) = wheeled.get(&name) else { continue };
            let lods: Vec<u32> = lods.iter().filter_map(|h| self.models.get(h).copied()).collect();
            // Named after its plainest level of detail ("dominator", not "dominator_hi").
            let Some(&base) = self.models.get(&name).or(lods.last()) else { continue };
            if !lods.is_empty() {
                let wheels = wheel_specs.iter().map(|s| s.bone).collect();
                found.push(Vehicle {
                    name: ix.items[base as usize].name.clone(),
                    lods,
                    wheels,
                    wheel_specs: wheel_specs.clone(),
                    catalog: k,
                });
            }
        }
        found
    }
}

/// The vehicles of every catalog, in catalog order: one per body, by name.
pub(crate) fn finish(mut out: Vec<Vehicle>) -> Vec<Vehicle> {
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
        assert_eq!(wheeled.get(&10).map(|s| s.iter().map(|w| w.bone).collect::<Vec<_>>()), Some(vec![0xc563_2281]));
        assert!(!wheeled.contains_key(&20));
    }

    #[test]
    fn family_comes_from_catalog_name() {
        assert_eq!(VehicleFamily::from_catalog("vehicles_cars_suv"), VehicleFamily::Cars);
        assert_eq!(VehicleFamily::from_catalog("vehicles_boats_speed"), VehicleFamily::Boats);
        assert_eq!(VehicleFamily::from_catalog("vehicles_bicycles-scooters-mobility"), VehicleFamily::Bicycles);
        assert_eq!(VehicleFamily::from_catalog("vehicles_police"), VehicleFamily::Emergency);
        assert_eq!(VehicleFamily::from_catalog("vehicles_coastguard"), VehicleFamily::Emergency);
        assert_eq!(VehicleFamily::from_catalog("vehicles_flyers"), VehicleFamily::Flyers);
        assert_eq!(VehicleFamily::from_catalog("vehicles_trains"), VehicleFamily::Trains);
        assert_eq!(VehicleFamily::from_catalog("vehicles_quads"), VehicleFamily::Quads);
    }
}
