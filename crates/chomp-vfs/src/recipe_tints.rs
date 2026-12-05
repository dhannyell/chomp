//! Vehicle colours. The vehicle shaders take no colour texture: a vertex is
//! coloured by its vehicle's tint for the slot its colour's alpha names
//! ([`crate::mesh::Mesh::vehicle_slots`]). The tints are an XML document
//! (`CPaletteIndexedRecipeTintsArray`) listing, per vehicle, its recipe
//! combinations (the vehicle alone, or with secondary recipes: brands,
//! stylings, plain colours) and, for each, the colour of every slot.
//!
//! A combination's slots are packed indices (`bitsPerIndex` each, in
//! 16-bit words, lowest bits first) into its own palette followed by the
//! group's shared palette. A colour is 5-bit blue, green and red, red
//! lowest; what the top bit flags is not known.

use std::collections::HashMap;

const ROOT: &str = "<CPaletteIndexedRecipeTintsArray";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Combo {
    /// The secondary recipes, none for the vehicle alone.
    pub recipes: Vec<String>,
    /// Each slot's packed colour, none where its index is past the palettes.
    slots: Vec<Option<u16>>,
}

impl Combo {
    /// The colour of a slot, RGB.
    pub fn colour(&self, slot: u16) -> Option<[u8; 3]> {
        self.slots.get(slot as usize).copied().flatten().map(colour)
    }
}

/// A packed colour as RGB.
pub fn colour(c: u16) -> [u8; 3] {
    let five = |v: u16| ((v & 31) * 255 / 31) as u8;
    [five(c), five(c >> 5), five(c >> 10)]
}

#[derive(Debug, Default)]
pub struct RecipeTints {
    /// Each vehicle's combinations, by its lowercase name.
    vehicles: HashMap<String, Vec<Combo>>,
}

impl RecipeTints {
    /// Reads the document, when it is the tints'.
    pub fn parse(text: &[u8]) -> Option<Self> {
        let head = &text[..text.len().min(256)];
        if !head.windows(ROOT.len()).any(|w| w == ROOT.as_bytes()) {
            return None;
        }
        let text = std::str::from_utf8(text).ok()?;
        let mut out = RecipeTints::default();
        let mut rest = text;
        while let Some((combos, after)) = element(rest, "recipeCombinations") {
            let Some((tints, after)) = element(after, "tints") else { break };
            rest = after;
            let shared = element(tints, "sharedPalette").map(|(s, _)| shorts(s)).unwrap_or_default();
            let entries = element(tints, "entries").map_or("", |(s, _)| s);
            let tables: Vec<Vec<Option<u16>>> = entries.split("<numEntries").skip(1).map(|e| table(e, &shared)).collect();
            for (k, combo) in combos.split("<vehicleName>").skip(1).enumerate() {
                let Some((name, recipes)) = combo.split_once("</vehicleName>") else { continue };
                let recipes = recipes.split("<Item>").skip(1).filter_map(|r| r.split_once("</Item>")).map(|(r, _)| r.trim().to_string()).collect();
                let slots = tables.get(k).cloned().unwrap_or_default();
                out.vehicles.entry(name.trim().to_lowercase()).or_default().push(Combo { recipes, slots });
            }
        }
        (!out.vehicles.is_empty()).then_some(out)
    }

    pub fn len(&self) -> usize {
        self.vehicles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.vehicles.is_empty()
    }

    /// A vehicle's combinations.
    pub fn combos(&self, vehicle: &str) -> &[Combo] {
        self.vehicles.get(&vehicle.to_lowercase()).map_or(&[], Vec::as_slice)
    }

    /// The vehicle's own look: its combination without secondary recipes,
    /// else its first.
    pub fn plain(&self, vehicle: &str) -> Option<&Combo> {
        let combos = self.combos(vehicle);
        combos.iter().find(|c| c.recipes.is_empty()).or(combos.first())
    }

    /// The look to show over `slots` (each with its weight, as the number
    /// of vertices using it): the vehicle's own, unless its panels differ
    /// (no colour covers half the weight); then, of the combinations
    /// colouring the most weight, the one whose commonest colour covers the
    /// most (a brand or a paint covers it all).
    pub fn even(&self, vehicle: &str, slots: &[(u16, usize)]) -> Option<&Combo> {
        // The weight it colours, and its commonest colour's (near colours,
        // a step apart, as one).
        let score = |c: &Combo| {
            let mut by: HashMap<u16, usize> = HashMap::new();
            for &(s, n) in slots {
                if let Some(Some(packed)) = c.slots.get(s as usize) {
                    *by.entry(*packed & 0x7bde).or_default() += n;
                }
            }
            (by.values().sum::<usize>(), by.values().copied().max().unwrap_or(0))
        };
        if let Some(own) = self.combos(vehicle).iter().find(|c| c.recipes.is_empty()) {
            let (all, top) = score(own);
            if all > 0 && 2 * top >= all {
                return Some(own);
            }
        }
        let scored: Vec<((usize, usize), &Combo)> = self.combos(vehicle).iter().map(|c| (score(c), c)).collect();
        let most = scored.iter().map(|((w, _), _)| *w).max().filter(|&w| w > 0)?;
        scored.into_iter().filter(|((w, _), _)| *w == most).fold(None, |best: Option<(usize, &Combo)>, ((_, d), c)| match best {
            Some((b, _)) if b >= d => best,
            _ => Some((d, c)),
        }).map(|(_, c)| c)
    }
}

