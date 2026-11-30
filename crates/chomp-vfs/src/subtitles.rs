//! Video subtitles. A `CMovieSubtitleContainer` (RBF0, in the `moviesubs`
//! archives) names a text block, which is both the video's file name and the
//! name of its localized text table. Its events say when each line shows
//! (seconds), and each line gives the text's key and how long it stays.

use crate::{loctext, rbf, rpf9};

/// When one line of a movie shows, and the key of its text.
#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub duration: f64,
    pub key: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Movie {
    /// Lowercased: the video's name without extension, and the text table's.
    pub block: String,
    /// In time order.
    pub cues: Vec<Cue>,
}

/// One line in one language.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// The text between `<tag>` and `</tag>`, for each occurrence.
fn elements<'a>(xml: &'a str, tag: &str) -> impl Iterator<Item = &'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut rest = xml;
    std::iter::from_fn(move || {
        let from = rest.find(&open)? + open.len();
        let len = rest[from..].find(&close)?;
        let found = &rest[from..from + len];
        rest = &rest[from + len + close.len()..];
        Some(found)
    })
}

/// The number in `<tag value="…" />`.
fn value(xml: &str, tag: &str) -> Option<f64> {
    let open = format!("<{tag} value=\"");
    let rest = &xml[xml.find(&open)? + open.len()..];
    rest[..rest.find('"')?].parse().ok()
}

/// The entries of the list named `tag`.
fn items<'a>(xml: &'a str, tag: &str) -> impl Iterator<Item = &'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let list = xml.find(&open).and_then(|from| Some(&xml[from..from + xml[from..].find(&close)?])).unwrap_or("");
    list.split("<Item").skip(1)
}

/// A movie's subtitles, or `None` when `b` is not a subtitle container.
pub fn parse(b: &[u8]) -> Option<Movie> {
    let xml = rbf::to_xml(b).ok()?;
    if !xml.contains("<CMovieSubtitleContainer") {
        return None;
    }
    let block = elements(&xml, "TextBlockName").next()?.to_lowercase();
    let lines: Vec<(Option<u32>, f64)> = items(&xml, "pCutsceneEventArgsList")
        .map(|i| {
            let key = elements(i, "cName").next().map(|n| rpf9::joaat(&n.to_lowercase()));
            (key, value(i, "fSubtitleDuration").unwrap_or(0.))
        })
        .collect();
    let mut cues: Vec<Cue> = items(&xml, "pCutsceneEventList")
        .filter_map(|i| {
            let start = value(i, "fTime")?;
            let (key, duration) = *lines.get(value(i, "iEventArgsIndex")? as usize)?;
            (start.is_finite() && duration > 0.).then_some(Cue { start, duration, key: key? })
        })
        .collect();
    cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    Some(Movie { block, cues })
}

/// The game's markup out: `~n~` breaks the line, other `~…~` codes go.
fn plain(text: &str) -> String {
    let mut out = String::new();
    for (i, part) in text.split('~').enumerate() {
        if i % 2 == 0 {
            out.push_str(part);
        } else if part == "n" {
            out.push('\n');
        }
    }
    out.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// The movie's lines in the language of `table`; cues without text are left out.
pub fn lines(movie: &Movie, table: &[loctext::Entry]) -> Vec<Line> {
    let texts: std::collections::HashMap<u32, &str> = table.iter().map(|e| (e.key, e.text.as_str())).collect();
    movie
        .cues
        .iter()
        .filter_map(|c| {
            let text = plain(texts.get(&c.key)?);
            (!text.is_empty()).then(|| Line { start: c.start, end: c.start + c.duration, text })
        })
        .collect()
}

/// The line showing at `seconds`: of overlapping ones, the latest to start.
pub fn at(lines: &[Line], seconds: f64) -> Option<&Line> {
    let started = lines.partition_point(|l| l.start <= seconds);
    lines[..started].iter().rev().find(|l| seconds < l.end)
}

/// The language of a text table from its archive's path:
/// `…/data/lang/american_story000` is `american`.
pub fn language(archive: &str) -> Option<&str> {
    let name = archive.split("data/lang/").nth(1)?.split('/').next()?;
    Some(name.rsplit_once('_').map_or(name, |(language, _)| language))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_goes() {
        assert_eq!(plain("~t~~s~Oi~n~~m~(ES) Claro."), "Oi\n(ES) Claro.");
    }

    #[test]
    fn shows_the_line_of_the_moment() {
        let movie = Movie { block: "a".into(), cues: vec![Cue { start: 1., duration: 2., key: 7 }, Cue { start: 2., duration: 0.5, key: 8 }, Cue { start: 9., duration: 1., key: 99 }] };
        let table = [loctext::Entry { key: 7, text: "one".into() }, loctext::Entry { key: 8, text: "two".into() }];
        let l = lines(&movie, &table);
        assert_eq!(l.len(), 2);
        let text = |t| at(&l, t).map(|l| l.text.as_str());
        assert_eq!([text(0.5), text(1.5), text(2.2), text(2.7), text(3.)], [None, Some("one"), Some("two"), Some("one"), None]);
    }

    #[test]
    fn language_of_an_archive() {
        assert_eq!(language("pack/x.rpf/data/lang/chinesesimp_story000"), Some("chinesesimp"));
        assert_eq!(language("data.rpf/data/moviesubs"), None);
    }

    #[test]
    fn other_bytes_are_not_subtitles() {
        assert!(parse(b"RBF0").is_none());
        assert!(parse(&[0; 16]).is_none());
    }
}
