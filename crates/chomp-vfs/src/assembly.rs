//! Things the game builds from several entries: a character from its parts,
//! a vehicle from its body (its wheels and parts come later). Each assembly
//! names its parts and the entries that say how they go together, all found
//! in the game's own data.

use crate::characters::{Characters, PedRecord};
use crate::vehicles::Vehicle;

/// Where an assembly comes from, and so how it is put together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A character of the part catalogs, by its index in their list.
    Character(u32),
    /// A vehicle of the category catalogs, by its index in their list.
    Vehicle(u32),
}

#[derive(Debug, Clone)]
pub struct Assembly {
    pub name: String,
    pub source: Source,
    /// Its parts, by entry: each part's finest level of detail.
    pub parts: Vec<u32>,
    /// The entries that say how the parts go together (compositions).
    pub plans: Vec<u32>,
    pub ped: Option<PedRecord>,
}

impl Assembly {
    /// What it is, as a word ("character").
    pub fn kind(&self) -> &'static str {
        match self.source {
            Source::Character(_) => "character",
            Source::Vehicle(_) => "vehicle",
        }
    }

    /// The entry it is filed beside: a character's first plan, else its
    /// first part (a vehicle's body), else its ped catalog.
    pub fn anchor(&self) -> Option<u32> {
        match self.source {
            Source::Character(_) => self.plans.first().or(self.parts.first()).copied().or(self.ped.map(|ped| ped.catalog)),
            Source::Vehicle(_) => self.parts.first().copied(),
        }
    }
}

/// Every assembly the sources describe, by name.
pub fn find(characters: &Characters, vehicles: &[Vehicle]) -> Vec<Assembly> {
    let mut out: Vec<Assembly> = characters
        .list
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.pool)
        .map(|(k, c)| Assembly {
            name: c.name.clone(),
            source: Source::Character(k as u32),
            parts: c.parts.iter().filter_map(|p| p.lods.first().copied()).collect(),
            plans: c.compositions.clone(),
            ped: c.ped,
        })
        .chain(vehicles.iter().enumerate().map(|(k, v)| Assembly {
            name: v.name.clone(),
            source: Source::Vehicle(k as u32),
            parts: v.lods.first().copied().into_iter().collect(),
            plans: vec![v.catalog],
            ped: None,
        }))
        .filter(|a| a.anchor().is_some())
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}
