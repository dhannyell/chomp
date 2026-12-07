//! The results screen's controls: the type strip with its filters popover,
//! the thumbnail size and list/grid switches, and ticking entries for a
//! batch export.

use super::*;
use gpui::{ElementId, Hsla};
use std::path::PathBuf;

/// A filter the token row can take off.
#[derive(Clone, Copy)]
enum Token {
    Kind(AssetKind),
    Family(usize),
    VehicleFamily(chomp_vfs::vehicles::VehicleFamily),
    CharacterGroup(chomp_vfs::characters::CharacterGroup),
    AnimalClass(chomp_vfs::characters::AnimalClass),
    Name,
    Scope(browser_extras::Scope),
}

/// A tick box: filled pink with a check when on, an outline when off (a
/// filled dark box on the open row's white reads as ticked).
pub(super) fn checkbox(t: &Theme, on: bool) -> Div {
    div()
        .size(px(14.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(2.))
        .border_1()
        .border_color(if on { t.accent } else { t.border_strong })
        .when(on, |d| d.bg(t.accent))
        .children(on.then(|| ui::icon("icons/check.svg", 10., t.text_on_light)))
}

impl Chomp {
    // ---- filter words ----

    fn active_words(&self, word: Word) -> Vec<String> {
        self.query.split_whitespace().filter_map(|w| word.value(&w.to_lowercase()).map(str::to_string)).collect()
    }

    pub(super) fn active_kinds(&self) -> Vec<AssetKind> {
        let mut out: Vec<AssetKind> = Vec::new();
        for k in self.active_words(Word::Type).iter().filter_map(|w| kind_of_word(w)) {
            if !out.contains(&k) {
                out.push(k);
            }
        }
        out
    }

    /// The format families the query names, once each.
    pub(super) fn active_families(&self) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for i in self.active_words(Word::Format).iter().filter_map(|w| self.family_of(w)) {
            if !out.contains(&i) {
                out.push(i);
            }
        }
        out
    }

    pub(super) fn name_filter(&self) -> Option<NameFilter> {
        self.active_words(Word::Name).iter().rev().find_map(|w| name_filter_of(w))
    }

    /// The query without the `word`s that `drop` names.
    pub(super) fn query_without(&self, word: Word, drop: impl Fn(&str) -> bool) -> String {
        let kept = |w: &&str| word.value(&w.to_lowercase()).is_none_or(|v| !drop(v));
        self.query.split_whitespace().filter(kept).collect::<Vec<_>>().join(" ")
    }

    /// Takes the type, format and name words out of the query, not refiltering.
    pub(super) fn clear_filter_words(&mut self) {
        for word in [Word::Type, Word::Format, Word::Name, Word::In] {
            self.query = self.query_without(word, |_| true);
        }
    }

    /// Appends `word:value` unless it is there, not refiltering.
    pub(super) fn add_filter_word(&mut self, word: Word, value: &str) {
        let tag = format!("{}{value}", word.prefix());
        if !self.query.split_whitespace().any(|w| w.to_lowercase() == tag.to_lowercase()) {
            if !self.query.is_empty() {
                self.query.push(' ');
            }
            self.query.push_str(&tag);
        }
    }

    pub(super) fn toggle_kind(&mut self, k: AssetKind) {
        if self.active_kinds().contains(&k) {
            self.query = self.query_without(Word::Type, |v| kind_of_word(v) == Some(k));
        } else {
            self.add_filter_word(Word::Type, kind_word(k));
        }
        // A format of a type no longer chosen would show nothing.
        let kinds = self.active_kinds();
        if !kinds.is_empty() {
            let stray: Vec<usize> = self
                .active_families()
                .into_iter()
                .filter(|&i| self.lib.as_ref().is_some_and(|l| !kinds.contains(&l.families[i].kind)))
                .collect();
            for i in stray {
                self.query = self.query_without(Word::Format, |v| self.family_of(v) == Some(i));
            }
            if !kinds.contains(&AssetKind::Vehicle) {
                self.vehicle_families.clear();
            }
            if !kinds.contains(&AssetKind::Character) {
                self.character_groups.clear();
                self.animal_classes.clear();
            }
        }
        self.refilter();
    }

    pub(super) fn toggle_vehicle_family(&mut self, vf: chomp_vfs::vehicles::VehicleFamily) {
        if let Some(pos) = self.vehicle_families.iter().position(|&x| x == vf) {
            self.vehicle_families.remove(pos);
        } else {
            self.vehicle_families.push(vf);
        }
        self.refilter();
    }

    pub(super) fn toggle_character_group(&mut self, cg: chomp_vfs::characters::CharacterGroup) {
        if let Some(pos) = self.character_groups.iter().position(|&x| x == cg) {
            self.character_groups.remove(pos);
        } else {
            self.character_groups.push(cg);
        }
        if self.character_groups != [chomp_vfs::characters::CharacterGroup::Animals] {
            self.animal_classes.clear();
        }
        self.refilter();
    }

    pub(super) fn toggle_animal_class(&mut self, ac: chomp_vfs::characters::AnimalClass) {
        if let Some(pos) = self.animal_classes.iter().position(|&x| x == ac) {
            self.animal_classes.remove(pos);
        } else {
            self.animal_classes.push(ac);
        }
        self.refilter();
    }

    pub(super) fn toggle_family(&mut self, i: usize) {
        if self.active_families().contains(&i) {
            self.query = self.query_without(Word::Format, |v| self.family_of(v) == Some(i));
        } else if let Some(f) = self.lib.as_ref().and_then(|l| l.families.get(i)) {
            let word = slug(&tr_label(&f.name));
            self.add_filter_word(Word::Format, &word);
        }
        self.refilter();
    }

    pub(super) fn set_name_filter(&mut self, to: Option<NameFilter>) {
        self.query = self.query_without(Word::Name, |_| true);
        if let Some(n) = to {
            self.add_filter_word(Word::Name, n.word());
        }
        self.refilter();
    }

    fn clear_filters(&mut self) {
        self.clear_filter_words();
        self.vehicle_families.clear();
        self.character_groups.clear();
        self.animal_classes.clear();
        self.refilter();
    }

    // ---- type strip ----

    /// A type chip's frame: white when it is the filter, plain otherwise.
    fn kind_chip(&self, t: &Theme, on: bool) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(26.))
            .px(px(8.))
            .rounded(px(2.))
            .cursor_pointer()
            .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
            .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.bg_raised).text_color(t.text)))
    }

    /// The types the strip shows in `width` (the most common that fit, and
    /// the active ones) and how many types are left for the popover.
    fn strip_kinds(&self, width: f32) -> (Vec<AssetKind>, usize) {
        let active = self.active_kinds();
        let mut ranked: Vec<AssetKind> = KINDS.into_iter().filter(|&k| self.counts.kinds[k as usize] > 0).collect();
        ranked.sort_by_key(|&k| std::cmp::Reverse(self.counts.kinds[k as usize]));
        // A chip is its padding, dot and gaps, the label and the count wide.
        let chip = |k: AssetKind| 38. + k.label().chars().count() as f32 * 7.5 + short_count(self.counts.kinds[k as usize] as usize).chars().count() as f32 * 6.6;
        // The active ones are always there, and "All" takes its share.
        let mut fit = active.clone();
        let mut budget = width - 70. - active.iter().map(|&k| chip(k)).sum::<f32>();
        for k in ranked.iter().copied().filter(|k| !active.contains(k)) {
            if budget - chip(k) < 0. {
                break;
            }
            budget -= chip(k);
            fit.push(k);
        }
        let shown: Vec<AssetKind> = KINDS.into_iter().filter(|k| fit.contains(k) || active.contains(k)).collect();
        let more = ranked.iter().filter(|k| !shown.contains(k)).count();
        (shown, more)
    }

    /// One row of types, never scrolling, and the button to the rest.
    pub(super) fn filter_bar(&self, t: &Theme, l: Layout, cx: &mut Context<Self>) -> Div {
        let active = self.active_kinds();
        let extra = usize::from(self.name_filter().is_some()) + self.active_scopes().len();
        let formats = self.active_families().len();
        // The two buttons are about this wide; a badge adds to each.
        // In a narrow list the filters button keeps only its count, so the
        // chosen types still show beside "All".
        let compact = l.list < 720.;
        let (_, more) = self.strip_kinds(l.list);
        let button_w = if compact { 56. } else if more > 0 { 160. } else { 100. } + if extra > 0 { 24. } else { 0. };
        let format_w = 100. + if formats > 0 { 24. } else { 0. };
        let (strip, more) = self.strip_kinds((l.list - 24. - button_w - format_w - 12.).max(0.));
        let button_label: SharedString = match (compact, more > 0) {
            (true, true) => format!("+{more}").into(),
            (true, false) => SharedString::default(),
            (false, true) => trf("+{} types · filters", &[&more]).into(),
            (false, false) => tr("Filters").into(),
        };
        let open = self.filters_open;
        div()
            .relative()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(12.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.border)
            .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                if this.filters_open && !this.menu_area.get().contains(&e.position) {
                    this.filters_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .overflow_hidden()
                    .child({
                        // "All" clears the types; its count is every entry of every type.
                        let on = active.is_empty();
                        let total: u32 = self.counts.kinds.iter().sum();
                        self.kind_chip(t, on)
                            .id("kind-all")
                            .child(ui::display(t, tr("All"), 12.).font_weight(FontWeight::SEMIBOLD))
                            .child(ui::mono(t, short_count(total as usize)).text_size(px(11.)).text_color(if on { t.text_muted } else { t.text_faint }))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.query = this.query_without(Word::Type, |_| true);
                                this.vehicle_families.clear();
                                this.character_groups.clear();
                                this.animal_classes.clear();
                                this.refilter();
                                cx.notify();
                            }))
                    })
                    .children(strip.into_iter().map(|k| {
                        let on = active.contains(&k);
                        let n = self.counts.kinds[k as usize];
                        self.kind_chip(t, on)
                            .child(div().size(px(8.)).flex_none().rounded(px(1.)).bg(t.kind_color(k)))
                            .child(ui::display(t, k.label(), 12.).font_weight(FontWeight::SEMIBOLD))
                            .child(ui::mono(t, short_count(n as usize)).text_size(px(11.)).text_color(if on { t.text_muted } else { t.text_faint }))
                            .id(("kind", k as usize))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.toggle_kind(k);
                                cx.notify();
                            }))
                    })),
            )
            .child(self.format_menu(t, formats, cx))
            .child(
                div()
                    .id("filters-button")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(if open { t.text } else { t.border_strong })
                    .bg(if open { t.text } else { gpui::transparent_black() })
                    .text_color(if open { t.text_on_light } else { t.text })
                    .cursor_pointer()
                    .when(!open, |d| d.hover(|s| s.bg(t.bg_raised)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.filters_open = !this.filters_open;
                        this.format_menu_open = false;
                        this.thumb_menu_open = false;
                        this.view_options_open = false;
                        cx.notify();
                    }))
                    .child(ui::icon("icons/sliders-horizontal.svg", 14., if open { t.text_on_light } else { t.text }))
                    .children((!button_label.is_empty()).then(|| ui::display(t, button_label, 12.).font_weight(FontWeight::SEMIBOLD)))
                    .children((extra > 0).then(|| {
                        div()
                            .min_w(px(16.))
                            .h(px(16.))
                            .px(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(t.accent)
                            .text_color(t.text_on_light)
                            .text_size(px(11.))
                            .child(extra.to_string())
                    })),
            )
            .children(open.then(|| gpui::deferred(self.filters_popover(t, cx)).with_priority(1)))
    }

    /// A line of the popover: tick, optional type dot, name and count.
    fn filter_row(&self, t: &Theme, id: impl Into<ElementId>, on: bool, dot: Option<Hsla>, label: SharedString, n: u32) -> Stateful<Div> {
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .px(px(6.))
            .rounded(px(2.))
            .cursor_pointer()
            .text_size(px(12.))
            .hover(|s| s.bg(t.bg_raised))
            .child(checkbox(t, on))
            .children(dot.map(|c| div().size(px(8.)).flex_none().rounded(px(1.)).bg(c)))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(label))
            .child(ui::mono(t, short_count(n as usize)).text_size(px(11.)).text_color(t.text_faint))
    }

    /// Types, formats and name filters, in a popover under the strip.
    fn filters_popover(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let kinds = self.active_kinds();
        let names = self.name_filter();
        let lib = self.lib.as_ref();
        // The library's own order, so the boxes stay put while ticking them.
        let ranked: Vec<AssetKind> = lib
            .map(|l| l.kind_counts.iter().map(|&(k, _)| k).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .filter(|&k| self.counts.kinds[k as usize] > 0 || kinds.contains(&k))
            .collect();
        let rule = || div().h(px(1.)).w_full().bg(t.border);
        let label = |text: &str| ui::section(t, text);
        div()
            .id("filters-popover")
            .occlude()
            .absolute()
            .top(px(40.))
            .right(px(12.))
            .w(px(340.))
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(px(4.))
            .border_1()
            .border_color(t.border_strong)
            .bg(t.bg_surface)
            .shadow_lg()
            .child(self.menu_probe())
            .child(
                div().flex().flex_col().gap(px(6.)).child(label(tr("Type"))).child(div().flex().flex_wrap().gap(px(4.)).children(ranked.into_iter().map(|k| {
                    self.filter_row(t, ("filter-kind", k as usize), kinds.contains(&k), Some(t.kind_color(k)), k.label().into(), self.counts.kinds[k as usize])
                        .w(px(151.))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_kind(k);
                            cx.notify();
                        }))
                }))),
            )
            .child(rule())
            .child(div().flex().flex_col().gap(px(6.)).child(label(tr("Name"))).child(div().flex().gap(px(4.)).children(
                [(None, "All"), (Some(NameFilter::Known), "Known"), (Some(NameFilter::Hash), "Hash only")].into_iter().enumerate().map(|(i, (value, text))| {
                    let on = names == value;
                    div()
                        .id(("filter-name", i))
                        .flex()
                        .items_center()
                        .h(px(24.))
                        .px(px(8.))
                        .rounded(px(2.))
                        .cursor_pointer()
                        .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
                        .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                        .child(ui::display(t, tr(text), 11.).font_weight(FontWeight::SEMIBOLD))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_name_filter(value);
                            cx.notify();
                        }))
                }),
            )))
            .child(rule())
            .child(
                div()
                    .id("filter-world")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(26.))
                    .px(px(6.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .hover(|s| s.bg(t.bg_raised))
                    .child(checkbox(t, self.scope_on(browser_extras::Scope::World)))
                    .child(div().flex_1().min_w_0().child(tr("Only what appears in the world")))
                    // Unavailable until the maps are counted.
                    .children(self.world_pos.is_none().then(|| ui::mono(t, "…").text_size(px(11.)).text_color(t.text_faint)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_scope(browser_extras::Scope::World);
                        cx.notify();
                    })),
            )
    }

    /// Secondary subfilter bar for vehicle families (from catalog PSO names), shown when Vehicle is selected.
    pub(super) fn vehicle_subfilter_bar(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let active_kinds = self.active_kinds();
        let show = active_kinds == [AssetKind::Vehicle];
        if !show {
            return None;
        }
        let total_vehicles: u32 = self.counts.vehicle_families.iter().sum();
        if total_vehicles == 0 && self.vehicle_families.is_empty() {
            return None;
        }
        let chips: Vec<Stateful<Div>> = chomp_vfs::vehicles::VehicleFamily::ALL
            .into_iter()
            .filter(|&vf| self.counts.vehicle_families[vf.index()] > 0 || self.vehicle_families.contains(&vf))
            .map(|vf| {
                let on = self.vehicle_families.contains(&vf);
                let n = self.counts.vehicle_families[vf.index()];
                div()
                    .id(("veh-family", vf.index()))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .h(px(24.))
                    .px(px(8.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(if on { t.text } else { t.border })
                    .cursor_pointer()
                    .text_size(px(12.))
                    .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                    .child(tr(vf.label()))
                    .child(
                        ui::mono(t, short_count(n as usize))
                            .text_size(px(11.))
                            .text_color(if on { t.text_muted } else { t.text_faint }),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_vehicle_family(vf);
                        cx.notify();
                    }))
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .px(px(12.))
                .py(px(6.))
                .bg(t.bg_surface)
                .border_b_1()
                .border_color(t.border)
                .child(
                    ui::display(t, tr("Family"), 11.)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_faint)
                        .mr(px(4.)),
                )
                .children(chips)
                .child(
                    div()
                        .ml_auto()
                        .text_size(px(11.))
                        .text_color(t.text_faint)
                        .child(tr("Paint and wheels are in the inspector")),
                ),
        )
    }

    /// Secondary subfilter bar for character groups, shown when Character is selected.
    pub(super) fn character_subfilter_bar(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if self.active_kinds() != [AssetKind::Character] {
            return None;
        }
        let total: u32 = self.counts.character_groups.iter().sum();
        if total == 0 && self.character_groups.is_empty() {
            return None;
        }
        let chips: Vec<Stateful<Div>> = chomp_vfs::characters::CharacterGroup::ALL
            .into_iter()
            .filter(|&cg| self.counts.character_groups[cg.index()] > 0 || self.character_groups.contains(&cg))
            .map(|cg| {
                let on = self.character_groups.contains(&cg);
                let n = self.counts.character_groups[cg.index()];
                div()
                    .id(("char-group", cg.index()))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .h(px(24.))
                    .px(px(8.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(if on { t.text } else { t.border })
                    .cursor_pointer()
                    .text_size(px(12.))
                    .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                    .child(tr(cg.label()))
                    .child(
                        ui::mono(t, short_count(n as usize))
                            .text_size(px(11.))
                            .text_color(if on { t.text_muted } else { t.text_faint }),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_character_group(cg);
                        cx.notify();
                    }))
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .px(px(12.))
                .py(px(6.))
                .bg(t.bg_surface)
                .border_b_1()
                .border_color(t.border)
                .child(
                    ui::display(t, tr("Type"), 11.)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_faint)
                        .mr(px(4.)),
                )
                .children(chips)
                .child(
                    div()
                        .ml_auto()
                        .text_size(px(11.))
                        .text_color(t.text_faint)
                        .child(tr("Profiles and outfits are in the inspector")),
                ),
        )
    }

    /// Second-level subfilter bar for animal biological classes when only Animals is active.
    pub(super) fn animal_class_subfilter_bar(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if self.active_kinds() != [AssetKind::Character]
            || self.character_groups != [chomp_vfs::characters::CharacterGroup::Animals]
        {
            return None;
        }
        let chips: Vec<Stateful<Div>> = chomp_vfs::characters::AnimalClass::ALL
            .into_iter()
            .filter(|&ac| self.counts.animal_classes[ac.index()] > 0 || self.animal_classes.contains(&ac))
            .map(|ac| {
                let on = self.animal_classes.contains(&ac);
                let n = self.counts.animal_classes[ac.index()];
                div()
                    .id(("animal-class", ac.index()))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .h(px(24.))
                    .px(px(8.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(if on { t.text } else { t.border })
                    .cursor_pointer()
                    .text_size(px(12.))
                    .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                    .child(tr(ac.label()))
                    .child(
                        ui::mono(t, short_count(n as usize))
                            .text_size(px(11.))
                            .text_color(if on { t.text_muted } else { t.text_faint }),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_animal_class(ac);
                        cx.notify();
                    }))
            })
            .collect();
        if chips.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .px(px(12.))
                .py(px(6.))
                .bg(t.bg_surface)
                .border_b_1()
                .border_color(t.border)
                .child(
                    div()
                        .pl(px(10.))
                        .border_l_1()
                        .border_color(t.border_strong)
                        .mr(px(4.))
                        .child(
                            ui::display(t, tr("Class"), 11.)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text_faint),
                        ),
                )
                .children(chips),
        )
    }

    /// The filters in force, each to take off, and "Clear".
    pub(super) fn filter_tokens(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let lib = self.lib.as_ref()?;
        let mut tokens: Vec<(String, Token)> = Vec::new();
        tokens.extend(self.active_kinds().into_iter().map(|k| (format!("{}{}", Word::Type.prefix(), kind_word(k)), Token::Kind(k))));
        tokens.extend(self.vehicle_families.iter().copied().map(|vf| (format!("{}{}", tr("group:"), tr(vf.label()).to_lowercase()), Token::VehicleFamily(vf))));
        tokens.extend(self.character_groups.iter().copied().map(|cg| (format!("{}{}", tr("group:"), tr(cg.label()).to_lowercase()), Token::CharacterGroup(cg))));
        tokens.extend(self.animal_classes.iter().copied().map(|ac| (format!("{}{}", tr("class:"), tr(ac.label()).to_lowercase()), Token::AnimalClass(ac))));
        tokens.extend(self.active_families().into_iter().map(|i| (format!("{}{}", Word::Format.prefix(), slug(&tr_label(&lib.families[i].name))), Token::Family(i))));
        tokens.extend(self.name_filter().map(|n| (format!("{}{}", Word::Name.prefix(), n.word()), Token::Name)));
        tokens.extend(self.active_scopes().into_iter().map(|s| (format!("{}{}", Word::In.prefix(), browser_extras::scope_word(s)), Token::Scope(s))));
        let any = !tokens.is_empty();
        let has_text = self.has_free_text();
        if !any && !has_text {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .px(px(12.))
                .py(px(6.))
                .border_b_1()
                .border_color(t.border)
                .children(tokens.into_iter().enumerate().map(|(i, (label, token))| {
                    div()
                        .id(("token", i))
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .h(px(22.))
                        .pl(px(8.))
                        .pr(px(4.))
                        .rounded(px(11.))
                        .bg(t.bg_overlay)
                        .text_color(t.mint)
                        .child(ui::mono(t, label).text_size(px(11.)))
                        .child(
                            div()
                                .id(("token-x", i))
                                .size(px(16.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .child(ui::icon("icons/x.svg", 12., t.text_muted))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    match token {
                                        Token::Kind(k) => this.toggle_kind(k),
                                        Token::Family(f) => this.toggle_family(f),
                                        Token::VehicleFamily(vf) => this.toggle_vehicle_family(vf),
                                        Token::CharacterGroup(cg) => this.toggle_character_group(cg),
                                        Token::AnimalClass(ac) => this.toggle_animal_class(ac),
                                        Token::Name => this.set_name_filter(None),
                                        Token::Scope(s) => this.toggle_scope(s),
                                    }
                                    cx.notify();
                                })),
                        )
                }))
                .children(any.then(|| {
                    div()
                        .id("tokens-clear")
                        .ml(px(4.))
                        .cursor_pointer()
                        .text_color(t.text_muted)
                        .hover(|s| s.text_color(t.text))
                        .child(ui::display(t, tr("Clear"), 11.).font_weight(FontWeight::SEMIBOLD))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.clear_filters();
                            cx.notify();
                        }))
                }))
                .children(has_text.then(|| self.search_in_toggle(t, cx))),
        )
    }

    /// "Format ▾": the file formats (BVH, Bink, PSO…) of the chosen types,
    /// most common first, each to tick; several show any of them.
    fn format_menu(&self, t: &Theme, chosen: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = self.format_menu_open;
        let mut dropdown = div()
            .id("format-menu")
            .relative()
            .flex_none()
            .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                if this.format_menu_open && !this.menu_area.get().contains(&e.position) {
                    this.format_menu_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("format-trigger")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(if open { t.text } else { t.border_strong })
                    .bg(if open { t.text } else { gpui::transparent_black() })
                    .text_color(if open { t.text_on_light } else { t.text })
                    .cursor_pointer()
                    .when(!open, |d| d.hover(|s| s.bg(t.bg_raised)))
                    .child(ui::display(t, tr("Format"), 12.).font_weight(FontWeight::SEMIBOLD))
                    .children((chosen > 0).then(|| {
                        div().min_w(px(16.)).h(px(16.)).px(px(4.)).flex().items_center().justify_center().rounded(px(8.)).bg(t.accent).text_color(t.text_on_light).text_size(px(11.)).child(chosen.to_string())
                    }))
                    .child(ui::icon("icons/chevron-down.svg", 12., if open { t.text_on_light } else { t.text_muted }))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.format_menu_open = !this.format_menu_open;
                        this.filters_open = false;
                        this.thumb_menu_open = false;
                        this.view_options_open = false;
                        cx.notify();
                    })),
            );
        if open {
            let kinds = self.active_kinds();
            let families = self.active_families();
            // Formats of the chosen types; the ones with nothing to show wait out of the way.
            let mut fams: Vec<(usize, &crate::data::Family, u32)> = self
                .lib
                .as_ref()
                .map(|l| {
                    l.families
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| kinds.is_empty() || kinds.contains(&f.kind))
                        .map(|(i, f)| (i, f, self.counts.families.get(i).copied().unwrap_or(0)))
                        .filter(|&(i, _, n)| n > 0 || families.contains(&i))
                        .collect()
                })
                .unwrap_or_default();
            fams.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.count.cmp(&a.1.count)));
            let menu = self.menu_panel(t, "format-list", 300.).child(
                div().id("format-rows").max_h(px(360.)).overflow_y_scroll().flex().flex_col().gap(px(1.)).children(fams.into_iter().map(|(i, f, n)| {
                    self.filter_row(t, ("filter-format", i), families.contains(&i), Some(t.kind_color(f.kind)), tr_label(&f.name).into(), n).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_family(i);
                        cx.notify();
                    }))
                })),
            );
            dropdown = dropdown.child(gpui::deferred(menu).with_priority(1));
        }
        dropdown
    }

    // ---- thumbnail size, sorting, list/grid ----

    /// An outlined menu button.
    fn menu_button(&self, t: &Theme, id: &'static str, label: impl Into<SharedString>, open: bool) -> Stateful<Div> {
        div()
            .id(id)
            .h(px(26.))
            .px(px(8.))
            .rounded(px(2.))
            .border_1()
            .border_color(t.border)
            .flex()
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .text_size(px(12.))
            .text_color(if open { t.text } else { t.text_muted })
            .hover(|d| d.text_color(t.text))
            .child(label.into())
            .child(ui::icon("icons/chevron-down.svg", 12., t.text_muted))
    }

    /// A line of a dropdown: white when it is the chosen one.
    fn menu_row(&self, t: &Theme, id: (&'static str, usize), label: String, selected: bool) -> Stateful<Div> {
        div()
            .id(id)
            .flex()
            .items_center()
            .h(px(28.))
            .px(px(8.))
            .rounded(px(2.))
            .cursor_pointer()
            .text_size(px(12.))
            .when(selected, |d| d.bg(t.text).text_color(t.text_on_light))
            .when(!selected, |d| d.text_color(t.text).hover(|s| s.bg(t.bg_raised)))
            .child(label)
    }

    fn menu_panel(&self, t: &Theme, id: &'static str, w: f32) -> Stateful<Div> {
        div()
            .id(id)
            .occlude()
            .absolute()
            .top(px(30.))
            .right_0()
            .w(px(w))
            .p(px(4.))
            .rounded(px(4.))
            .border_1()
            .border_color(t.border_strong)
            .bg(t.bg_surface)
            .shadow_lg()
            .child(self.menu_probe())
    }

    /// "Thumbnail: Medium ▾", for the views that have pictures.
    fn thumb_menu(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected = if self.grid { self.grid_size } else { self.list_size };
        let mut dropdown = div()
            .id("thumb-menu")
            .relative()
            .flex_none()
            .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                if this.thumb_menu_open && !this.menu_area.get().contains(&e.position) {
                    this.thumb_menu_open = false;
                    cx.notify();
                }
            }))
            .child(self.menu_button(t, "thumb-trigger", trf("Thumbnail: {}", &[&tr(THUMB_SIZES[selected].0)]), self.thumb_menu_open).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.thumb_menu_open = !this.thumb_menu_open;
                this.view_options_open = false;
                this.filters_open = false;
                cx.notify();
            })));
        if self.thumb_menu_open {
            let menu = self.menu_panel(t, "thumb-list", 150.).children(THUMB_SIZES.iter().enumerate().map(|(index, &(label, ..))| {
                self.menu_row(t, ("thumbnail-size", index), tr(label).to_owned(), index == selected).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    if this.grid {
                        this.grid_size = index;
                        this.cols = this.grid_cols(this.layout(window));
                    } else {
                        this.list_size = index;
                    }
                    this.thumb_menu_open = false;
                    let row = this.selected.unwrap_or(0) / if this.grid { this.cols.max(1) } else { 1 };
                    this.list.scroll_to_item(row, ScrollStrategy::Top);
                    cx.notify();
                }))
            }));
            dropdown = dropdown.child(gpui::deferred(menu).with_priority(1));
        }
        dropdown
    }

    /// "Sort ▾", where the headers do not already do it.
    fn sort_menu(&self, t: &Theme, l: Layout, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        // The list's headers sort too; only the menu restores the archive order.
        if !self.grid && l.col_size && self.sort_by == SortBy::Archive {
            return None;
        }
        let mut dropdown = div()
            .id("view-options")
            .relative()
            .flex_none()
            .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                if this.view_options_open && !this.menu_area.get().contains(&e.position) {
                    this.view_options_open = false;
                    cx.notify();
                }
            }))
            .child(self.menu_button(t, "view-options-trigger", tr("Sort"), self.view_options_open).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.view_options_open = !this.view_options_open;
                this.thumb_menu_open = false;
                this.filters_open = false;
                cx.notify();
            })));
        if self.view_options_open {
            let menu = self.menu_panel(t, "view-options-menu", 176.).children(
                [(SortBy::Archive, "Archive order"), (SortBy::Name, "Name"), (SortBy::Size, "Size")]
                    .into_iter()
                    .enumerate()
                    .filter(|(_, (order, _))| match order {
                        SortBy::Archive => true,
                        SortBy::Name => self.grid,
                        SortBy::Size => self.grid || !l.col_size,
                    })
                    .map(|(index, (order, label))| {
                        let active = self.sort_by == order;
                        let label = if active && order != SortBy::Archive {
                            format!("{} {}", tr(label), if self.sort_descending { "↓" } else { "↑" })
                        } else {
                            tr(label).to_owned()
                        };
                        self.menu_row(t, ("sort-results", index), label, active).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.view_options_open = false;
                            this.apply_sort(order, cx);
                        }))
                    }),
            );
            dropdown = dropdown.child(gpui::deferred(menu).with_priority(1));
        }
        Some(dropdown)
    }

    /// The header's view controls: sorting, thumbnail size, list or grid.
    pub(super) fn view_controls(&self, t: &Theme, l: Layout, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .children(self.sort_menu(t, l, cx))
            .children(self.has_thumbnails().then(|| self.thumb_menu(t, cx)))
            .child(self.view_switch(t, cx))
    }

    /// List / grid, two icon buttons.
    fn view_switch(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        div().flex().flex_none().h(px(26.)).rounded(px(2.)).overflow_hidden().border_1().border_color(t.border).children([("icons/list.svg", "List"), ("icons/layout-grid.svg", "Grid")].into_iter().enumerate().map(|(i, (icon, label))| {
            let on = (i == 1) == self.grid;
            div()
                .id(label)
                .w(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(on, |d| d.bg(t.text))
                .when(!on, |d| d.hover(|s| s.bg(t.bg_raised)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if this.grid != (i == 1) {
                        this.grid = i == 1;
                        if let Some(ix) = this.selected {
                            let row = if this.grid { ix / this.cols.max(1) } else { ix };
                            this.list.scroll_to_item(row, ScrollStrategy::Top);
                        }
                        cx.notify();
                    }
                }))
                .child(ui::icon(icon, 14., if on { t.text_on_light } else { t.text_muted }))
        }))
    }

    // ---- ticking entries ----

    pub(super) fn is_ticking(&self) -> bool {
        !self.checked.is_empty()
    }

    /// A click on result `ix`: Ctrl ticks it (the first time with the open
    /// entry too), Shift ticks the run from the anchor, a plain click opens it.
    pub(super) fn click_result(&mut self, ix: usize, e: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.list_focus, cx);
        if ix >= self.hits.len() {
            return;
        }
        let m = e.modifiers();
        if m.control || m.platform {
            self.tick(ix, cx);
        } else if m.shift {
            let from = self.check_anchor.or(self.selected).unwrap_or(ix).min(self.hits.len() - 1);
            let (a, b) = if from < ix { (from, ix) } else { (ix, from) };
            self.checked = self.hits[a..=b].iter().copied().collect();
            cx.notify();
        } else {
            self.check_anchor = Some(ix);
            let before = self.current_id();
            self.select(ix, cx);
            self.record_history(before);
        }
    }

    /// Ticks or unticks result `ix`. Starting from nothing ticked, the open
    /// entry is ticked along with it.
    pub(super) fn tick(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(&id) = self.hits.get(ix) else { return };
        if !self.checked.remove(&id) {
            if !self.is_ticking() && let Some(open) = self.current_id() {
                self.checked.insert(open);
            }
            self.checked.insert(id);
        }
        self.check_anchor = Some(ix);
        cx.notify();
    }

    /// Ticks every result, or unticks them when all are ticked.
    fn tick_all(&mut self, cx: &mut Context<Self>) {
        if self.hits.iter().all(|h| self.checked.contains(h)) {
            for h in &self.hits {
                self.checked.remove(h);
            }
        } else {
            self.checked.extend(self.hits.iter().copied());
        }
        cx.notify();
    }

    /// A result's tick box, laid over the corner of its picture: shown on
    /// hover of the `group`, and always while anything is ticked.
    pub(super) fn tick_box(&self, t: &Theme, ix: usize, group: SharedString, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = self.hits.get(ix).is_some_and(|h| self.checked.contains(h));
        let shown = on || self.is_ticking();
        div()
            .id(("tick", ix))
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .p(px(2.))
            .cursor_pointer()
            .opacity(if shown { 1. } else { 0. })
            .group_hover(group, |s| s.opacity(1.))
            .child(checkbox(t, on))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.tick(ix, cx);
            }))
    }

    /// The list header's tick box: all the results at once.
    pub(super) fn tick_all_box(&self, t: &Theme, width: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let all = !self.hits.is_empty() && self.hits.iter().all(|h| self.checked.contains(h));
        div()
            .id("tick-all")
            .w(px(width))
            .flex_none()
            .flex()
            .items_center()
            .cursor_pointer()
            .children(self.is_ticking().then(|| checkbox(t, all)))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.tick_all(cx)))
    }

    /// The bar under the results while entries are ticked.
    pub(super) fn batch_bar(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if !self.is_ticking() {
            return None;
        }
        let running = self.batch_job.as_ref();
        let mut bar = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .h(px(44.))
            .px(px(12.))
            .border_t_1()
            .border_color(t.border)
            .bg(t.bg_surface)
            .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                if this.batch_menu_open && !this.menu_area.get().contains(&e.position) {
                    this.batch_menu_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(6.))
                    .child(ui::display(t, group(self.checked.len()), 14.))
                    .child(ui::display(t, format!("· {}", group(self.hits.len())), 14.).text_color(t.text_faint))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(tr("selected"))),
            )
            .child(ui::spacer())
            .child(
                div()
                    .id("batch-clear")
                    .px(px(8.))
                    .cursor_pointer()
                    .text_color(t.text_muted)
                    .hover(|s| s.text_color(t.text))
                    .child(ui::display(t, tr("Clear"), 12.).font_weight(FontWeight::SEMIBOLD))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.checked.clear();
                        this.batch_menu_open = false;
                        cx.notify();
                    })),
            );
        bar = match running {
            Some(job) => bar.child(
                ui::button(t, "batch-cancel", &trf("Cancel export · {}%", &[&job.percent()]), Variant::Secondary)
                    .h(px(28.))
                    .px(px(12.))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.cancel_batch())),
            ),
            None => bar.child(
                div()
                    .id("batch-export")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .px(px(12.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .hover(|s| s.bg(t.bg_raised))
                    .child(ui::icon("icons/download.svg", 14., t.text))
                    .child(ui::display(t, tr("Export selection"), 12.).font_weight(FontWeight::SEMIBOLD))
                    .child(ui::icon("icons/chevron-down.svg", 12., t.text_muted))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.batch_menu_open = !this.batch_menu_open;
                        cx.notify();
                    })),
            ),
        };
        if self.batch_menu_open && running.is_none() {
            let row = |id: &'static str, label: &'static str| {
                div().id(id).flex().items_center().h(px(32.)).px(px(10.)).rounded(px(2.)).cursor_pointer().text_size(px(13.)).hover(|s| s.bg(t.bg_raised)).child(tr(label))
            };
            let menu = div()
                .id("batch-menu")
                .occlude()
                .absolute()
                .right(px(12.))
                .bottom(px(48.))
                .w(px(260.))
                .p(px(4.))
                .rounded(px(4.))
                .border_1()
                .border_color(t.border_strong)
                .bg(t.bg_surface)
                .shadow_lg()
                .child(self.menu_probe())
                .child(row("batch-default", "Default format of each type").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.batch_menu_open = false;
                    this.export_selection(false, cx);
                })))
                .child(row("batch-original", "Original bytes").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.batch_menu_open = false;
                    this.export_selection(true, cx);
                })))
                .child(
                    div()
                        .id("batch-structure")
                        .mx(px(4.))
                        .mt(px(4.))
                        .px(px(6.))
                        .py(px(6.))
                        .border_t_1()
                        .border_color(t.border)
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .cursor_pointer()
                        .child(div().mt(px(2.)).child(checkbox(t, self.keep_structure)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .child(tr("Keep folder structure"))
                                .child(div().text_size(px(11.)).text_color(t.text_faint).child(tr("archive/folder/file, as in the game. Without it, everything goes in one folder."))),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.keep_structure = !this.keep_structure;
                            cx.notify();
                        })),
                )
                .child(div().px(px(10.)).py(px(6.)).text_size(px(11.)).text_color(t.text_faint).child(tr("Runs in the background; progress shows here.")));
            bar = bar.child(gpui::deferred(menu).with_priority(1));
        }
        Some(bar)
    }

    /// Writes the ticked entries into a folder of their own: decoded, with
    /// the extension of their format, or as stored in the archive.
    fn export_selection(&mut self, original: bool, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        if self.batch_job.is_some() || self.checked.is_empty() {
            return;
        }
        let items: Vec<Asset> = self.checked.iter().filter_map(|&id| lib.assets.get(id as usize).cloned()).collect();
        let names = output_names(&items, self.keep_structure, original);
        let files: Vec<PathBuf> = items.iter().map(|a| lib.file_path(a)).collect();
        let batch = batch_ui::Batch {
            total: items.len(),
            summary: "{} of {} files saved · {}",
            item: Box::new(move |i| {
                let a = &items[i];
                // A put-together entry has no bytes in any archive.
                if a.kind.is_assembly() {
                    return Err(tr("an assembly has no bytes of its own; export it from the detail panel").to_string());
                }
                let bytes = if original {
                    chomp_vfs::read_stored(&files[i], a.offset, a.stored).map_err(|e| tr_error(&e.to_string()))?
                } else {
                    a.read(&files[i]).map_err(|e| tr_error(&e.0))?
                };
                Ok((names[i].clone(), bytes))
            }),
        };
        let root = self.extract_dir.clone();
        self.export_batch_to(root, "selection".into(), batch, cx);
    }
}

