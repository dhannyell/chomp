//! What the Browser adds around the results: how often an entry stands in
//! the world (the column, the filter and "See in world"), favorites, the
//! history of opened entries with its breadcrumb, the Data tab, and the
//! volume, speed and loop of the players.

use super::*;
use batch_ui::write_file as write;
use gpui::Hsla;

// ---- filter words ----

/// What `in:` narrows the results to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Scope {
    World,
    Favorites,
}

/// The scope a word after `in:` names, in either language.
pub(super) fn scope_of_word(v: &str) -> Option<Scope> {
    match v {
        "world" | "mundo" => Some(Scope::World),
        "favorites" | "favoritos" => Some(Scope::Favorites),
        _ => None,
    }
}

/// The word a scope goes by in the query.
pub(super) fn scope_word(s: Scope) -> &'static str {
    match s {
        Scope::World => tr("world"),
        Scope::Favorites => tr("favorites"),
    }
}

// ---- the players' controls ----

/// How the players sound and run, kept from one entry to the next.
#[derive(Clone, Copy)]
pub(super) struct Media {
    audio_volume: u8,
    audio_muted: bool,
    audio_loop: bool,
    audio_speed: f32,
    video_volume: u8,
    video_muted: bool,
    video_speed: f32,
}

/// Speeds the sound and the video offer.
const AUDIO_SPEEDS: [f32; 3] = [0.5, 1., 1.5];
const VIDEO_SPEEDS: [f32; 3] = [0.5, 1., 2.];

/// A volume setting (0 to 100) as the gain it plays at.
fn gain(volume: u8, muted: bool) -> f32 {
    if muted { 0. } else { f32::from(volume.min(100)) / 100. }
}

