//! Game data found by what it is rather than where it sits: the XML and meta
//! files are recognised by their root element, and the files they point to
//! are resolved from the paths they give. Paths change between versions and
//! platforms; the references the game itself follows do not.

use super::*;
use rayon::prelude::*;

/// The game's text data files, decoded once.
pub(super) struct TextFiles {
    files: Vec<(usize, String)>,
    by_path: HashMap<String, usize>,
}

/// Larger text files are logs and dumps, not data the renderer needs.
const LARGEST: u64 = 4 << 20;

impl TextFiles {
    pub fn load(lib: &Library) -> Self {
        let mut by_path = HashMap::new();
        let mut files = Vec::new();
        for (i, a) in lib.assets.iter().enumerate() {
            let name = a.name.to_ascii_lowercase();
            if !(name.ends_with(".xml") || name.ends_with(".meta")) {
                continue;
            }
            by_path.insert(name, i);
            if a.size > LARGEST {
                continue;
            }
            if let Ok(data) = decoded_resource(lib, a) {
                files.push((i, String::from_utf8_lossy(&data).into_owned()));
            }
        }
        Self { files, by_path }
    }

    /// Files whose root element is `root`, as (asset, text).
    pub fn with_root<'a>(&'a self, root: &'a str) -> impl Iterator<Item = (usize, &'a str)> + 'a {
        let open = format!("<{root}");
        self.files.iter().filter_map(move |(i, text)| {
            let body = text.trim_start_matches('\u{feff}').trim_start();
            let body = if body.starts_with("<?") { body.split_once("?>").map_or(body, |(_, b)| b) } else { body };
            let first = body.trim_start();
            let after = first.strip_prefix(open.as_str())?;
            after.starts_with(['>', ' ', '/', '\t', '\r', '\n']).then_some((*i, text.as_str()))
        })
    }

    /// The text of the file a game path points to (`COMMON:/DATA/X.XML`,
    /// `$(common)/data/x.xml`, `platform:/...`), whatever its device.
    pub fn resolve(&self, reference: &str) -> Option<&str> {
        let asset = *self.by_path.get(&relative_path(reference))?;
        self.files.iter().find(|(i, _)| *i == asset).map(|(_, text)| text.as_str())
    }
}

/// A game path without its device prefix, lowercase with forward slashes.
fn relative_path(reference: &str) -> String {
    let path = reference.trim().replace('\\', "/");
    let path = match path.split_once(":/") {
        Some((_, rest)) => rest,
        None if path.starts_with("$(") => path.split_once(")/").map_or(path.as_str(), |(_, rest)| rest),
        None => path.as_str(),
    };
    path.trim_start_matches('/').to_ascii_lowercase()
}

/// Text of every `<tag>` element directly in `xml`, in order.
pub(super) fn elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut found = Vec::new();
    let mut rest = xml;
    while let Some((_, after)) = rest.split_once(open.as_str()) {
        let Some((body, tail)) = after.split_once(close.as_str()) else { break };
        found.push(body.trim());
        rest = tail;
    }
    found
}

/// The `value` attribute (or an attribute `attr`) of the first `<tag .../>`.
pub(super) fn attribute(xml: &str, tag: &str, attr: &str) -> Option<f32> {
    let (_, after) = xml.split_once(&format!("<{tag} "))?;
    let element = after.split_once('>')?.0;
    let (_, value) = element.split_once(&format!("{attr}=\""))?;
    value.split_once('"')?.0.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_paths_lose_their_device() {
        assert_eq!(relative_path("COMMON:/DATA/TIMECYCLE/W_SUNNY.XML"), "data/timecycle/w_sunny.xml");
        assert_eq!(relative_path("$(common)/data/timecycle/TC_Files.meta"), "data/timecycle/tc_files.meta");
        assert_eq!(relative_path("data\\x.xml"), "data/x.xml");
    }

    #[test]
    fn reads_elements_and_attributes() {
        let xml = "<a><Item>x</Item><Item> y </Item><origin x=\"-5.0\" y=\"7\" /><width value=\"16\" /></a>";
        assert_eq!(elements(xml, "Item"), ["x", "y"]);
        assert_eq!(attribute(xml, "origin", "x"), Some(-5.));
        assert_eq!(attribute(xml, "width", "value"), Some(16.));
    }
}

/// Converts a VFS emissive descriptor and decoded texture into the renderer's HDR emissive layer.
pub(super) fn material_emissive(
    em: &chomp_vfs::mesh::Emissive,
    texture: Arc<chomp_render::WorldTexture>,
) -> chomp_render::MaterialEmissive {
    chomp_render::MaterialEmissive {
        texture,
        color: em.color,
        // Native luminance is in nits (e.g. 5000–15000 for neon signs); scale to HDR scene units.
        strength: (em.intensity / 2500.0).clamp(0.6, 8.0),
    }
}

