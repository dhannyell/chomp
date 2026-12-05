//! Subtitles over the video player: finding the video's, and the controls.

use super::*;
use chomp_vfs::subtitles::{self, Line};

/// A video's subtitles in each language the game has them in.
pub(super) type Tracks = Vec<(SharedString, Arc<Vec<Line>>)>;

/// The language's own name; unknown ones show as the game calls them.
fn language_name(code: &str) -> &str {
    match code {
        "american" => "English",
        "brazilian" => "Português (Brasil)",
        "chinesesimp" => "简体中文",
        "chinesetrad" => "繁體中文",
        "french" => "Français",
        "german" => "Deutsch",
        "italian" => "Italiano",
        "japanese" => "日本語",
        "korean" => "한국어",
        "mexican" => "Español (México)",
        "polish" => "Polski",
        "russian" => "Русский",
        "spanish" => "Español",
        other => other,
    }
}

/// The chosen language when the video has it, else the interface's, else English.
fn pick<'a>(tracks: &'a Tracks, chosen: Option<&SharedString>) -> Option<&'a (SharedString, Arc<Vec<Line>>)> {
    let interface = if i18n::lang() == i18n::Lang::Pt { "brazilian" } else { "american" };
    let find = |code: &str| tracks.iter().find(|(c, _)| c.as_ref() == code);
    chosen.and_then(|c| find(c)).or_else(|| find(interface)).or_else(|| find("american")).or_else(|| tracks.first())
}

fn read(lib: &Library, id: u32) -> Option<Vec<u8>> {
    let a = &lib.assets[id as usize];
    let raw = chomp_vfs::read_stored(&lib.file_path(a), a.offset, a.stored).ok()?;
    chomp_vfs::decode(&raw, a.size).ok()
}

/// The subtitles of the video `a`; empty when the game has none for it.
pub(super) fn tracks(lib: &Library, a: &Asset) -> Tracks {
    let file = a.name.rsplit('/').next().unwrap_or(&a.name).to_lowercase();
    let block = file.strip_suffix(".bk2").unwrap_or(&file);
    let movies = lib.movie_subtitles.get_or_init(|| {
        lib.subtitle_files.iter().filter_map(|&id| subtitles::parse(&read(lib, id)?)).map(|m| (m.block.clone(), m)).collect()
    });
    let Some(movie) = movies.get(block) else { return Vec::new() };
    let mut found: std::collections::BTreeMap<&str, Vec<Line>> = Default::default();
    for &id in lib.text_tables.get(&chomp_vfs::rpf9::hash64(block)).into_iter().flatten() {
        let Some(language) = subtitles::language(&lib.assets[id as usize].dir) else { continue };
        let Some(table) = read(lib, id).and_then(|b| chomp_vfs::loctext::parse(&b)) else { continue };
        // A language can have the table in several packs: the fullest counts.
        let lines = subtitles::lines(movie, &table);
        let kept = found.entry(language).or_default();
        if lines.len() > kept.len() {
            *kept = lines;
        }
    }
    found.into_iter().filter(|(_, l)| !l.is_empty()).map(|(c, l)| (c.to_string().into(), Arc::new(l))).collect()
}

impl Chomp {
    /// The line over the picture at `seconds`, when subtitles are on.
    pub(super) fn subtitle_overlay(&self, v: &Video, seconds: f64, box_h: f32) -> Option<Div> {
        if !self.subtitles_on {
            return None;
        }
        let (_, lines) = pick(&v.subtitles, self.subtitle_lang.as_ref())?;
        let line = subtitles::at(lines, seconds)?;
        let size = (box_h * 0.045).clamp(12., 30.);
        Some(
            div().absolute().left_0().right_0().bottom(px(box_h * 0.05)).flex().justify_center().px(px(12.)).child(
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(2.))
                    .bg(gpui::black().opacity(0.7))
                    .text_color(gpui::white())
                    .text_size(px(size))
                    .line_height(px(size * 1.35))
                    .text_center()
                    .flex()
                    .flex_col()
                    .children(line.text.split('\n').map(|l| div().child(SharedString::from(l.to_string())))),
            ),
        )
    }

    /// The on/off button and the language menu; None for a video without subtitles.
    pub(super) fn subtitle_controls(&self, t: &Theme, v: &Video, cx: &mut Context<Self>) -> Option<Div> {
        let (current, _) = pick(&v.subtitles, self.subtitle_lang.as_ref())?;
        let on = self.subtitles_on;
        let toggle = ui::button(t, "subtitles", if on { tr("Hide subtitles") } else { tr("Show subtitles") }, Variant::Neutral).h(px(26.)).px(px(8.)).on_click(cx.listener(
            |this, _: &ClickEvent, _, cx| {
                this.subtitles_on = !this.subtitles_on;
                this.subtitle_menu_open = false;
                cx.notify();
            },
        ));
        let mut row = div().flex().flex_none().items_center().gap(px(4.)).child(toggle);
        if !on {
            return Some(row);
        }
        let mut dropdown = div()
            .id("subtitle-language")
            .relative()
            .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                if this.subtitle_menu_open && !this.menu_area.get().contains(&e.position) {
                    this.subtitle_menu_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("subtitle-language-button")
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(px(2.))
                    .bg(t.bg_overlay)
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .cursor_pointer()
                    .hover(|d| d.text_color(t.text))
                    .child(SharedString::from(language_name(current).to_string()))
                    .child(ui::icon("icons/chevron-down.svg", 12., t.text_muted))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.subtitle_menu_open = !this.subtitle_menu_open;
                        cx.notify();
                    })),
            );
        if self.subtitle_menu_open {
            // The controls sit under the picture: the menu opens upwards.
            let menu = div()
                .id("subtitle-menu")
                .occlude()
                .absolute()
                .bottom(px(30.))
                .right_0()
                .w(px(190.))
                .rounded(px(3.))
                .border_1()
                .border_color(t.border)
                .bg(t.bg_surface)
                .shadow_lg()
                .child(self.menu_probe())
                .child(
                    div().id("subtitle-list").max_h(px(240.)).overflow_y_scroll().p(px(4.)).children(v.subtitles.iter().enumerate().map(|(i, (code, _))| {
                        let code = code.clone();
                        let chosen = code == *current;
                        div()
                            .id(("subtitle-track", i))
                            .flex()
                            .items_center()
                            .h(px(26.))
                            .px(px(8.))
                            .rounded(px(2.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(if chosen { t.accent } else { t.text })
                            .when(chosen, |d| d.bg(t.bg_raised))
                            .hover(|d| d.bg(t.bg_overlay))
                            .child(SharedString::from(language_name(&code).to_string()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.subtitle_lang = Some(code.clone());
                                this.subtitle_menu_open = false;
                                cx.notify();
                            }))
                    })),
                );
            dropdown = dropdown.child(gpui::deferred(menu).with_priority(1));
        }
        row = row.child(dropdown);
        Some(row)
    }
}