/// "0.5×", "1×", "1.5×".
fn speed_label(v: f32) -> String {
    let s = if v.fract() == 0. { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{}×", if i18n::lang() == i18n::Lang::Pt { s.replace('.', ",") } else { s })
}

impl Media {
    pub(super) fn load() -> Self {
        Self {
            audio_volume: settings::u8_opt("audio_volume", 80, 100),
            audio_muted: false,
            audio_loop: false,
            audio_speed: 1.,
            video_volume: settings::u8_opt("video_volume", 80, 100),
            video_muted: false,
            video_speed: 1.,
        }
    }

    /// Remembers the volumes for the next run.
    pub(super) fn save(&self) {
        let _ = settings::set_u8_opt("audio_volume", self.audio_volume);
        let _ = settings::set_u8_opt("video_volume", self.video_volume);
    }

    pub(super) fn apply_voice(&self, v: &Voice) {
        v.set_gain(gain(self.audio_volume, self.audio_muted));
        v.set_speed(self.audio_speed);
        v.set_loop(self.audio_loop);
    }

    fn apply_player(&self, p: &Player) {
        p.set_gain(gain(self.video_volume, self.video_muted));
        p.set_speed(self.video_speed);
    }

    pub(super) fn start_player(&self, s: Source) -> Player {
        let p = Player::start(s);
        self.apply_player(&p);
        p
    }
}

/// A query split into its filter words, its free text and the words
/// searched inside the entries (after `text:`).
fn split_query(q: &str) -> (Vec<&str>, Vec<&str>, Vec<&str>) {
    let (mut filters, mut free, mut inside) = (Vec::new(), Vec::new(), Vec::new());
    let mut in_text = false;
    for w in q.split_whitespace() {
        let lower = w.to_lowercase();
        if in_text {
            inside.push(w);
        } else if let Some(v) = Word::Text.value(&lower) {
            in_text = true;
            // The value keeps its case: it follows the prefix.
            if !v.is_empty() {
                inside.push(&w[w.len() - v.len()..]);
            }
        } else if [Word::Type, Word::Format, Word::Name, Word::In].iter().any(|k| k.value(&lower).is_some()) {
            filters.push(w);
        } else {
            free.push(w);
        }
    }
    (filters, free, inside)
}

/// The query with its free text searched in the names (`content` false) or
/// inside the entries, where `text:` keeps it after the filter words.
fn search_in(q: &str, content: bool) -> String {
    let (filters, free, inside) = split_query(q);
    let words: Vec<&str> = free.into_iter().chain(inside).collect();
    if words.is_empty() {
        return q.to_string();
    }
    let mut out: Vec<String> = filters.iter().map(|w| w.to_string()).collect();
    if content {
        out.push(format!("{}{}", Word::Text.prefix(), words[0]));
        out.extend(words[1..].iter().map(|w| w.to_string()));
    } else {
        out.extend(words.iter().map(|w| w.to_string()));
    }
    out.join(" ")
}

/// The nodes from the root down to `n`: its ancestors are the nearest
/// earlier nodes of each lesser depth (ids are depth-first).
fn tree_path(depths: &[u32], n: usize) -> Vec<usize> {
    let mut path = vec![n];
    let mut depth = depths[n];
    for k in (0..n).rev() {
        if depth == 0 {
            break;
        }
        if depths[k] < depth {
            path.push(k);
            depth = depths[k];
        }
    }
    path.reverse();
    path
}

/// `at` after stepping `by` in a history of `len`, given whether the open
/// entry is the one at `at`. None when there is nowhere to go; the second
/// is whether `at` itself is the target (the open entry had wandered off it).
fn history_step(len: usize, at: usize, on_it: bool, by: isize) -> Option<(usize, bool)> {
    if len == 0 {
        return None;
    }
    let at = at.min(len - 1);
    if by < 0 {
        if !on_it {
            Some((at, true))
        } else {
            at.checked_sub(1).map(|a| (a, false))
        }
    } else if at + 1 < len {
        Some((at + 1, false))
    } else {
        None
    }
}

/// `v` as a clock, to the tenth of a second.
fn tenths(secs: f64) -> String {
    let t = (secs.max(0.) * 10.).round() as u64;
    format!("{}:{:02}.{}", t / 600, t / 10 % 60, t % 10)
}

impl Chomp {
    // ---- the world ----

    /// Counts the placements of each model in the world's maps, off the UI
    /// thread (cached after the first time).
    pub(super) fn start_world_pos(&mut self, job: chomp_vfs::worldpos::Job, cx: &mut Context<Self>) {
        let lib = self.lib.clone();
        self.world_pos_busy = true;
        cx.spawn(async move |this, cx| {
            let t = Instant::now();
            let counts = cx.background_executor().spawn(async move { job.run() }).await;
            this.update(cx, |this, cx| {
                if this.lib.as_ref().map(Arc::as_ptr) != lib.as_ref().map(Arc::as_ptr) {
                    return;
                }
                this.world_pos_busy = false;
                let n = counts.placed();
                this.world_pos = Some(Arc::new(counts));
                this.say(trf("World positions: {} models · {} s", &[&group(n), &dec(t.elapsed().as_secs_f64(), 1)]), cx);
                // An `in:world` typed meanwhile can now run.
                if this.scope_on(Scope::World) {
                    this.refilter();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The list's "World" cell: how many placements, pink when there are some.
    pub(super) fn world_cell(&self, t: &Theme, id: u32, sel: bool) -> Div {
        let (text, color): (SharedString, Hsla) = match &self.world_pos {
            None => ("…".into(), t.text_faint),
            Some(w) => match w.count(id) {
                0 => ("—".into(), if sel { t.text_faint } else { t.border_strong }),
                n => (group(n as usize).into(), if sel { t.text_on_light } else { t.route }),
            },
        };
        ui::mono(t, text).w(px(56.)).flex_none().flex().justify_end().text_size(px(11.)).text_color(color)
    }

    /// "N positions in the world" with the way there, under the viewer.
    pub(super) fn world_card(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if self.detail_tab != 0 {
            return None;
        }
        let id = self.current_id()?;
        let w = self.world_pos.as_ref()?;
        let (n, at) = (w.count(id), w.first(id)?);
        if n == 0 {
            return None;
        }
        let title: SharedString = if n == 1 { tr("1 position in the world").into() } else { trf("{} positions in the world", &[&group(n as usize)]).into() };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(10.))
                .mx(px(16.))
                .mb(px(8.))
                .p(px(10.))
                .rounded(px(4.))
                .border_1()
                .border_color(t.border)
                .bg(t.bg_app)
                .child(
                    div()
                        .size(px(36.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(2.))
                        .bg(t.route.opacity(0.16))
                        .child(ui::icon("icons/map-pin.svg", 18., t.route)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(ui::display(t, title, 14.).overflow_hidden().whitespace_nowrap().text_ellipsis())
                        .child(
                            ui::mono(t, trf("first at X {} Y {} Z {}", &[&dec(at[0] as f64, 0), &dec(at[1] as f64, 0), &dec(at[2] as f64, 0)]))
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        ),
                )
                .child(
                    ui::button(t, "see-in-world", tr("See in world"), Variant::Secondary)
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(ui::key_dim(t, "G"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.see_in_world(cx);
                        })),
                ),
        )
    }

    /// Opens the World at the open entry's first placement. False when it has none.
    pub(super) fn see_in_world(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.current_id().and_then(|id| self.world_pos.as_ref()?.first(id)) else { return false };
        self.open_world_at(at, cx);
        true
    }

    /// The chip that returns to the World, when the Browser came from there.
    pub(super) fn back_to_world_chip(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        (self.came_from_world && self.world.is_some()).then(|| {
            div()
                .id("back-to-world")
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .h(px(26.))
                .px(px(10.))
                .rounded(px(13.))
                .border_1()
                .border_color(t.route.opacity(0.5))
                .bg(t.route.opacity(0.15))
                .text_color(t.route)
                .cursor_pointer()
                .hover(|s| s.bg(t.route.opacity(0.25)))
                .child(ui::icon("icons/map-pin.svg", 12., t.route))
                .child(ui::display(t, tr("Back to the world"), 12.).font_weight(FontWeight::SEMIBOLD))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.came_from_world = false;
                    this.screen = Screen::World;
                    if let Some(w) = &this.world {
                        window.focus(&w.focus, cx);
                    }
                    cx.notify();
                }))
        })
    }

    // ---- names or contents ----

    /// Whether the query has text to look for, in the names or inside.
    pub(super) fn has_free_text(&self) -> bool {
        let (_, free, inside) = split_query(&self.query);
        !free.is_empty() || !inside.is_empty()
    }

    fn searches_content(&self) -> bool {
        self.query.split_whitespace().any(|w| Word::Text.value(&w.to_lowercase()).is_some())
    }

    /// "Search in: Name · Content", for the text typed.
    pub(super) fn search_in_toggle(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let content = self.searches_content();
        // The contents can be searched once read.
        let ready = self.text.is_some();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .ml_auto()
            .child(div().text_size(px(11.)).text_color(t.text_faint).child(tr("Search in")))
            .child(div().flex().h(px(22.)).rounded(px(2.)).overflow_hidden().border_1().border_color(t.border).children([(false, "Name"), (true, "Content")].into_iter().map(|(inside, label)| {
                let on = content == inside;
                let usable = !inside || ready || on;
                div()
                    .id(("search-in", usize::from(inside)))
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(!on && usable, |d| d.cursor_pointer().text_color(t.text_muted).hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                    .when(!on && !usable, |d| d.text_color(t.text_faint))
                    .child(ui::display(t, if inside && !ready && !on { format!("{} …", tr(label)) } else { tr(label).to_string() }, 11.).font_weight(FontWeight::SEMIBOLD))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if usable && content != inside {
                            this.query = search_in(&this.query, inside);
                            this.refilter();
                            cx.notify();
                        }
                    }))
            })))
    }

    // ---- `in:` words ----

    pub(super) fn scope_on(&self, scope: Scope) -> bool {
        self.query.split_whitespace().any(|w| Word::In.value(&w.to_lowercase()).and_then(scope_of_word) == Some(scope))
    }

    /// The scopes the query names, once each, in the order they were typed.
    pub(super) fn active_scopes(&self) -> Vec<Scope> {
        let mut out = Vec::new();
        for s in self.query.split_whitespace().filter_map(|w| Word::In.value(&w.to_lowercase()).and_then(scope_of_word)) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }

    pub(super) fn toggle_scope(&mut self, scope: Scope) {
        if self.scope_on(scope) {
            self.query = self.query_without(Word::In, |v| scope_of_word(v) == Some(scope));
        } else {
            self.add_filter_word(Word::In, scope_word(scope));
        }
        self.refilter();
    }

    // ---- favorites ----

    /// An entry's stable key: where it is and what it is called (the hash when it has no name).
    fn fav_key(a: &Asset) -> String {
        format!("{}\t{}", a.dir, a.name)
    }

    /// Finds the library's entries for the favorites saved.
    pub(super) fn load_favorites(&mut self) {
        let keys: HashSet<&str> = self.favorites.iter().map(String::as_str).collect();
        let names: HashSet<&str> = self.favorites.iter().filter_map(|k| k.split_once('\t').map(|(_, n)| n)).collect();
        let ids = self
            .assets()
            .iter()
            .enumerate()
            .filter(|(_, a)| names.contains(a.name.as_ref()) && keys.contains(Self::fav_key(a).as_str()))
            .map(|(i, _)| i as u32)
            .collect();
        self.fav_ids = ids;
    }

    pub(super) fn toggle_favorite(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(key) = self.assets().get(id as usize).map(Self::fav_key) else { return };
        if self.fav_ids.remove(&id) {
            self.favorites.retain(|k| *k != key);
        } else {
            self.fav_ids.insert(id);
            if !self.favorites.contains(&key) {
                self.favorites.push(key);
            }
        }
        let _ = settings::set_favorites(&self.favorites);
        cx.notify();
    }

    /// The inspector header's star.
    pub(super) fn star_button(&self, t: &Theme, id: u32, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = self.fav_ids.contains(&id);
        div()
            .id("favorite")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(px(24.))
            .h(px(24.))
            .rounded(px(2.))
            .cursor_pointer()
            .hover(|s| s.bg(t.bg_raised))
            .child(ui::icon(if on { "icons/star-fill.svg" } else { "icons/star.svg" }, 15., if on { t.gold } else { t.text_faint }))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_favorite(id, cx)))
    }

    /// The tree's "Favorites" row, under "All archives".
    pub(super) fn favorites_node(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = self.scope_on(Scope::Favorites);
        div()
            .id("tree-favorites")
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .mx(px(6.))
            .px(px(6.))
            .rounded(px(2.))
            .cursor_pointer()
            .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
            .when(!on, |d| d.hover(|s| s.bg(t.bg_raised)))
            .child(ui::icon(if on { "icons/star-fill.svg" } else { "icons/star.svg" }, 16., if on { t.text_on_light } else { t.gold }))
            .child(div().flex_1().child(tr("Favorites")))
            .child(ui::mono(t, group(self.fav_ids.len())).text_size(px(11.)).mr(px(4.)).text_color(if on { t.text_on_light } else { t.text_faint }))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.toggle_scope(Scope::Favorites);
                cx.notify();
            }))
    }

    // ---- history and breadcrumb ----

    /// Notes that entry `now` was opened by the user, `before` being what was open.
    pub(super) fn record_history(&mut self, before: Option<u32>) {
        let Some(now) = self.current_id() else { return };
        if self.history.is_empty() {
            self.history.extend(before);
            self.history_at = self.history.len().saturating_sub(1);
        }
        if self.history.get(self.history_at) == Some(&now) {
            return;
        }
        // Opening from the middle drops what was ahead.
        self.history.truncate((self.history_at + 1).min(self.history.len()));
        self.history.push(now);
        const MAX: usize = 200;
        if self.history.len() > MAX {
            self.history.remove(0);
        }
        self.history_at = self.history.len() - 1;
    }

    fn history_target(&self, by: isize) -> Option<(usize, bool)> {
        let on_it = self.history.get(self.history_at).is_some_and(|&h| Some(h) == self.current_id());
        history_step(self.history.len(), self.history_at, on_it, by)
    }

    /// Back or forward through the entries opened.
    pub(super) fn step_history(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some((at, _)) = self.history_target(by) else { return };
        let Some(&id) = self.history.get(at) else { return };
        self.history_at = at;
        self.show(id, cx);
    }

    /// The two arrows left of the header's title.
    pub(super) fn history_buttons(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let button = |id: &'static str, icon: &'static str, by: isize, cx: &mut Context<Self>| {
            let can = self.history_target(by).is_some();
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(28.))
                .rounded(px(2.))
                .opacity(if can { 1. } else { 0.3 })
                .when(can, |d| d.cursor_pointer().hover(|s| s.bg(t.bg_raised)))
                .child(ui::icon(icon, 16., t.text_muted))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.step_history(by, cx)))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .child(button("history-back", "icons/arrow-left.svg", -1, cx))
            .child(button("history-forward", "icons/arrow-right.svg", 1, cx))
    }

    /// "All archives › levels.rpf › …", each part taking the scope back to it.
    pub(super) fn breadcrumb(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let lib = self.lib.as_ref();
        let mut path: Vec<(SharedString, Option<u32>)> = Vec::new();
        if let (Some(n), Some(lib)) = (self.tree_sel, lib) {
            let depths: Vec<u32> = lib.tree.nodes.iter().map(|n| n.depth).collect();
            path.extend(tree_path(&depths, n as usize).into_iter().map(|k| (lib.tree.nodes[k].name.clone(), Some(k as u32))));
        }
        if self.scope_on(Scope::Favorites) {
            path.push((tr("Favorites").into(), None));
        }
        let last = path.len();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .overflow_hidden()
            .child(
                div()
                    .id("crumb-root")
                    .flex_none()
                    .cursor_pointer()
                    .text_color(if last == 0 { t.text } else { t.text_muted })
                    .hover(|s| s.text_color(t.text))
                    .child(ui::display(t, tr("All archives"), 16.))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.tree_sel = None;
                        this.refilter();
                        cx.notify();
                    })),
            )
            .children(path.into_iter().enumerate().flat_map(|(i, (name, node))| {
                let current = i + 1 == last;
                [
                    ui::icon("icons/chevron-right.svg", 14., t.text_faint).into_any_element(),
                    div()
                        .id(("crumb", i))
                        .flex_none()
                        .text_color(if current { t.text } else { t.text_muted })
                        .when(node.is_some(), |d| d.cursor_pointer().hover(|s| s.text_color(t.text)))
                        .child(ui::display(t, name, 16.))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(n) = node {
                                this.tree_sel = Some(n);
                                this.refilter();
                                cx.notify();
                            }
                        }))
                        .into_any_element(),
                ]
            }))
    }

    /// Shows entry `id` in the results, keeping the filters when it is among them.
    pub(super) fn show(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some(ix) = self.hits.iter().position(|&hit| hit == id) {
            self.select(ix, cx);
        } else {
            self.reveal_only(id, cx);
        }
    }

    // ---- the Data tab ----

    /// The entry's facts as label and value rows.
    fn facts(&self, a: &Asset, id: Option<u32>) -> Vec<(SharedString, String)> {
        let mut rows: Vec<(SharedString, String)> = Vec::new();
        let mut row = |label: &'static str, value: String| rows.push((tr(label).into(), value));
        row("Name", a.name.to_string());
        row("Archive", a.dir.to_string());
        if let Some(h) = a.hash {
            row("Name hash", format!("{h:#010x}"));
        }
        if let Some(h) = a.hash64 {
            row("Path hash", format!("{h:#018x}"));
        }
        row("Offset", format!("{:#x}", a.offset));
        row("Size", format!("{} ({} bytes)", human_size(a.size), group(a.size as usize)));
        row("In archive", format!("{} ({})", human_size(a.stored), if a.stored < a.size { tr("compressed") } else { tr("as is") }));
        row("Format", tr_label(&a.format));
        row("Type", a.kind.label().to_string());
        if a.modified {
            row("Modified", tr("yes").to_string());
        }
        let Some(id) = id else { return rows };
        if let Some(s) = self.sounds.as_ref().filter(|s| s.id == id)
            && let Some(bank) = &s.bank
        {
            row("Sounds in the bank", group(bank.sounds.len()));
            if let Some(snd) = bank.sounds.get(s.index) {
                row("Sound id", format!("{:08x}", snd.id));
                row("Codec", sound::codec_name(snd.codec));
                row("Sample rate", format!("{} Hz", group(snd.rate as usize)));
            }
            if let Some(Ok(c)) = &s.clip {
                row("Length", format!("{} s", dec(c.secs(), 2)));
                row("Channels", c.channels.to_string());
            }
        }
        if let Some(info) = self.video.as_ref().filter(|v| v.id == id).and_then(|v| v.player.as_ref()).and_then(|p| p.info()) {
            row("Picture", format!("{}×{}", info.width, info.height));
            row("Frame rate", format!("{} fps", dec(info.fps, 2)));
            row("Frames", group(info.frames as usize));
            if info.fps > 0. {
                row("Length", format!("{} s", dec(f64::from(info.frames) / info.fps, 2)));
            }
            row(
                "Audio track",
                match info.audio {
                    Some((rate, ch)) => trf("{} Hz, {} channels", &[&rate, &ch]),
                    None => tr("no audio").into(),
                },
            );
        }
        if let Some(texs) = self.shown_preview().and_then(|p| p.textures.as_ref()) {
            row("Textures", group(texs.len()));
            if let Some(t) = self.tex.as_ref().filter(|t| t.id == id).and_then(|t| texs.get(t.index)) {
                row("Shown texture", format!("{}×{} · {} mips · format {}", t.width, t.height, t.mips, t.format));
            }
        }
        if let Some(Ok((v, tri, parts))) = self.model.as_ref().filter(|m| m.id == id).and_then(|m| m.info.as_ref()) {
            row("Vertices", group(*v));
            row("Triangles", group(*tri));
            row("Parts", group(*parts));
        }
        if let Some(w) = &self.world_pos
            && w.count(id) > 0
        {
            row("In the world", if w.count(id) == 1 { tr("1 placement").to_string() } else { trf("{} placements", &[&group(w.count(id) as usize)]) });
        }
        if let Some(uses) = self.uses_of(id) {
            row("Uses", trf("{} entries", &[&group(uses.len())]));
        }
        if let Some(r) = &self.refs {
            row("Used by", trf("{} entries", &[&group(r.used_by(id).len())]));
        }
        rows
    }

    /// The Data tab: what the app knows of the entry, one fact a line.
    pub(super) fn data_view(&self, t: &Theme, a: &Asset, id: Option<u32>, _cx: &mut Context<Self>) -> AnyElement {
        let rows = self.facts(a, id);
        div()
            .id("data-tab")
            .flex_1()
            .min_h(px(160.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .children(rows.into_iter().enumerate().map(|(i, (label, value))| {
                div()
                    .id(("fact", i))
                    .flex()
                    .items_start()
                    .gap(px(12.))
                    .py(px(7.))
                    .border_b_1()
                    .border_color(t.border)
                    .child(div().w(px(120.)).flex_none().child(ui::display(t, label, 12.).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint)))
                    .child(ui::mono(t, value).flex_1().min_w_0().text_size(px(12.)).overflow_hidden().text_ellipsis())
            }))
            .into_any_element()
    }

    // ---- players ----

    /// Pushes the settings to the playing sound and video.
    fn apply_media(&self) {
        if let Some(v) = self.sounds.as_ref().and_then(|s| s.voice.as_ref()) {
            self.media.apply_voice(v);
        }
        if let Some(p) = self.video.as_ref().and_then(|v| v.player.as_ref()) {
            self.media.apply_player(p);
        }
    }

    fn set_volume_at(&mut self, video: bool, x: Pixels) {
        let b = self.volume_bar[video as usize].get();
        let w = f32::from(b.size.width);
        if w <= 0. {
            return;
        }
        let v = (f32::from(x - b.origin.x) / w * 100.).round().clamp(0., 100.) as u8;
        if video {
            (self.media.video_volume, self.media.video_muted) = (v, false);
        } else {
            (self.media.audio_volume, self.media.audio_muted) = (v, false);
        }
        self.apply_media();
    }

    pub(super) fn drag_volume(&mut self, video: bool, at: gpui::Point<Pixels>) {
        self.set_volume_at(video, at.x);
    }

    fn toggle_mute(&mut self, video: bool) {
        if video {
            self.media.video_muted = !self.media.video_muted;
        } else {
            self.media.audio_muted = !self.media.audio_muted;
        }
        self.apply_media();
    }

    /// The mute button and the slider, for the sound (`video` false) or the video.
    fn volume_slider(&self, t: &Theme, video: bool, cx: &mut Context<Self>) -> Div {
        let (volume, muted) = if video { (self.media.video_volume, self.media.video_muted) } else { (self.media.audio_volume, self.media.audio_muted) };
        let shown = if muted { 0 } else { volume };
        let frac = f32::from(shown) / 100.;
        let bar = self.volume_bar[video as usize].clone();
        let which = usize::from(video);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .id(("mute", which))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.bg_raised))
                    .child(ui::icon(if shown == 0 { "icons/volume-x.svg" } else { "icons/volume.svg" }, 16., if shown == 0 { t.danger } else { t.text_muted }))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_mute(video);
                        this.media.save();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id(("volume", which))
                    .relative()
                    .w(px(96.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(4.))
                            .rounded(px(2.))
                            .bg(t.bg_overlay)
                            .child(div().absolute().left_0().top_0().h_full().rounded(px(2.)).bg(t.text).w(relative(frac))),
                    )
                    .child(div().absolute().top(px(3.)).size(px(12.)).rounded(px(6.)).bg(t.text).left(relative(frac)).ml(px(-6.)))
                    .child(canvas(move |b, _, _| bar.set(b), |_, _, _, _| ()).absolute().size_full())
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                            this.drag = Some(Drag::Volume(video));
                            this.set_volume_at(video, e.position.x);
                            cx.notify();
                        }),
                    ),
            )
            .child(ui::mono(t, shown.to_string()).w(px(24.)).text_size(px(11.)).text_color(t.text_faint))
    }

    /// A row of speeds, the chosen one in white.
    fn speed_pills(&self, t: &Theme, video: bool, cx: &mut Context<Self>) -> Div {
        let (speeds, chosen) = if video { (VIDEO_SPEEDS, self.media.video_speed) } else { (AUDIO_SPEEDS, self.media.audio_speed) };
        div().flex().flex_none().items_center().h(px(26.)).rounded(px(2.)).overflow_hidden().border_1().border_color(t.border).children(speeds.into_iter().enumerate().map(|(i, v)| {
            let on = (chosen - v).abs() < 1e-3;
            div()
                .id((if video { "video-speed" } else { "audio-speed" }, i))
                .flex()
                .items_center()
                .justify_center()
                .w(px(40.))
                .h_full()
                .cursor_pointer()
                .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
                .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                .child(ui::mono(t, speed_label(v)).text_size(px(11.)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if video {
                        this.media.video_speed = v;
                    } else {
                        this.media.audio_speed = v;
                    }
                    this.apply_media();
                    cx.notify();
                }))
        }))
    }

    /// Loop, speed and volume under the sound's transport, and the segment to export.
    pub(super) fn audio_controls(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let looping = self.media.audio_loop;
        let (from, to) = self.segment.unzip();
        let secs = self.sounds.as_ref().and_then(|s| s.voice.as_ref()).map_or(0., |v| v.clip.secs());
        let mark = |id: &'static str, label: &'static str, start: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .h(px(24.))
                .px(px(8.))
                .rounded(px(2.))
                .border_1()
                .border_color(t.border)
                .cursor_pointer()
                .text_color(t.text_muted)
                .hover(|s| s.bg(t.bg_raised).text_color(t.text))
                .child(ui::display(t, tr(label), 11.).font_weight(FontWeight::SEMIBOLD))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.mark_segment(start);
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(4.))
            .border_1()
            .border_color(t.border)
            .bg(t.bg_app)
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(10.))
                    .child(
                        div()
                            .id("audio-loop")
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .h(px(26.))
                            .px(px(8.))
                            .rounded(px(2.))
                            .border_1()
                            .border_color(if looping { t.accent } else { t.border })
                            .cursor_pointer()
                            .text_color(if looping { t.accent } else { t.text_muted })
                            .hover(|s| s.bg(t.bg_raised))
                            .child(ui::icon("icons/repeat.svg", 14., if looping { t.accent } else { t.text_muted }))
                            .child(ui::display(t, tr("Loop"), 12.).font_weight(FontWeight::SEMIBOLD))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.media.audio_loop = !this.media.audio_loop;
                                this.apply_media();
                                cx.notify();
                            })),
                    )
                    .child(self.speed_pills(t, false, cx))
                    .child(ui::spacer())
                    .child(self.volume_slider(t, false, cx)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(ui::display(t, tr("Segment"), 12.).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint).mr(px(4.)))
                    .child(mark("segment-start", "Start here", true, cx))
                    .child(mark("segment-end", "End here", false, cx))
                    .children(self.segment.is_some().then(|| {
                        div()
                            .id("segment-clear")
                            .px(px(6.))
                            .cursor_pointer()
                            .text_color(t.text_muted)
                            .hover(|s| s.text_color(t.text))
                            .child(ui::display(t, tr("Clear"), 11.).font_weight(FontWeight::SEMIBOLD))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.segment = None;
                                cx.notify();
                            }))
                    }))
                    .children(from.zip(to).map(|(a, b)| ui::mono(t, format!("{} – {}", tenths(f64::from(a) * secs), tenths(f64::from(b) * secs))).text_size(px(11.)).text_color(t.accent))),
            )
    }

    /// Speed and volume under the video's transport.
    pub(super) fn video_controls(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(10.))
            .child(self.speed_pills(t, true, cx))
            .children((self.media.video_speed != 1.).then(|| div().text_size(px(11.)).text_color(t.text_faint).child(tr("Sound is muted off 1×"))))
            .child(ui::spacer())
            .child(self.volume_slider(t, true, cx))
    }

    // ---- exporting a stretch of a sound ----

    /// Sets one end of the segment to where the sound is playing.
    fn mark_segment(&mut self, start: bool) {
        let Some(frac) = self.sounds.as_ref().and_then(|s| s.voice.as_ref()).map(|v| (v.secs() / v.clip.secs().max(1e-9)).clamp(0., 1.) as f32) else { return };
        let (a, b) = self.segment.unwrap_or((0., 1.));
        self.segment = Some(if start { (frac, if b > frac { b } else { 1. }) } else { (if a < frac { a } else { 0. }, frac) });
    }

    /// The footer's "Export segment", beside Export, while a stretch is marked.
    pub(super) fn export_segment_button(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let (a, b) = self.segment?;
        let id = self.current_id()?;
        self.sounds.as_ref().filter(|s| s.id == id && matches!(s.clip, Some(Ok(_))))?;
        (b > a).then(|| {
            ui::button(t, "export-segment", tr("Export segment"), Variant::Secondary)
                .h(px(34.))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.export_segment(cx)))
        })
    }

    /// The marked stretch of the shown sound as a WAV file.
    fn export_segment(&mut self, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(s) = self.sounds.as_ref() else { return };
        let (Some(Ok(clip)), Some((from, to)), Some(bank)) = (s.clip.clone(), self.segment, s.bank.clone()) else { return };
        let a = lib.assets[s.id as usize].clone();
        let base = a.name.rsplit('/').next().unwrap_or(&a.name);
        let base = base.strip_suffix(".awc").unwrap_or(base);
        let file = format!("{base}_{:08x}_part.wav", bank.sounds[s.index].id);
        self.save_as(&a, file, cx, move |_, dest, cx| {
            cx.spawn(async move |this, cx| {
                let out = dest.clone();
                let r = cx
                    .background_executor()
                    .spawn(async move {
                        let bytes = sound::export_part(&clip, from, to)?;
                        write(&out, &bytes)?;
                        Ok::<_, String>(bytes.len() as u64)
                    })
                    .await;
                this.update(cx, |this, cx| this.say_audio_saved(r, &dest, cx)).ok();
            })
            .detach();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_words_in_both_languages() {
        assert_eq!(scope_of_word("world"), Some(Scope::World));
        assert_eq!(scope_of_word("mundo"), Some(Scope::World));
        assert_eq!(scope_of_word("favoritos"), Some(Scope::Favorites));
        assert_eq!(scope_of_word("favorites"), Some(Scope::Favorites));
        assert_eq!(scope_of_word("other"), None);
        assert_eq!(Word::In.value("in:world"), Some("world"));
        assert_eq!(Word::In.value("no:mundo"), Some("mundo"));
        // Neither "name:" nor "nome:" is an `in:` word.
        assert_eq!(Word::In.value("nome:known"), None);
        assert_eq!(Word::In.value("name:known"), None);
        assert_eq!(Word::Name.value("no:mundo"), None);
    }

    #[test]
    fn query_split_and_rewritten_for_content_search() {
        let (f, free, inside) = split_query("type:texture road in:world text:Foo bar");
        assert_eq!((f, free, inside), (vec!["type:texture", "in:world"], vec!["road"], vec!["Foo", "bar"]));
        assert_eq!(search_in("type:model road", true), "type:model text:road");
        assert_eq!(search_in("road sign type:model", true), "type:model text:road sign");
        assert_eq!(search_in("type:model text:road sign", false), "type:model road sign");
        // No text: nothing to move.
        assert_eq!(search_in("type:model", true), "type:model");
        assert_eq!(search_in("text:", false), "text:");
        // Round trip.
        assert_eq!(search_in(&search_in("a b in:world", true), false), "in:world a b");
        let (_, free, inside) = split_query("tipo:audio texto:Olá mundo");
        assert!(free.is_empty());
        assert_eq!(inside, vec!["Olá", "mundo"]);
    }

    #[test]
    fn history_walks_and_wanders() {
        // Nothing opened, nowhere to go.
        assert_eq!(history_step(0, 0, false, -1), None);
        // On the newest of three: back goes one, forward nowhere.
        assert_eq!(history_step(3, 2, true, -1), Some((1, false)));
        assert_eq!(history_step(3, 2, true, 1), None);
        // In the middle both ways work; at the start there is no back.
        assert_eq!(history_step(3, 1, true, 1), Some((2, false)));
        assert_eq!(history_step(3, 0, true, -1), None);
        // Having moved off the entry (arrow keys), back returns to it first.
        assert_eq!(history_step(3, 0, false, -1), Some((0, true)));
    }

    #[test]
    fn tree_path_names_the_ancestors() {
        // a(0) b(1) c(2) d(1) e(2): the path to e is a, d, e.
        let depths = [0, 1, 2, 1, 2];
        assert_eq!(tree_path(&depths, 4), [0, 3, 4]);
        assert_eq!(tree_path(&depths, 2), [0, 1, 2]);
        assert_eq!(tree_path(&depths, 0), [0]);
    }

    #[test]
    fn volume_and_speed_read_well() {
        assert_eq!(gain(80, false), 0.8);
        assert_eq!(gain(80, true), 0.);
        assert_eq!(gain(200, false), 1.);
        assert_eq!(speed_label(0.5), "0.5×");
        assert_eq!(speed_label(1.), "1×");
        assert_eq!(tenths(65.37), "1:05.4");
    }
}