/// A material's detail settings as the renderer takes them.
pub(super) fn material_detail(
    d: &chomp_vfs::mesh::Detail,
    mask: Option<Arc<chomp_render::WorldTexture>>,
    dirt: Option<(chomp_vfs::mesh::Dirt, Arc<chomp_render::WorldTexture>)>,
    emissive: Option<(chomp_vfs::mesh::Emissive, Arc<chomp_render::WorldTexture>)>,
) -> chomp_render::MaterialDetail {
    chomp_render::MaterialDetail {
        bumpiness: d.bumpiness,
        normal_scale: d.normal_scale,
        tiling: d.tiling,
        intensity: d.intensity,
        index: d.index,
        rotation: d.rotation,
        albedo: d.albedo,
        roughness: d.roughness,
        vertex_mask: d.vertex_mask,
        vertex_contrast: d.vertex_contrast,
        color: d.color,
        levels: d.levels,
        glass: false,
        sign: false,
        mask,
        dirt: dirt.map(|(dirt, texture)| chomp_render::MaterialDirt {
            texture,
            level: dirt.level,
            contrast: dirt.contrast,
            threshold: dirt.threshold,
            uv_scale: dirt.uv_scale,
            uv_offset: dirt.uv_offset,
            roughness: dirt.roughness,
            metalness: dirt.metalness,
            overlay: dirt.overlay,
            blend: dirt.blend,
        }),
        emissive: emissive.map(|(em, tex)| material_emissive(&em, tex)),
        translucent: false,
        layers: None,
        subsurface: 0.0,
        no_clearcoat: false,
        is_hair: false,
        garment: None,
        surface: None, specular_map: None,
    }
}

/// The texture catalog's instance root (a PSO in the game's data).
const TEXTURE_CATALOG: u32 = 0x5ffc_ec36;
/// Its entry for the shared detail atlas, which materials leave unbound
/// (their `0cd27763` slot is empty) and the engine supplies.
const DETAIL_ATLAS_ENTRY: u64 = 0xd09c_00d6;

/// The detail atlas's texture: the catalog maps entries to up to five
/// texture hashes (field `76d87206` of the root, then `fe9cffba.13e0df5e`).
fn detail_atlas_hash(lib: &Library) -> Option<u64> {
    use chomp_vfs::pso::{Document, Value};
    lib.assets.par_iter().filter(|a| a.format.contains("PSO")).find_map_any(|a| {
        let data = decoded_resource(lib, a).ok()?;
        if chomp_vfs::pso::root(&data) != Some(TEXTURE_CATALOG) {
            return None;
        }
        let root = Document::parse(&data)?.root()?;
        let Value::Map(entries) = root.get(0x76d8_7206)? else { return None };
        let (_, entry) = entries.iter().find(|(key, _)| key.int() == Some(DETAIL_ATLAS_ENTRY))?;
        entry.get(0xfe9c_ffba)?.get(0x13e0_df5e)?.list().first()?.int().filter(|&h| h != 0)
    })
}

/// Finds and decodes the detail atlas once, and hands it to the renderer.
pub(super) fn ensure_detail_atlas(lib: &Library) {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        if let Some(atlas) = detail_atlas_hash(lib).and_then(|hash| decode_atlas(lib, hash)) {
            chomp_render::set_detail_atlas(Arc::new(atlas));
        }
    });
}

/// Every layer of a texture array, linear RGBA, with mips halved down to 1×1.
fn decode_atlas(lib: &Library, hash: u64) -> Option<chomp_render::DetailAtlas> {
    use chomp_vfs::texture;
    let (store, index) = lib.ttdb.find(hash)?;
    let t = store.texture(index);
    if t.depth < 2 || t.shape != texture::Shape::Flat {
        return None;
    }
    let codec = texture::Codec::of(t.format)?;
    let pixels = store.pixels(index, 256 << 20).ok()?;
    let top = texture::mip(&t, 0);
    let mut layers = (0..t.depth).into_par_iter()
        .map(|l| texture::picture(&pixels, &top, codec, &texture::Layout::tiled(&t, codec).ok()?.layer(l)).ok())
        .collect::<Option<Vec<_>>>()?;
    let mut mips = vec![layers.concat()];
    let (mut w, mut h) = (t.width, t.height);
    while w > 1 || h > 1 {
        layers = layers.par_iter().map(|p| texture::halve(p, w, h).0).collect();
        (w, h) = ((w / 2).max(1), (h / 2).max(1));
        mips.push(layers.concat());
    }
    Some(chomp_render::DetailAtlas { width: t.width, height: t.height, layers: t.depth, mips })
}