/// The inside of the first `<tag>` element in `s` (empty when it closes
/// itself), and what follows it.
fn element<'a>(s: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let open = format!("<{tag}");
    let mut from = 0;
    let start = loop {
        let at = from + s[from..].find(&open)?;
        // Not a longer tag that starts the same.
        match s.as_bytes().get(at + open.len()) {
            Some(b'>' | b' ' | b'/' | b'\t' | b'\r' | b'\n') => break at,
            _ => from = at + open.len(),
        }
    };
    let head_end = start + s[start..].find('>')?;
    if s.as_bytes()[head_end - 1] == b'/' {
        return Some(("", &s[head_end + 1..]));
    }
    let close = format!("</{tag}>");
    let end = head_end + s[head_end..].find(&close)?;
    Some((&s[head_end + 1..end], &s[end + close.len()..]))
}

/// The value attribute of `<tag value="…" />`, as a number.
fn value(s: &str, tag: &str) -> Option<usize> {
    let at = s.find(&format!("<{tag}"))?;
    let v = &s[at..];
    let v = &v[v.find("value=\"")? + 7..];
    v[..v.find('"')?].trim().parse().ok()
}

fn shorts(s: &str) -> Vec<u16> {
    s.split_whitespace().filter_map(|x| x.parse::<i32>().ok()).map(|x| x as u16).collect()
}

/// One combination's slots, from the text after its `<numEntries`.
fn table(e: &str, shared: &[u16]) -> Vec<Option<u16>> {
    let e = format!("<numEntries{e}");
    let n = value(&e, "numEntries").unwrap_or(0);
    let bits = value(&e, "bitsPerIndex").unwrap_or(0).min(16);
    let packed = element(&e, "packedIndices").map(|(s, _)| shorts(s)).unwrap_or_default();
    let mut palette = element(&e, "palette").map(|(s, _)| shorts(s)).unwrap_or_default();
    palette.extend_from_slice(shared);
    (0..n)
        .map(|k| {
            let at = k * bits;
            let word = |w: usize| u32::from(packed.get(w).copied().unwrap_or(0));
            let index = ((word(at / 16) | word(at / 16 + 1) << 16) >> (at % 16)) as usize & ((1usize << bits) - 1);
            palette.get(index).copied()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<CPaletteIndexedRecipeTintsArray>
  <data>
    <Item>
      <recipeCombinations>
        <Item>
          <vehicleName>Truck</vehicleName>
          <secondaryRecipes />
        </Item>
        <Item>
          <vehicleName>Truck</vehicleName>
          <secondaryRecipes>
            <Item>TRUCK_BRAND</Item>
          </secondaryRecipes>
        </Item>
      </recipeCombinations>
      <tints>
        <sharedPalette content="short_array">
          31
        </sharedPalette>
        <entries>
          <Item>
            <numEntries value="3" />
            <bitsPerIndex value="6" />
            <packedIndices content="short_array">
              1024
            </packedIndices>
            <palette content="short_array">
              992
            </palette>
          </Item>
          <Item>
            <numEntries value="1" />
            <bitsPerIndex value="0" />
            <packedIndices content="short_array" />
            <palette content="short_array">
              31744
            </palette>
          </Item>
        </entries>
      </tints>
    </Item>
  </data>
</CPaletteIndexedRecipeTintsArray>"#;

    #[test]
    fn slots_index_the_palette_then_the_shared_one() {
        let t = RecipeTints::parse(DOC.as_bytes()).unwrap();
        let combos = t.combos("TRUCK");
        assert_eq!(combos.len(), 2);
        assert_eq!(combos[1].recipes, vec!["TRUCK_BRAND".to_string()]);
        // 1024 = indices 0, 16 (past both palettes: the end), 0.
        let plain = t.plain("truck").unwrap();
        assert_eq!(plain.colour(0), Some([0, 255, 0]));
        assert_eq!(plain.colour(1), None);
        assert_eq!(plain.colour(2), Some([0, 255, 0]));
        assert_eq!(plain.colour(3), None);
        assert_eq!(combos[1].colour(0), Some([0, 0, 255]));
    }

    #[test]
    fn the_own_look_unless_its_panels_differ() {
        let mut t = RecipeTints::default();
        let combo = |recipes: &[&str], slots: &[u16]| Combo { recipes: recipes.iter().map(|r| r.to_string()).collect(), slots: slots.iter().map(|&s| Some(s)).collect() };
        t.vehicles.insert("car".into(), vec![combo(&["BRAND"], &[31, 31, 31]), combo(&[], &[992, 992, 31])]);
        assert!(t.even("car", &[(0, 1), (1, 1), (2, 1)]).unwrap().recipes.is_empty());
        t.vehicles.insert("car".into(), vec![combo(&["BRAND"], &[31, 31, 31]), combo(&[], &[992, 31744, 31])]);
        assert_eq!(t.even("car", &[(0, 1), (1, 1), (2, 1)]).unwrap().recipes, vec!["BRAND".to_string()]);
    }

    #[test]
    fn the_even_look_has_one_colour() {
        let t = RecipeTints::parse(DOC.as_bytes()).unwrap();
        // Slots 0 and 2: green both in the plain look; the brand's colours only slot 0.
        assert_eq!(t.even("truck", &[(0, 10), (2, 10)]).unwrap().recipes.len(), 0);
        assert_eq!(t.even("truck", &[(0, 10)]).unwrap().recipes.len(), 0);
        assert!(t.even("van", &[(0, 1)]).is_none());
    }

    #[test]
    fn red_is_lowest() {
        assert_eq!(colour(31), [255, 0, 0]);
        assert_eq!(colour(31 << 10), [0, 0, 255]);
    }

    #[test]
    fn other_documents_are_not_tints() {
        assert!(RecipeTints::parse(b"<?xml version=\"1.0\"?>\n<CVehicleDistantLightData />").is_none());
    }
}
