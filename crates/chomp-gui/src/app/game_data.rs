//! Game data found by what it is rather than where it sits: the XML and meta
//! files are recognised by their root element, and the files they point to
//! are resolved from the paths they give. Paths change between versions and
//! platforms; the references the game itself follows do not.

use super::*;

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