/// A file name that Windows takes: no reserved characters, no dot or space at the end.
fn safe_part(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() || "<>:\"|?*\\".contains(c) { '_' } else { c }).collect();
    let s = s.trim_end_matches(['.', ' ']);
    if s.is_empty() { "_".into() } else { s.to_string() }
}

/// Where each entry goes under the export folder: under its archive path
/// with `keep`, else in the folder itself. Entries that would land on the
/// same name get a number after it.
fn output_names(items: &[Asset], keep: bool, original: bool) -> Vec<String> {
    let mut used = std::collections::HashSet::new();
    items
        .iter()
        .map(|a| {
            let ext = chomp_vfs::extension(&a.format);
            let base = a.name.rsplit('/').next().unwrap_or(&a.name);
            // As stored there is no conversion; names that carry their own extension keep it.
            let file = safe_part(&if original || base.contains('.') || ext.is_empty() { base.to_string() } else { format!("{base}.{ext}") });
            let folders: Vec<String> = if keep {
                a.dir.split('/').chain(a.name.split('/').take(a.name.matches('/').count())).map(safe_part).collect()
            } else {
                Vec::new()
            };
            let path = |file: &str| folders.iter().map(String::as_str).chain([file]).collect::<Vec<_>>().join("/");
            let mut out = path(&file);
            let (stem, dot) = match file.rfind('.').filter(|&i| i > 0) {
                Some(i) => file.split_at(i),
                None => (file.as_str(), ""),
            };
            let mut n = 1;
            while !used.insert(out.to_lowercase()) {
                n += 1;
                out = path(&format!("{stem}_{n}{dot}"));
            }
            out
        })
        .collect()
}
