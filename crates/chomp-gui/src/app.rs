//! The window: titlebar, rail, current screen and the prompt bar.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, ClickEvent, Corners, Pixels, RenderImage, canvas, point, relative, size, Context, Div, FocusHandle, FontWeight, Image, ImageFormat, KeyBinding, KeyDownEvent,
    ScrollStrategy, SharedString, Stateful, UniformListScrollHandle, Window, WindowControlArea, actions, div, img,
    prelude::*, px, uniform_list,
};

use crate::assets::app_icon;
use crate::data::{Asset, Library, human_size, slug};
use crate::i18n::{self, dec, group, tr, tr_error, tr_label, trf};
use crate::mods;
use crate::mp4;
use crate::player::{Player, Source};
use crate::sound::{self, Clip, Voice};
use crate::settings;
use crate::theme::{ActiveTheme, AssetKind, Theme};
use crate::ui::{self, Variant};
use crate::mods::Mod;

mod audio_ui;
mod world_ui;
mod world_catalog;
mod game_data;
mod lighting;
mod water;
mod world_cartography;
mod batch_ui;
mod browser_ui;
mod browser_extras;
mod bvh_ui;
mod channels_ui;
mod cloth_layers;
mod cloth_seen;
#[cfg(test)]
mod cloth_measure;
mod export_ui;
mod glb_look;
mod floating_preview;
mod hair_cover;
mod mods_ui;
mod model_viewer_ui;
mod search_ui;
mod settings_ui;
mod subs_ui;
mod texture_export_ui;
mod thumbnails;
mod wardrobe_ui;

actions!(chomp, [SelectPrev, SelectNext, PageUp, PageDown, FocusSearch, Escape, Open, Replace, Extract, FindInGame, HistoryBack, HistoryForward, TogglePlay, ToggleFullscreen, WorldFullscreen, WorldMap, WorldFrame, WorldIsolate, WorldTree, WorldVisual, PrevSound, NextSound, ToggleRail, ToggleTree, WorldStats]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, Some("Chomp")),
        KeyBinding::new("down", SelectNext, Some("Chomp")),
        KeyBinding::new("pageup", PageUp, Some("Chomp")),
        KeyBinding::new("pagedown", PageDown, Some("Chomp")),
        KeyBinding::new("ctrl-k", FocusSearch, Some("Chomp")),
        KeyBinding::new("escape", Escape, Some("Chomp")),
        KeyBinding::new("enter", Open, Some("Chomp")),
        // Single-letter actions only where typing does not go to the search.
        KeyBinding::new("r", Replace, Some("Results")),
        KeyBinding::new("x", Extract, Some("Results")),
        KeyBinding::new("g", FindInGame, Some("Results")),
        KeyBinding::new("alt-left", HistoryBack, Some("Chomp")),
        KeyBinding::new("alt-right", HistoryForward, Some("Chomp")),
        KeyBinding::new("space", TogglePlay, Some("Results")),
        KeyBinding::new("f11", WorldFullscreen, Some("World")),
        KeyBinding::new("f", WorldFrame, Some("World")),
        KeyBinding::new("i", WorldIsolate, Some("World")),
        KeyBinding::new("t", WorldTree, Some("World")),
        KeyBinding::new("o", WorldVisual, Some("World")),
        KeyBinding::new("m", WorldMap, Some("World")),
        KeyBinding::new("f3", WorldStats, Some("World")),
        KeyBinding::new("\\", ToggleRail, Some("World")),
        KeyBinding::new("\\", ToggleRail, Some("Results")),
        KeyBinding::new("ctrl-b", ToggleTree, Some("Chomp")),
        KeyBinding::new("f", ToggleFullscreen, Some("Results")),
        KeyBinding::new("left", PrevSound, Some("Results")),
        KeyBinding::new("right", NextSound, Some("Results")),
        KeyBinding::new("space", TogglePlay, Some("Fullscreen")),
        KeyBinding::new("f", ToggleFullscreen, Some("Fullscreen")),
        KeyBinding::new("escape", ToggleFullscreen, Some("Fullscreen")),
    ]);
}

#[derive(Clone, Copy, PartialEq)]
enum Screen {
    Home,
    Browser,
    World,
    Mods,
    Live,
    Settings,
}

/// The grid's cells.
const THUMB_SIZES: [(&str, f32, f32, f32, f32); 4] = [
    ("Small", 26., 36., 130., 120.),
    ("Medium", 36., 44., 168., 158.),
    ("Large", 62., 58., 220., 196.),
    ("Extra large", 96., 80., 282., 242.),
];

const DEFAULT_THUMB_SIZE: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy { Archive, Name, Size }
/// The handles between panels.
const SPLIT: f32 = 5.;
const RAIL: f32 = 56.;
/// The results list keeps at least this much when panels are dragged.
const MIN_LIST: f32 = 340.;

/// What is being dragged with the mouse held.
#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Tree,
    Detail,
    /// A scrollbar's thumb: which list, the pointer's place along it and the list's offset when grabbed.
    Thumb(Bar, f32, f32),
    /// Selecting in the search box.
    Search,
    FloatingPreview { start: gpui::Point<Pixels>, bounds: floating_preview::PreviewBounds, resize: bool },
    /// The edge above a viewer's list: the pointer's y and the list's height
    /// when grabbed.
    Pane(Pane, f32, f32),
    /// A volume slider: the video's (else the sound's).
    Volume(bool),
}

/// A list under a viewer, whose height the user can drag.
#[derive(Clone, Copy, PartialEq)]
enum Pane {
    /// A sound bank's sounds.
    Tracks,
    /// A dictionary's textures.
    Textures,
}

impl Pane {
    /// What the height is saved as.
    fn name(self) -> &'static str {
        match self {
            Pane::Tracks => "tracks",
            Pane::Textures => "textures",
        }
    }
}

/// The least a list under a viewer keeps: three rows.
const PANE_MIN: f32 = 90.;

#[derive(Clone, Copy, PartialEq)]
enum Bar {
    Results,
    Viewer,
    /// The text viewer's, sideways: long lines are not wrapped.
    ViewerX,
    Pane(Pane),
}

impl Bar {
    fn sideways(self) -> bool {
        self == Bar::ViewerX
    }

    /// The pointer's place along the bar.
    fn along(self, p: gpui::Point<Pixels>) -> f32 {
        f32::from(if self.sideways() { p.x } else { p.y })
    }

    /// The list's visible length, how far it scrolls and where it is.
    fn extent(self, h: &gpui::ScrollHandle) -> (f32, f32, f32) {
        let (size, max, off) = (h.bounds().size, h.max_offset(), h.offset());
        if self.sideways() {
            (f32::from(size.width), f32::from(max.width), -f32::from(off.x))
        } else {
            (f32::from(size.height), f32::from(max.height), -f32::from(off.y))
        }
    }

    fn scroll(self, h: &gpui::ScrollHandle, to: f32) {
        let off = h.offset();
        h.set_offset(if self.sideways() { point(px(-to), off.y) } else { point(off.x, px(-to)) });
    }
}

/// Panel widths and what fits, from the window width. Panels shrink in steps
/// and drop what does not fit instead of being cut at the window edge.
/// Window width from which the home screen puts its details in a second column.
const HOME_WIDE: f32 = 1800.;

#[derive(Clone, Copy)]
struct Layout {
    w: f32,
    tree: Option<f32>,
    detail: f32,
    /// The results list's width.
    list: f32,
    col_size: bool,
    col_format: bool,
    /// The archive path gets a column of its own; before that it sits under the name.
    col_archive: bool,
    /// How many times the entry stands in the world.
    col_world: bool,
}

impl Layout {
    /// `tree` and `detail` are the widths the user dragged the panels to.
    /// `rail` is the side menu's width (none when hidden); `tree_hidden`
    /// drops the archives panel.
    fn of(window: &Window, tree_pref: Option<f32>, detail_pref: Option<f32>, rail: f32, tree_hidden: bool) -> Self {
        let w = f32::from(window.viewport_size().width);
        let tree = if tree_hidden {
            None
        } else if w >= 1500. {
            Some(280.)
        } else if w >= 1240. {
            Some(236.)
        } else if w >= 1040. {
            Some(200.)
        } else {
            None
        };
        let detail = if w >= 1560. {
            460.
        } else if w >= 1300. {
            380.
        } else {
            320.
        };
        let mut tree = tree.map(|d| tree_pref.unwrap_or(d).clamp(160., 600.));
        let mut detail = detail_pref.unwrap_or(detail).clamp(300., 1400.);
        // What is left for the results list, past the rail and the handles.
        let room = |tree: Option<f32>, detail: f32| w - rail - tree.unwrap_or(0.) - detail - 2. * SPLIT;
        let short = MIN_LIST - room(tree, detail);
        if short > 0. {
            detail = (detail - short).max(300.);
        }
        let short = MIN_LIST - room(tree, detail);
        if let (true, Some(t)) = (short > 0., tree.as_mut()) {
            *t = (*t - short).max(160.);
        }
        let list = room(tree, detail);
        Self {
            w,
            tree,
            detail,
            list,
            col_size: list >= 470.,
            col_format: list >= 660.,
            col_archive: list >= 840.,
            col_world: list >= 560.,
        }
    }
}

struct Indexing {
    dir: std::path::PathBuf,
    cancelled: Arc<AtomicBool>,
    progress: Arc<chomp_vfs::IndexProgress>,
    /// Set by the worker once the install is opened.
    totals: Arc<std::sync::OnceLock<IndexTotals>>,
}

struct IndexTotals {
    build: String,
    bytes: u64,
    /// Of `bytes`, those in archives an earlier index kept the formats of.
    cached: u64,
    archives: usize,
}

pub struct Chomp {
    screen: Screen,
    icon: Arc<Image>,
    lib: Option<Arc<Library>>,
    indexing: Option<Indexing>,
    query: String,
    hits: Vec<u32>,
    /// The search's caret, a byte offset into `query`; `None` is the end.
    caret: Option<usize>,
    /// The other end of the search's selection.
    anchor: Option<usize>,
    /// The query as last laid out, to find what the pointer is over.
    search_layout: Rc<std::cell::RefCell<Option<gpui::TextLayout>>>,
    selected: Option<usize>,
    list: UniformListScrollHandle,
    search_focus: FocusHandle,
    list_focus: FocusHandle,
    tree_sel: Option<u32>,
    expanded: HashSet<u32>,
    tree_scroll: UniformListScrollHandle,
    detail_tab: usize,
    /// Decoded start of the selected entry, by asset index.
    preview: Option<(u32, Preview)>,
    preview_for: Option<u32>,
    preview_generation: u64,
    /// The selected video's player and its latest picture.
    /// The video fills the window (and the screen).
    fullscreen: bool,
    world_fullscreen: bool,
    video: Option<Video>,
    /// The selected sound bank and the sound being shown.
    sounds: Option<Sounds>,
    tracks_scroll: UniformListScrollHandle,
    textures_scroll: UniformListScrollHandle,
    /// The heights the user dragged the viewers' lists to, and where each
    /// list was last painted.
    pane_h: [Option<f32>; 2],
    pane_box: [Rc<Cell<Bounds<Pixels>>>; 3],
    /// The selected model's 3D view, and the GPU thread that draws it
    /// (started on the first model, kept for the next ones).
    model: Option<ModelView>,
    renderer: Option<chomp_render::Viewer>,
    /// Draws the wardrobe's pictures of parts, apart from the shown model.
    piece_renderer: Option<chomp_render::Viewer>,
    /// Skeleton and model picked for animations; the human reference stands
    /// in for what was not.
    anim_ref: [Option<u32>; 2],
    anim_setup: bool,
    /// The last skeleton and model loaded, by their ids, for the next clip.
    anim_rig: Option<([u32; 2], Arc<crate::animation_playback::Rig>)>,
    /// Pictures to take out of the window's atlas on the next frame.
    stale: Vec<Arc<RenderImage>>,
    extracting: usize,
    /// The MP4 being made, one at a time.
    mp4: Option<Arc<mp4::Progress>>,
    filter_ms: f64,
    status: SharedString,
    /// Why the chosen folder could not be opened.
    folder_error: Option<SharedString>,
    /// Panel widths the user dragged to.
    tree_w: Option<f32>,
    detail_w: Option<f32>,
    /// The side menu and the archives panel, folded away.
    rail_hidden: bool,
    tree_hidden: bool,
    drag: Option<Drag>,
    /// The grid's columns as last drawn.
    cols: usize,
    /// Results as a grid of cards instead of a list.
    grid: bool,
    list_size: usize,
    grid_size: usize,
    sort_by: SortBy,
    sort_descending: bool,
    thumbnails: thumbnails::Thumbnails,
    /// The filters popover is open.
    filters_open: bool,
    thumb_menu_open: bool,
    format_menu_open: bool,
    /// The sort menu is open.
    view_options_open: bool,
    /// Entries ticked for a batch, by id so they outlive refiltering.
    checked: std::collections::BTreeSet<u32>,
    /// Where a Shift+click range starts: a row of the results.
    check_anchor: Option<usize>,
    batch_menu_open: bool,
    /// Batch export writes archive/dir/name paths instead of one flat folder.
    keep_structure: bool,
    /// The entry whose export menu is open.
    export_menu: Option<u32>,
    glb_pieces: Vec<u32>,
    map_fidelity: settings::Fidelity,
    map_time_of_day: u8,
    map_weather: u8,
    /// Clock hour of the game's timecycle lighting.
    map_hour: f32,
    /// The game weather lighting the map, by its weather-file name.
    map_weather_name: String,
    /// The cloudscape the sky follows; empty: the weather's own.
    map_sky_name: String,
    /// Where the clock slider was last laid out.
    map_hour_bar: Rc<Cell<Bounds<Pixels>>>,
    /// The World screen's panels, kept across travels.
    world_ui: world_ui::panels::WorldUi,
    map_water: bool,
    map_resolution: u8,
    map_aa: u8,
    map_shadows: u8,
    map_gtao: bool,
    map_clouds: bool,
    map_vsync: bool,
    map_show_interiors: bool,
    /// What the scripts place, shown on the 2D map once read.
    map_show_scripted: bool,
    map_scripted: Option<Arc<Vec<crate::data::ScriptedPlacement>>>,
    map_scripted_loading: bool,
    /// The scripted placement under the pointer on the 2D map.
    map_scripted_hover: Option<usize>,
    model_fidelity: settings::Fidelity,
    world: Option<world_ui::WorldView>,
    world_catalog: Option<Arc<world_catalog::WorldCatalog>>,
    world_catalog_loading: bool,
    world_cartography: Option<Arc<world_cartography::Cartography>>,
    world_cartography_loading: bool,
    world_cartography_error: Option<String>,
    /// Video subtitles: off until asked for; the language once picked.
    subtitles_on: bool,
    subtitle_lang: Option<SharedString>,
    subtitle_menu_open: bool,
    /// Where the open dropdown was drawn. It hangs outside its button, so a
    /// press there is not "outside" the dropdown.
    menu_area: Rc<Cell<Bounds<Pixels>>>,
    /// The texture shown from the selected dictionary.
    tex: Option<TexView>,
    /// The channels textures are shown with, kept from one to the next.
    tex_channel: channels_ui::Channel,
    /// Which entries cite which, once found.
    refs: Option<Arc<chomp_vfs::refs::Refs>>,
    refs_job: Option<Arc<chomp_vfs::refs::Job>>,
    /// Stored bytes the full scan has read so far.
    refs_done: Arc<std::sync::atomic::AtomicU64>,
    /// The search for the entries' names, while it runs.
    naming: Option<Arc<chomp_vfs::harvest::Progress>>,
    /// Entries whose name was found after the library was put together.
    names_found: usize,
    /// What the selected entry cites, read from it alone.
    entry_uses: Option<(u32, Vec<u32>)>,
    refs_busy: bool,
    /// The text inside the entries, once read (cached per archive file).
    text: Option<Arc<chomp_vfs::textindex::TextIndex>>,
    text_busy: bool,
    /// With a `text:` search: each result's first matching line.
    text_hits: HashMap<u32, u32>,
    /// The words of that search.
    text_words: Vec<String>,
    /// Where the shown text has them.
    found: Option<Found>,
    counts: Counts,
    /// Active vehicle family subfilters (empty = all families).
    vehicle_families: Vec<chomp_vfs::vehicles::VehicleFamily>,
    /// Active character group subfilters (empty = all groups).
    character_groups: Vec<chomp_vfs::characters::CharacterGroup>,
    /// Active animal class subfilters when filtering Animals (empty = all classes).
    animal_classes: Vec<chomp_vfs::characters::AnimalClass>,
    /// Placements per entry in the world, once counted.
    world_pos: Option<Arc<chomp_vfs::worldpos::WorldCounts>>,
    world_pos_busy: bool,
    /// Favorite entries by `archive path<TAB>name`, and the ones the library holds.
    favorites: Vec<String>,
    fav_ids: HashSet<u32>,
    /// Entries opened, oldest first, and where the user is in them.
    history: Vec<u32>,
    history_at: usize,
    /// The Browser was opened from the World's selection panel.
    came_from_world: bool,
    media: browser_extras::Media,
    volume_bar: [Rc<Cell<Bounds<Pixels>>>; 2],
    /// A stretch of the sound, in fractions of its length, to export alone.
    segment: Option<(f32, f32)>,
    /// The text or hex view fills the space of the list and the detail.
    viewer_full: bool,
    floating_preview: Option<floating_preview::PreviewBounds>,
    viewer_scroll: UniformListScrollHandle,
    /// The byte picked in the hex view.
    hex_sel: Option<usize>,
    /// The viewers' font size.
    view_font: f32,
    /// Extraction: ask for a path each time, else write under the folder.
    extract_asks: bool,
    /// A whole bank being saved.
    batch_job: Option<Arc<batch_ui::Job>>,
    extract_dir: std::path::PathBuf,
    /// The mod being made, and its last build: folder and spec.
    modpack: Mod,
    built: Option<(std::path::PathBuf, String)>,
    building: bool,
    cache_status: Option<SharedString>,
    settings_ui: settings_ui::State,
}

impl Chomp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::win_chrome::install_frameless(window);
        let list_focus = cx.focus_handle();
        window.focus(&list_focus, cx);
        // The folder the user chose last time (CHOMP_GAME overrides it, for development).
        let start = std::env::var_os("CHOMP_GAME").map(std::path::PathBuf::from).or_else(settings::game_dir);
        let mut me = Self {
            screen: Screen::Home,
            icon: Arc::new(Image::from_bytes(ImageFormat::Svg, app_icon().to_vec())),
            lib: None,
            indexing: None,
            // CHOMP_QUERY starts with a search (development).
            query: std::env::var("CHOMP_QUERY").unwrap_or_default(),
            hits: Vec::new(),
            caret: None,
            anchor: None,
            search_layout: Default::default(),
            selected: None,
            list: UniformListScrollHandle::new(),
            search_focus: cx.focus_handle(),
            list_focus,
            tree_sel: None,
            expanded: HashSet::new(),
            tree_scroll: UniformListScrollHandle::new(),
            detail_tab: 0,
            preview: None,
            preview_for: None,
            preview_generation: 0,
            video: None,
            sounds: None,
            tracks_scroll: UniformListScrollHandle::new(),
            textures_scroll: UniformListScrollHandle::new(),
            pane_h: [Pane::Tracks, Pane::Textures].map(|p| settings::height(p.name())),
            pane_box: Default::default(),
            model: None,
            renderer: None,
            piece_renderer: None,
            anim_ref: [None; 2],
            anim_setup: false,
            anim_rig: None,
            fullscreen: false,
            world_fullscreen: false,
            stale: Vec::new(),
            extracting: 0,
            mp4: None,
            filter_ms: 0.,
            status: "".into(),
            folder_error: None,
            tree_w: settings::width("tree"),
            detail_w: settings::width("detail"),
            rail_hidden: settings::bool_opt("rail_hidden", false),
            tree_hidden: settings::bool_opt("tree_hidden", false),
            drag: None,
            cols: 1,
            grid: false,
            list_size: DEFAULT_THUMB_SIZE,
            grid_size: DEFAULT_THUMB_SIZE,
            sort_by: SortBy::Archive,
            sort_descending: false,
            thumbnails: Default::default(),
            filters_open: false,
            thumb_menu_open: false,
            format_menu_open: false,
            view_options_open: false,
            checked: Default::default(),
            check_anchor: None,
            batch_menu_open: false,
            keep_structure: false,
            export_menu: None,
            glb_pieces: Vec::new(),
            world: None,
            map_fidelity: settings::fidelity("map_fidelity"),
            map_time_of_day: 0,
            map_weather: 0,
            map_hour: lighting::PRESET_HOURS[0],
            map_weather_name: lighting::PRESET_WEATHERS[0].to_string(),
            map_sky_name: String::new(),
            map_hour_bar: Default::default(),
            world_ui: world_ui::panels::WorldUi::new(cx),
            map_water: settings::bool_opt("map_water", true),
            map_resolution: settings::u8_opt("map_resolution", 0, 4),
            map_aa: if settings::has_key("map_aa") {
                settings::u8_opt("map_aa", 1, 2)
            } else if settings::has_key("map_msaa") && !settings::bool_opt("map_msaa", true) {
                0
            } else {
                1
            },
            map_shadows: settings::u8_opt("map_shadows", 2, 2),
            map_gtao: settings::bool_opt("map_gtao", true),
            map_clouds: settings::bool_opt("map_clouds", true),
            map_vsync: settings::bool_opt("map_vsync", false),
            map_show_interiors: false,
            map_show_scripted: false,
            map_scripted: None,
            map_scripted_loading: false,
            map_scripted_hover: None,
            model_fidelity: settings::fidelity("model_fidelity"),
            world_catalog: None,
            world_catalog_loading: false,
            world_cartography: None,
            world_cartography_loading: false,
            world_cartography_error: None,
            subtitles_on: false,
            subtitle_lang: None,
            subtitle_menu_open: false,
            menu_area: Default::default(),
            tex: None,
            tex_channel: channels_ui::Channel::Rgba,
            refs: None,
            refs_busy: false,
            refs_job: None,
            refs_done: Default::default(),
            naming: None,
            names_found: 0,
            entry_uses: None,
            text: None,
            text_busy: false,
            text_hits: HashMap::new(),
            text_words: Vec::new(),
            found: None,
            counts: Counts::default(),
            vehicle_families: Vec::new(),
            character_groups: Vec::new(),
            animal_classes: Vec::new(),
            world_pos: None,
            world_pos_busy: false,
            favorites: settings::favorites(),
            fav_ids: HashSet::new(),
            history: Vec::new(),
            history_at: 0,
            came_from_world: false,
            media: browser_extras::Media::load(),
            volume_bar: Default::default(),
            segment: None,
            viewer_full: false,
            floating_preview: None,
            viewer_scroll: UniformListScrollHandle::new(),
            hex_sel: None,
            view_font: 12.,
            extract_asks: settings::extract_asks(),
            batch_job: None,
            extract_dir: settings::extract_dir(),
            modpack: Mod::load(),
            built: None,
            building: false,
            cache_status: None,
            settings_ui: Default::default(),
        };
        if let Some(dir) = start {
            me.open_folder(dir, false, cx);
        }
        me
    }

    /// Asks the user for the game folder.
    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("Choose the game folder").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| this.open_folder(dir, true, cx)).ok();
        })
        .detach();
    }

    pub(super) fn assets_ready(&self) -> bool {
        self.indexing.is_none()
            && self.lib.as_ref().is_some_and(|lib| lib.indexed > 0 && lib.assets.iter().any(|asset| asset.kind != AssetKind::Archive))
    }

    fn cancel_indexing(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.indexing.take() {
            job.cancelled.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    /// Indexes `dir` off the UI thread; `remember` saves it for the next run.
    fn open_folder(&mut self, dir: std::path::PathBuf, remember: bool, cx: &mut Context<Self>) {
        self.cancel_indexing(cx);
        let cancelled = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(chomp_vfs::IndexProgress::default());
        let totals = Arc::new(std::sync::OnceLock::new());
        self.indexing = Some(Indexing { dir: dir.clone(), cancelled: cancelled.clone(), progress: progress.clone(), totals: totals.clone() });
        self.folder_error = None;
        cx.notify();
        // Repaints while indexing runs. The window only draws when something
        // notifies it, so the Home's progress bar and its sweep get a steady
        // 60 frames a second here; other screens only need the progress text.
        let watched = cancelled.clone();
        cx.spawn(async move |this, cx| {
            let mut wait = Duration::from_millis(16);
            loop {
                cx.background_executor().timer(wait).await;
                let running = this.update(cx, |this, cx| {
                    let running = this.indexing.as_ref().is_some_and(|job| Arc::ptr_eq(&job.cancelled, &watched));
                    if running {
                        wait = Duration::from_millis(if this.screen == Screen::Home { 16 } else { 250 });
                        cx.notify();
                    }
                    running
                });
                if !running.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let cancel_worker = cancelled.clone();
            let lib = cx
                .background_executor()
                .spawn(async move {
                    let install = chomp_vfs::open_install(&dir)?;
                    let cached = chomp_vfs::cached_bytes(&install);
                    let _ = totals.set(IndexTotals { build: install.build.label().to_string(), bytes: install.bytes, cached, archives: install.archives.len() });
                    progress.set_stage(chomp_vfs::Stage::Preparing);
                    let caps = chomp_vfs::Captures::load_with(&chomp_vfs::Captures::default_dirs(), &progress.captures);
                    let Some(ix) = chomp_vfs::index_with_progress(&install, &caps, &cancel_worker, &progress) else {
                        return Ok::<_, String>(None);
                    };
                    progress.set_stage(chomp_vfs::Stage::Catalog);
                    let job = chomp_vfs::refs::Job::new(&ix);
                    let names = Some(chomp_vfs::harvest::Job::new(&ix)).filter(|job| !job.done());
                    let world = chomp_vfs::worldpos::Job::new(&ix);
                    let text = chomp_vfs::textindex::Job::new(&ix, &settings::text_langs());
                    if cancel_worker.load(Ordering::Relaxed) {
                        return Ok(None);
                    }
                    Ok(Some((Library::build_with(install, ix, &progress.catalog), job, text, world, names)))
                })
                .await;
            this.update(cx, |this, cx| {
                if !this.indexing.as_ref().is_some_and(|job| Arc::ptr_eq(&job.cancelled, &cancelled)) {
                    return;
                }
                this.indexing = None;
                match lib {
                    Ok(Some((lib, job, text, world, names))) => {
                        if remember {
                            let _ = settings::set_game_dir(&lib.install.root);
                        }
                        this.clear_thumbnails();
                        let first_installation = this.lib.is_none();
                        this.lib = Some(Arc::new(lib));
                        this.checked.clear();
                        this.load_favorites();
                        if first_installation && this.assets_ready()
                            && std::env::var("CHOMP_SCREEN").as_deref() == Ok("browser")
                        {
                            this.screen = Screen::Browser;
                        }
                        this.anim_ref = [None; 2];
                        this.glb_pieces.clear();
                        this.release_cartography_details();
                        this.world = None;
                        this.world_catalog = None;
                        this.world_catalog_loading = false;
                        if let Some(previous) = this.world_cartography.take() {
                            this.stale.push(previous.image.clone());
                        }
                        this.world_cartography_loading = false;
                        this.world_cartography_error = None;
                        this.anim_rig = None;
                        this.sync_mod_pictures();
                        // The first vehicle or character opened would wait for these.
                        if let Some(lib) = this.lib.clone().filter(|lib| !lib.vehicles.is_empty() || !lib.characters.list.is_empty()) {
                            cx.background_executor().spawn(async move {
                                if !lib.vehicles.is_empty() {
                                    lib.vehicle_looks();
                                }
                                if settings::fidelity("model_fidelity") == settings::Fidelity::High {
                                    game_data::ensure_detail_atlas(&lib);
                                }
                                if !lib.characters.list.is_empty() {
                                    lib.prepare_characters();
                                }
                            }).detach();
                        }
                        this.refs = None;
                        this.entry_uses = None;
                        this.start_refs(job, cx);
                        this.world_pos = None;
                        this.start_world_pos(world, cx);
                        this.history.clear();
                        this.history_at = 0;
                        this.segment = None;
                        this.text = None;
                        this.text_hits.clear();
                        this.start_text(text, cx);
                        this.start_names(names, cx);
                        this.selected = None;
                        this.tree_sel = None;
                        this.expanded.clear();
                        this.set_preview(None, cx);
                        // A fresh catalog may reuse the same entry IDs.
                        this.clear_media();
                        // Ready by the time a first model is chosen.
                        let viewer = chomp_render::Viewer::new();
                        viewer.prepare();
                        this.renderer = Some(viewer);
                        this.preview_generation = this.preview_generation.wrapping_add(1);
                        this.preview_for = None;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let error: SharedString = tr_error(&e).into();
                        this.folder_error = Some(error.clone());
                        this.say(error, cx);
                    }
                }
                this.refilter();
                // CHOMP_EXTRACT=1 extracts the first result once loaded (development).
                if std::env::var("CHOMP_EXTRACT").is_ok_and(|v| v == "1") {
                    this.extract(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Loads which entries cite which, if an earlier scan left them cached.
    fn start_refs(&mut self, job: chomp_vfs::refs::Job, cx: &mut Context<Self>) {
        let lib = self.lib.clone();
        let job = Arc::new(job);
        self.refs_job = Some(job.clone());
        self.refs_busy = true;
        self.refs_done = Default::default();
        cx.spawn(async move |this, cx| {
            let refs = cx.background_executor().spawn(async move { job.cached() }).await;
            this.update(cx, |this, cx| {
                if this.lib.as_ref().map(Arc::as_ptr) != lib.as_ref().map(Arc::as_ptr) {
                    return;
                }
                this.refs_busy = false;
                this.refs = refs.map(Arc::new);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Finds which entries cite which, off the UI thread: asked for, as it
    /// reads the game's data through.
    fn build_refs(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.refs_job.clone().filter(|_| !self.refs_busy) else { return };
        let lib = self.lib.clone();
        self.refs_busy = true;
        self.refs_done = Default::default();
        let done = self.refs_done.clone();
        // Repaints the progress while the scan runs.
        let watched = done.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let running = this.update(cx, |this, cx| {
                    let running = this.refs_busy && Arc::ptr_eq(&this.refs_done, &watched);
                    if running {
                        cx.notify();
                    }
                    running
                });
                if !running.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let t = Instant::now();
            let refs = cx.background_executor().spawn(async move { job.build(&done) }).await;
            this.update(cx, |this, cx| {
                if this.lib.as_ref().map(Arc::as_ptr) != lib.as_ref().map(Arc::as_ptr) {
                    return;
                }
                this.refs_busy = false;
                let n = refs.len();
                this.refs = Some(Arc::new(refs));
                this.say(trf("File relations: {} · {} s", &[&group(n), &dec(t.elapsed().as_secs_f64(), 1)]), cx);
            })
            .ok();
        })
        .detach();
    }

    /// Finds the entries' names, off the UI thread, the first time a version of
    /// the game is opened. The library keeps the names it has until the user
    /// asks for the new ones.
    fn start_names(&mut self, job: Option<chomp_vfs::harvest::Job>, cx: &mut Context<Self>) {
        self.stop_names();
        self.names_found = 0;
        let Some(job) = job else { return };
        let progress = Arc::new(chomp_vfs::harvest::Progress::default());
        self.naming = Some(progress.clone());
        let is_current = |this: &Self, progress: &Arc<_>| this.naming.as_ref().is_some_and(|p| Arc::ptr_eq(p, progress));
        // Repaints the progress while it runs.
        let watched = progress.clone();
        cx.spawn(async move |this, cx| {
            let mut shown = None;
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let running = this.update(cx, |this, cx| {
                    let running = is_current(this, &watched);
                    if running && shown.replace(watched.percent()) != Some(watched.percent()) {
                        cx.notify();
                    }
                    running
                });
                if !running.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        let worker = progress.clone();
        cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async move { job.run(&worker).map(|names| job.named_by(&names)) }).await;
            this.update(cx, |this, cx| {
                if is_current(this, &progress) {
                    this.naming = None;
                    this.names_found = found.unwrap_or(0);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn stop_names(&mut self) {
        if let Some(progress) = self.naming.take() {
            progress.cancelled.store(true, Ordering::Relaxed);
        }
    }

    /// Opens the installation again, now with the names found.
    fn show_names(&mut self, cx: &mut Context<Self>) {
        self.names_found = 0;
        if let Some(dir) = self.lib.as_ref().map(|lib| lib.install.root.clone()) {
            self.open_folder(dir, false, cx);
        }
    }

    /// The name search in the bottom bar: its progress, then its result.
    fn names_note(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if self.indexing.is_some() {
            return None;
        }
        let row = |note: String| div().flex().flex_none().items_center().gap(px(10.)).text_size(px(12.)).text_color(t.text_muted).child(note);
        let button = |id: &'static str, label: &str| ui::button(t, id, label, Variant::Secondary).h(px(26.)).px(px(10.));
        if let Some(progress) = &self.naming {
            return Some(row(trf("Finding file names (first time only)… {}%", &[&progress.percent()])).child(
                button("names-stop", tr("Cancel")).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.stop_names();
                    cx.notify();
                })),
            ));
        }
        (self.names_found > 0).then(|| {
            row(trf("{} more files have names", &[&group(self.names_found)]))
                .child(button("names-show", tr("Reload to show")).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.show_names(cx))))
        })
    }

    /// Reads the text inside the entries, off the UI thread (cached per archive file).
    fn start_text(&mut self, job: chomp_vfs::textindex::Job, cx: &mut Context<Self>) {
        let lib = self.lib.clone();
        self.text_busy = true;
        cx.spawn(async move |this, cx| {
            let t = Instant::now();
            let text = cx.background_executor().spawn(async move { job.run() }).await;
            this.update(cx, |this, cx| {
                if this.lib.as_ref().map(Arc::as_ptr) != lib.as_ref().map(Arc::as_ptr) {
                    return;
                }
                this.text_busy = false;
                let n = text.lines();
                this.text = Some(Arc::new(text));
                this.say(trf("Text search: {} lines · {} s", &[&group(n), &dec(t.elapsed().as_secs_f64(), 1)]), cx);
                // A `text:` search typed meanwhile can now run.
                if this.query.split_whitespace().any(|w| Word::Text.value(&w.to_lowercase()).is_some()) {
                    this.refilter();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Shows entry `id` in the results: no filters, no scope.
    fn reveal(&mut self, id: u32, cx: &mut Context<Self>) {
        let before = self.current_id();
        self.reveal_only(id, cx);
        self.record_history(before);
    }

    /// `reveal`, without noting it in the history.
    fn reveal_only(&mut self, id: u32, cx: &mut Context<Self>) {
        self.query.clear();
        self.tree_sel = None;
        self.refilter();
        if let Some(ix) = self.hits.iter().position(|&hit| hit == id) {
            self.select(ix, cx);
        }
        cx.notify();
    }

    fn assets(&self) -> &[Asset] {
        self.lib.as_ref().map_or(&[], |l| &l.assets)
    }

    /// Plain substring search plus `tipo:` filters, over every row. The time
    /// is shown in the prompt bar: this is the budget the real index has to beat.
    fn refilter(&mut self) {
        self.anchor = None;
        let t = Instant::now();
        // Several type or format words add up: an entry may be any of them.
        let mut kinds: Vec<AssetKind> = Vec::new();
        let mut families: Option<Vec<u16>> = None;
        let mut names = None;
        let (mut only_world, mut only_fav) = (false, false);
        let mut words = Vec::new();
        // `text:` takes the rest of the query: words looked for inside the entries.
        let mut text_words: Option<Vec<String>> = None;
        for w in self.query.split_whitespace() {
            let w = w.to_lowercase();
            if let Some(tw) = &mut text_words {
                tw.push(w);
            } else if let Some(v) = Word::Text.value(&w) {
                text_words = Some(if v.is_empty() { Vec::new() } else { vec![v.to_string()] });
            } else if let Some(f) = Word::Format.value(&w) {
                // An unknown family matches nothing.
                let set = families.get_or_insert_with(Vec::new);
                set.extend(self.family_of(f).map(|i| i as u16));
            } else if let Some(k) = Word::Type.value(&w) {
                kinds.extend(kind_of_word(k));
            } else if let Some(n) = Word::Name.value(&w) {
                names = name_filter_of(n).or(names);
            } else if let Some(s) = Word::In.value(&w) {
                match browser_extras::scope_of_word(s) {
                    Some(browser_extras::Scope::World) => only_world = true,
                    Some(browser_extras::Scope::Favorites) => only_fav = true,
                    None => {}
                }
            } else {
                words.push(w);
            }
        }
        let range = match (self.tree_sel, &self.lib) {
            (Some(n), Some(l)) => n..=l.tree.nodes[n as usize].last,
            _ => 0..=u32::MAX,
        };
        let (n_fam, n_nodes) = self.lib.as_ref().map_or((0, 0), |l| (l.families.len(), l.tree.nodes.len()));
        let mut counts = Counts { families: vec![0; n_fam], ..Default::default() };
        let mut per_node = vec![0u32; n_nodes];
        let mut hits = Vec::new();
        // Each entry's first matching line; with no index yet, nothing matches.
        self.text_hits.clear();
        self.text_words = text_words.clone().unwrap_or_default();
        let text_on = text_words.as_ref().is_some_and(|w| !w.is_empty());
        if let (Some(tw), Some(text)) = (text_words.as_ref().filter(|w| !w.is_empty()), &self.text) {
            for h in text.search(tw) {
                self.text_hits.entry(h.item).or_insert(h.line);
            }
        }
        for (i, a) in self.assets().iter().enumerate() {
            if !words.is_empty() && self.lib.as_ref().is_some_and(|lib| !lib.matches_words(i as u32, a, &words)) {
                continue;
            }
            if text_on && !self.text_hits.contains_key(&(i as u32)) {
                continue;
            }
            if names.is_some_and(|n| n.excludes(a)) {
                continue;
            }
            // Until the world is counted, `in:world` leaves everything in.
            if only_world && self.world_pos.as_ref().is_some_and(|w| w.count(i as u32) == 0) {
                continue;
            }
            if only_fav && !self.fav_ids.contains(&(i as u32)) {
                continue;
            }
            let kind_ok = kinds.is_empty() || kinds.contains(&a.kind);
            let family_ok = families.as_ref().is_none_or(|f| f.contains(&a.family));
            let in_scope = range.contains(&a.archive);
            let veh_fam = self.lib.as_ref().and_then(|lib| lib.vehicle_family(i as u32));
            let veh_fam_ok = self.vehicle_families.is_empty() || veh_fam.is_some_and(|vf| self.vehicle_families.contains(&vf));
            let char_cls = self.lib.as_ref().and_then(|lib| lib.character_group(i as u32));
            let char_grp_ok = self.character_groups.is_empty()
                || char_cls.is_some_and(|(cg, _)| self.character_groups.contains(&cg));
            let animal_ok = self.animal_classes.is_empty()
                || char_cls.and_then(|(_, ac)| ac).is_some_and(|ac| self.animal_classes.contains(&ac));
            let sub_ok = veh_fam_ok && char_grp_ok && animal_ok;
            if in_scope && family_ok {
                counts.kinds[a.kind as usize] += 1;
                if let Some(vf) = veh_fam {
                    counts.vehicle_families[vf.index()] += 1;
                }
                if let Some((cg, ac)) = char_cls {
                    counts.character_groups[cg.index()] += 1;
                    if let Some(ac) = ac {
                        counts.animal_classes[ac.index()] += 1;
                    }
                }
            }
            if in_scope && kind_ok && sub_ok {
                if let Some(c) = counts.families.get_mut(a.family as usize) {
                    *c += 1;
                }
            }
            if kind_ok && family_ok && sub_ok {
                if let Some(c) = per_node.get_mut(a.archive as usize) {
                    *c += 1;
                }
                if in_scope {
                    hits.push(i as u32);
                }
            }
        }
        if !kinds.is_empty() || families.is_some() || !self.vehicle_families.is_empty() || !self.character_groups.is_empty() || !self.animal_classes.is_empty() || names.is_some() || !words.is_empty() || text_on || only_world || only_fav {
            let mut run = Vec::with_capacity(n_nodes + 1);
            run.push(0u32);
            for c in per_node {
                run.push(run.last().unwrap() + c);
            }
            counts.tree = Some(run);
        }
        self.sort_hits(&mut hits);
        self.hits = hits;
        self.counts = counts;
        self.filter_ms = t.elapsed().as_secs_f64() * 1000.;
        self.selected = if self.hits.is_empty() { None } else { Some(0) };
        self.list.scroll_to_item(0, ScrollStrategy::Top);
        self.find_text();
    }

    /// The family a query word names, in either language.
    fn family_of(&self, word: &str) -> Option<usize> {
        self.lib.as_ref()?.families.iter().position(|x| x.slug == word || slug(&tr_label(&x.name)) == word)
    }

    fn layout(&self, window: &Window) -> Layout {
        Layout::of(window, self.tree_w, self.detail_w, self.rail_w(), self.tree_hidden)
    }

    /// The side menu's width: none while it is hidden.
    fn rail_w(&self) -> f32 {
        if self.rail_hidden { 0. } else { RAIL }
    }

    fn toggle_rail(&mut self, cx: &mut Context<Self>) {
        self.rail_hidden = !self.rail_hidden;
        let _ = settings::set_bool_opt("rail_hidden", self.rail_hidden);
        cx.notify();
    }

    fn toggle_tree(&mut self, cx: &mut Context<Self>) {
        self.tree_hidden = !self.tree_hidden;
        let _ = settings::set_bool_opt("tree_hidden", self.tree_hidden);
        cx.notify();
    }

    /// Cards a grid row holds at the list's width.
    fn sort_hits(&self, hits: &mut [u32]) {
        let assets = self.assets();
        match self.sort_by {
            SortBy::Archive => hits.sort_unstable(),
            order => hits.sort_unstable_by(|&a, &b| {
                let (left, right) = (&assets[a as usize], &assets[b as usize]);
                let key = match order {
                    SortBy::Name => left.sort_name().cmp(right.sort_name()),
                    SortBy::Size => left.size.cmp(&right.size),
                    SortBy::Archive => unreachable!(),
                };
                (if self.sort_descending { key.reverse() } else { key }).then_with(|| a.cmp(&b))
            }),
        }
    }

    fn apply_sort(&mut self, order: SortBy, cx: &mut Context<Self>) {
        let selected = self.current_id();
        self.sort_descending = order != SortBy::Archive && self.sort_by == order && !self.sort_descending;
        self.sort_by = order;
        let mut hits = std::mem::take(&mut self.hits);
        self.sort_hits(&mut hits);
        self.selected = selected.and_then(|id| hits.iter().position(|&hit| hit == id));
        self.hits = hits;
        let row = self.selected.unwrap_or(0) / if self.grid { self.cols.max(1) } else { 1 };
        self.list.scroll_to_item(row, ScrollStrategy::Top);
        cx.notify();
    }

    fn grid_cols(&self, l: Layout) -> usize {
        (((l.list - 16.) / THUMB_SIZES[self.thumb_size(self.grid_size)].3).floor() as usize).max(1)
    }

    /// Follows the mouse while a panel edge or a scrollbar is held.
    fn drag_to(&mut self, e: &gpui::MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.drag else { return };
        if e.pressed_button != Some(gpui::MouseButton::Left) {
            self.end_drag();
            cx.notify();
            return;
        }
        let x = f32::from(e.position.x);
        let w = f32::from(window.viewport_size().width);
        match d {
            Drag::Tree => self.tree_w = Some((x - self.rail_w() - SPLIT / 2.).clamp(160., 600.)),
            Drag::Detail => self.detail_w = Some((w - x - SPLIT / 2.).clamp(300., 1400.)),
            Drag::Search => self.search_drag(e.position),
            Drag::FloatingPreview { start, bounds, resize } => {
                self.floating_preview = Some(bounds.dragged(e.position - start, resize, window.viewport_size()));
            }
            Drag::Volume(video) => self.drag_volume(video, e.position),
            Drag::Pane(pane, grab, start) => self.pane_h[pane as usize] = Some((start + grab - f32::from(e.position.y)).clamp(PANE_MIN, 2000.)),
            Drag::Thumb(bar, grab, start) => {
                let h = self.bar_handle(bar).0.borrow().base_handle.clone();
                let (view, max, _) = bar.extent(&h);
                if view > 0. && max > 0. {
                    let thumb = (view * view / (view + max)).max(24.);
                    let k = max / (view - thumb).max(1.);
                    bar.scroll(&h, (start + (bar.along(e.position) - grab) * k).clamp(0., max));
                }
            }
        }
        cx.notify();
    }

    fn end_drag(&mut self) {
        match self.drag.take() {
            Some(Drag::Tree) => {
                let _ = self.tree_w.map(|w| settings::set_width("tree", w));
            }
            Some(Drag::Detail) => {
                let _ = self.detail_w.map(|w| settings::set_width("detail", w));
            }
            Some(Drag::Pane(pane, ..)) => {
                let _ = self.pane_h[pane as usize].map(|h| settings::set_height(pane.name(), h));
            }
            Some(Drag::Volume(_)) => self.media.save(),
            _ => {}
        }
    }

    fn bar_handle(&self, bar: Bar) -> &UniformListScrollHandle {
        match bar {
            Bar::Results => &self.list,
            Bar::Viewer | Bar::ViewerX => &self.viewer_scroll,
            Bar::Pane(Pane::Tracks) => &self.tracks_scroll,
            Bar::Pane(Pane::Textures) => &self.textures_scroll,
        }
    }

    /// The handle between two panels.
    fn splitter(&self, t: &Theme, which: Drag, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = self.drag == Some(which);
        div()
            .id(if which == Drag::Tree { "split-tree" } else { "split-detail" })
            .w(px(SPLIT))
            .h_full()
            .flex_none()
            .cursor_col_resize()
            .when(on, |d| d.bg(t.accent))
            .when(!on, |d| d.hover(|s| s.bg(t.border)))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _: &gpui::MouseDownEvent, _, cx| {
                    this.drag = Some(which);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    /// A scrollbar over the right (or bottom) edge of a list: shows where the
    /// view is, and its thumb or track can be dragged or clicked.
    fn scrollbar(&self, t: &Theme, bar: Bar, cx: &mut Context<Self>) -> AnyElement {
        let h = self.bar_handle(bar).0.borrow().base_handle.clone();
        let (view, max, off) = bar.extent(&h);
        // The list's extent is only known once laid out, after this: when it
        // turns out different, draw again.
        let me = cx.entity_id();
        let settle = canvas(
            move |_, window, _| {
                let (v, m, _) = bar.extent(&h);
                if (v, m) != (view, max) {
                    window.on_next_frame(move |_, cx| cx.notify(me));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_0();
        if view <= 0. || max <= 0. {
            return settle.into_any_element();
        }
        let across = bar.sideways();
        let thumb = (view * view / (view + max)).max(24.);
        let top = off / max * (view - thumb);
        let held = matches!(self.drag, Some(Drag::Thumb(b, ..)) if b == bar);
        div()
            .id(match bar {
                Bar::Results => "bar-results",
                Bar::Viewer => "bar-viewer",
                Bar::ViewerX => "bar-viewer-x",
                Bar::Pane(Pane::Tracks) => "bar-tracks",
                Bar::Pane(Pane::Textures) => "bar-textures",
            })
            .absolute()
            .map(|d| if across { d.left_0().bottom_0().h(px(10.)).w_full() } else { d.top_0().right_0().w(px(10.)).h_full() })
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    let h = this.bar_handle(bar).0.borrow().base_handle.clone();
                    let (view, max, off) = bar.extent(&h);
                    let thumb = (view * view / (view + max)).max(24.);
                    let top = off / max.max(1.) * (view - thumb);
                    let y = bar.along(e.position - h.bounds().origin);
                    // On the track: jump so the thumb centers there, then drag.
                    let start = if y < top || y > top + thumb {
                        let o = ((y - thumb / 2.) / (view - thumb).max(1.) * max).clamp(0., max);
                        bar.scroll(&h, o);
                        o
                    } else {
                        off
                    };
                    this.drag = Some(Drag::Thumb(bar, bar.along(e.position), start));
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .map(|d| if across { d.bottom(px(2.)).left(px(top)).h(px(6.)).w(px(thumb)) } else { d.right(px(2.)).top(px(top)).w(px(6.)).h(px(thumb)) })
                    .rounded(px(3.))
                    .bg(if held { t.text_muted } else { t.text_faint.opacity(0.6) }),
            )
            .child(settle)
            .into_any_element()
    }

    /// A viewer's list with its scrollbar, under an edge that drags its
    /// height. Until dragged it takes `default`, or else what is left over. A
    /// height with no room gives way to the viewer's own minimum.
    fn pane(&self, t: &Theme, pane: Pane, default: Option<f32>, list: impl IntoElement, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let held = matches!(self.drag, Some(Drag::Pane(p, ..)) if p == pane);
        let cell = self.pane_box[pane as usize].clone();
        let (grip, lit) = (t.border, t.accent);
        let edge = div()
            .id(("pane-edge", pane as usize))
            .group("pane-edge")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w_full()
            .h(px(SPLIT + 4.))
            .cursor_row_resize()
            .child(div().w(px(48.)).h(px(3.)).rounded(px(2.)).bg(if held { lit } else { grip }).group_hover("pane-edge", move |s| s.bg(lit)))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    let height = f32::from(this.pane_box[pane as usize].get().size.height);
                    this.drag = Some(Drag::Pane(pane, f32::from(e.position.y), height));
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        let body = div()
            .relative()
            .min_h(px(PANE_MIN))
            .map(|d| match self.pane_h[pane as usize].or(default) {
                Some(h) => d.h(px(h)),
                None => d.flex_1(),
            })
            .rounded(px(2.))
            .border_1()
            .border_color(t.border)
            .overflow_hidden()
            .child(canvas(move |b, _, _| cell.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .child(list)
            .child(self.scrollbar(t, Bar::Pane(pane), cx));
        [edge.into_any_element(), body.into_any_element()]
    }

    fn current(&self) -> Option<&Asset> {
        self.current_id().map(|i| &self.assets()[i as usize])
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.hits.is_empty() {
            return;
        }
        let ix = ix.min(self.hits.len() - 1);
        self.selected = Some(ix);
        let row = if self.grid { ix / self.cols.max(1) } else { ix };
        self.list.scroll_to_item(row, ScrollStrategy::Top);
        cx.notify();
    }

    /// Up and down move a row: in the grid, a row of cards.
    fn move_by(&mut self, d: isize, cx: &mut Context<Self>) {
        let cur = self.selected.unwrap_or(0) as isize;
        let d = if self.grid { d * self.cols.max(1) as isize } else { d };
        self.select((cur + d).max(0) as usize, cx);
    }

    fn say(&mut self, s: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = s.into();
        cx.notify();
    }
}

/// What the viewers show of an entry: its decoded bytes (the start of big
/// ones) and, when they read as text, the text line by line.
#[derive(Clone)]
struct Preview {
    bytes: Arc<Vec<u8>>,
    /// Whether `bytes` is the whole entry.
    whole: bool,
    lines: Option<Arc<Vec<SharedString>>>,
    /// The longest line: how far the text scrolls sideways.
    widest: usize,
    /// What the text is, when it is not the file as is.
    note: Option<SharedString>,
    error: Option<SharedString>,
    /// Formats drawn as a picture (heightmaps), with a caption.
    picture: Option<(Arc<RenderImage>, SharedString)>,
    /// A texture dictionary's textures; `bytes` holds their pixels.
    textures: Option<Arc<Vec<chomp_vfs::texture::Texture>>>,
}

/// About how many columns a line takes: East Asian letters take two.
fn columns(line: &str) -> usize {
    if line.is_ascii() { line.len() } else { line.chars().map(|c| if c >= '\u{1100}' { 2 } else { 1 }).sum() }
}

/// The lines of entry `id`'s text that hold every word of a `text:` search.
struct Found {
    id: u32,
    words: Vec<String>,
    lines: Vec<u32>,
    /// Which of `lines` is shown.
    at: usize,
}

/// The lines holding every word (ASCII case ignored, as the index does), or
/// else the first that starts as `line`, the one the index found: long lines
/// are cut at different lengths here and there.
fn lines_with(lines: &[SharedString], words: &[String], line: &str) -> Vec<u32> {
    use rayon::prelude::*;
    let words: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
    let found: Vec<u32> = lines.par_iter().enumerate().filter(|(_, l)| {
        let l = l.to_ascii_lowercase();
        words.iter().all(|w| l.contains(w.as_str()))
    }).map(|(i, _)| i as u32).collect();
    let start: String = line.trim().chars().take(80).collect();
    if found.is_empty() && !start.is_empty() {
        return lines.iter().position(|l| l.contains(&start)).map(|i| i as u32).into_iter().collect();
    }
    found
}

/// Where `line` has any of the words, in order and apart.
fn marks(line: &str, words: &[String]) -> Vec<std::ops::Range<usize>> {
    let line = line.to_ascii_lowercase();
    let mut all: Vec<_> = words.iter().map(|w| w.to_ascii_lowercase()).filter(|w| !w.is_empty())
        .flat_map(|w| line.match_indices(w.as_str()).map(|(i, m)| i..i + m.len()).collect::<Vec<_>>()).collect();
    all.sort_by_key(|r| r.start);
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for r in all {
        match out.last_mut() {
            Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

#[cfg(test)]
#[test]
fn finds_and_marks_the_searched_words() {
    let lines: Vec<SharedString> = ["a Road", "nothing", "the road to the BEACH", "some very long line, cut"].into_iter().map(Into::into).collect();
    let words = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    assert_eq!(lines_with(&lines, &words(&["road"]), ""), [0, 2]);
    assert_eq!(lines_with(&lines, &words(&["beach", "ROAD"]), ""), [2]);
    assert_eq!(lines_with(&lines, &words(&["absent"]), "some very long"), [3]);
    assert!(lines_with(&lines, &words(&["absent"]), "").is_empty());
    assert_eq!(marks(&lines[2], &words(&["beach", "ROAD", "oad t"])), [4..10, 16..21]);
    assert!(marks("é", &words(&["road"])).is_empty());
}

const KINDS: [AssetKind; 10] = [AssetKind::Texture, AssetKind::Model, AssetKind::Vehicle, AssetKind::Character, AssetKind::Animation, AssetKind::Audio, AssetKind::Video, AssetKind::Script, AssetKind::Data, AssetKind::Archive];

/// The query's filter words, "type:texture" and "format:clip-dictionary",
/// read in either language and written in the interface's.
#[derive(Clone, Copy)]
enum Word {
    Type,
    Format,
    Text,
    /// "name:known" or "name:hash": entries with a name from the game's lists, or only a hash.
    Name,
    /// "in:world" or "in:favorites": only entries in the world, or starred.
    In,
}

impl Word {
    fn prefixes(self) -> [&'static str; 2] {
        match self {
            Word::Type => ["type:", "tipo:"],
            Word::Format => ["format:", "formato:"],
            Word::Text => ["text:", "texto:"],
            Word::Name => ["name:", "nome:"],
            Word::In => ["in:", "no:"],
        }
    }

    fn prefix(self) -> &'static str {
        tr(self.prefixes()[0])
    }

    /// What follows the prefix, when `w` (lowercased) is this word.
    fn value(self, w: &str) -> Option<&str> {
        self.prefixes().into_iter().find_map(|p| w.strip_prefix(p))
    }
}

/// The word a type goes by in the query.
fn kind_word(k: AssetKind) -> &'static str {
    match k {
        AssetKind::Texture => tr("texture"),
        AssetKind::Model => tr("model"),
        AssetKind::Animation => tr("animation"),
        AssetKind::Audio => tr("audio"),
        AssetKind::Video => tr("video"),
        AssetKind::Data => tr("data"),
        AssetKind::Archive => "archive",
        AssetKind::Vehicle => tr("vehicle"),
        AssetKind::Character => tr("character"),
        AssetKind::Script => "script",
    }
}

fn kind_of_word(w: &str) -> Option<AssetKind> {
    Some(match w {
        "texture" | "textura" => AssetKind::Texture,
        "model" | "modelo" => AssetKind::Model,
        "animation" | "animacao" | "animação" => AssetKind::Animation,
        "audio" | "áudio" => AssetKind::Audio,
        "video" | "vídeo" => AssetKind::Video,
        "data" | "dados" => AssetKind::Data,
        "archive" | "rpf" => AssetKind::Archive,
        "vehicle" | "veiculo" | "veículo" => AssetKind::Vehicle,
        "character" | "personagem" => AssetKind::Character,
        "script" => AssetKind::Script,
        _ => return None,
    })
}

/// Which entries "name:" keeps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NameFilter {
    /// Only entries whose name the game's lists give.
    Known,
    /// Only entries that show as their hash.
    Hash,
}

impl NameFilter {
    fn excludes(self, a: &Asset) -> bool {
        crate::data::is_hash_name(a) != (self == NameFilter::Hash)
    }

    /// The word the query uses, in the interface's language.
    fn word(self) -> &'static str {
        match self {
            NameFilter::Known => tr("known"),
            NameFilter::Hash => "hash",
        }
    }
}

fn name_filter_of(w: &str) -> Option<NameFilter> {
    match w {
        "known" | "conhecido" | "conhecidos" => Some(NameFilter::Known),
        "hash" | "hashes" => Some(NameFilter::Hash),
        _ => None,
    }
}

/// How many entries each filter choice would show, as of the last filtering.
#[derive(Default)]
struct Counts {
    /// Per type, in the scope, with the other filters.
    kinds: [u32; 10],
    /// Per vehicle family, in the scope, with the other filters.
    vehicle_families: [u32; 11],
    /// Per character group, in the scope, with the other filters.
    character_groups: [u32; 6],
    /// Per animal class, in the scope, with the other filters.
    animal_classes: [u32; 7],
    /// Per format family, in the scope, with the other filters.
    families: Vec<u32>,
    /// Running totals over the archive tree (an archive's subtree is a
    /// contiguous range), all filters applied; `None` with no filter.
    tree: Option<Vec<u32>>,
}

impl Counts {
    fn subtree(&self, first: u32, last: u32) -> Option<u32> {
        self.tree.as_ref().map(|t| t[last as usize + 1] - t[first as usize])
    }
}

/// Read on selection; the viewers offer to read the rest.
const PREVIEW_BYTES: u64 = 8 << 20;
/// tr("Load all") stops here.
const FULL_BYTES: u64 = 1 << 30;
/// Read whole without asking when a search found its words further in.
const FOUND_BYTES: u64 = 128 << 20;

impl Preview {
    fn load(lib: &Library, a: &Asset, limit: u64) -> Self {
        let path = lib.file_path(a);
        let want = a.size.min(limit);
        let whole = want == a.size;
        let decoded = if whole {
            a.read(&path)
        } else {
            chomp_vfs::read_entry_preview(&path, a.offset, a.stored, want, a.encoding.as_deref())
        }.map_err(|e| tr_error(&e.0));
        match decoded {
            Ok(b) => {
                let table = if whole && a.format.contains("localized text") { chomp_vfs::loctext::parse(&b).filter(|e| !e.is_empty()) } else { None };
                let (lines, note) = if let Some(table) = table {
                    let lines = table.into_iter().map(|e| SharedString::from(format!("{:08x}  {}", e.key, e.text.lines().collect::<Vec<_>>().join(" ")))).collect();
                    (Some(lines), Some(tr("Localized text: key and string").into()))
                } else if chomp_vfs::rbf::is_rbf(&b) {
                    match chomp_vfs::rbf::to_xml(&b) {
                        Ok(x) => (text_lines(x.as_bytes()), Some(tr("Binary XML (RBF0), converted").into())),
                        Err(e) if whole => (None, Some(trf("Binary XML (RBF0) unreadable: {}", &[&e]).into())),
                        Err(_) => (None, Some(tr("Binary XML (RBF0): load all to convert").into())),
                    }
                } else if chomp_vfs::pso::is_pso(&b) {
                    (Some(pso_lines(&b)), Some(tr("PSO metadata: the file's sections · fields by hash, see Hex").into()))
                } else if let Some(l) = text_lines(&b) {
                    (Some(l), None)
                } else {
                    match strings_of(&b) {
                        Some(l) => (Some(l), Some(tr("Text found in the binary").into())),
                        None => (None, None),
                    }
                };
                let (lines, note) = if a.format.contains("· script") {
                    match chomp_vfs::script::Script::read(&b).filter(|_| whole) {
                        Some(s) => (Some(script_lines(&s, natives_near(&path).as_deref(), lib)), Some(tr("Script: the natives it calls, by hash, then its code").into())),
                        None if !whole => (None, Some(tr("Load the complete file to list its code").into())),
                        None => (lines, note),
                    }
                } else if a.format.contains("clip dictionary") {
                    if whole {
                        match chomp_vfs::animation::dictionary(&b) {
                            Ok(dict) => {
                                let mut result: Vec<SharedString> = vec![dict.name.into(), "".into()];
                                for anim in dict.animations {
                                    result.push(anim.name.into());
                                    result.push(trf("{} frames · {} s · {} tracks · {} sequences", &[&anim.frames, &format!("{:.2}", anim.duration), &anim.tracks.len(), &anim.sequence_frames.len()]).into());
                                    result.push("".into());
                                }
                                (Some(result), Some(tr("Animation details; use Animation setup to play").into()))
                            }
                            Err(_) => (None, Some(tr("Animation details could not be read; see Hex").into())),
                        }
                    } else {
                        (None, Some(tr("Load the complete file to inspect animations").into()))
                    }
                } else { (lines, note) };
                let picture = heightmap_picture(&b);
                let (textures, lines, note) = if a.kind == AssetKind::Texture && whole {
                    match chomp_vfs::texture::dictionary(&b, a.size as usize) {
                        Ok(t) => (Some(Arc::new(t)), None, None),
                        Err(e) => (None, None, Some(trf("Texture dictionary unreadable: {}", &[&tr_error(&e)]).into())),
                    }
                } else {
                    (None, lines, note)
                };
                let widest = lines.iter().flatten().enumerate().max_by_key(|(_, l)| columns(l)).map_or(0, |(i, _)| i);
                Self { bytes: Arc::new(b), whole, lines: lines.map(Arc::new), widest, note, error: None, picture, textures }
            }
            Err(e) => Self { bytes: Default::default(), whole: false, lines: None, widest: 0, note: None, error: Some(e.into()), picture: None, textures: None },
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires a local game installation"]
fn finds_models_scripts_place() {
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let index = chomp_vfs::index_with_saved_names(&install, &chomp_vfs::Captures::default());
    let lib = Library::build(install, index);
    let t = std::time::Instant::now();
    let found = lib.scripted_placements();
    let mut kinds: HashMap<String, usize> = HashMap::new();
    for p in &found { *kinds.entry(format!("{:?}", lib.assets[p.asset as usize].kind)).or_default() += 1; }
    eprintln!("{} placements in {:?}: {kinds:?}", found.len(), t.elapsed());
    for p in found.iter().filter(|p| lib.assets[p.asset as usize].name.contains("mermaid")) {
        eprintln!("{} ({:?}, {}) at {:?} by {}", lib.assets[p.asset as usize].name, lib.assets[p.asset as usize].kind, lib.assets[p.asset as usize].format, p.position, lib.assets[p.script as usize].name);
    }
    assert!(found.len() > 300);
}

#[cfg(test)]
#[test]
#[ignore = "requires a local game installation"]
fn text_search_results_have_their_line_in_the_viewer() {
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let index = chomp_vfs::index_with_saved_names(&install, &chomp_vfs::Captures::default());
    let text = chomp_vfs::textindex::Job::new(&index, &["american".to_string()]).run();
    let lib = Library::build(install, index);
    assert!(lib.assets.iter().any(|a| a.kind == AssetKind::Script));
    // A line from the middle of each of some entries of every family.
    let mut seen: HashMap<u16, (u32, u32)> = HashMap::new();
    let mut missed = Vec::new();
    for (id, a) in lib.assets.iter().enumerate() {
        let lines = text.lines_of(id as u32);
        let done = seen.entry(a.family).or_default();
        if lines.is_empty() || done.0 >= 60 {
            continue;
        }
        done.0 += 1;
        let line = text.line((lines.start + lines.end) / 2);
        let words: Vec<String> = line.split_whitespace().take(3).map(str::to_ascii_lowercase).collect();
        let p = Preview::load(&lib, a, FULL_BYTES);
        if p.lines.as_ref().is_none_or(|l| lines_with(l, &words, line).is_empty()) {
            done.1 += 1;
            missed.push(format!("{} {} · {:?} · {}", a.format, a.name, p.note, line.chars().take(90).collect::<String>()));
        }
    }
    for (family, (n, bad)) in &seen {
        eprintln!("{:24} {n} read, {bad} without the line", lib.families[*family as usize].name);
    }
    eprintln!("{}", missed.iter().step_by(1 + missed.len() / 40).cloned().collect::<Vec<_>>().join("\n"));
    assert!(missed.is_empty(), "{} missed", missed.len());
}

#[cfg(test)]
#[test]
#[ignore = "requires a local game installation"]
fn previews_a_scripts_native_calls() {
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let index = chomp_vfs::index_with_saved_names(&install, &chomp_vfs::Captures::default());
    let lib = Library::build(install, index);
    let asset = lib.assets.iter().filter(|a| a.format.contains("· script")).max_by_key(|a| a.size).expect("a script");
    let preview = Preview::load(&lib, asset, FULL_BYTES);
    let lines = preview.lines.expect("native calls listed");
    eprintln!("{}", lines.iter().take(12).map(|l| l.to_string()).collect::<Vec<_>>().join("\n"));
    assert!(lines.len() > 100, "{} lines", lines.len());
    assert!(lines[3].len() >= 16 && u64::from_str_radix(&lines[3][..16], 16).is_ok(), "{}", lines[3]);
    // A script that places a model names it in its code.
    let placed = lib.scripted_placements().into_iter().find(|p| !crate::data::is_hash_name(&lib.assets[p.asset as usize])).expect("a placed model with a name");
    let lines = Preview::load(&lib, &lib.assets[placed.script as usize], FULL_BYTES).lines.expect("its code");
    let name = format!("; {}", lib.assets[placed.asset as usize].name);
    let at = lines.iter().position(|l| l.ends_with(&name)).expect("the model's name beside its key");
    eprintln!("{}", lines[at.saturating_sub(4)..].iter().take(14).map(|l| l.to_string()).collect::<Vec<_>>().join("\n"));
    let code = lines.iter().position(|l| l.contains("enter ")).expect("the code listed");
    eprintln!("{} lines\n{}", lines.len(), lines[code - 4..].iter().take(40).map(|l| l.to_string()).collect::<Vec<_>>().join("\n"));
}

#[cfg(test)]
#[test]
#[ignore = "requires the local Xbox 1.0.2.1 game installation"]
fn previews_encrypted_main_colortable() {
    let mut install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    install.archives.retain(|path| {
        matches!(path.to_str(), Some("anim.rpf" | "common.rpf" | "data.rpf"))
    });
    let index = chomp_vfs::index_with_saved_names(&install, &chomp_vfs::Captures::default());
    let lib = Library::build(install, index);
    let hash = chomp_vfs::rpf9::hash64("data/ui/loose/main_colortable");
    let asset = lib.assets.iter().find(|a| a.hash64 == Some(hash)).expect("main_colortable indexed");
    assert!(asset.format.contains("PSO metadata"));
    let path = lib.file_path(asset);
    let preview = Preview::load(&lib, asset, PREVIEW_BYTES);
    assert!(preview.whole, "{:?}", preview.error);
    assert_eq!(preview.bytes.len(), 48_232);
    assert!(preview.lines.as_ref().unwrap().iter().any(|line| line.starts_with("PSIN")));
    let exported = asset.read(&path).unwrap();
    assert_eq!(&*preview.bytes, &exported);
    assert!(chomp_vfs::pso::Document::parse(&exported).unwrap().root().is_some());
}

/// A PSO file's sections, one per line, then the text in it.
fn pso_lines(b: &[u8]) -> Vec<SharedString> {
    let mut out = vec![tr("PSO metadata (the RAGE parser's binary format)").into()];
    if let Some(r) = chomp_vfs::pso::root(b) {
        out.push(trf("Root structure: {}", &[&format!("{r:#010x}")]).into());
    }
    out.push("".into());
    for s in chomp_vfs::pso::sections(b) {
        out.push(format!("{}  {:#08x}  {:>10}  {}", s.tag, s.offset, human_size(s.size as u64), tr_label(chomp_vfs::pso::describe(&s.tag))).into());
    }
    if let Some(text) = strings_of(b).or_else(|| text_lines(b)) {
        out.extend(["".into(), tr("Text found in the binary").into()]);
        out.extend(text);
    }
    out
}

/// A heightmap drawn at least ~512 px across, and what it covers.
fn heightmap_picture(b: &[u8]) -> Option<(Arc<RenderImage>, SharedString)> {
    let m = chomp_vfs::pamh::parse(b).ok()?;
    let scale = (512 / m.width.max(m.height)).max(1);
    let (w, h, px) = m.picture(scale);
    let img = image::RgbaImage::from_raw(w as u32, h as u32, px)?;
    let (lo, hi) = m.range();
    let caption = trf(
        "Heightmap {}×{} · x {}…{} · y {}…{} · height {}…{} m",
        &[&m.width, &m.height, &dec(m.min[0] as f64, 0), &dec(m.max[0] as f64, 0), &dec(m.min[1] as f64, 0), &dec(m.max[1] as f64, 0), &dec(lo as f64, 0), &dec(hi as f64, 0)],
    );
    Some((Arc::new(RenderImage::new(vec![image::Frame::new(img)])), caption.into()))
}

/// Longest line kept, and most lines.
const LINE_CHARS: usize = 4000;
const MAX_LINES: usize = 1_000_000;

fn clip_line(l: &str) -> SharedString {
    let l = l.replace('\t', "    ");
    if l.chars().count() > LINE_CHARS { (l.chars().take(LINE_CHARS).collect::<String>() + "…").into() } else { l.into() }
}

/// The lines, when the bytes read as text.
/// The game's executable beside the archives, for the natives' hashes:
/// the first folder up from the archive that holds one.
fn natives_near(path: &std::path::Path) -> Option<Arc<chomp_vfs::script::Natives>> {
    static NEAR: std::sync::OnceLock<std::sync::Mutex<HashMap<std::path::PathBuf, Option<Arc<chomp_vfs::script::Natives>>>>> = std::sync::OnceLock::new();
    let mut near = NEAR.get_or_init(Default::default).lock().ok()?;
    for dir in path.ancestors().skip(1) {
        let found = near.entry(dir.to_path_buf()).or_insert_with(|| chomp_vfs::script::Natives::find(dir).map(Arc::new));
        if found.is_some() {
            return found.clone();
        }
    }
    None
}

/// A script's native calls, one line per native: its hash (or, without the
/// executable, where its handler is), the arguments it takes, what it
/// returns and how often it is called. Then its code, by function, when it
/// reads as instructions.
fn script_lines(s: &chomp_vfs::script::Script, natives: Option<&chomp_vfs::script::Natives>, lib: &Library) -> Vec<SharedString> {
    let mut count: HashMap<(u32, u8, u8), usize> = HashMap::new();
    for c in s.calls() {
        *count.entry((c.target, c.args, c.returns)).or_default() += 1;
    }
    let mut rows: Vec<(String, u8, u8, usize)> = count.into_iter().filter_map(|((target, args, returns), n)| {
        let name = match natives {
            Some(x) => format!("{:016x}", x.hash(target)?),
            None if args <= 32 && returns <= 8 => format!("handler +{target:#x}"),
            None => return None,
        };
        Some((name, args, returns, n))
    }).collect();
    rows.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.0.cmp(&b.0)));
    let calls: usize = rows.iter().map(|r| r.3).sum();
    let mut out: Vec<SharedString> = vec![
        trf("Script {} · {} bytes of code", &[&format!("{:08x}", s.name), &s.code.len()]).into(),
        trf("{} calls to {} natives", &[&calls, &rows.len()]).into(),
        "".into(),
    ];
    out.extend(rows.into_iter().map(|(name, args, returns, n)| SharedString::from(trf("{}  {} args → {}  ×{}", &[&name, &args, &returns, &n]))));
    if !s.is_readable() {
        out.extend(["".into(), tr("Its code is for a version of the game Chomp does not know").into()]);
        return out;
    }
    let mut wanted = s.constants();
    wanted.0.extend(s.modules.iter().map(|m| m.name));
    let (hashes, keys) = lib.names_of(&wanted);
    let names = chomp_vfs::script::ops::Names {
        native: &|t| natives?.hash(t),
        hash: &|h| hashes.get(&h).map(|n| n.to_string()),
        key: &|k| keys.get(&k).map(|n| n.to_string()),
    };
    let functions = s.functions();
    out.extend(["".into(), trf("Code · {} functions", &[&functions.len()]).into()]);
    for i in s.instructions() {
        if out.len() >= MAX_LINES {
            out.push(tr("The listing stops here: the script is too long").into());
            break;
        }
        if functions.contains(&i.at) {
            out.extend(["".into(), trf("Function {}", &[&format!("{:x}", i.at)]).into()]);
        }
        out.push(clip_line(&format!("{:>8x}  {}", i.at, s.text(i, &names))));
    }
    out
}

fn text_lines(b: &[u8]) -> Option<Vec<SharedString>> {
    let b = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b);
    let head = &b[..b.len().min(4096)];
    let printable = head.iter().filter(|&&c| c >= 0x20 || c == b'\n' || c == b'\r' || c == b'\t').count();
    if head.is_empty() || printable * 100 < head.len() * 97 {
        return None;
    }
    Some(String::from_utf8_lossy(b).lines().take(MAX_LINES).map(clip_line).collect())
}

/// Binaries that carry a lot of text (localized strings, names, paths):
/// their readable runs, when they make up a good part of the bytes.
fn strings_of(b: &[u8]) -> Option<Vec<SharedString>> {
    let mut runs: Vec<SharedString> = Vec::new();
    let mut covered = 0;
    let s = String::from_utf8_lossy(b);
    for run in s.split(|c: char| c.is_control() || c == '\u{fffd}') {
        let run = run.trim();
        if !wordy(run) {
            continue;
        }
        covered += run.len();
        if runs.len() < MAX_LINES {
            runs.push(clip_line(run));
        }
    }
    if b.is_empty() || covered * 100 < b.len() * 10 || runs.len() < 3 {
        return None;
    }
    Some(runs)
}

/// Reads like words or a name, not like bytes that happen to be printable.
fn wordy(run: &str) -> bool {
    let n = run.chars().count();
    let letters: Vec<char> = run.chars().filter(|c| c.is_alphabetic()).collect();
    let mut distinct: Vec<char> = run.chars().collect();
    distinct.sort_unstable();
    distinct.dedup();
    if n < 4 || distinct.len() < 3 || letters.len() * 2 < n {
        return false;
    }
    let vowels = letters.iter().filter(|c| "aeiouyáéíóúâêôãõàAEIOUYÁÉÍÓÚÂÊÔÃÕÀ".contains(**c)).count();
    let plausible = (20..=70).contains(&(vowels * 100 / letters.len().max(1)));
    // Mixed case after the first letter ("HmHFjn") is how noise looks.
    let tail: Vec<char> = letters.iter().skip(1).copied().collect();
    let one_case = tail.iter().all(|c| c.is_lowercase()) || tail.iter().all(|c| c.is_uppercase());
    let separated = run.contains(|c: char| c.is_whitespace() || "_/.@:-".contains(c));
    plausible && (separated || (one_case && n >= 5))
}

/// What the bytes at `at` read as, for the hex view's inspector.
fn inspect(b: &[u8], at: usize) -> Vec<(&'static str, String)> {
    let get = |n: usize| -> Option<Vec<u8>> { b.get(at..at + n).map(<[u8]>::to_vec) };
    let mut out = vec![("Offset", format!("{at:#x} · {at}"))];
    if let Some(v) = get(1) {
        let c = v[0];
        let ch = if (0x20..0x7f).contains(&c) { format!("'{}'", c as char) } else { "·".into() };
        out.push(("Byte", format!("{c:#04x} · {c} · {} · {ch} · {c:08b}", c as i8)));
    }
    if let Some(v) = get(2) {
        let (le, be) = (u16::from_le_bytes([v[0], v[1]]), u16::from_be_bytes([v[0], v[1]]));
        out.push(("16 bits", format!("{le} · {} (LE) · {be} (BE)", le as i16)));
    }
    if let Some(v) = get(4) {
        let a: [u8; 4] = v.try_into().unwrap();
        let (le, be) = (u32::from_le_bytes(a), u32::from_be_bytes(a));
        out.push(("32 bits", format!("{le} · {} · {le:#010x} (LE) · {be} (BE)", le as i32)));
        out.push(("float", format!("{} (LE) · {} (BE)", f32::from_le_bytes(a), f32::from_be_bytes(a))));
    }
    if let Some(v) = get(8) {
        let a: [u8; 8] = v.try_into().unwrap();
        let le = u64::from_le_bytes(a);
        out.push(("64 bits", format!("{le} · {le:#018x} (LE)")));
        out.push(("double", format!("{} (LE)", f64::from_le_bytes(a))));
    }
    let text: String = b[at..b.len().min(at + 32)].iter().map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '·' }).collect();
    out.push((tr("Text"), text));
    out
}

impl Chomp {
    fn current_id(&self) -> Option<u32> {
        if let Some(asset) = self.world_selected_asset() {
            return Some(asset);
        }
        self.selected.and_then(|s| self.hits.get(s)).copied()
    }

    /// Loads the selected entry's preview off the UI thread, once per selection.
    fn ensure_preview(&mut self, cx: &mut Context<Self>) {
        let id = self.current_id();
        if id == self.preview_for {
            return;
        }
        self.preview_for = id;
        self.preview_generation = self.preview_generation.wrapping_add(1);
        let generation = self.preview_generation;
        self.hex_sel = None;
        self.viewer_scroll.0.borrow().base_handle.set_offset(point(px(0.), px(0.)));
        self.clear_media();
        self.set_preview(None, cx);
        let (Some(id), Some(lib)) = (id, self.lib.clone()) else {
            self.release_model();
            return;
        };
        self.find_uses(id, generation, cx);
        // An assembly has no bytes of its own: it is shown put together.
        if lib.assembly(id).is_some() {
            self.start_model(id, lib, cx);
            return;
        }
        if is_clip(&lib.assets[id as usize]) || is_scene(&lib.assets[id as usize]) {
            // After a pause, so that arrowing past clips loads none of them.
            self.start_animation(Duration::from_millis(150), cx);
        } else if is_model(&lib.assets[id as usize]) || (bvh_ui::is_bvh(&lib.assets[id as usize]) && lib.bvh.contains_key(&id)) {
            self.start_model(id, lib.clone(), cx);
        } else {
            self.release_model();
        }
        if lib.assets[id as usize].format.as_ref() == "Bink 2" {
            self.start_video(id, lib.clone(), cx);
        }
        if lib.assets[id as usize].format.ends_with("audio") {
            self.start_sounds(id, lib.clone(), cx);
        }
        cx.spawn(async move |this, cx| {
            let a = lib.assets[id as usize].clone();
            let p = cx.background_executor().spawn(async move { Preview::load(&lib, &a, PREVIEW_BYTES) }).await;
            this.update(cx, |this, cx| {
                if this.preview_generation == generation {
                    this.set_preview(Some((id, p)), cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Reads what entry `id` cites, while the full relations are not there.
    fn find_uses(&mut self, id: u32, generation: u64, cx: &mut Context<Self>) {
        let Some(job) = self.refs_job.clone().filter(|_| self.refs.is_none()) else { return };
        cx.spawn(async move |this, cx| {
            let uses = cx.background_executor().spawn(async move { job.uses_of(id) }).await;
            this.update(cx, |this, cx| {
                if this.preview_generation == generation {
                    this.entry_uses = Some((id, uses));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// What entry `id` cites, if known.
    fn uses_of(&self, id: u32) -> Option<&[u32]> {
        match &self.refs {
            Some(r) => Some(r.uses(id)),
            None => self.entry_uses.as_ref().filter(|u| u.0 == id).map(|u| u.1.as_slice()),
        }
    }

    fn clear_media(&mut self) {
        if let Some(old) = self.video.take() {
            self.stale.extend(old.image);
        }
        self.sounds = None;
        self.drop_texture();
        self.drop_model();
    }

    fn set_preview(&mut self, p: Option<(u32, Preview)>, cx: &mut Context<Self>) {
        if let Some((_, old)) = std::mem::replace(&mut self.preview, p) {
            self.stale.extend(old.picture.map(|(img, _)| img));
        }
        let keep = self.tex.as_ref().map_or(0, |t| t.index);
        self.drop_texture();
        if self.preview.as_ref().is_some_and(|(_, p)| p.textures.as_ref().is_some_and(|t| !t.is_empty())) {
            self.show_texture(keep, cx);
        }
        self.find_text();
        // Found past the part that was read: read the rest.
        let cut = self.preview.as_ref().filter(|(_, p)| !p.whole && p.error.is_none()).map(|p| p.0);
        if let Some(id) = cut
            && self.found.is_none()
            && self.text_hits.contains_key(&id)
            && self.assets().get(id as usize).is_some_and(|a| a.size <= FOUND_BYTES)
        {
            self.load_all(cx);
        }
    }

    /// Finds the words of the `text:` search in the shown text and goes to
    /// the first, unless they were found already.
    fn find_text(&mut self) {
        let old = self.found.take();
        let Some((id, p)) = self.preview.as_ref().filter(|(id, _)| self.current_id() == Some(*id)) else { return };
        let id = *id;
        let (Some(lines), Some(&hit), Some(text)) = (&p.lines, self.text_hits.get(&id), &self.text) else { return };
        let lines = lines_with(lines, &self.text_words, text.line(hit));
        if lines.is_empty() {
            return;
        }
        let same = old.filter(|f| f.id == id && f.words == self.text_words);
        let at = same.as_ref().map_or(0, |f| f.at.min(lines.len() - 1));
        self.found = Some(Found { id, words: self.text_words.clone(), lines, at });
        if same.is_none() {
            self.detail_tab = 0;
            self.show_found();
        }
    }

    /// Scrolls the text to the shown match, sideways too when it is far in.
    fn show_found(&self) {
        let (Some(f), Some((_, p))) = (&self.found, &self.preview) else { return };
        let Some(lines) = &p.lines else { return };
        let row = f.lines[f.at] as usize;
        let before = marks(&lines[row], &f.words).first().map_or(0, |m| lines[row][..m.start].chars().count());
        let scroll = &self.viewer_scroll.0.borrow().base_handle.clone();
        let view = Some(f32::from(scroll.bounds().size.width)).filter(|&w| w > 0.).unwrap_or(400.);
        let x = (before as f32 + lines.len().to_string().len() as f32 + 1.) * self.view_font * 0.62;
        scroll.set_offset(point(px(if x > view * 0.7 { view * 0.4 - x } else { 0. }), scroll.offset().y));
        self.viewer_scroll.scroll_to_item(row, ScrollStrategy::Center);
    }

    /// Goes to the next match, or the one before, around the ends.
    fn step_found(&mut self, by: isize, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.found {
            f.at = (f.at as isize + by).rem_euclid(f.lines.len() as isize) as usize;
            self.show_found();
            cx.notify();
        }
    }

    fn drop_texture(&mut self) {
        if let Some(Ok(img)) = self.tex.take().and_then(|t| t.image) {
            self.stale.push(img);
        }
    }

    /// Shows texture `index` of the shown dictionary, from its first layer.
    fn show_texture(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(texs) = self.preview.as_ref().and_then(|(_, p)| p.textures.as_ref()) else { return };
        let index = index.min(texs.len().saturating_sub(1));
        let normal = texs.get(index).and_then(|t| chomp_vfs::texture::Codec::of(t.format)).is_some_and(channels_ui::two_channel);
        self.drop_texture();
        // The list keeps the shown texture in sight.
        self.textures_scroll.scroll_to_item(index, ScrollStrategy::Top);
        self.decode_texture(index, 0, 0, normal, cx);
    }

    fn step_texture(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(n) = self.shown_preview().and_then(|p| p.textures.as_ref()).map(|t| t.len()) else { return };
        let cur = self.tex.as_ref().map_or(0, |t| t.index);
        let i = (cur as isize + by).clamp(0, n as isize - 1) as usize;
        if i != cur {
            self.show_texture(i, cx);
            cx.notify();
        }
    }

    /// Reads the whole selected entry into the viewers.
    fn load_all(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(lib)) = (self.current_id(), self.lib.clone()) else { return };
        let generation = self.preview_generation;
        self.say(tr("Loading the whole file…"), cx);
        cx.spawn(async move |this, cx| {
            let a = lib.assets[id as usize].clone();
            let p = cx.background_executor().spawn(async move { Preview::load(&lib, &a, FULL_BYTES) }).await;
            this.update(cx, |this, cx| {
                if this.preview_generation == generation {
                    this.set_preview(Some((id, p)), cx);
                    this.status = "".into();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens the video off the UI thread, then repaints whenever a new picture is ready.
    fn start_video(&mut self, id: u32, lib: Arc<Library>, cx: &mut Context<Self>) {
        let generation = self.preview_generation;
        cx.spawn(async move |this, cx| {
            let a = lib.assets[id as usize].clone();
            let path = lib.file_path(&a);
            let source = cx.background_executor().spawn(async move { Source::open(&path, &a) }).await;
            let ok = this
                .update(cx, |this, cx| {
                    if this.preview_generation != generation {
                        return false;
                    }
                    this.video = Some(match source {
                        Ok(s) => Video { id, player: Some(this.media.start_player(s)), image: None, error: None, bar: Default::default(), seen: Default::default(), subtitles: Vec::new() },
                        Err(e) => Video { id, player: None, image: None, error: Some(e.into()), bar: Default::default(), seen: Default::default(), subtitles: Vec::new() },
                    });
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !ok {
                return;
            }
            // Beside the playback loop: the first read must not hold the pictures.
            let source = lib.clone();
            let read = cx.background_executor().spawn(async move { subs_ui::tracks(&source, &source.assets[id as usize]) });
            this.update(cx, |_, cx| {
                cx.spawn(async move |this, cx| {
                    let tracks = read.await;
                    this.update(cx, |this, cx| {
                        if this.preview_generation == generation
                            && let Some(v) = this.video.as_mut()
                        {
                            v.subtitles = tracks;
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            })
            .ok();
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(8)).await;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.preview_generation != generation {
                            return false;
                        }
                        let Some(v) = this.video.as_mut() else { return false };
                        let Some(p) = v.player.as_mut() else { return false };
                        let mut changed = false;
                        if let Some(pic) = p.take_new() {
                            if let Some(img) = image::RgbaImage::from_raw(pic.width, pic.height, pic.bgra) {
                                let new = Arc::new(RenderImage::new(vec![image::Frame::new(img)]));
                                if let Some(old) = v.image.replace(new) {
                                    this.stale.push(old);
                                }
                                changed = true;
                            }
                        }
                        let p = v.player.as_ref().unwrap();
                        let state = (p.position(), p.paused(), p.error().is_some());
                        if state != v.seen {
                            v.seen = state;
                            changed = true;
                        }
                        if changed {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        let current = self.current_id();
        if let Some(p) = self.model.as_mut().filter(|m| Some(m.id) == current).and_then(|m| m.playback.as_mut()) {
            p.toggle();
            cx.notify();
        } else if let Some(p) = self.video.as_ref().and_then(|v| v.player.as_ref()) {
            p.toggle();
            cx.notify();
        } else if let Some(v) = self.sounds.as_ref().and_then(|s| s.voice.as_ref()) {
            v.toggle();
            cx.notify();
        }
    }

    /// Opens the selected sound bank off the UI thread, then shows its first sound.
    fn start_sounds(&mut self, id: u32, lib: Arc<Library>, cx: &mut Context<Self>) {
        self.sounds = Some(Sounds { id, bank: None, error: None, index: 0, together: false, clip: None, peaks: Vec::new(), voice: None, wave: Default::default(), seen: (0, true) });
        cx.spawn(async move |this, cx| {
            let a = lib.assets[id as usize].clone();
            let path = lib.file_path(&a);
            let bank = cx.background_executor().spawn(async move { sound::Bank::open(&path, &a) }).await;
            this.update(cx, |this, cx| {
                let Some(s) = this.sounds.as_mut().filter(|s| s.id == id) else { return };
                match bank {
                    Ok(b) => {
                        s.bank = Some(Arc::new(b));
                        this.pick_sound(0, cx);
                    }
                    Err(e) => s.error = Some(e.into()),
                }
                cx.notify();
            })
            .ok();
            // Repaints while a sound plays.
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(33)).await;
                let alive = this
                    .update(cx, |this, cx| {
                        let Some(s) = this.sounds.as_mut().filter(|s| s.id == id) else { return false };
                        if let Some(v) = s.voice.as_ref() {
                            let state = ((v.secs() * 30.) as u64, v.paused.load(std::sync::atomic::Ordering::Relaxed));
                            if state != s.seen {
                                s.seen = state;
                                cx.notify();
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// Shows the bank's sound `i`, decoding it off the UI thread.
    fn pick_sound(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(s) = self.sounds.as_mut() else { return };
        let Some(bank) = s.bank.clone() else { return };
        if i >= bank.sounds.len() {
            return;
        }
        let together = s.together;
        let (id, playing) = (s.id, s.voice.as_ref().is_some_and(|v| !v.paused.load(std::sync::atomic::Ordering::Relaxed)));
        s.index = i;
        // The list keeps the shown track in sight.
        let row = if s.together { 0 } else { i + usize::from(bank.channels) };
        self.tracks_scroll.scroll_to_item(row, ScrollStrategy::Top);
        s.clip = None;
        s.voice = None;
        s.peaks.clear();
        self.segment = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let clip = cx
                .background_executor()
                .spawn(async move {
                    let c = if together {
                        sound::for_listening(sound::decode_channels(&bank.bytes, &bank.sounds)?)
                    } else {
                        sound::decode(&bank.bytes, &bank.sounds[i])?
                    };
                    let peaks = c.peaks(720);
                    Ok::<_, String>((Arc::new(c), peaks))
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(s) = this.sounds.as_mut().filter(|s| s.id == id && s.index == i && s.together == together) else { return };
                match clip {
                    Ok((c, peaks)) => {
                        s.peaks = peaks;
                        match Voice::start(c.clone()) {
                            Ok(v) => {
                                // Keeps playing when moving through the bank.
                                v.paused.store(!playing, std::sync::atomic::Ordering::Relaxed);
                                this.media.apply_voice(&v);
                                s.voice = Some(v);
                            }
                            Err(e) => s.error = Some(trf("audio: {}", &[&e]).into()),
                        }
                        s.clip = Some(Ok(c));
                    }
                    Err(e) => s.clip = Some(Err(e.into())),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Left and right: through a sound bank, else across the grid.
    fn step_side(&mut self, by: isize, cx: &mut Context<Self>) {
        let current = self.current_id();
        let clips = self.model.as_ref().filter(|m| Some(m.id) == current).and_then(|m| m.playback.as_ref());
        if let Some(p) = clips.filter(|p| p.latest.lock().unwrap().count > 1) {
            p.step(by);
            cx.notify();
        } else if self.sounds.as_ref().is_some_and(|s| s.bank.is_some()) {
            self.step_sound(by, cx);
        } else if self.tex.is_some() {
            self.step_texture(by, cx);
        } else if self.grid {
            let cur = self.selected.unwrap_or(0) as isize;
            self.select((cur + by).max(0) as usize, cx);
        }
    }

    fn step_sound(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(s) = self.sounds.as_ref() else { return };
        let Some(n) = s.bank.as_ref().map(|b| b.sounds.len()) else { return };
        let i = (s.index as isize + by).clamp(0, n as isize - 1) as usize;
        if i != s.index {
            if let Some(s) = self.sounds.as_mut() {
                s.together = false;
            }
            self.pick_sound(i, cx);
        }
    }

    /// Writes the selected entry, decoded: where the user picks, or under the
    /// output folder in folders named after the archive path.
    fn extract(&mut self, cx: &mut Context<Self>) {
        if self.export_default(cx) {
            return;
        }
        let (Some(id), Some(lib)) = (self.current_id(), self.lib.clone()) else { return };
        let a = lib.assets[id as usize].clone();
        let ext = chomp_vfs::extension(&a.format);
        let base = a.name.rsplit('/').next().unwrap_or(&a.name).to_string();
        // Names that carry their own extension keep it.
        let file = if base.contains('.') || ext.is_empty() { base } else { format!("{base}.{ext}") };
        let asset = a.clone();
        self.save_as(&asset, file, cx, move |this, dest, cx| this.write_entry(lib, id, dest, cx));
    }

    fn export_glb(&mut self, assembled: bool, cx: &mut Context<Self>) {
        let (Some(id), Some(lib)) = (self.current_id(), self.lib.clone()) else { return };
        let skeleton_id = self.anim_ref[0].or_else(|| crate::animation_playback::human_reference(&lib).map(|x| x.0));
        let a = lib.assets[id as usize].clone();
        let mut ids = if assembled { self.glb_pieces.clone() } else { Vec::new() };
        if !ids.contains(&id) { ids.push(id); }
        let pieces: Vec<_> = ids.into_iter().map(|id| lib.assets[id as usize].clone()).collect();
        let suffix = if assembled { "-assembled" } else { "" };
        let file = format!("{}{suffix}.glb", a.name.rsplit('/').next().unwrap_or(&a.name));
        let asset = a.clone();
        let variant = self.active_vehicle_variant(id);
        self.save_as(&asset, file, cx, move |_, dest, cx| Self::write_glb(lib, a, pieces, skeleton_id, None, None, variant, None, dest, cx));
    }

    /// Saves every part of the character the current entry belongs to, each
    /// its own object, on the character's own skeleton when it has one:
    /// `as_shown` in the preview, or as the files store it (for mods).
    fn export_character_glb(&mut self, as_shown: bool, cx: &mut Context<Self>) {
        let (Some(id), Some(lib)) = (self.current_id(), self.lib.clone()) else { return };
        // A vehicle: its body, named after it.
        if let Some(asm) = lib.assembly(id).filter(|a| matches!(a.source, chomp_vfs::assembly::Source::Vehicle(_))) {
            let pieces: Vec<Asset> = asm.parts.iter().filter_map(|&k| lib.assets.get(k as usize).cloned()).collect();
            let Some(mut named) = pieces.first().cloned() else { return };
            named.name = asm.name.clone().into();
            let a = lib.assets[id as usize].clone();
            let file = format!("{}.glb", asm.name);
            let variant = self.active_vehicle_variant(id);
            self.save_as(&a, file, cx, move |_, dest, cx| Self::write_glb(lib, named, pieces, None, None, None, variant, None, dest, cx));
            return;
        }
        let Some(c) = lib.character_of(id) else { return };
        // The character's rig is looked for when writing (see write_glb).
        let skeleton_id = self.anim_ref[0].or_else(|| crate::animation_playback::human_reference(&lib).map(|x| x.0));
        // Each part's finest drawable is picked when writing (using the active outfit, hair & beard variation when selected).
        let (selected_outfit, chosen) = self
            .model
            .as_ref()
            .filter(|m| m.id == id)
            .and_then(|m| m.character_variants.as_ref())
            .map_or((None, HashMap::new()), |cv| (cv.selected_outfit(), cv.chosen.clone()));
        let parts = character_parts_for_selection(&lib, &mut ModelTextures::new(&lib), c, selected_outfit, &chosen);
        let pieces: Vec<Asset> = parts.iter().flat_map(|p| p.0.iter().filter_map(|&l| lib.assets.get(l as usize).cloned())).collect();
        let groups: Vec<usize> = parts.iter().map(|p| p.0.iter().filter(|&&l| (l as usize) < lib.assets.len()).count()).collect();
        let looks: Vec<Look> = parts.iter().map(|p| p.1.clone()).collect();
        let grooms = (character_grooms(&lib, &parts), groom_colours(&lib, &parts));
        let shown = as_shown.then(|| lib.characters.list.iter().position(|x| x.name == c.name)).flatten()
            .map(|character| glb_look::AsShown { character, selected: selected_outfit, parts });
        let file = if as_shown { format!("{}.glb", c.name) } else { format!("{}-mod.glb", c.name) };
        let a = lib.assets[id as usize].clone();
        let mut named = a.clone();
        named.name = c.name.clone().into();
        self.save_as(&a, file, cx, move |_, dest, cx| Self::write_glb(lib, named, pieces, skeleton_id, Some((groups, looks)), Some(grooms), VehicleVariantChoice::default(), shown, dest, cx));
    }

    fn active_vehicle_variant(&self, id: u32) -> VehicleVariantChoice {
        self.model
            .as_ref()
            .filter(|m| m.id == id)
            .and_then(|m| m.vehicle_variants.as_ref())
            .map(|vv| VehicleVariantChoice {
                paint: vv.paints.get(vv.paint_idx).map(|p| p.look),
                wheel_style: vv.wheel_idx,
                livery: vv.livery_idx,
                wear: vv.wear_idx,
                keep_textures: false,
            })
            .unwrap_or_default()
    }

    /// With `groups` (a whole character), `pieces` holds each part's levels
    /// of detail, `groups` how many each and how each looks (the body
    /// regions hidden in it, its hue); the finest of each is written, as its own object,
    /// as the preview shows it with `shown`.
    #[allow(clippy::too_many_arguments)]
    fn write_glb(lib: Arc<Library>, a: Asset, pieces: Vec<Asset>, skeleton_id: Option<u32>, groups: Option<(Vec<usize>, Vec<Look>)>, grooms: Option<(Vec<u32>, GroomColours)>, variant: VehicleVariantChoice, shown: Option<glb_look::AsShown>, dest: std::path::PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let out = dest.clone();
            let result = cx.background_executor().spawn(async move {
                let separate = groups.is_some();
                let pieces = match &groups {
                    Some((groups, _)) => finest(&lib, &pieces, groups),
                    None => pieces,
                };
                let looks = groups.map(|g| g.1).unwrap_or_default();
                let skeleton_id = if separate { character_skeleton(&lib, &a.name, &pieces).or(skeleton_id) } else { skeleton_id };
                let (bytes, missing) = encode_glb_with_variant(&lib, &a.name, &pieces, skeleton_id, separate, &looks, grooms.and_then(|(g, colours)| hair_guides(&lib, &g, &colours)), variant, shown.as_ref())?;
                if let Some(d) = out.parent() {
                    std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                }
                std::fs::write(out, bytes).map_err(|e| e.to_string())?;
                Ok::<usize, String>(missing)
            }).await;
            this.update(cx, |this, cx| {
                let message = match result {
                    Ok(missing) => {
                        let mut message = trf("GLB saved · {}", &[&dest.display()]);
                        if missing > 0 {
                            message += &trf(" · {} bones not found in any skeleton, placed by their vertices", &[&missing]);
                        }
                        message
                    }
                    Err(e) => trf("GLB export failed: {}", &[&tr_error(&e)]),
                };
                this.say(message, cx);
            }).ok();
        }).detach();
    }

    /// Saves the selected video as MP4; while one is being made, stops it.
    fn export_mp4(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.mp4.as_ref() {
            p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        let (Some(id), Some(lib)) = (self.current_id(), self.lib.clone()) else { return };
        let a = lib.assets[id as usize].clone();
        let base = a.name.rsplit('/').next().unwrap_or(&a.name);
        let file = format!("{}.mp4", base.strip_suffix(".bk2").unwrap_or(base));
        self.save_as(&a, file, cx, move |this, dest, cx| this.write_mp4(lib, id, dest, cx));
    }

    fn write_mp4(&mut self, lib: Arc<Library>, id: u32, dest: std::path::PathBuf, cx: &mut Context<Self>) {
        // A second save dialog may have been open.
        if self.mp4.is_some() {
            return;
        }
        let a = lib.assets[id as usize].clone();
        let progress = Arc::new(mp4::Progress::default());
        self.mp4 = Some(progress.clone());
        self.say(trf("Exporting {}…", &[&a.name]), cx);
        // Repaints the button's percentage while it runs.
        let watched = progress.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                let running = this.update(cx, |this, cx| {
                    let running = this.mp4.as_ref().is_some_and(|p| Arc::ptr_eq(p, &watched));
                    if running {
                        cx.notify();
                    }
                    running
                });
                if !running.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let path = lib.file_path(&a);
            let out = dest.clone();
            let r = cx
                .background_executor()
                .spawn(async move {
                    let source = Source::open(&path, &a)?;
                    mp4::export(&source, &out, &progress)
                })
                .await;
            this.update(cx, |this, cx| {
                this.mp4 = None;
                let msg = match r {
                    Ok(x) => {
                        let mut msg = trf("MP4 saved · {} · {}", &[&human_size(x.bytes), &dest.display()]);
                        if x.bad_frames > 0 || x.bad_tracks > 0 {
                            msg += &trf(" · with faults: {} frames, {} audio tracks", &[&x.bad_frames, &x.bad_tracks]);
                        }
                        msg
                    }
                    Err(e) => trf("MP4 export failed: {}", &[&e]),
                };
                this.say(msg, cx);
            })
            .ok();
        })
        .detach();
    }

    fn write_entry(&mut self, lib: Arc<Library>, id: u32, dest: std::path::PathBuf, cx: &mut Context<Self>) {
        let a = lib.assets[id as usize].clone();
        self.extracting += 1;
        self.say(trf("Extracting {}…", &[&a.name]), cx);
        cx.spawn(async move |this, cx| {
            let path = lib.file_path(&a);
            let out = dest.clone();
            let r = cx
                .background_executor()
                .spawn(async move {
                    let data = a.read(&path).map_err(|e| tr_error(&e.0))?;
                    if let Some(d) = out.parent() {
                        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                    }
                    std::fs::write(&out, &data).map_err(|e| e.to_string())?;
                    Ok::<usize, String>(data.len())
                })
                .await;
            this.update(cx, |this, cx| {
                this.extracting -= 1;
                let msg = match r {
                    Ok(n) => trf("Extracted · {} · {}", &[&human_size(n as u64), &dest.display()]),
                    Err(e) => trf("Extract failed: {}", &[&e]),
                };
                this.say(msg, cx);
            })
            .ok();
        })
        .detach();
    }

    fn choose_extract_dir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("Choose the output folder").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| {
                let _ = settings::set_extract_dir(&dir);
                this.extract_dir = dir;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for Chomp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let l = self.layout(window);
        self.refresh_world_panels();
        self.ensure_preview(cx);
        self.prepare_world_surface(window, cx);
        for img in self.stale.drain(..) {
            let _ = window.drop_image(img);
        }
        if self.world_fullscreen && (self.screen != Screen::World || self.world.is_none()) {
            self.world_fullscreen = false;
            if window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        }
        if self.fullscreen {
            if let Some(v) = self.video.as_ref().filter(|v| Some(v.id) == self.current_id()) {
                let h = f32::from(window.viewport_size().height);
                return div()
                    .track_focus(&self.list_focus)
                    .key_context("Fullscreen")
                    .size_full()
                    .bg(gpui::black())
                    .text_color(t.text)
                    .font_family(t.font_ui.clone())
                    .text_size(px(14.))
                    .p(px(16.))
                    .on_action(cx.listener(|this, _: &TogglePlay, _, cx| this.toggle_play(cx)))
                    .on_action(cx.listener(|this, _: &ToggleFullscreen, window, cx| this.toggle_fullscreen(window, cx)))
                    .child(self.video_view(&t, v, (h - 160.).max(120.), true, cx))
                    .into_any_element();
            }
            // The video went away: back to the window.
            self.fullscreen = false;
            if window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        }
        if self.world_fullscreen && let Some(w) = self.world.as_ref() {
            return div().key_context("Chomp World").track_focus(&w.focus).size_full().flex().flex_col()
                .relative().overflow_hidden()
                .bg(t.bg_app).text_color(t.text).font_family(t.font_ui.clone()).text_size(px(14.))
                .on_action(cx.listener(|this, _: &Escape, window, cx| {
                    if this.world.as_ref().is_some_and(|w| w.cartographic) {
                        this.close_cartography(window, cx);
                    } else if !this.world_escape(window, cx) && !this.dismiss_world_selection(cx) {
                        this.toggle_world_fullscreen(window, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &WorldFullscreen, window, cx| this.toggle_world_fullscreen(window, cx)))
                .on_action(cx.listener(|this, _: &WorldMap, window, cx| this.toggle_world_map(window, cx)))
                .on_action(cx.listener(|this, _: &WorldFrame, _, cx| this.frame_world_selection(cx)))
                .on_action(cx.listener(|this, _: &WorldIsolate, _, cx| this.toggle_world_isolate(cx)))
                .on_action(cx.listener(|this, _: &WorldTree, _, cx| this.toggle_world_tree(cx)))
                .on_action(cx.listener(|this, _: &WorldStats, _, cx| this.toggle_world_stats(cx)))
                .on_action(cx.listener(|this, _: &WorldVisual, window, cx| this.toggle_world_popover(world_ui::panels::Popover::Visual, window, cx)))
                .child(self.world_screen(&t, window, cx))
                .into_any_element();
        }
        let body = match self.screen {
            Screen::Home => self.home(&t, l, cx).into_any_element(),
            Screen::Browser => self.browser(&t, l, cx).into_any_element(),
            Screen::World => div().key_context("World").flex().flex_1().min_h_0()
                .on_action(cx.listener(|this, _: &WorldFullscreen, window, cx| this.toggle_world_fullscreen(window, cx)))
                .on_action(cx.listener(|this, _: &WorldMap, window, cx| this.toggle_world_map(window, cx)))
                .on_action(cx.listener(|this, _: &WorldFrame, _, cx| this.frame_world_selection(cx)))
                .on_action(cx.listener(|this, _: &WorldIsolate, _, cx| this.toggle_world_isolate(cx)))
                .on_action(cx.listener(|this, _: &WorldTree, _, cx| this.toggle_world_tree(cx)))
                .on_action(cx.listener(|this, _: &WorldStats, _, cx| this.toggle_world_stats(cx)))
                .on_action(cx.listener(|this, _: &WorldVisual, window, cx| this.toggle_world_popover(world_ui::panels::Popover::Visual, window, cx)))
                .child(self.world_screen(&t, window, cx)).into_any_element(),
            Screen::Mods => self.mods_screen(&t, cx),
            Screen::Live => empty(&t, "icons/live.svg", tr("Game not connected"), tr("The live bridge comes in a later phase.")).into_any_element(),
            Screen::Settings => self.settings(&t, cx).into_any_element(),
        };
        self.cols = self.grid_cols(l);
        let floating = self.floating_preview_element(&t, window.viewport_size(), cx);
        let texture = self.floating_texture_element(&t, l, window.viewport_size(), cx);
        div()
            .key_context(if self.screen == Screen::World { "Chomp World" } else { "Chomp" })
            .size_full()
            .when(matches!(self.drag, Some(Drag::Tree | Drag::Detail)), |d| d.cursor_col_resize())
            .when(matches!(self.drag, Some(Drag::Pane(..))), |d| d.cursor_row_resize())
            .when(matches!(self.drag, Some(Drag::FloatingPreview { resize: true, .. })), |d| {
                d.cursor(gpui::CursorStyle::ResizeUpLeftDownRight)
            })
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, window, cx| this.drag_to(e, window, cx)))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| {
                    if this.drag.is_some() {
                        this.end_drag();
                        cx.notify();
                    }
                }),
            )
            .flex()
            .flex_col()
            .bg(t.bg_app)
            .text_color(t.text)
            .font_family(t.font_ui.clone())
            .text_size(px(14.))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| this.move_by(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.move_by(1, cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.move_by(-15, cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.move_by(15, cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                if !this.assets_ready() { return; }
                if this.screen != Screen::World || !this.focus_world_search(window, cx) {
                    this.screen = Screen::Browser;
                    window.focus(&this.search_focus, cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.viewer_full {
                    this.viewer_full = false;
                } else if this.screen == Screen::Browser && !this.search_focus.is_focused(window) && !this.checked.is_empty() {
                    this.checked.clear();
                } else if this.screen == Screen::Browser && !this.search_focus.is_focused(window)
                    && this.inspected_model().is_some() {
                    this.close_texture_inspection();
                } else if this.screen == Screen::Browser && !this.search_focus.is_focused(window)
                    && this.floating_preview.is_some() {
                    this.dock_floating_preview(cx);
                } else if this.screen == Screen::World && this.world.as_ref().is_some_and(|w| w.cartographic) {
                    this.close_cartography(window, cx);
                } else if this.screen == Screen::World && (this.world_escape(window, cx) || this.dismiss_world_selection(cx)) {
                    return;
                } else if this.search_focus.is_focused(window) {
                    if this.query.is_empty() {
                        window.focus(&this.list_focus, cx);
                    } else {
                        this.query.clear();
                        this.refilter();
                    }
                } else if this.screen != Screen::Home {
                    this.screen = Screen::Home;
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Open, window, cx| {
                if this.screen == Screen::World {
                    this.open_world_selection_in_library(window, cx);
                } else if this.screen == Screen::Home && this.lib.is_none() {
                    this.choose_folder(cx);
                } else if this.screen == Screen::Home {
                    if this.assets_ready() { this.screen = Screen::Browser; }
                } else if this.search_focus.is_focused(window) {
                    window.focus(&this.list_focus, cx);
                } else if let Some(a) = this.current() {
                    let s = trf("Open {}: the viewer comes with the archive reader.", &[&a.name]);
                    this.say(s, cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Replace, _, cx| {
                this.replace_selected(cx)
            }))
            .on_action(cx.listener(|this, _: &Extract, _, cx| this.extract(cx)))
            .on_action(cx.listener(|this, _: &TogglePlay, _, cx| this.toggle_play(cx)))
            .on_action(cx.listener(|this, _: &ToggleFullscreen, window, cx| this.toggle_fullscreen(window, cx)))
            .on_action(cx.listener(|this, _: &PrevSound, _, cx| this.step_side(-1, cx)))
            .on_action(cx.listener(|this, _: &NextSound, _, cx| this.step_side(1, cx)))
            .on_action(cx.listener(|this, _: &FindInGame, _, cx| {
                if !this.see_in_world(cx) {
                    this.say(tr("Find in game: needs the live bridge."), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &HistoryBack, _, cx| this.step_history(-1, cx)))
            .on_action(cx.listener(|this, _: &HistoryForward, _, cx| this.step_history(1, cx)))
            .on_action(cx.listener(|this, _: &ToggleRail, _, cx| this.toggle_rail(cx)))
            .on_action(cx.listener(|this, _: &ToggleTree, _, cx| {
                if this.screen == Screen::Browser {
                    this.toggle_tree(cx);
                }
            }))
            .child(self.titlebar(&t, l, window, cx))
            .child(div().flex().flex_1().min_h_0().children((!self.rail_hidden).then(|| self.rail(&t, cx))).child(div().flex_1().min_w_0().flex().child(body)))
            .child(self.prompt_bar(&t, l, window, cx))
            .children(floating)
            .children(texture)
            .into_any_element()
    }
}

// ---------------------------------------------------------------- chrome

impl Chomp {
    fn titlebar(&self, t: &Theme, l: Layout, window: &Window, cx: &mut Context<Self>) -> Div {
        let focused = self.search_focus.is_focused(window);
        let drag_mouse_down = |ev: &gpui::MouseDownEvent, window: &mut Window, _cx: &mut App| {
            if ev.click_count >= 2 {
                window.zoom_window();
            } else {
                crate::win_chrome::start_drag(window);
            }
        };
        let win_btn = |id: &'static str, path: &'static str, area: WindowControlArea, hover: gpui::Hsla| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .flex_none()
                .w(px(46.))
                .h_full()
                .window_control_area(area)
                .hover(move |s| s.bg(hover))
                .child(ui::icon(path, 16., t.text_muted))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(44.))
            .bg(t.bg_surface)
            .border_b_1()
            .border_color(t.border)
            .child(
                div().flex().flex_1().min_w_0().h_full().items_center().overflow_hidden()
                    .child(
                        div()
                            .id("rail-toggle")
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(28.))
                            .ml(px(10.))
                            .rounded(px(2.))
                            .cursor_pointer()
                            .hover(|s| s.bg(t.bg_raised))
                            .child(ui::icon(if self.rail_hidden { "icons/panel-left-open.svg" } else { "icons/panel-left-close.svg" }, 16., t.text_muted))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_rail(cx))),
                    )
                    .child(
                        div()
                            .id("brand")
                            .flex()
                            .items_center()
                            .flex_none()
                            .gap(px(10.))
                            .h_full()
                            .pl(px(14.))
                            .pr(px(16.))
                            .window_control_area(WindowControlArea::Drag)
                            .on_mouse_down(gpui::MouseButton::Left, drag_mouse_down)
                            .child(img(self.icon.clone()).size(px(24.)))
                            .child(ui::display(t, "Chomp", 20.)),
                    )
                    .children((l.w >= 960. && (self.lib.is_some() || self.indexing.is_none())).then(|| ui::chip(t, &self.lib.as_ref().map_or(tr("No installation").into(), |l| l.install.build.label()), None, None)))
                    .child(
                        ui::spacer()
                            .id("drag-left")
                            .h_full()
                            .window_control_area(WindowControlArea::Drag)
                            .on_mouse_down(gpui::MouseButton::Left, drag_mouse_down),
                    ),
            )
            .children((self.screen == Screen::Browser && self.assets_ready()).then(||
                div()
                    .id("search")
                    .key_context("Search")
                    .track_focus(&self.search_focus)
                    .on_key_down(cx.listener(Self::on_search_key))
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(Self::search_mouse_down))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.screen = Screen::Browser;
                        window.focus(&this.search_focus, cx);
                        cx.notify();
                    }))
                    .flex_none()
                    .w(px((l.w - 600.).clamp(150., 520.)))
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .rounded(px(2.))
                    .bg(t.bg_app)
                    .border_1()
                    .border_color(if focused { t.text } else { t.border })
                    .cursor_text()
                    .child(ui::icon("icons/search.svg", 15., t.text_faint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(if self.query.is_empty() && !focused {
                                self.search_layout.borrow_mut().take();
                                div().text_color(t.text_faint).child(tr("Search assets, commands and mods"))
                            } else {
                                // The query laid out whole, and the caret drawn over it where the
                                // layout puts the letter: the text never moves with the caret.
                                let selected = self.search_selection();
                                let highlight = gpui::HighlightStyle { background_color: Some(t.accent.opacity(0.4)), ..Default::default() };
                                let text = gpui::StyledText::new(SharedString::from(self.query.clone()))
                                    .with_highlights((focused && !selected.is_empty()).then_some((selected, highlight)));
                                let layout = text.layout().clone();
                                *self.search_layout.borrow_mut() = Some(layout.clone());
                                let (at, color) = (self.caret(), t.text);
                                div().relative().h(px(18.)).flex().items_center().child(text).children(focused.then(|| {
                                    canvas(
                                        |_, _, _| {},
                                        move |b, _, window, _| {
                                            let p = layout.position_for_index(at).unwrap_or(b.origin);
                                            window.paint_quad(gpui::fill(Bounds::new(point(p.x, b.origin.y), size(px(1.), b.size.height)), color));
                                        },
                                    )
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full()
                                }))
                            }),
                    )
                    .child(ui::key(t, "Ctrl K").rounded(px(4.)))),
            )
            .child(
                div().flex().flex_1().min_w_0().h_full().items_center()
                    .child(
                        ui::spacer()
                            .id("drag-right")
                            .min_w(px(24.))
                            .h_full()
                            .window_control_area(WindowControlArea::Drag)
                            .on_mouse_down(gpui::MouseButton::Left, drag_mouse_down),
                    )
                    .child(
                        win_btn("min", "icons/win-min.svg", WindowControlArea::Min, t.bg_raised)
                            .on_click(|_, window, _| window.minimize_window()),
                    )
                    .child(
                        win_btn("max", "icons/win-max.svg", WindowControlArea::Max, t.bg_raised)
                            .on_click(|_, window, _| window.zoom_window()),
                    )
                    .child(
                        win_btn("close", "icons/win-close.svg", WindowControlArea::Close, gpui::rgb(0xc42b1c).into())
                            .on_click(|_, window, cx| {
                                window.remove_window();
                                cx.quit();
                            }),
                    ),
            )
    }

    fn rail(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let item = |id: &'static str, path: &'static str, screen: Screen, cx: &mut Context<Self>| {
            let on = self.screen == screen;
            let enabled = !matches!(screen, Screen::Browser | Screen::World | Screen::Mods)
                || self.assets_ready();
            div()
                .id(id)
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .size(px(40.))
                .rounded(px(4.))
                .when(on, |d| d.bg(t.bg_raised))
                .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(t.bg_raised)).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    if screen == Screen::World {
                        this.open_world(None, cx);
                        if let Some(w) = &this.world { window.focus(&w.focus, cx); }
                        return;
                    }
                    this.screen = screen;
                    this.came_from_world = false;
                    cx.notify();
                })))
                .child(ui::icon(path, 20., if !enabled { t.text_faint } else if on { t.text } else { t.text_muted }))
                .children(on.then(|| div().absolute().left(px(-8.)).top(px(8.)).w(px(3.)).h(px(24.)).rounded(px(2.)).bg(t.accent)))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .w(px(56.))
            .py(px(10.))
            .bg(t.bg_surface)
            .border_r_1()
            .border_color(t.border)
            .child(item("rail-home", "icons/library.svg", Screen::Home, cx))
            .child(item("rail-browser", "icons/search.svg", Screen::Browser, cx))
            .child(item("rail-world", "icons/map.svg", Screen::World, cx))
            .child(item("rail-mods", "icons/layers.svg", Screen::Mods, cx))
            .child(item("rail-live", "icons/live.svg", Screen::Live, cx))
            .child(ui::spacer())
            .child(item("rail-settings", "icons/gear.svg", Screen::Settings, cx))
    }

    fn selection_prompts(&self) -> Vec<(&'static str, &'static str)> {
        let current = self.current_id();
        let mut prompts = Vec::new();
        if current.is_none() {
            return prompts;
        }
        prompts.push((tr("Export"), "X"));
        let paused = if let Some(p) = self.model.as_ref().filter(|m| Some(m.id) == current).and_then(|m| m.playback.as_ref()) {
            Some(p.paused)
        } else if let Some(p) = self.video.as_ref().filter(|v| Some(v.id) == current).and_then(|v| v.player.as_ref()) {
            prompts.push((tr("Full screen"), "F"));
            Some(p.paused())
        } else {
            let voice = self.sounds.as_ref().filter(|s| Some(s.id) == current).and_then(|s| s.voice.as_ref());
            voice.map(|v| v.ended() || v.paused.load(std::sync::atomic::Ordering::Relaxed))
        };
        if let Some(paused) = paused {
            prompts.push((if paused { tr("Play") } else { tr("Pause") }, tr("Space")));
        }
        if self.replace_target().is_some() {
            prompts.push((tr("Replace"), "R"));
        }
        prompts
    }

    fn prompt_bar(&self, t: &Theme, l: Layout, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(22.))
            .h(px(44.))
            .px(px(18.))
            .bg(t.bg_surface)
            .border_t_1()
            .border_color(t.border);
        let left: SharedString = if self.indexing.is_some() {
            tr("Indexing game files…").into()
        } else if !self.status.is_empty() {
            self.status.clone()
        } else if self.screen == Screen::Browser {
            trf(
                "{} of {} entries · filter {} ms",
                &[&group(self.hits.len()), &group(self.assets().len()), &dec(self.filter_ms, 1)],
            )
            .into()
        } else if let Some(lib) = &self.lib {
            trf(
                "{} indexed archives of {} · {} entries · read in {} ms",
                &[&group(lib.indexed), &group(lib.tree.nodes.len()), &group(lib.assets.len()), &dec(lib.index_ms, 0)],
            )
            .into()
        } else {
            tr("No game folder chosen").into()
        };
        bar = bar.child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12.))
                .text_color(t.text_faint)
                .child(left),
        );
        bar = bar.children(self.names_note(t, cx));
        let prompts: Vec<(&str, &str)> = match self.screen {
            Screen::Home if self.assets_ready() => vec![(tr("Search"), "Ctrl K"), (tr("Open"), "⏎")],
            Screen::Home => Vec::new(),
            Screen::Browser if self.search_focus.is_focused(window) => vec![(tr("Results"), "⏎"), (tr("Clear"), "Esc")],
            Screen::Browser => self.selection_prompts(),
            Screen::World if self.world.as_ref().is_some_and(|w| w.cartographic) => vec![(tr("Map"), "M"), (tr("Back"), "Esc")],
            Screen::World => vec![
                (tr("Scene"), "T"),
                (tr("Frame"), "F"),
                (tr("Isolate"), "I"),
                (tr("Visual"), "O"),
                (tr("Map"), "M"),
                (tr("Fullscreen"), "F11"),
                (tr("Back"), "Esc"),
            ],
            _ => vec![(tr("Back"), "Esc")],
        };
        // Narrow: keys only, the labels come back when there is room.
        let labels = l.w >= 1180.;
        bar.child(div().flex().flex_none().items_center().gap(px(if labels { 22. } else { 10. })).children(prompts.iter().map(
            |(label, k)| {
                if labels { ui::prompt(t, label, k) } else { ui::key(t, k.to_string()) }
            },
        )))
    }
}

// ---------------------------------------------------------------- screens

impl Chomp {
    fn home(&self, t: &Theme, l: Layout, cx: &mut Context<Self>) -> Stateful<Div> {
        let roomy = l.w >= 1280.;
        let wide = l.w >= HOME_WIDE;
        let page = |body: Div| {
            div()
                .id("home")
                .flex_1()
                .min_w_0()
                .flex()
                // The body as tall as what it holds, so all of it scrolls into
                // view, and in the middle of a window taller than that.
                .items_start()
                .when(wide, |d| d.justify_center())
                .px(px(if roomy { 56. } else { 28. }))
                .py(px(if roomy { 40. } else { 28. }))
                .overflow_y_scroll()
                .child(body.flex_1().min_w_0().my_auto().max_w(px(if wide { 1760. } else { 1180. })).flex().flex_col())
        };
        match self.lib.as_ref().filter(|_| self.assets_ready()) {
            Some(lib) => page(div().gap(px(18.)).child(self.home_header(t, lib, cx)).child(self.home_body(t, lib, roomy, wide, cx))),
            None if self.indexing.is_some() => page(div().gap(px(18.)).child(self.home_indexing_header(t, cx)).child(self.home_progress(t)).child(self.home_entries(t, cx, false))),
            None => page(div().gap(px(18.)).child(self.home_setup(t, cx))),
        }
    }

    /// No folder or a folder that failed: what to choose and one way to do it.
    fn home_setup(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let sub: SharedString = self.folder_error.clone().unwrap_or_else(|| tr("Choose the folder with common.rpf and levels.rpf").into());
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(ui::display(t, tr("No game folder"), 11.).text_color(t.text_faint))
                    .child(ui::display(t, tr("Choose the game folder"), 20.))
                    .child(div().text_size(px(12.)).text_color(t.text_faint).child(sub)),
            )
            .child(
                ui::button(t, "choose", tr("Choose folder…"), Variant::Primary)
                    .child(ui::key(t, "⏎").bg(t.text_on_light).text_color(t.accent))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.choose_folder(cx))),
            )
    }

    /// Indexing in progress: same header as the ready state, with the way out.
    fn home_indexing_header(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let job = self.indexing.as_ref();
        let totals = job.and_then(|j| j.totals.get());
        let build = totals.map(|x| x.build.clone()).or_else(|| self.lib.as_ref().map(|l| l.install.build.label().to_string()));
        let title: SharedString = build.map_or_else(|| tr("Indexing game files…").into(), Into::into);
        let path = job.map(|j| j.dir.display().to_string()).unwrap_or_default();
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(ui::display(t, tr("Indexing"), 11.).text_color(t.text_faint))
                    .child(ui::display(t, title, 20.))
                    .child(ui::mono(t, path).text_color(t.text_faint).overflow_hidden().whitespace_nowrap().text_ellipsis()),
            )
            .child(cancel_index_button(t, "home-cancel-indexing", cx))
            .child(
                ui::button(t, "change", tr("Change folder"), Variant::Secondary)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.choose_folder(cx))),
            )
    }

    /// Share of the archives read so far, then the catalog being built.
    fn home_progress(&self, t: &Theme) -> Div {
        use chomp_vfs::Stage;
        let card = div().flex().flex_col().gap(px(10.)).p(px(16.)).bg(t.bg_surface).rounded(px(4.)).border_1().border_color(t.border);
        let Some(job) = &self.indexing else { return card };
        let p = &job.progress;
        let stage = p.stage();
        let Some(totals) = job.totals.get().filter(|_| stage > Stage::Opening) else {
            return card.child(div().text_size(px(13.)).text_color(t.text_muted).child(tr("Opening the folder…"))).child(loading_track(t, "indexing-progress", None));
        };
        let done = p.archives_done.load(Ordering::Relaxed);
        let bytes = p.bytes_done.load(Ordering::Relaxed);
        let read = |c: &chomp_vfs::Count| (c.done.load(Ordering::Relaxed), c.total.load(Ordering::Relaxed));
        let archives = if totals.bytes > 0 { (bytes as f32 / totals.bytes as f32).clamp(0., 1.) } else { done as f32 / totals.archives.max(1) as f32 };
        let (title, fractions, detail) = match stage {
            Stage::Opening | Stage::Preparing => {
                let (tocs, toc_total) = read(&p.captures);
                let (names, name_total) = read(&p.names);
                // The name lists are read once the captured indexes are all open.
                let captured = if name_total > 0 { 1. } else { p.captures.fraction().unwrap_or(0.) };
                let prepared = (captured + p.names.fraction().unwrap_or(0.)) / 2.;
                (tr("Preparing"), [prepared, 0., 0.], trf("{} of {} captured indexes · {} of {} of names", &[&group(tocs as usize), &group(toc_total as usize), &human_size(names), &human_size(name_total)]))
            }
            Stage::Archives => (tr("Reading the archives"), [1., archives, 0.], trf("{} of {} archives · {} of {} read", &[&group(done), &group(totals.archives), &human_size(bytes), &human_size(totals.bytes)])),
            Stage::Catalog => {
                let (got, total) = read(&p.catalog);
                let detail = if total > 0 { trf("{} of {} of catalogs read", &[&human_size(got), &human_size(total)]) } else { String::new() };
                (tr("Building the catalog"), [1., 1., p.catalog.fraction().unwrap_or(0.)], detail)
            }
        };
        // One bar for the three steps, each its share of the time they are
        // expected to take; reading the archives is quick only where an
        // earlier index kept their formats.
        let weights = [PREPARE_MS, archive_ms(totals.cached, totals.bytes), CATALOG_MS];
        let frac = weights.iter().zip(fractions).map(|(w, f)| w * f).sum::<f32>() / weights.iter().sum::<f32>();
        card.child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .gap(px(12.))
                .child(ui::display(t, format!("{:.0}%", (frac * 100.).floor()), 28.))
                .child(div().text_size(px(13.)).text_color(t.text_muted).child(trf("Step {} of {} · {}", &[&(stage as u8).to_string(), &"3", &title]))),
        )
        // Never `Some(0.)`: the track takes that for "unknown" and fills itself.
        .child(loading_track(t, "indexing-progress", Some(frac.max(0.001))))
        .child(div().text_size(px(12.)).text_color(t.text_muted).child(detail))
    }

    /// The installation: a small label, the build, where it is and how big.
    fn home_header(&self, t: &Theme, lib: &Library, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(ui::display(t, tr("Installation detected"), 11.).text_color(t.text_faint))
                    .child(ui::display(t, lib.install.build.label(), 20.))
                    .child(
                        ui::mono(
                            t,
                            format!("{} · {} archives · {}", lib.install.root.display(), group(lib.install.archives.len()), human_size(lib.install.bytes)),
                        )
                        .text_color(t.text_faint)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis(),
                    ),
            )
            .child(
                ui::button(t, "change", tr("Change folder"), Variant::Secondary)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.choose_folder(cx))),
            )
    }

    /// Library and World cards; `ready` false dims them until the index is built.
    fn home_entries(&self, t: &Theme, cx: &mut Context<Self>, ready: bool) -> Div {
        let card = || div().flex().flex_col().gap(px(10.)).p(px(16.)).bg(t.bg_surface).rounded(px(4.)).border_1().border_color(t.border);
        let entry = |icon_path: &'static str, title: &str, text: &str, button: Option<Stateful<Div>>, wait: Div| {
            card()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(div().flex().flex_none().items_center().justify_center().size(px(32.)).rounded(px(16.)).bg(t.icon_disc).child(ui::icon(icon_path, 16., t.text_muted)))
                        .child(ui::display(t, title, 17.)),
                )
                .child(div().flex_1().text_size(px(13.)).text_color(t.text_muted).child(text.to_string()))
                .child(match button {
                    Some(button) => div().flex().child(button),
                    None => wait,
                })
        };
        // Dimmed stand-in for a button while the index is not ready.
        let waiting = |label: &str| {
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(34.))
                        .px(px(16.))
                        .rounded(px(2.))
                        .border_1()
                        .border_color(t.border)
                        .text_color(t.text_faint)
                        .child(ui::display(t, label, 15.)),
                )
                .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(t.text_faint).child(tr("Available when the index is ready")))
        };
        div()
            .flex()
            .gap(px(14.))
            .child(entry(
                "icons/library.svg",
                tr("Library"),
                tr("Search, filter and preview every asset in the archives."),
                ready.then(|| {
                    ui::button(t, "open", tr("Open library"), Variant::Primary).child(ui::key(t, "⏎").bg(t.text_on_light).text_color(t.accent)).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.screen = Screen::Browser;
                            cx.notify();
                        },
                    ))
                }),
                waiting(tr("Open library")),
            ))
            .child(entry(
                "icons/map.svg",
                tr("World"),
                tr("Walk the game map in 3D with its placed objects."),
                ready.then(|| {
                    ui::button(t, "open-world", tr("Open world"), Variant::Secondary).on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_world(None, cx);
                        if let Some(w) = &this.world {
                            window.focus(&w.focus, cx);
                        }
                    }))
                }),
                waiting(tr("Open world")),
            ))
    }

    /// Entry cards, index status, content by type, reading and known names,
    /// with the shortcuts beside them when there is room.
    fn home_body(&self, t: &Theme, lib: &Library, roomy: bool, wide: bool, cx: &mut Context<Self>) -> Div {
        let card = || div().flex().flex_col().gap(px(10.)).p(px(16.)).bg(t.bg_surface).rounded(px(4.)).border_1().border_color(t.border);
        let entries = self.home_entries(t, cx, true);

        let status = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(ui::icon("icons/check.svg", 14., t.green))
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(tr("Index ready")))
            .child(
                div().text_size(px(12.)).text_color(t.text_muted).child(trf(
                    "· {} files · {} of {} archives indexed",
                    &[&group(lib.first_assembly as usize), &group(lib.indexed), &group(lib.tree.nodes.len())],
                )),
            );

        // One card per type present, `per_row` to a row.
        let per_row = if roomy { 4 } else { 2 };
        let kinds: Vec<(AssetKind, usize)> = lib.kind_counts.clone();
        let rows = kinds.chunks(per_row).enumerate().map(|(r, chunk)| {
            div()
                .flex()
                .gap(px(10.))
                .children(chunk.iter().enumerate().map(|(c, &(kind, n))| {
                    div()
                        .id(("home-kind", r * per_row + c))
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .h(px(52.))
                        .px(px(12.))
                        .bg(t.bg_surface)
                        .rounded(px(4.))
                        .border_1()
                        .border_color(t.border)
                        .cursor_pointer()
                        .hover(|s| s.bg(t.bg_raised).border_color(t.border_strong))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show_kind(kind, cx)))
                        .child(div().size(px(10.)).flex_none().rounded(px(2.)).bg(t.kind_color(kind)))
                        .child(div().flex_1().min_w_0().child(ui::display(t, kind.label(), 13.)))
                        .child(ui::mono(t, compact(n)).text_color(t.text_muted))
                }))
                // As wide as a button: its padding and border count in the width.
                .children((chunk.len()..per_row).map(|_| div().flex_1().min_w_0().px(px(13.))))
        });
        let content = div().flex().flex_col().gap(px(10.)).child(ui::section(t, tr("Content"))).child(div().flex().flex_col().gap(px(10.)).children(rows));

        // Reading: what could not be read or told apart.
        let errors = lib.tree.nodes.iter().filter(|n| n.error.is_some()).count();
        let unknown = lib.families.iter().find(|f| f.slug == "binary").map_or(0, |f| f.count);
        let row = || div().flex().items_center().gap(px(12.)).min_h(px(28.));
        let reading = card()
            .gap(px(6.))
            .child(
                row()
                    .child(div().flex_1().text_size(px(13.)).child(tr("Archives with errors")))
                    .children((errors == 0).then(|| ui::icon("icons/check.svg", 14., t.green)))
                    .child(ui::mono(t, group(errors)).text_color(if errors == 0 { t.green } else { t.danger })),
            )
            .children((unknown > 0).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .child(
                        row()
                            .child(div().flex_1().text_size(px(13.)).child(tr("Unidentified format")))
                            .child(ui::mono(t, group(unknown)).text_color(t.gold)),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_faint).child(tr("These open in the hex viewer.")))
            }));
        let reading = div().flex().flex_col().gap(px(10.)).child(ui::section(t, tr("Reading"))).child(reading);

        // Known names: only a share when the index tells named from hash-only.
        let total = lib.first_assembly as usize;
        let known = (total > 0).then(|| {
            let frac = lib.named as f32 / total as f32;
            let pct = if lib.named < total { (frac * 100.).floor() } else { 100. };
            div().flex().flex_col().gap(px(10.)).child(ui::section(t, tr("Known names"))).child(
                card()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(10.))
                            .child(ui::display(t, format!("{pct:.0}%"), 20.))
                            .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(t.text_muted).child(trf("{} of {} files have a name · the rest show as a code (hash)", &[&group(lib.named), &group(total)]))),
                    )
                    .child(div().h(px(6.)).bg(t.text.opacity(0.07)).child(div().h_full().w(gpui::relative(frac.clamp(0., 1.))).bg(t.mint)))
                    .child(div().text_size(px(12.)).text_color(t.text_faint).child(tr(
                        "The game's archives keep a code (hash) for each file, not its name. Files with a name can be searched and browsed by it.",
                    )))
                    .children(self.naming.as_ref().map(|p| {
                        let done = p.percent() as f32 / 100.;
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .mt(px(6.))
                            .child(div().text_size(px(13.)).text_color(t.text).child(trf("Finding the other names in the game's files… {}%", &[&p.percent()])))
                            .child(div().h(px(4.)).bg(t.text.opacity(0.07)).child(div().h_full().w(gpui::relative(done.clamp(0., 1.))).bg(t.text_muted)))
                            .child(div().text_size(px(12.)).text_color(t.text_faint).child(tr(
                                "Only once for each version of the game, in the background: it takes several minutes and Chomp can be used meanwhile. The names are kept for next time.",
                            )))
                    }))
                    .when(self.names_found > 0, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .text_size(px(12.))
                                .text_color(t.text_muted)
                                .child(trf("{} more files have names", &[&group(self.names_found)]))
                                .child(
                                    ui::button(t, "home-names-show", tr("Reload to show"), Variant::Secondary)
                                        .h(px(26.))
                                        .px(px(10.))
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.show_names(cx))),
                                ),
                        )
                    }),
            )
        });

        // Shortcuts: the search field has its own key.
        let shortcuts = div().flex().flex_col().gap(px(10.)).child(ui::section(t, tr("Shortcuts"))).child(
            card().gap(px(4.)).child(
                div()
                    .id("home-search")
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .min_h(px(32.))
                    .px(px(8.))
                    .mx(px(-8.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.bg_raised))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.screen = Screen::Browser;
                        window.focus(&this.search_focus, cx);
                        cx.notify();
                    }))
                    .child(div().flex_1().min_w_0().text_size(px(13.)).child(tr("Search an asset by name")))
                    .child(ui::key(t, "Ctrl K")),
            ),
        );

        let main = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(entries)
            .child(status)
            .child(content);
        // With room beside the rest, the details go there, under the shortcuts.
        let side = div().flex().flex_col().flex_none().when(roomy, |d| d.w(px(if wide { 520. } else { 400. }))).gap(px(18.)).child(shortcuts);
        let (main, side) = if roomy { (main, side.child(reading).children(known)) } else { (main.child(reading).children(known), side) };
        div().flex().gap(px(24.)).when(!roomy, |d| d.flex_col()).child(main).child(side)
    }

    /// Opens the library showing only `kind`.
    fn show_kind(&mut self, kind: AssetKind, cx: &mut Context<Self>) {
        self.tree_sel = None;
        self.query = format!("{}{}", Word::Type.prefix(), kind_word(kind));
        self.refilter();
        self.screen = Screen::Browser;
        cx.notify();
    }

    fn browser(&self, t: &Theme, l: Layout, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .flex()
            .min_w_0()
            .overflow_hidden()
            .children(l.tree.map(|w| self.tree(t, w, cx)))
            .children(l.tree.map(|_| self.splitter(t, Drag::Tree, cx)))
            .when(self.viewer_full && self.current().is_some(), |d| d.child(self.viewer_page(t, l, cx)))
            .when(!(self.viewer_full && self.current().is_some()), |d| {
                d.child(self.results(t, l, cx)).child(self.splitter(t, Drag::Detail, cx)).child(self.detail(t, l, cx))
            })
    }

    /// Archive ids the tree shows now, depth-first, children of open nodes only.
    fn tree_rows(&self) -> Vec<u32> {
        let Some(lib) = &self.lib else { return Vec::new() };
        let mut out = Vec::new();
        let mut stack: Vec<u32> = lib.tree.roots.iter().rev().copied().collect();
        while let Some(n) = stack.pop() {
            out.push(n);
            if self.expanded.contains(&n) {
                // Nested archives without an index have nothing to show yet;
                // they stay in the results as entries.
                let nodes = &lib.tree.nodes;
                stack.extend(nodes[n as usize].children.iter().rev().filter(|&&c| nodes[c as usize].indexed));
            }
        }
        out
    }

    fn tree_row(&self, t: &Theme, n: u32, cx: &mut Context<Self>) -> Stateful<Div> {
        let lib = self.lib.as_ref().unwrap();
        let node = &lib.tree.nodes[n as usize];
        let sel = self.tree_sel == Some(n);
        let open = self.expanded.contains(&n);
        let has_children = node.children.iter().any(|&c| lib.tree.nodes[c as usize].indexed);
        let (fg, faint) = if sel { (t.text_on_light, t.text_on_light) } else { (t.text, t.text_faint) };
        let matching = self.counts.subtree(n, node.last);
        let right: SharedString = if !node.indexed {
            if node.error.is_some() { tr("error").into() } else { tr("no index").into() }
        } else if let Some(m) = matching {
            group(m as usize).into()
        } else if node.depth == 0 {
            human_size(node.bytes).into()
        } else {
            group(node.entries as usize).into()
        };
        div()
            .id(("tree", n as usize))
            .w_full()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .pl(px(6. + node.depth.min(6) as f32 * 14.))
            .pr(px(10.))
            .rounded(px(2.))
            .cursor_pointer()
            .text_color(if node.indexed && matching != Some(0) { fg } else { faint })
            .when(sel, |d| d.bg(t.text))
            .when(!sel, |d| d.hover(|s| s.bg(t.bg_raised)))
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                // Click selects; clicking the selected one (or double-click) opens it.
                if this.tree_sel == Some(n) || e.click_count() > 1 {
                    if !this.expanded.remove(&n) {
                        this.expanded.insert(n);
                    }
                }
                this.tree_sel = Some(n);
                this.refilter();
                cx.notify();
            }))
            .child(div().size(px(14.)).flex_none().children(has_children.then(|| {
                ui::icon(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" }, 14., if sel { fg } else { t.text_faint })
            })))
            .child(ui::icon("icons/rpf.svg", 16., if sel { fg } else { t.text_muted }))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(node.name.clone()))
            .child(ui::mono(t, right).flex_none().text_size(px(11.)).text_color(faint))
    }

    fn tree(&self, t: &Theme, width: f32, cx: &mut Context<Self>) -> Div {
        let rows = self.tree_rows();
        let total = self.lib.as_ref().map_or(0, |l| l.tree.nodes.len());
        div()
            .w(px(width))
            .flex_none()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.bg_surface)
            .border_r_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .px(px(14.))
                    .py(px(12.))
                    .gap(px(8.))
                    .child(ui::section(t, "Archives"))
                    .child(ui::spacer())
                    .child(ui::mono(t, group(total)).text_color(t.text_faint))
                    .child(
                        div()
                            .id("tree-hide")
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded(px(2.))
                            .cursor_pointer()
                            .hover(|s| s.bg(t.bg_raised))
                            .child(ui::icon("icons/panel-left-close.svg", 14., t.text_muted))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_tree(cx))),
                    ),
            )
            .child(
                div()
                    .id("tree-all")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .mx(px(6.))
                    .px(px(6.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .when(self.tree_sel.is_none() && !self.scope_on(browser_extras::Scope::Favorites), |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(self.tree_sel.is_some() || self.scope_on(browser_extras::Scope::Favorites), |d| d.hover(|s| s.bg(t.bg_raised)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.tree_sel = None;
                        if this.scope_on(browser_extras::Scope::Favorites) {
                            this.toggle_scope(browser_extras::Scope::Favorites);
                        } else {
                            this.refilter();
                        }
                        cx.notify();
                    }))
                    .child(ui::icon("icons/library.svg", 16., if self.tree_sel.is_none() && !self.scope_on(browser_extras::Scope::Favorites) { t.text_on_light } else { t.text_muted }))
                    .child(div().flex_1().child(tr("All archives")))
                    .children(self.counts.tree.as_ref().map(|r| {
                        ui::mono(t, group(*r.last().unwrap() as usize))
                            .text_size(px(11.))
                            .mr(px(4.))
                            .text_color(if self.tree_sel.is_none() && !self.scope_on(browser_extras::Scope::Favorites) { t.text_on_light } else { t.text_faint })
                    })),
            )
            .child(self.favorites_node(t, cx))
            .child(
                uniform_list(
                    "tree-rows",
                    rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        let t = cx.theme().clone();
                        let rows = this.tree_rows();
                        range.filter_map(|i| rows.get(i).copied()).map(|n| this.tree_row(&t, n, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.tree_scroll)
                .flex_1()
                .px(px(6.)),
            )
    }

    fn results(&self, t: &Theme, l: Layout, cx: &mut Context<Self>) -> Stateful<Div> {
        let header = |l: &str| ui::display(t, l, 12.).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint);
        div()
            .id("results")
            .key_context("Results")
            .track_focus(&self.list_focus)
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(48.))
                    .px(px(16.))
                    .border_b_1()
                    .border_color(t.border)
                    .children(self.tree_hidden.then(|| {
                        div()
                            .id("tree-show")
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(28.))
                            .rounded(px(2.))
                            .cursor_pointer()
                            .hover(|s| s.bg(t.bg_raised))
                            .child(ui::icon("icons/panel-left-open.svg", 16., t.text_muted))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_tree(cx)))
                    }))
                    .child(self.history_buttons(t, cx))
                    .child(self.breadcrumb(t, cx))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(t.text_faint)
                            .child(trf("· {} results", &[&group(self.hits.len())])),
                    )
                    .child(ui::spacer())
                    .children(self.back_to_world_chip(t, cx))
                    .child(self.view_controls(t, l, cx)),
            )
            .child(self.filter_bar(t, l, cx))
            .children(self.vehicle_subfilter_bar(t, cx))
            .children(self.character_subfilter_bar(t, cx))
            .children(self.animal_class_subfilter_bar(t, cx))
            .children(self.filter_tokens(t, cx))
            .when(!self.grid, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .mx(px(8.))
                        .px(px(12.))
                        .h(px(30.))
                        .border_b_1()
                        .border_color(t.border)
                        .child(self.tick_all_box(t, THUMB_SIZES[self.thumb_size(self.list_size)].1, cx))
                        .child(self.sort_header(t, SortBy::Name, "Name", cx).flex_1())
                        .children(l.col_format.then(|| header(tr("Format")).w(px(150.)).flex_none()))
                        .children(l.col_archive.then(|| header(tr("Archive")).w(px(170.)).flex_none()))
                        .children(l.col_world.then(|| header(tr("World")).w(px(56.)).flex_none().flex().justify_end()))
                        .children(l.col_size.then(|| self.sort_header(t, SortBy::Size, "Size", cx).w(px(70.)).flex_none().justify_end())),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(if self.grid {
                        let cols = self.cols.max(1);
                        uniform_list(
                            "result-grid",
                            self.hits.len().div_ceil(cols),
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                let t = cx.theme().clone();
                                if range.len() > 1 || this.hits.len() <= cols {
                                    this.visible_thumbnails(range.start * cols..range.end * cols, cx);
                                }
                                range
                                    .map(|r| {
                                        div().flex().gap(px(8.)).h(px(THUMB_SIZES[this.thumb_size(this.grid_size)].4)).py(px(4.)).children(
                                            (r * cols..((r + 1) * cols).min(this.hits.len())).map(|ix| this.result_card(&t, ix, cx)),
                                        )
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.list)
                        .flex_1()
                        .px(px(12.))
                    } else {
                        uniform_list(
                            "result-rows",
                            self.hits.len(),
                            cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                                let t = cx.theme().clone();
                                let l = this.layout(window);
                                if range.len() > 1 || this.hits.len() == 1 {
                                    this.visible_thumbnails(range.clone(), cx);
                                }
                                range.map(|ix| this.result_row(&t, l, ix, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.list)
                        .flex_1()
                        .px(px(8.))
                    })
                    .child(self.scrollbar(t, Bar::Results, cx)),
            )
            .children(self.batch_bar(t, cx))
    }

    fn sort_header(&self, t: &Theme, order: SortBy, label: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.sort_by == order;
        div().id(label).flex().items_center().gap(px(5.)).cursor_pointer()
            .text_color(if active { t.text } else { t.text_faint })
            .hover(|d| d.text_color(t.text))
            .child(ui::display(t, tr(label), 12.).font_weight(FontWeight::SEMIBOLD))
            .children((active || order == SortBy::Size).then(|| {
                let arrow = if !active { "↕" } else if self.sort_descending { "↓" } else { "↑" };
                div().text_size(px(12.)).child(arrow)
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.apply_sort(order, cx)))
    }

    /// Reports where an open dropdown is drawn.
    fn menu_probe(&self) -> impl IntoElement {
        let area = self.menu_area.clone();
        canvas(move |b, _, _| area.set(b), |_, _, _, _| ()).absolute().inset_0()
    }

    /// Whether the filters leave a view with pictures: textures or videos.
    fn has_thumbnails(&self) -> bool {
        let mut kinds = self.active_kinds();
        if kinds.is_empty() {
            let lib = self.lib.as_ref();
            kinds = self.active_families().into_iter().filter_map(|i| Some(lib?.families.get(i)?.kind)).collect();
        }
        !kinds.is_empty() && kinds.iter().all(|k| matches!(k, AssetKind::Texture | AssetKind::Video))
    }

    /// The chosen thumbnail size, or the usual one where there are none.
    fn thumb_size(&self, chosen: usize) -> usize {
        if self.has_thumbnails() { chosen } else { DEFAULT_THUMB_SIZE }
    }

    fn result_card(&self, t: &Theme, ix: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let a = &self.assets()[self.hits[ix] as usize];
        let sel = self.selected == Some(ix);
        let ticked = self.checked.contains(&self.hits[ix]);
        let group = SharedString::from(format!("card-{ix}"));
        let faint = if sel { gpui::rgb(0x4a4d66).into() } else { t.text_faint };
        let family_name = self.lib.as_ref().and_then(|l| l.families.get(a.family as usize)).map(|f| SharedString::from(tr_label(&f.name))).unwrap_or_default();
        div()
            .id(("card", ix))
            .group(group.clone())
            .relative()
            .w(px(THUMB_SIZES[self.thumb_size(self.grid_size)].3 - 8.))
            .h_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(2.))
            .border_1()
            .border_color(if sel { t.text } else if ticked { t.accent } else { t.border })
            .text_color(if sel { t.text_on_light } else { t.text })
            .when(sel, |d| d.bg(t.text))
            .when(!sel, |d| d.bg(t.bg_surface).hover(|s| s.bg(t.bg_raised)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| this.click_result(ix, e, window, cx)))
            .child(self.tick_box(t, ix, group, cx).top(px(6.)).left(px(6.)))
            .child(div().flex_1().min_h_0().flex().items_center().justify_center().child(
                self.thumbnails.image(self.hits[ix]).map_or_else(
                    || ui::icon(a.kind.icon(), 40., if sel { t.text_on_light } else { t.kind_color(a.kind) }).into_any_element(),
                    |picture| img(picture).w_full().h_full().object_fit(gpui::ObjectFit::Contain).into_any_element(),
                ),
            ))
            .child(div().w_full().text_size(px(12.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(a.name.clone()))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .overflow_hidden()
                    .child(if sel { ui::kind_tag(t, a.kind).bg(t.text_on_light.opacity(0.1)).text_color(t.text_on_light) } else { ui::kind_tag(t, a.kind) })
                    .child(
                        div()
                            .min_w_0()
                            .px(px(5.))
                            .h(px(18.))
                            .flex()
                            .items_center()
                            .rounded(px(2.))
                            .bg(if sel { t.text_on_light.opacity(0.1) } else { t.bg_raised })
                            .text_size(px(10.))
                            .text_color(faint)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(family_name),
                    ),
            )
            .child(ui::mono(t, human_size(a.size)).w_full().text_size(px(10.)).text_color(faint))
    }

    /// The line a `text:` search found in entry `id`, with its key when it has one.
    fn found_line(&self, id: u32) -> Option<SharedString> {
        let line = *self.text_hits.get(&id)?;
        let text = self.text.as_ref()?;
        Some(match text.key(line) {
            Some(k) => format!("{k:08x}  {}", text.line(line)).into(),
            None => text.line(line).to_string().into(),
        })
    }

    fn result_row(&self, t: &Theme, l: Layout, ix: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let a = &self.assets()[self.hits[ix] as usize];
        let sel = self.selected == Some(ix);
        let ticked = self.checked.contains(&self.hits[ix]);
        let group = SharedString::from(format!("row-{ix}"));
        let (fg, faint) = if sel { (t.text_on_light, gpui::rgb(0x4a4d66).into()) } else { (t.text, t.text_faint) };
        let found = self.found_line(self.hits[ix]);
        div()
            .id(("row", ix))
            .group(group.clone())
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(THUMB_SIZES[self.thumb_size(self.list_size)].2))
            .px(px(12.))
            .rounded(px(2.))
            .text_color(fg)
            .when(sel, |d| d.bg(t.text))
            .when(!sel && ticked, |d| d.bg(t.bg_raised))
            .when(!sel, |d| d.hover(|s| s.bg(t.bg_raised)))
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| this.click_result(ix, e, window, cx)))
            .child(div().relative().w(px(THUMB_SIZES[self.thumb_size(self.list_size)].1)).h(px(THUMB_SIZES[self.thumb_size(self.list_size)].2 - 10.)).flex_none().flex().items_center().justify_center().child(
                self.thumbnails.image(self.hits[ix]).map_or_else(
                    || ui::icon(a.kind.icon(), 16., if sel { t.text_on_light } else { t.kind_color(a.kind) }).into_any_element(),
                    |picture| img(picture).w_full().h_full().object_fit(gpui::ObjectFit::Contain).into_any_element(),
                ),
            ).child(self.tick_box(t, ix, group, cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(a.name.clone()))
                            .children(a.modified.then(|| ui::tag(t, tr("Modified"), if sel { t.text_on_light } else { t.accent }))),
                    )
                    // The archive path has its own column when there is room.
                    .children((found.is_some() || !l.col_archive).then(|| {
                        ui::mono(t, found.unwrap_or_else(|| a.dir.clone())).text_size(px(11.)).text_color(faint).whitespace_nowrap().text_ellipsis()
                    })),
            )
            .children(l.col_format.then(|| {
                let family = self.lib.as_ref().and_then(|lib| lib.families.get(a.family as usize)).map(|f| SharedString::from(tr_label(&f.name))).unwrap_or_default();
                div()
                    .w(px(150.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .text_color(if sel { t.text_on_light } else { t.text_muted })
                    .child(div().size(px(8.)).flex_none().rounded(px(1.)).bg(t.kind_color(a.kind)))
                    .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(family))
            }))
            .children(l.col_archive.then(|| ui::mono(t, a.dir.clone()).w(px(170.)).flex_none().text_size(px(11.)).text_color(faint).overflow_hidden().whitespace_nowrap().text_ellipsis()))
            .children(l.col_world.then(|| self.world_cell(t, self.hits[ix], sel)))
            .children(l.col_size.then(|| ui::mono(t, human_size(a.size)).w(px(70.)).flex_none().flex().justify_end().text_size(px(11.)).text_color(if sel { fg } else { t.text_muted })))
    }

    fn detail(&self, t: &Theme, l: Layout, cx: &mut Context<Self>) -> Div {
        let panel = div()
            .w(px(l.detail))
            .flex_none()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.bg_surface)
            .border_l_1()
            .border_color(t.border)
            // The player's keys work once the panel is clicked, not the search box's.
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| {
                window.focus(&this.list_focus, cx);
                cx.notify();
            }));
        let Some(a) = self.current() else {
            return panel.child(empty(t, "icons/search.svg", tr("Nothing found"), tr("Try another term or remove the type filter.")));
        };
        let wide = l.detail >= 460.;
        let replaceable = self.replace_target().is_some();
        // Hash, path and offset, one click each to the clipboard.
        let copy_chip = |id: &'static str, label: String, copy: String, cx: &mut Context<Self>| {
            let what = label.clone();
            div()
                .id(id)
                .flex()
                .items_center()
                .h(px(24.))
                .px(px(7.))
                .rounded(px(2.))
                .border_1()
                .border_color(t.border)
                .bg(t.bg_app)
                .cursor_pointer()
                .hover(|s| s.border_color(t.border_strong).text_color(t.text))
                .text_color(t.text_muted)
                .child(ui::mono(t, label).text_size(px(11.)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()));
                    this.say(trf("Copied {}", &[&what]), cx);
                }))
        };
        let replace = |cx: &mut Context<Self>| {
            ui::button(t, "replace", tr("Replace texture…"), Variant::Primary)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.replace_selected(cx)))
        };
        panel
            .child(
                div()
                    .px(px(16.))
                    .pt(px(14.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(ui::mono(t, a.name.clone()).text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())
                            .children(a.modified.then(|| ui::tag(t, tr("Modified"), t.accent)))
                            .children(self.current_id().map(|id| self.star_button(t, id, cx)))
                            .child(ui::kind_tag(t, a.kind)),
                    )
                    .child(
                        ui::mono(t, format!("{} · {}", a.dir, tr_label(&a.format)))
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .mt(px(4.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .mt(px(8.))
                            .children(a.hash.map(|h| copy_chip("copy-hash", format!("{h:#010x}"), format!("{h:#010x}"), cx)))
                            .child(copy_chip("copy-path", tr("Path").to_string(), format!("{}/{}", a.dir, a.name), cx))
                            .child(copy_chip("copy-offset", format!("{:#x}", a.offset), format!("{:#x}", a.offset), cx))
                            .child(ui::spacer())
                            .children(self.floating_preview.is_none().then(|| {
                                ui::button(t, "float-preview", tr("Float preview"), Variant::Ghost)
                                    .h(px(24.))
                                    .px(px(8.))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.open_floating_preview(window, cx);
                                    }))
                            })),
                    ),
            )
            .children(self.current_id().filter(|_| world_ui::is_map(a)).map(|id| {
                div().px(px(16.)).pt(px(7.)).child(
                    ui::button(t, "open-world-region", tr("Open map region"), Variant::Secondary)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_world(Some(id), cx)))
                )
            }))
            .child(self.animation_setup(t, cx))
            .child(self.viewer_tabs(t, false, cx))
            .child(div().flex_1().min_h_0().flex().flex_col().px(px(16.)).py(px(12.)).child(
                if self.floating_preview.is_some() && self.detail_tab == self.floating_viewer_tab() {
                    self.floating_preview_placeholder(t, cx)
                } else {
                    self.viewer(t, l.detail - 32., false, self.detail_tab, cx)
                },
            ))
            .children(self.world_card(t, cx))
            .children((!wide).then(|| {
                div().px(px(16.)).pb(px(8.)).child(
                    ui::mono(t, trf("{} · {} in archive · offset {}", &[&human_size(a.size), &human_size(a.stored), &format!("{:#x}", a.offset)]))
                        .text_size(px(11.))
                        .text_color(t.text_faint)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis(),
                )
            }))
            .child(if wide {
                // The sizes sit on the left of the actions, the main one on the right.
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(16.))
                    .h(px(60.))
                    .flex_none()
                    .border_t_1()
                    .border_color(t.border)
                    .child(
                        ui::mono(t, trf("{} · {} in archive", &[&human_size(a.size), &human_size(a.stored)]))
                            .text_size(px(11.))
                            .text_color(t.text_faint)
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .children(replaceable.then(|| replace(cx)))
                    .children(self.export_segment_button(t, cx))
                    .children(self.export_cancel_buttons(t, cx))
                    .child(self.export_button(t, false, cx))
            } else {
                // Narrow: the main action gets its own full-width row.
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(14.))
                    .border_t_1()
                    .border_color(t.border)
                    .children(replaceable.then(|| replace(cx).w_full()))
                    .children(self.export_segment_button(t, cx).map(|b| b.w_full()))
                    .children(self.export_cancel_buttons(t, cx).into_iter().map(|b| b.w_full()))
                    .child(div().flex().child(self.export_button(t, true, cx)))
            })
    }

    /// For clips and for what they can play on: which skeleton and model the
    /// animations use, collapsed to one line.
    fn animation_setup(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(a) = self.current() else { return div() };
        let clip = is_clip(a);
        let skeleton_candidate = is_model(a);
        let model_candidate = a.kind == AssetKind::Model || a.format.contains("resource 0x4 ");
        if !(clip || skeleton_candidate || model_candidate) {
            return div();
        }
        let selected = self.current_id();
        let custom = self.anim_ref.iter().any(Option::is_some);
        let title = trf("Animation reference: {}", &[&if custom { tr("custom") } else { tr("human") }]);
        let title = format!("{title} {}", if self.anim_setup { "▴" } else { "▾" });
        let names: Vec<SharedString> = [tr("Skeleton"), tr("Model")].into_iter().zip(self.anim_ref).map(|(label, id)| {
            let name = id.and_then(|id| self.lib.as_ref()?.assets.get(id as usize)).map(|a| format!("{} · {}", a.name, a.dir)).unwrap_or_else(|| tr("human").to_string());
            format!("{label}: {name}").into()
        }).collect();
        let set = |index: usize, label: &'static str, id: &'static str, cx: &mut Context<Self>| {
            ui::button(t, id, label, Variant::Secondary).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.anim_ref[index] = selected;
                cx.notify();
            }))
        };
        div().px(px(16.)).pt(px(8.))
            .child(div().id("animation-setup-toggle").cursor_pointer().text_size(px(12.)).text_color(t.text_muted)
                .hover(|s| s.text_color(t.text))
                .child(title)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| { this.anim_setup = !this.anim_setup; cx.notify(); })))
            .when(self.anim_setup, |d| d
                .children(names.into_iter().map(|name| div().mt(px(4.)).text_size(px(11.)).text_color(t.text_muted).overflow_hidden().whitespace_nowrap().text_ellipsis().child(name)))
                .child(div().mt(px(4.)).text_size(px(11.)).text_color(t.text_faint).child(tr("To change it, select a skeleton or a model in the results and assign it here.")))
                .child(div().mt(px(6.)).flex().flex_wrap().gap(px(4.))
                    .when(skeleton_candidate, |d| d.child(set(0, tr("Use as skeleton"), "animation-set-skeleton", cx)))
                    .when(model_candidate, |d| d.child(set(1, tr("Use as model"), "animation-set-model", cx)))
                    .when(custom, |d| d.child(ui::button(t, "animation-reset", tr("Use the human reference"), Variant::Ghost)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.anim_ref = [None; 2];
                            if clip {
                                this.start_animation(Duration::ZERO, cx);
                            }
                            cx.notify();
                        })))))
            )
    }

    /// Visualizar / Hex, the font size and the expand button.
    fn viewer_tabs(&self, t: &Theme, full: bool, cx: &mut Context<Self>) -> Div {
        let tab = |i: usize, label: SharedString, cx: &mut Context<Self>| {
            let on = self.detail_tab == i;
            div()
                .id(("tab", i))
                .px(px(12.))
                .pt(px(10.))
                .pb(px(8.))
                .border_b_2()
                .border_color(if on { t.text } else { gpui::transparent_black() })
                .text_color(if on { t.text } else { t.text_faint })
                .cursor_pointer()
                .hover(|s| s.text_color(t.text))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.detail_tab = i;
                    cx.notify();
                }))
                .child(ui::display(t, label, 14.))
        };
        let small = |id: &'static str, label: &'static str, by: f32, cx: &mut Context<Self>| {
            div()
                .id(id)
                .px(px(8.))
                .py(px(2.))
                .rounded(px(2.))
                .cursor_pointer()
                .text_color(t.text_muted)
                .hover(|s| s.bg(t.bg_raised).text_color(t.text))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.view_font = (this.view_font + by).clamp(9., 24.);
                    cx.notify();
                }))
                .child(ui::display(t, label, 13.))
        };
        // The size and expand controls matter for text and hex.
        let textual = self.detail_tab == 1 || self.shown_preview().is_some_and(|p| p.lines.is_some());
        div()
            .mx(px(8.))
            .mt(px(10.))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(t.border)
            .child(tab(0, tr("View").into(), cx))
            .child(tab(3, tr("Data").into(), cx))
            .child(tab(2, self.relations_label(), cx))
            .child(tab(1, "Hex".into(), cx))
            .child(ui::spacer())
            .when(textual, |d| {
                d.child(small("font-down", "A−", -1., cx)).child(small("font-up", "A+", 1., cx)).child(
                    div()
                        .id("expand")
                        .ml(px(4.))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(2.))
                        .cursor_pointer()
                        .text_color(t.text_muted)
                        .hover(|s| s.bg(t.bg_raised).text_color(t.text))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if !this.viewer_full {
                                this.dock_floating_preview(cx);
                            }
                            this.viewer_full = !this.viewer_full;
                            cx.notify();
                        }))
                        .child(ui::display(t, if full { tr("Collapse") } else { tr("Expand") }, 13.)),
                )
            })
    }

    fn shown_preview(&self) -> Option<&Preview> {
        let id = self.current_id();
        self.preview.as_ref().filter(|(pid, _)| Some(*pid) == id).map(|(_, p)| p)
    }

    /// The selected entry's content for the current tab, `width` wide.
    fn viewer(&self, t: &Theme, width: f32, full: bool, tab: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(a) = self.current() else { return div().into_any_element() };
        let id = self.current_id();
        if tab == 2 {
            return self.relations_view(t, cx);
        }
        if tab == 3 {
            return self.data_view(t, a, id, cx);
        }
        let box_h = (width * 9. / 16.).clamp(180., 640.);
        let frame = || div().flex_1().min_h(px(160.)).rounded(px(2.)).bg(t.bg_raised).overflow_hidden();
        let note = |text: SharedString, color| frame().p(px(12.)).child(div().text_color(color).text_size(px(12.)).child(text)).into_any_element();
        if let Some(asm) = id.and_then(|id| self.lib.as_ref()?.assembly(id)) {
            if let Some(m) = self.model.as_ref().filter(|m| Some(m.id) == id && tab == 0) {
                return self.model_view(t, m, cx);
            }
            if matches!(asm.source, chomp_vfs::assembly::Source::Vehicle(_)) {
                return note(tr("A vehicle's body and wheels, from its category's catalog. Relations lists both; Export GLB saves the vehicle with wheels.").into(), t.text_muted);
            }
            return note(trf("{} parts · {} compositions. Relations lists them; Export GLB puts them together, as the default outfit wears them.", &[&asm.parts.len(), &asm.plans.len()]).into(), t.text_muted);
        }
        if tab == 0 && !full {
            if let Some(v) = self.video.as_ref().filter(|v| Some(v.id) == id) {
                return self.video_view(t, v, box_h, false, cx).into_any_element();
            }
            if let Some(s) = self.sounds.as_ref().filter(|s| Some(s.id) == id) {
                return self.sound_view(t, s, box_h.min(260.), cx).into_any_element();
            }
            if a.format.as_ref() == "Bink 2" {
                return note(tr("Opening video…").into(), t.text_faint);
            }
        }
        if tab == 0 {
            if let Some(m) = self.model.as_ref().filter(|m| Some(m.id) == id) {
                return self.model_view(t, m, cx);
            }
        }
        let Some(p) = self.shown_preview() else { return note(tr("Reading…").into(), t.text_faint) };
        if let Some(e) = p.error.clone() {
            return note(e, t.danger);
        }
        let partial = (!p.whole).then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .mb(px(8.))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.))
                        .text_color(t.text_faint)
                        .child(trf("Showing the first {} of {}", &[&human_size(p.bytes.len() as u64), &human_size(a.size)])),
                )
                .child(
                    ui::button(t, "load-all", tr("Load all"), Variant::Ghost)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_all(cx))),
                )
        });
        let body = match (tab, &p.lines) {
            (0, _) if p.textures.is_some() => self.texture_view(t, p.textures.clone().unwrap(), cx),
            (0, _) if p.picture.is_some() => {
                let (img, caption) = p.picture.clone().unwrap();
                frame()
                    .flex()
                    .flex_col()
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                let sz = img.size(0);
                                let (iw, ih) = (i32::from(sz.width) as f32, i32::from(sz.height) as f32);
                                let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                                if iw <= 0. || ih <= 0. {
                                    return;
                                }
                                let k = (bw / iw).min(bh / ih);
                                let (w, h) = (iw * k, ih * k);
                                let origin = point(bounds.origin.x + px((bw - w) / 2.), bounds.origin.y + px((bh - h) / 2.));
                                let _ = window.paint_image(Bounds::new(origin, size(px(w), px(h))), Corners::default(), img.clone(), 0, false);
                            },
                        )
                        .flex_1()
                        .min_h(px(160.))
                        .m(px(8.)),
                    )
                    .child(ui::mono(t, caption).text_size(px(11.)).text_color(t.text_faint).px(px(10.)).pb(px(8.)))
                    .into_any_element()
            }
            (0, Some(lines)) => self.text_view(t, lines.clone(), p.widest, p.note.clone(), cx),
            (0, None) => frame()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(ui::icon(a.kind.icon(), 56., t.kind_color(a.kind)))
                .child(
                    div()
                        .text_color(t.text_faint)
                        .text_size(px(12.))
                        .child(p.note.clone().unwrap_or_else(|| tr("No viewer for this format yet · see Hex").into())),
                )
                .into_any_element(),
            _ => self.hex_view(t, p.bytes.clone(), width, cx),
        };
        div().flex_1().min_h_0().flex().flex_col().children(partial).child(body).into_any_element()
    }

    fn relations_label(&self) -> SharedString {
        if let Some(asm) = self.current_id().and_then(|id| self.lib.as_ref()?.assembly(id)) {
            return trf("Relations {}", &[&short_count(asm.parts.len() + asm.plans.len())]).into();
        }
        let n = self.current_id().map_or(0, |id| {
            self.refs.as_ref().map_or(0, |r| r.used_by(id).len()) + self.uses_of(id).map_or(0, <[u32]>::len)
        });
        if n > 0 { trf("Relations {}", &[&short_count(n)]).into() } else { tr("Relations").into() }
    }

    /// Where the entry is used and what it uses, from the hashes the game's
    /// data cites; a click shows the other entry.
    fn relations_view(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let frame = div().flex_1().min_h(px(160.)).rounded(px(2.)).bg(t.bg_raised).overflow_hidden();
        let (Some(id), Some(lib)) = (self.current_id(), self.lib.as_ref()) else { return frame.into_any_element() };
        // The model and BVH link comes from the index: it shows without the scan.
        let assembly = lib.assembly(id);
        let linked: Vec<u32> = lib.bvh.get(&id).copied().into_iter().collect();
        let linked_title = if bvh_ui::is_bvh(&lib.assets[id as usize]) { tr("Linked model") } else { tr("Linked BVH") };
        // Who uses the entry takes the full scan: offered, then its progress.
        let search = (self.refs.is_none() && assembly.is_none() && self.refs_job.is_some()).then(|| {
            let note = |msg: SharedString| div().text_size(px(12.)).text_color(t.text_faint).child(msg);
            let total = self.refs_job.as_ref().map_or(0, |j| j.bytes());
            let read = self.refs_done.load(Ordering::Relaxed);
            let body = div().flex().flex_col().items_start().gap(px(6.)).m(px(10.));
            if !self.refs_busy {
                body.child(ui::button(t, "find-used-by", tr("Find what uses this entry"), Variant::Secondary)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.build_refs(cx))))
                    .child(note(tr("The first search reads all the game's data; the result is kept.").into()))
            } else {
                let percent = (read * 100).checked_div(total).unwrap_or(0).min(100);
                body.child(note(trf("Reading file relations… {}%", &[&percent]).into()))
            }
        });
        const MAX: usize = 300;
        let section = |title: &str, items: &[u32], key: &'static str, cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(ui::section(t, &format!("{title} · {}", group(items.len()))).mt(px(10.)).mb(px(4.)).mx(px(10.)))
                .when(items.is_empty(), |d| d.child(div().mx(px(10.)).text_size(px(12.)).text_color(t.text_faint).child(tr("none"))))
                .children(items.iter().take(MAX).enumerate().map(|(k, &other)| {
                    let a = &lib.assets[other as usize];
                    let fam = lib.families.get(a.family as usize).map(|f| SharedString::from(tr_label(&f.name))).unwrap_or_default();
                    div()
                        .id((key, k))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .h(px(26.))
                        .mx(px(4.))
                        .px(px(6.))
                        .rounded(px(2.))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.bg_overlay))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.reveal(other, cx)))
                        .child(ui::icon(a.kind.icon(), 14., t.kind_color(a.kind)))
                        .child(div().flex_none().max_w(px(260.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.)).child(a.name.clone()))
                        .child(div().flex_none().px(px(5.)).h(px(18.)).flex().items_center().rounded(px(2.)).bg(t.bg_overlay).text_size(px(10.)).text_color(t.text_muted).child(fam))
                        .child(ui::mono(t, a.dir.clone()).flex_1().min_w_0().text_size(px(11.)).text_color(t.text_faint).overflow_hidden().whitespace_nowrap().text_ellipsis())
                }))
                .when(items.len() > MAX, |d| d.child(div().mx(px(10.)).text_size(px(11.)).text_color(t.text_faint).child(trf("and {} more", &[&group(items.len() - MAX)]))))
        };
        frame
            .child(
                div()
                    .id("relations")
                    .size_full()
                    .overflow_y_scroll()
                    .pb(px(10.))
                    .children((!linked.is_empty()).then(|| section(linked_title, &linked, "linked", cx)))
                    .children(assembly.map(|asm| div().flex().flex_col().child(section(tr("Parts"), &asm.parts, "parts", cx)).child(section(tr("Compositions"), &asm.plans, "plans", cx))))
                    .children(search)
                    .children(self.refs.as_ref().filter(|_| assembly.is_none()).map(|refs| section(tr("Used by"), refs.used_by(id), "used-by", cx)))
                    .children(self.uses_of(id).filter(|_| assembly.is_none()).map(|uses| section(tr("Uses"), uses, "uses", cx))),
            )
            .into_any_element()
    }

    /// Writes the shown texture as a PNG where the user picks.
    fn save_texture_png(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(img)) = self.tex.as_ref().and_then(|t| t.image.clone()) else { return };
        let Some(a) = self.current() else { return };
        let hash = self
            .shown_preview()
            .and_then(|p| p.textures.as_ref())
            .and_then(|ts| ts.get(self.tex.as_ref().map_or(0, |t| t.index)))
            .and_then(|t| t.hash)
            .map_or_else(String::new, |h| format!("_{h:08x}"));
        let base = a.name.rsplit('/').next().unwrap_or(&a.name).to_string();
        let suffix = self
            .shown_preview()
            .and_then(|p| p.textures.as_ref())
            .and_then(|ts| ts.get(self.tex.as_ref().map_or(0, |t| t.index)))
            .map_or_else(String::new, |t| self.texture_suffix(t));
        let file = format!("{base}{hash}{suffix}.png");
        let a = a.clone();
        self.save_as(&a, file, cx, move |_, dest, cx| Self::write_png(img, dest, cx));
    }

    fn write_png(img: Arc<RenderImage>, dest: std::path::PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let out = dest.clone();
            let r = cx
                .background_executor()
                .spawn(async move {
                    if let Some(d) = out.parent() {
                        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                    }
                    let sz = img.size(0);
                    let (w, h) = (i32::from(sz.width) as u32, i32::from(sz.height) as u32);
                    let px = img.as_bytes(0).ok_or(tr("empty image"))?.to_vec();
                    image::save_buffer(&out, &px, w, h, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |this, cx| {
                let msg = match r {
                    Ok(()) => trf("PNG saved · {}", &[&dest.display()]),
                    Err(e) => trf("Save PNG failed: {}", &[&e]),
                };
                this.say(msg, cx);
            })
            .ok();
        })
        .detach();
    }

    fn line_h(&self) -> f32 {
        (self.view_font * 1.45).round()
    }

    /// Text, virtualized line by line, scrolling both ways.
    fn text_view(&self, t: &Theme, lines: Arc<Vec<SharedString>>, widest: usize, note: Option<SharedString>, cx: &mut Context<Self>) -> AnyElement {
        let (fs, lh) = (self.view_font, self.line_h());
        let digits = lines.len().max(1).to_string().len();
        let gutter = (digits as f32 + 1.) * fs * 0.62;
        let (muted, faint) = (t.text_muted, t.text_faint);
        let mono = t.font_mono.clone();
        let (bright, gold, row_bg) = (t.text, t.gold, t.accent.opacity(0.22));
        // The match shown, and the words to mark wherever they are.
        let current = self.found.as_ref().map(|f| f.lines[f.at] as usize);
        let words = self.found.as_ref().map(|f| f.words.clone()).unwrap_or_default();
        let matches = self.found.as_ref().map(|f| {
            let step = |id, label, by| {
                ui::button(t, id, label, Variant::Neutral)
                    .h(px(24.))
                    .px(px(10.))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.step_found(by, cx)))
            };
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .mb(px(6.))
                .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(gold).child(trf("Match {} of {} · line {}", &[&(f.at + 1), &f.lines.len(), &(f.lines[f.at] + 1)])))
                .when(f.lines.len() > 1, |d| d.child(step("found-previous", tr("Previous"), -1)).child(step("found-next", tr("Next"), 1)))
        });
        div()
            .flex_1()
            .min_h(px(160.))
            .flex()
            .flex_col()
            .children(matches)
            .children(note.map(|n| div().mb(px(6.)).text_size(px(11.)).text_color(t.text_faint).child(n)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .rounded(px(2.))
                    .bg(t.bg_raised)
                    .overflow_hidden()
                    .child(
                        uniform_list("text-lines", lines.len(), move |range: std::ops::Range<usize>, _, _| {
                            range
                                .map(|i| {
                                    let here = current == Some(i);
                                    let marked: Vec<_> = marks(&lines[i], &words).into_iter().map(|r| {
                                        (r, gpui::HighlightStyle { color: Some(bright), background_color: Some(gold.opacity(if here { 0.55 } else { 0.28 })), ..Default::default() })
                                    }).collect();
                                    let number = if here { gold } else { faint };
                                    div()
                                        .flex()
                                        .min_w_full()
                                        // Past the list's padding and the scrollbar.
                                        .pr(px(28.))
                                        .when(here, |d| d.bg(row_bg))
                                        .h(px(lh))
                                        .font_family(mono.clone())
                                        .text_size(px(fs))
                                        .line_height(px(lh))
                                        .whitespace_nowrap()
                                        .child(div().flex_none().w(px(gutter)).mr(px(10.)).text_right().text_color(number).child((i + 1).to_string()))
                                        .child(div().flex_none().text_color(if here { bright } else { muted }).child(gpui::StyledText::new(lines[i].clone()).with_highlights(marked)))
                                })
                                .collect::<Vec<_>>()
                        })
                        .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
                        .with_width_from_item(Some(widest))
                        .track_scroll(&self.viewer_scroll)
                        .size_full()
                        .p(px(8.))
                        .pb(px(14.)),
                    )
                    .child(self.scrollbar(t, Bar::ViewerX, cx))
                    .child(self.scrollbar(t, Bar::Viewer, cx)),
            )
            .into_any_element()
    }

    /// Bytes as hex and ASCII, as many a row as fit; a click picks a byte and
    /// the inspector below reads it as numbers and text.
    fn hex_view(&self, t: &Theme, bytes: Arc<Vec<u8>>, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let (fs, lh) = (self.view_font - 1., self.line_h() - 1.);
        let cw = fs * 0.62;
        // Offset (8) + gap, 3 a byte, gap, 1 a byte; the scrollbar and padding.
        let fits = |n: usize| (10. + 3. * n as f32 + 2. + n as f32) * cw + 36. <= width;
        let per_row = [32usize, 16, 8].into_iter().find(|&n| fits(n)).unwrap_or(4);
        let rows = bytes.len().div_ceil(per_row);
        let sel = self.hex_sel;
        let mono = t.font_mono.clone();
        let (muted, faint, on_bg, on_fg, accent) = (t.text_muted, t.text_faint, t.accent, t.text_on_light, t.accent.opacity(0.25));
        let list_bytes = bytes.clone();
        let list = uniform_list(
            "hex-rows",
            rows,
            cx.processor(move |_this, range: std::ops::Range<usize>, _, cx| {
                let b = &list_bytes;
                range
                    .map(|r| {
                        let start = r * per_row;
                        let end = (start + per_row).min(b.len());
                        let cell = |off: usize, text: String, w: f32, hex: bool, cx: &mut Context<Self>| {
                            let picked = sel == Some(off);
                            div()
                                .id((if hex { "hx" } else { "ha" }, off))
                                .flex_none()
                                .w(px(w))
                                .cursor_pointer()
                                .when(picked, |d| d.bg(on_bg).text_color(on_fg))
                                .when(!picked && sel.is_some_and(|s| s / per_row == r), |d| d.bg(accent))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(move |this, _: &gpui::MouseDownEvent, _, cx| {
                                        this.hex_sel = Some(off);
                                        cx.notify();
                                    }),
                                )
                                .child(text)
                        };
                        let hex: Vec<_> = (start..end).map(|o| cell(o, format!("{:02x}", b[o]), cw * 3., true, cx)).collect();
                        let ascii: Vec<_> = (start..end)
                            .map(|o| {
                                let c = b[o];
                                cell(o, if (0x20..0x7f).contains(&c) { (c as char).to_string() } else { ".".into() }, cw, false, cx)
                            })
                            .collect();
                        div()
                            .flex()
                            .h(px(lh))
                            .font_family(mono.clone())
                            .text_size(px(fs))
                            .line_height(px(lh))
                            .whitespace_nowrap()
                            .text_color(muted)
                            .child(div().flex_none().w(px(cw * 10.)).text_color(faint).child(format!("{start:08x}")))
                            .children(hex)
                            .child(div().flex_none().w(px(cw * 2.)))
                            .children(ascii)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.viewer_scroll)
        .size_full()
        .p(px(8.));
        let inspector = div()
            .mt(px(8.))
            .p(px(10.))
            .rounded(px(2.))
            .bg(t.bg_raised)
            .flex()
            .flex_col()
            .gap(px(2.))
            .text_size(px(11.))
            .children(match sel.filter(|&s| s < bytes.len()) {
                Some(at) => inspect(&bytes, at)
                    .into_iter()
                    .map(|(k, v)| {
                        div()
                            .flex()
                            .gap(px(10.))
                            .child(div().w(px(64.)).flex_none().text_color(t.text_faint).child(k))
                            .child(ui::mono(t, v).text_color(t.text_muted).overflow_hidden().whitespace_nowrap().text_ellipsis())
                    })
                    .collect::<Vec<_>>(),
                None => vec![div().text_color(t.text_faint).child(tr("Click a byte to see what it stands for."))],
            });
        div()
            .flex_1()
            .min_h(px(160.))
            .flex()
            .flex_col()
            .child(div().relative().flex_1().min_h_0().rounded(px(2.)).bg(t.bg_raised).overflow_hidden().child(list).child(self.scrollbar(t, Bar::Viewer, cx)))
            .child(inspector)
            .into_any_element()
    }

    /// The text or hex view over the list and the detail.
    fn viewer_page(&self, t: &Theme, l: Layout, cx: &mut Context<Self>) -> Div {
        let Some(a) = self.current() else { return div() };
        let width = l.list + SPLIT + l.detail;
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(t.bg_surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .px(px(16.))
                    .pt(px(14.))
                    .child(ui::display(t, a.name.clone(), 19.).min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())
                    .child(ui::mono(t, format!("{} · {}", a.dir, tr_label(&a.format))).text_color(t.text_faint).overflow_hidden().whitespace_nowrap().text_ellipsis())
                    .child(ui::spacer())
                    .child(ui::key(t, "Esc")),
            )
            .child(self.viewer_tabs(t, true, cx))
            .child(div().flex_1().min_h_0().flex().flex_col().px(px(16.)).py(px(12.)).child(self.viewer(t, width - 32., true, self.detail_tab, cx)))
    }
}

impl Chomp {
    /// Switches the interface's language and remembers it. Filter words in the
    /// query are rewritten in the new language.
    fn set_lang(&mut self, l: i18n::Lang, cx: &mut Context<Self>) {
        let kinds = self.active_kinds();
        let families = self.active_families();
        let names = self.name_filter();
        i18n::set_lang(l);
        let _ = settings::set_lang(l);
        self.clear_filter_words();
        for k in kinds {
            self.add_filter_word(Word::Type, kind_word(k));
        }
        let family_names: Vec<_> = families.into_iter().filter_map(|i| self.lib.as_ref().map(|lib| lib.families[i].name.clone())).collect();
        for name in family_names {
            self.add_filter_word(Word::Format, &slug(&tr_label(&name)));
        }
        if let Some(n) = names {
            self.add_filter_word(Word::Name, n.word());
        }
        self.refilter();
        cx.notify();
    }
}

struct Video {
    id: u32,
    player: Option<Player>,
    image: Option<Arc<RenderImage>>,
    error: Option<SharedString>,
    /// Where the progress bar was painted, for clicks.
    bar: Rc<Cell<Bounds<Pixels>>>,
    /// Position, paused and failed as last drawn.
    seen: (u32, bool, bool),
    /// Empty until read, and for a video without subtitles.
    subtitles: subs_ui::Tracks,
}

/// A model shown in 3D: decoded off the UI thread, drawn by the renderer's
/// thread whenever the view changes.
#[derive(Default, Clone, Copy)]
pub(super) struct VehicleVariantChoice {
    /// The vehicle's look (`VehicleLooks::look`), or `None` for its first.
    pub paint: Option<usize>,
    /// Selected index into `WHEEL_STYLES` (`0` = catalog default).
    pub wheel_style: usize,
    /// Selected livery (`*_sign_mesh_*`) index (`0` = none, `1..` = group index + 1).
    pub livery: usize,
    /// Selected wear/rust overlay (`*_overlay`) index (`0` = none, `1..` = group index + 1).
    pub wear: usize,
    /// Whether the textures stay for the next look ([`ModelTextures`]).
    pub keep_textures: bool,
}

#[derive(Clone)]
pub(super) struct VehiclePaintOption {
    /// Which of the vehicle's looks (`VehicleLooks::look`).
    pub look: usize,
    pub label: String,
    pub swatches: Vec<[u8; 3]>,
}

#[derive(Clone)]
pub(super) struct VehicleOverlayGroup {
    pub label: String,
    pub assets: Vec<u32>,
}

pub(super) struct VehicleVariants {
    pub body_asset: u32,
    pub paints: Vec<VehiclePaintOption>,
    pub paint_idx: usize,
    pub has_wheels: bool,
    pub wheel_idx: usize,
    pub liveries: Vec<VehicleOverlayGroup>,
    pub livery_idx: usize,
    pub wears: Vec<VehicleOverlayGroup>,
    pub wear_idx: usize,
    pub busy: bool,
}

/// Selectable wheel styles for the vehicle inspector (`None` = auto by catalog/width;
/// `Some(None)` = no wheels / body only; `Some(Some((rim_tag, tyre_tag)))` = explicit style).
pub(super) const WHEEL_STYLES: &[(&str, Option<Option<(&str, &str)>>)] = &[
    ("Catalog default", None),
    ("Street", Some(Some(("street", "car")))),
    ("Sport", Some(Some(("highend", "lowpro")))),
    ("SUV", Some(Some(("suv", "car")))),
    ("Muscle", Some(Some(("muscle", "muscle")))),
    ("Off-road", Some(Some(("offroad", "offroad")))),
    ("Classic", Some(Some(("classic", "vintage")))),
    ("Race", Some(Some(("race", "track")))),
    ("Truck / Industrial", Some(Some(("industrial", "truck")))),
    ("Motorbike", Some(Some(("motorbike_street", "motorbike")))),
    ("Bicycle", Some(Some(("bicycle", "bicycle_road")))),
    ("Aircraft", Some(Some(("steel", "aircraft")))),
    ("None (body only)", Some(None)),
];

#[derive(Clone)]
pub(super) struct CharacterOutfitOption {
    pub label: String,
    /// `None` = default outfit; `Some((composition_asset_id, outfit_hash))` = explicit population outfit.
    pub outfit: Option<(u32, u32)>,
}

#[derive(Clone)]
pub(super) enum SlotOverride {
    /// Keep whatever part the active outfit wears for this category.
    Default,
    /// Replace the composition's category slot with this part.
    Use(chomp_vfs::characters::Worn),
    /// Remove the category slot completely (e.g. bald or clean-shaven).
    None,
}

pub(super) struct CharacterVariants {
    pub options: Vec<CharacterOutfitOption>,
    pub idx: usize,
    /// What can be worn, by category: the character's own parts first, then
    /// every other part of its body rig.
    pub wardrobe: Vec<crate::wardrobe::Category>,
    /// The category shown in the picker.
    pub shelf: usize,
    /// The part picked for each category changed from the outfit's.
    pub chosen: HashMap<u32, SlotOverride>,
    /// Pictures of parts, by catalog key, and whether some are being drawn.
    pub previews: std::collections::VecDeque<(u64, Option<Arc<RenderImage>>)>,
    pub previews_busy: bool,
    pub busy: bool,
}

impl CharacterVariants {
    pub fn selected_outfit(&self) -> Option<(u32, u32)> {
        self.options.get(self.idx).and_then(|o| o.outfit)
    }
}

struct ModelView {
    /// Where the animation's position bar is drawn.
    seek: Rc<Cell<Bounds<Pixels>>>,
    id: u32,
    /// Vertices, triangles and parts once decoded, or why it was not.
    info: Option<Result<(usize, usize, usize), SharedString>>,
    /// The renderer's number for it.
    shown: u64,
    billboard_yaw: Option<f32>,
    view: chomp_render::View,
    /// What the renderer was last asked to draw.
    sent: Option<chomp_render::View>,
    image: Option<Arc<RenderImage>>,
    /// GPU time of the shown picture.
    ms: f32,
    playback: Option<crate::animation_playback::Playback>,
    playback_error: Option<String>,
    /// Why nothing can be drawn.
    error: Option<SharedString>,
    /// Where the picture was laid out, the window's scale and the background.
    area: Rc<Cell<Area>>,
    /// The mouse's last position while dragging.
    drag: Option<gpui::Point<Pixels>>,
    /// The textures its materials use, and the one picked in the list.
    textures: Vec<ModelTex>,
    tex_sel: usize,
    tex_inspection: Option<TextureInspection>,
    tex_previews: std::collections::VecDeque<(u64, Option<Arc<RenderImage>>)>,
    tex_previews_busy: bool,
    tex_override: Vec<u16>,
    tex_request: u64,
    /// The decoded geometry, kept when a BVH can be drawn over it.
    mesh: Option<Arc<chomp_render::Model>>,
    bvh: Option<bvh_ui::Overlay>,
    /// The entry whose geometry is shown (a BVH shows its model's).
    source: u32,
    /// Render modes, detail levels and the texture carousel.
    viewer: model_viewer_ui::State,
    /// Vehicle paint & wheel variation state when previewing a vehicle.
    vehicle_variants: Option<VehicleVariants>,
    /// Character profile / outfit variation state when previewing a character.
    character_variants: Option<CharacterVariants>,
}

enum TextureInspection {
    Loading,
    Image(Arc<RenderImage>),
    Unavailable,
}

/// A texture a model's materials use, from the texture database.
#[derive(Clone)]
struct ModelTex {
    hash: u64,
    materials: Vec<u16>,
    width: u32,
    height: u32,
    format: &'static str,
    /// Stored in sRGB: a color texture (the others are normals and masks).
    color: bool,
    /// Its data can be read (and so replaced).
    readable: bool,
}

/// Bounds, scale and background (sRGB).
type Area = (Bounds<Pixels>, f32, [f32; 3]);

fn is_clip(a: &Asset) -> bool {
    a.format.contains("clip dictionary")
}

/// An animscene, played as a cutscene.
fn is_scene(a: &Asset) -> bool {
    a.format.contains("animscene")
}

/// An asset's decoded resource.
fn decoded_resource(lib: &Library, a: &Asset) -> Result<Vec<u8>, String> {
    a.read(&lib.file_path(a)).map_err(|e| e.0)
}

/// Where the drawables to export are: the one the viewer shows, or every one
/// of a dictionary.
fn glb_drawables(data: &[u8], a: &Asset) -> Result<Vec<usize>, String> {
    let size = a.size as usize;
    if !a.format.contains("resource 0x4 ") {
        let main = chomp_vfs::mesh::layout(data, size, a.format.contains("fragment")).ok().and_then(|l| l.first().map(|g| g.drawable));
        if let Some(at) = main {
            return Ok(vec![at]);
        }
    }
    let found: Vec<usize> = chomp_vfs::mesh::find_drawables(data, size).into_iter().map(|f| f.0).collect();
    if found.is_empty() {
        return Err("No supported drawable in this asset".into());
    }
    Ok(found)
}

/// What a part that is cut out of another is undivided.
fn whole_asset(lib: &Library, look: &Look) -> Option<Asset> {
    let whole: Vec<Asset> = look.whole.iter().filter_map(|&id| lib.assets.get(id as usize).cloned()).collect();
    (!whole.is_empty()).then(|| finest(lib, &whole, &[whole.len()]))?.into_iter().next()
}

/// The undivided drawable of a part that is cut (its place in `data`, the
/// bytes of `a`), dressed as the cut one is.
fn whole_mesh(data: &[u8], a: &Asset, look: &Look) -> Option<(usize, chomp_vfs::mesh::Mesh)> {
    let &[drawable] = glb_drawables(data, a).ok()?.as_slice() else { return None };
    Some((drawable, shown_mesh(data, a.size as usize, drawable, &Look { hidden: None, ..look.clone() }, true, None).ok()??))
}

/// A drawable as an assembly shows it: without the body regions its
/// clothes hide, normals that face away repaired, and none for a lone
/// triangle among other pieces (a placeholder for hair and brows drawn by
/// other means, not a surface). Its parts are still the file's geometries:
/// [`split_decorated_sheets`] comes after what goes by them.
fn shown_mesh(data: &[u8], size: usize, drawable: usize, look: &Look, among_others: bool, shape: Option<(&chomp_vfs::body_shape::Moves, &chomp_vfs::body_shape::Moves)>) -> Result<Option<chomp_vfs::mesh::Mesh>, String> {
    let mut mesh = chomp_vfs::mesh::drawable_in(data, size, drawable)?;
    if let Some((own, body)) = shape {
        let palettes: Vec<_> = chomp_vfs::mesh::layout_in(data, size, drawable)?.iter()
            .map(|l| chomp_vfs::animation::model_bone_palette(data, l.model).unwrap_or_default()).collect();
        chomp_vfs::body_shape::apply(&mut mesh, &palettes, own, body);
    }
    if let Some(h) = look.hidden {
        mesh.hide_regions(&h);
    }
    // The outfit's textures come first: a colour one among them wins.
    if !look.textures.is_empty() {
        let k = look.textures.len();
        for m in &mut mesh.materials {
            m.textures.splice(0..0, look.textures.iter().copied());
            // Keep `base_color_slots` and `texture_parameters` aligned with the
            // prepended outfit textures so normal/specular/detail lookups still
            // read their own slots instead of shifted neighbour textures.
            for slot in &mut m.base_color_slots {
                *slot += k;
            }
            m.base_color_slots.splice(0..0, 0..k);
            if !m.texture_parameters.is_empty() {
                // Slot 0 of `look.textures` is the outfit's diffuse texture; slot 1 (when present)
                // is the outfit's BC5 normal map (`0x1e77_bf4c`), which `preview_maps` validates by
                // format so non-normal or missing hashes cleanly fall back to the drawable's own slot.
                let prefix = (0..k).map(|i| match i {
                    0 => 0xc8e8_c282,
                    1 => 0x1e77_bf4c,
                    _ => 0u32,
                });
                m.texture_parameters.splice(0..0, prefix);
            }
        }
    }
    for m in &mut mesh.materials {
        m.tint = m.tint.or(look.tint);
        // ped_hair cards are coloured by the hair, not by the slot.
        if m.shader_hash != 0xb5d4_7c70 {
            m.slot_paint.clone_from(&look.paint);
        }
        // Decoration presets also include clothing dirt and prints. This bake is for skin.
        if matches!(m.shader_hash,
            0x379e_fcef | // ped_standard_head
            0x210f_bc6a | // ped_standard_skin
            0x8d69_edab | // ped_standard_lod_skin
            0x5ab0_b830   // ped_standard_skin_tattoo_bake
        ) {
            m.decoration_atlases.clone_from(&look.decorations);
        }
    }
    mesh.repair_normals();
    Ok((!(among_others && mesh.indices.len() <= 3)).then_some(mesh))
}

/// Find the character's uniquely named head shape without guessing among
/// multiple variants. Unsupported or missing resources leave the preview alone.
fn character_head_shape(lib: &Library, c: &chomp_vfs::characters::Character) -> Option<(Vec<u8>, usize)> {
    let prefix = format!("{}_head_", c.name.to_ascii_lowercase());
    let mut hashes: Vec<u64> = c.parts.iter().filter_map(|part| {
        let asset = lib.assets.get(*part.lods.first()? as usize)?;
        let name = asset.name.to_ascii_lowercase();
        (name.starts_with(&prefix) && name.ends_with("_full") && !name.contains("_eyes_"))
            .then_some(asset.hash64?)
    }).collect();
    hashes.sort_unstable();
    hashes.dedup();
    if hashes.len() != 1 { return None; }
    let mut shapes = lib.assets.iter().filter(|a| a.hash64 == Some(hashes[0]) && a.format.contains("resource 0x67 "));
    let shape = shapes.next()?;
    if shapes.next().is_some() { return None; }
    Some((decoded_resource(lib, shape).ok()?, shape.size as usize))
}

/// The body's decoration atlases lay it out on the second UV set (the head's
/// share its colour texture's, the first), so the bake needs each triangle on
/// both sets. Where the colour texture is shared (mirrored limbs reuse the
/// same texels) one baked texture cannot carry both sides' ink: the
/// triangles are split into sheets whose texels each lead to one place on
/// the atlases, every sheet past the first drawn with a copy of the material
/// (same textures, its own bake).
fn split_decorated_sheets(mesh: &mut chomp_vfs::mesh::Mesh) {
    const GRID: usize = 512;
    let [base, decor] = [&mesh.uv_sets[0], &mesh.uv_sets[1]];
    let mut indices = Vec::with_capacity(mesh.indices.len());
    let mut parts = Vec::with_capacity(mesh.parts.len());
    let mut copies: HashMap<(u16, usize), u16> = HashMap::new();
    let mut new_materials = Vec::new();
    let mut sheets: HashMap<u16, Vec<Vec<Option<[f32; 2]>>>> = HashMap::new();
    for p in &mesh.parts {
        let corners = &mesh.indices[p.start as usize..(p.start + p.count) as usize];
        let decorated = mesh.materials.get(p.shader as usize)
            .is_some_and(|m| !m.decoration_atlases.is_empty() && m.shader_hash != 0x379e_fcef);
        if !decorated {
            parts.push(chomp_vfs::mesh::Part { start: indices.len() as u32, ..*p });
            indices.extend_from_slice(corners);
            continue;
        }
        let grids = sheets.entry(p.shader).or_default();
        let mut by_sheet: Vec<Vec<(u32, [[f32; 2]; 6])>> = Vec::new();
        for (n, t) in corners.chunks_exact(3).enumerate() {
            let uv = |set: &Vec<[f32; 2]>, k: usize| set.get(t[k] as usize).copied();
            let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) =
                (uv(base, 0), uv(base, 1), uv(base, 2), uv(decor, 0), uv(decor, 1), uv(decor, 2))
            else {
                continue;
            };
            let tri = [a, b, c, d, e, f];
            // The texels the triangle covers (and its middle), with the atlas
            // place each leads to.
            let mut texels = Vec::new();
            let px = [a, b, c].map(|q| [q[0] * GRID as f32, q[1] * GRID as f32]);
            let area = (px[1][0] - px[0][0]) * (px[2][1] - px[0][1]) - (px[2][0] - px[0][0]) * (px[1][1] - px[0][1]);
            let at = |w: [f32; 3]| [0, 1].map(|k| w[0] * d[k] + w[1] * e[k] + w[2] * f[k]);
            let mid = [0, 1].map(|k| (px[0][k] + px[1][k] + px[2][k]) / 3.0);
            texels.push(((mid[1].max(0.0) as usize).min(GRID - 1) * GRID + (mid[0].max(0.0) as usize).min(GRID - 1), at([1.0 / 3.0; 3])));
            if area.abs() > 1e-9 {
                let lo = |k: usize| px.iter().map(|q| q[k]).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
                let hi = |k: usize| (px.iter().map(|q| q[k]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(GRID);
                for y in lo(1)..hi(1) {
                    for x in lo(0)..hi(0) {
                        let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                        let edge = |p: [f32; 2], q: [f32; 2]| ((q[0] - p[0]) * (cy - p[1]) - (cx - p[0]) * (q[1] - p[1])) / area;
                        let w = [edge(px[1], px[2]), edge(px[2], px[0]), edge(px[0], px[1])];
                        if w.iter().all(|&w| w >= 0.0) {
                            texels.push((y * GRID + x, at(w)));
                        }
                    }
                }
            }
            let fits = |grid: &Vec<Option<[f32; 2]>>| texels.iter().all(|&(i, q)| {
                grid[i].is_none_or(|o| (o[0] - q[0]).abs() + (o[1] - q[1]).abs() < 0.02)
            });
            let sheet = match grids.iter().position(fits) {
                Some(s) => s,
                None => {
                    grids.push(vec![None; GRID * GRID]);
                    grids.len() - 1
                }
            };
            for &(i, q) in &texels {
                grids[sheet][i] = Some(q);
            }
            if by_sheet.len() <= sheet {
                by_sheet.resize_with(sheet + 1, Vec::new);
            }
            by_sheet[sheet].push(((3 * n) as u32, tri));
        }
        for (sheet, tris) in by_sheet.into_iter().enumerate() {
            if tris.is_empty() {
                continue;
            }
            let material = if sheet == 0 {
                p.shader
            } else {
                *copies.entry((p.shader, sheet)).or_insert_with(|| {
                    let mut copy = mesh.materials[p.shader as usize].clone();
                    copy.decoration_uvs.clear();
                    new_materials.push(copy);
                    (mesh.materials.len() + new_materials.len() - 1) as u16
                })
            };
            let start = indices.len() as u32;
            for &(offset, tri) in &tris {
                indices.extend_from_slice(&corners[offset as usize..offset as usize + 3]);
                let target = match (material as usize).checked_sub(mesh.materials.len()) {
                    Some(k) => &mut new_materials[k],
                    None => &mut mesh.materials[material as usize],
                };
                target.decoration_uvs.push(tri);
            }
            parts.push(chomp_vfs::mesh::Part { start, count: indices.len() as u32 - start, shader: material, bones: p.bones });
        }
    }
    mesh.materials.extend(new_materials);
    mesh.indices = indices;
    mesh.parts = parts;
}

/// Formats a ped hair/beard drawable name (e.g. `player_story000_00_hairponytail_fr1_000_wavy_l08_...`
/// or `cs_jason_beardstubble_mr1_000_straight_l04_m_full`) into a compact UI label.
pub(crate) fn format_slot_label(drawable_name: &str, prefix: &str) -> String {
    let lower = drawable_name.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split('_').collect();
    let Some(hi) = tokens.iter().position(|t| t.starts_with(prefix) && t.len() > prefix.len()) else {
        return drawable_name.to_string();
    };
    let style_raw = tokens[hi].trim_start_matches(prefix);
    let mut chars = style_raw.chars();
    let style = match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => style_raw.to_string(),
    };
    let num = tokens.get(hi + 2).filter(|t| t.bytes().all(|b| b.is_ascii_digit()));
    let tex = tokens.get(hi + 3).filter(|t| matches!(**t, "straight" | "wavy" | "curly" | "braided" | "coily" | "afro"));
    let len = tokens
        .iter()
        .skip(hi + 2)
        .find(|t| t.len() == 3 && t.starts_with('l') && t[1..].bytes().all(|b| b.is_ascii_digit()))
        .map(|t| t.to_ascii_uppercase());
    let mut out = match num {
        Some(n) => format!("{style} {n}"),
        None => style,
    };
    if prefix == "beard" {
        if let Some(l) = len {
            out = format!("{out} · {l}");
        } else if let Some(t) = tex {
            out = format!("{out} · {t}");
        }
    } else if let Some(t) = tex {
        out = format!("{out} · {t}");
    }
    out
}

/// What a character can be shown in: its outfits, and the parts its body
/// rig can wear, by category.
fn build_character_variants(lib: &Library, id: u32) -> Option<CharacterVariants> {
    let mut options = Vec::new();
    let mut seen: std::collections::HashSet<(u32, u32)> = std::collections::HashSet::new();
    let mut comp_ids: Vec<u32> = Vec::new();
    // 1. Named profiles & outfits from poppedprofiles.
    for model in lib.population_models(id) {
        if !comp_ids.contains(&model.composition) {
            comp_ids.push(model.composition);
        }
        for profile in &model.profiles {
            for &outfit in &profile.outfits {
                if !seen.insert((model.composition, outfit)) {
                    continue;
                }
                let label = match &profile.name {
                    Some(name) if profile.outfits.len() == 1 => name.clone(),
                    Some(name) => format!("{name} · 0x{outfit:08x}"),
                    None => format!("0x{:08x} · 0x{outfit:08x}", profile.hash),
                };
                options.push(CharacterOutfitOption {
                    label,
                    outfit: Some((model.composition, outfit)),
                });
            }
        }
    }
    // 2. Native outfits declared directly inside the character's 0x71 composition(s).
    let character = lib.character_of(id);
    if let Some(c) = character {
        let mut comp_outfit_num = 0usize;
        for &comp_id in &c.compositions {
            if !comp_ids.contains(&comp_id) {
                comp_ids.push(comp_id);
            }
            let Some(asset) = lib.assets.get(comp_id as usize) else { continue };
            if !asset.format.starts_with("resource 0x71 ") {
                continue;
            }
            let Ok(data) = decoded_resource(lib, asset) else { continue };
            for oid in chomp_vfs::characters::outfit_ids(&data) {
                if !seen.insert((comp_id, oid)) {
                    continue;
                }
                if chomp_vfs::characters::outfit_by_id(&data, oid).is_empty() {
                    continue;
                }
                comp_outfit_num += 1;
                options.push(CharacterOutfitOption {
                    label: format!("Outfit {comp_outfit_num} · 0x{oid:08x}"),
                    outfit: Some((comp_id, oid)),
                });
            }
        }
    }
    // 3. What can be worn: the parts its own compositions offer, and every
    // part of its body rig (what shops and barbers have).
    let own: Vec<chomp_vfs::characters::Worn> = comp_ids
        .iter()
        .filter_map(|&k| lib.assets.get(k as usize))
        .filter(|a| a.format.starts_with("resource 0x71 "))
        .filter_map(|a| decoded_resource(lib, a).ok())
        .flat_map(|data| chomp_vfs::characters::slot_options(&data))
        .collect();
    let own_keys: HashSet<u64> = own.iter().map(|w| w.key).collect();
    let wardrobe_lib = lib.wardrobe();
    let rig = character.and_then(|c| wardrobe_lib.rig_of(c)).or_else(|| comp_ids.iter().find_map(|&k| lib.characters.of(k).and_then(|c| wardrobe_lib.rig_of(c))));
    let mut parts: HashMap<u64, chomp_vfs::characters::Worn> = HashMap::new();
    for w in own {
        parts.entry(w.key).or_insert(w);
    }
    for category in rig.map(|r| wardrobe_lib.categories(r)).unwrap_or_default() {
        for p in &category.pieces {
            parts.entry(p.worn.key).or_insert_with(|| p.worn.clone());
        }
    }
    let mut wardrobe = crate::wardrobe::shelves(lib, parts.into_values());
    for category in &mut wardrobe {
        for p in &mut category.pieces {
            p.own = own_keys.contains(&p.worn.key);
        }
        // Stable: each group keeps its order by label.
        category.pieces.sort_by_key(|p| !p.own);
    }
    // Parts that only fill the body in (no choice to make) are left out.
    wardrobe.retain(|c| c.pieces.len() > 1 || c.id == chomp_vfs::characters::CATEGORY_HAIR || c.id == chomp_vfs::characters::CATEGORY_BEARD);
    if options.len() > 1 {
        options.insert(
            0,
            CharacterOutfitOption {
                label: tr("Default outfit").to_string(),
                outfit: None,
            },
        );
    } else {
        options.clear();
    }
    if options.len() <= 1 && wardrobe.is_empty() {
        return None;
    }
    Some(CharacterVariants {
        options,
        idx: 0,
        wardrobe,
        shelf: 0,
        chosen: HashMap::new(),
        previews: Default::default(),
        previews_busy: false,
        busy: false,
    })
}

fn apply_slot_override(worn: &mut Vec<chomp_vfs::characters::Worn>, category: u32, choice: &SlotOverride) {
    match choice {
        SlotOverride::Default => {}
        SlotOverride::None => {
            worn.retain(|w| w.category != category);
        }
        SlotOverride::Use(custom) => {
            worn.retain(|w| w.category != category);
            worn.push(custom.clone());
        }
    }
}

fn character_parts_for_selection(
    lib: &Library,
    kept: &mut ModelTextures,
    c: &chomp_vfs::characters::Character,
    selected_outfit: Option<(u32, u32)>,
    chosen: &HashMap<u32, SlotOverride>,
) -> Vec<(Vec<u32>, Look)> {
    use chomp_vfs::characters::{hair_presets, outfit_with_decorations};
    let mut raw_outfit = if let Some((comp, outfit)) = selected_outfit {
        lib.assets
            .get(comp as usize)
            .and_then(|a| Some((a, decoded_resource(lib, a).ok()?)))
            .map(|(a, data)| (outfit_with_decorations(&data, Some(outfit)), hair_presets(&data, Some(outfit)), a.name.clone()))
            .filter(|o| !o.0.0.is_empty())
    } else {
        None
    };
    if raw_outfit.is_none() {
        raw_outfit = c
            .compositions
            .iter()
            .filter_map(|&k| lib.assets.get(k as usize))
            .filter_map(|a| Some((a, decoded_resource(lib, a).ok()?)))
            .map(|(a, d)| (outfit_with_decorations(&d, None), hair_presets(&d, None), a.name.clone()))
            .find(|o| !o.0.0.is_empty());
    }
    if let Some(((mut worn, presets), hair, name)) = raw_outfit {
        let mut categories: Vec<_> = chosen.iter().collect();
        categories.sort_by_key(|c| *c.0);
        for (&category, choice) in categories {
            apply_slot_override(&mut worn, category, choice);
        }
        let parts = named_hair(lib, &name, worn_parts(lib, kept, (worn, presets), &hair));
        if !parts.is_empty() {
            return parts;
        }
    }
    c.parts.iter().map(|p| (p.lods.clone(), Look::default())).collect()
}

/// Gives grooms that name no hair colour the preset named after the
/// composition that dresses them, when there is one: a creature's fur names
/// none, and its preset is keyed by the creature's own name (see
/// [`chomp_vfs::hair_colour::HairColours::named`]).
fn named_hair(lib: &Library, name: &str, mut parts: Vec<(Vec<u32>, Look)>) -> Vec<(Vec<u32>, Look)> {
    let groomed = |lods: &[u32]| lods.iter().any(|l| lib.grooms.contains_key(l));
    if !parts.iter().any(|(lods, look)| look.hair.is_none() && groomed(lods)) {
        return parts;
    }
    let Some(own) = lib.hair_colours().named(name).map(Arc::new) else { return parts };
    for (lods, look) in &mut parts {
        if look.hair.is_none() && groomed(lods) {
            look.hair = Some(own.clone());
            look.fur = true;
        }
    }
    parts
}

/// How a character's animscene has it when it opens: its bones' moves, and
/// where it stands in the world.
struct ScenePose {
    moves: chomp_vfs::body_shape::Moves,
    world: glam::Mat4,
}

/// Entity `entity` of the animscene `scene`, posed on `skeleton` by the first
/// clip it plays there.
fn scene_pose(lib: &Library, (scene, entity): (u32, u32), skeleton: &[chomp_vfs::animation::Bone]) -> Option<ScenePose> {
    use chomp_vfs::animation::{self, root};
    use glam::{Mat4, Quat, Vec3};
    let opening = chomp_vfs::animscene::parse(&decoded_resource(lib, lib.assets.get(scene as usize)?).ok()?)?.opening(entity)?;
    let bytes = decoded_resource(lib, lib.assets.iter().find(|a| a.hash == Some(opening.clip.dictionary) && a.format.contains("clip dictionary"))?).ok()?;
    let dict = animation::dictionary(&bytes).ok()?;
    let (key, t) = dict.clips.iter().find(|c| c.key == opening.clip.name)?.at(opening.offset)?;
    let x = dict.animations.iter().find(|x| x.key == key)?;
    let frame = (t / x.duration.max(1e-6) * x.frames.saturating_sub(1) as f32).round() as usize;
    let f = animation::decode::frame(&bytes, x, frame.min(x.frames.saturating_sub(1) as usize) as _).ok()?;
    let mut pose = animation::bind_pose(skeleton);
    animation::apply_frame(skeleton, &x.tracks, &f, &mut pose).ok()?;
    let turn = |kind| root::value(&x.tracks, &f, kind).map(Quat::from_array).filter(|q| q.length_squared() > 1e-6).map_or(Quat::IDENTITY, Quat::normalize);
    // The root track is the root itself, from the facing: `apply_frame` sets
    // it from the rest, which faces the other way, so that is taken back.
    if let Some(k) = skeleton.iter().position(|b| b.parent.is_none() && b.name.eq_ignore_ascii_case("skel_root")) {
        let rest = Quat::from_array(skeleton[k].rotation);
        pose[k].rotation = (rest.conjugate() * Quat::from_array(pose[k].rotation)).normalize().to_array();
    }
    let at = root::vec3(&x.tracks, &f, root::MOVER_TRANSLATION).map_or(Vec3::ZERO, Vec3::from);
    let mover = Mat4::from_rotation_translation(turn(root::MOVER_ROTATION), at) * Mat4::from_quat(turn(root::MOVER_FACING));
    Some(ScenePose { moves: chomp_vfs::body_shape::pose_moves(skeleton, &pose), world: opening.place * mover })
}

/// A character as a script leaves it: its default outfit, as the animscene
/// the script has it play poses it, when there is one.
fn load_scripted_character(lib: &Library, c: &chomp_vfs::characters::Character, scene: Option<(u32, u32)>) -> Result<(chomp_render::Model, Vec<ModelTex>, Option<glam::Mat4>), String> {
    // The fragment filed under the same key as its composition holds its
    // skeleton.
    let pose = scene.and_then(|scene| c.compositions.iter().filter_map(|&k| lib.assets.get(k as usize)).find_map(|comp| {
        let key = comp.hash64?;
        let skeleton = lib.assets.iter().filter(|a| a.hash64 == Some(key) && a.format.contains("fragment"))
            .find_map(|a| crate::animation_playback::skeleton(&decoded_resource(lib, a).ok()?).ok())?;
        scene_pose(lib, scene, &skeleton)
    }));
    let mut kept = ModelTextures::new(lib);
    let parts = character_parts_for_selection(lib, &mut kept, c, None, &HashMap::new());
    let (model, tex) = parts_model_posed(lib, &mut kept, &parts, character_head_shape(lib, c), Some((c, None)), pose.as_ref().map(|p| &p.moves))?;
    Ok((model, tex, pose.map(|p| p.world)))
}

/// Moves each guide strand of `hair` as the skin vertex nearest its root
/// moved (`followed`: each vertex at rest and its move), and each groom's
/// middle as the vertex nearest it.
fn follow_skin(hair: &mut chomp_render::Hair, followed: &[([f32; 3], Option<glam::Mat4>)]) {
    let points: Vec<([f32; 3], glam::Mat4)> = followed.iter().filter_map(|&(p, m)| Some((p, m?))).collect();
    if points.is_empty() {
        return;
    }
    // Vertices by cells of a few centimetres, looked through outward.
    const CELL: f32 = 0.04;
    let cell = |p: [f32; 3]| p.map(|v| (v / CELL).floor() as i32);
    let mut grid: HashMap<[i32; 3], Vec<usize>> = HashMap::new();
    for (k, (p, _)) in points.iter().enumerate() {
        grid.entry(cell(*p)).or_default().push(k);
    }
    let nearest = |p: [f32; 3]| -> glam::Mat4 {
        let c = cell(p);
        let d = |q: &[f32; 3]| (0..3).map(|k| (q[k] - p[k]).powi(2)).sum::<f32>();
        for ring in 1..4 {
            let best = (-ring..=ring).flat_map(|x| (-ring..=ring).flat_map(move |y| (-ring..=ring).map(move |z| [c[0] + x, c[1] + y, c[2] + z])))
                .filter_map(|k| grid.get(&k)).flatten()
                .min_by(|&&a, &&b| d(&points[a].0).total_cmp(&d(&points[b].0)));
            if let Some(&k) = best {
                return points[k].1;
            }
        }
        points.iter().min_by(|a, b| d(&a.0).total_cmp(&d(&b.0))).map_or(glam::Mat4::IDENTITY, |x| x.1)
    };
    let starts: Vec<usize> = hair.grooms.iter().map(|g| g.first as usize).chain(std::iter::once(hair.guides.len())).collect();
    for (gi, g) in hair.grooms.iter_mut().enumerate() {
        let per = (g.per_guide as usize).max(1);
        for guide in hair.guides[starts[gi]..starts[gi + 1].max(starts[gi])].chunks_mut(per) {
            let m = nearest([guide[0][0], guide[0][1], guide[0][2]]);
            for p in guide {
                let q = m.transform_point3(glam::Vec3::new(p[0], p[1], p[2]));
                p[..3].copy_from_slice(&q.to_array());
            }
        }
        g.centre = nearest(g.centre).transform_point3(glam::Vec3::from(g.centre)).to_array();
    }
}

/// Holds what is worn under a garment in where it comes through it, from
/// the outermost in. Garments say what goes under them by hiding some of it:
/// a shirt does so for trousers unless it is tucked in them. Skin stays as
/// it is: garments hide the regions of it they cover, so what is left shows.
fn hold_layers(meshes: &mut [chomp_vfs::mesh::Mesh], layers: &[u32], covers: &[Vec<u32>]) {
    // Necklaces, earrings, rings and watches may show over clothes that hide
    // some of them; a head is in no layer.
    const PASSES: usize = 4;
    let garment = |layer: u32| layer != 0 && !JEWELLERY.contains(&layer);
    let mut order: Vec<usize> = (0..meshes.len()).filter(|&k| garment(layers[k]) && layers[k] > 2).collect();
    order.sort_by_key(|&k| std::cmp::Reverse(layers[k]));
    let skin: Vec<usize> = (0..meshes.len()).filter(|&k| layers[k] <= 2).collect();
    let mut body: Option<Vec<cloth_layers::Sheet>> = None;
    let mut outers: HashMap<usize, cloth_layers::Outer> = HashMap::new();
    for (n, &inner) in order.iter().enumerate() {
        let mut held = std::mem::take(&mut meshes[inner]);
        let over: Vec<usize> = order[..n].iter().copied().filter(|&o| layers[o] > layers[inner] && covers[o].contains(&layers[inner]) && !cloth_seen::worn_over(&held, &meshes[o])).collect();
        if over.is_empty() {
            meshes[inner] = held;
            continue;
        }
        let under: Vec<&chomp_vfs::mesh::Mesh> = (0..meshes.len()).filter(|k| !over.contains(k)).map(|k| &meshes[k]).collect();
        let holders = over.clone();
        let over: Vec<&chomp_vfs::mesh::Mesh> = over.into_iter().map(|k| &meshes[k]).collect();
        let skin: Vec<&chomp_vfs::mesh::Mesh> = skin.iter().map(|&k| &meshes[k]).collect();
        let weld = cloth_layers::welded(&held.positions);
        let still = held.positions.clone();
        // What one pass leaves of a spot, the next may hold otherwise.
        for pass in 0..PASSES {
            let mut tries = vec![held.positions.clone()];
            if !cloth_seen::press(&mut held, &weld, &over) {
                break;
            }
            tries.push(held.positions.clone());
            for &k in &holders {
                outers.entry(k).or_insert_with(|| cloth_layers::Outer::of(&meshes[k]));
            }
            held.positions.clone_from(&tries[0]);
            holders.iter().for_each(|k| cloth_layers::hold(&mut held, &outers[k]));
            tries.push(held.positions.clone());
            // Slow, so only for what the others leave, and once.
            if pass == 1 {
                let body = body.get_or_insert_with(|| skin.iter().map(|m| cloth_layers::Sheet::shell(m)).collect());
                held.positions.clone_from(&tries[0]);
                holders.iter().for_each(|k| cloth_layers::settle(&mut held, &outers[k], body));
                tries.push(held.positions.clone());
            }
            cloth_seen::choose(&mut held, &still, &tries, &weld, &over, &under);
            if pass > 0 && held.positions == tries[0] {
                break;
            }
        }
        drop((over, under, skin));
        meshes[inner] = held;
    }
}

/// Lifts a necklace out of the garment it lies on. Garments say which
/// necklaces go under them by hiding some of those: one that does so for one
/// layer of necklaces and not for another has that other over it.
fn lift_necklaces(meshes: &mut [chomp_vfs::mesh::Mesh], layers: &[u32], covers: &[Vec<u32>]) {
    const NECKLACES: [u32; 2] = [8, 9];
    for k in (0..meshes.len()).filter(|&k| NECKLACES.contains(&layers[k])) {
        let mut necklace = std::mem::take(&mut meshes[k]);
        for o in (0..meshes.len()).filter(|&o| !covers[o].contains(&layers[k]) && covers[o].iter().any(|l| NECKLACES.contains(l))) {
            cloth_layers::lift(&mut necklace, &meshes[o]);
        }
        meshes[k] = necklace;
    }
}

/// Holds each groom of `hair` (read from `grooms`) under what `worn` meshes
/// cover its roots. Of those hidden by region where something covers them
/// the strands the clothes cover are left out instead: `skins` tells which
/// of `worn` are the body's own.
fn under_headwear(hair: &mut chomp_render::Hair, worn: &[(Vec<[f32; 3]>, Vec<u32>)], skins: &[bool], grooms: &[chomp_vfs::groom::Groom]) {
    if worn.is_empty() {
        return;
    }
    let mut thick = vec![0f32; hair.grooms.len()];
    for s in &hair.strands {
        if let Some(t) = thick.get_mut(s.groom as usize) {
            *t = t.max(s.clump[2]);
        }
    }
    let ends: Vec<usize> = hair.grooms.iter().skip(1).map(|g| g.first as usize).chain([hair.guides.len()]).collect();
    let of = |skin: bool| worn.iter().zip(skins).filter(|x| *x.1 == skin).map(|x| x.0).collect::<Vec<_>>();
    let (skin, clothes) = (of(true), of(false));
    let mut covered: Vec<Vec<bool>> = vec![Vec::new(); hair.grooms.len()];
    for (k, (((g, end), thick), groom)) in hair.grooms.iter().zip(ends).zip(thick).zip(grooms).enumerate() {
        let Some(guides) = hair.guides.get_mut(g.first as usize..end) else { continue };
        if groom.bare.is_empty() || groom.regions.iter().all(|&r| r == 0) {
            hair_cover::tuck(guides, g.per_guide as usize, g.centre, thick.min(0.01), worn);
        } else {
            covered[k] = hair_cover::covered(guides, g.per_guide as usize, &skin, &clothes);
        }
    }
    hair.strands.retain(|s| {
        let of = &covered[s.groom as usize];
        !s.corners.iter().zip(s.weights).any(|(&c, w)| w > 0.0 && of.get(c as usize) == Some(&true))
    });
}

/// A character's skin as hair roots sit on it: per vertex, its place and
/// texture coordinate, and the material it is drawn with (numbered across
/// the meshes, as they are put together).
#[derive(Default)]
struct Skin {
    points: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    materials: Vec<usize>,
}

impl Skin {
    fn of(meshes: &[chomp_vfs::mesh::Mesh]) -> Skin {
        let mut skin = Skin::default();
        let mut first = 0;
        for m in meshes {
            skin.add(m, first);
            first += m.materials.len();
        }
        skin
    }

    /// Takes in a mesh whose materials are numbered from `first`.
    fn add(&mut self, m: &chomp_vfs::mesh::Mesh, first: usize) {
        let mut material = vec![usize::MAX; m.positions.len()];
        for p in &m.parts {
            for &v in m.indices.iter().skip(p.start as usize).take(p.count as usize) {
                if let Some(x) = material.get_mut(v as usize) {
                    *x = first + p.shader as usize;
                }
            }
        }
        for (k, &mat) in material.iter().enumerate() {
            if mat != usize::MAX && let Some(&uv) = m.uvs.get(k) {
                self.points.push(m.positions[k]);
                self.uvs.push(uv);
                self.materials.push(mat);
            }
        }
    }

    /// The material of the skin nearest `p`.
    fn material_at(&self, p: [f32; 3]) -> Option<usize> {
        let d = |q: &[f32; 3]| (0..3).map(|k| (q[k] - p[k]).powi(2)).sum::<f32>();
        self.points.iter().enumerate().min_by(|a, b| d(a.1).total_cmp(&d(b.1))).map(|(k, _)| self.materials[k])
    }

    /// Multiplies each strand of `hair` by its skin's colour texture at the
    /// root's texture coordinate (a groom stores one per guide; a grown
    /// strand blends its guides'), as the game's strand shader does:
    /// weighed by the texture's alpha.
    fn colour(&self, hair: &mut chomp_render::Hair, grooms: &[chomp_vfs::groom::Groom], textures: &[Option<Arc<chomp_render::Image>>]) {
        let materials: Vec<Vec<Option<usize>>> = grooms.iter().map(|g| g.strands.iter().map(|s| s.points.first().and_then(|&p| self.material_at(p))).collect()).collect();
        for s in &mut hair.strands {
            let g = s.groom as usize;
            let Some(groom) = grooms.get(g) else { continue };
            let main = (0..3).max_by(|&a, &b| s.weights[a].total_cmp(&s.weights[b])).unwrap_or(0);
            let Some(image) = materials[g].get(s.corners[main] as usize).copied().flatten().and_then(|m| textures.get(m)).and_then(Option::as_ref) else { continue };
            let mut uv = [0.0f32; 2];
            for k in 0..3 {
                let Some(r) = groom.root_uvs.get(s.corners[k] as usize) else { continue };
                uv[0] += s.weights[k] * r[0];
                uv[1] += s.weights[k] * r[1];
            }
            let [r, g, b, a] = bilinear(image, uv);
            let linear = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
            let srgb = |c: f32| (if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 } * 255.0).round().clamp(0.0, 255.0) as u8;
            let tint = [r, g, b].map(|c| srgb(1.0 + a * (linear(c) - 1.0)));
            s.shade = chomp_render::HairStrand::shade_of(s.shade as u8, Some(tint));
        }
    }
}

/// An image's colour at `uv` (wrapping), each channel 0 to 1.
fn bilinear(image: &chomp_render::Image, uv: [f32; 2]) -> [f32; 4] {
    let (w, h) = (image.width.max(1) as usize, image.height.max(1) as usize);
    let x = uv[0].rem_euclid(1.0) * w as f32 - 0.5;
    let y = uv[1].rem_euclid(1.0) * h as f32 - 0.5;
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |i: f32, j: f32, c: usize| {
        let (i, j) = ((i as isize).rem_euclid(w as isize) as usize, (j as isize).rem_euclid(h as isize) as usize);
        image.rgba.get((j * w + i) * 4 + c).map_or(1.0, |&v| f32::from(v) / 255.0)
    };
    std::array::from_fn(|c| {
        let top = at(x0, y0, c) * (1.0 - fx) + at(x0 + 1.0, y0, c) * fx;
        let bottom = at(x0, y0 + 1.0, c) * (1.0 - fx) + at(x0 + 1.0, y0 + 1.0, c) * fx;
        top * (1.0 - fy) + bottom * fy
    })
}

/// One part alone, as the wardrobe picker shows it.
fn piece_model(lib: &Library, worn: &chomp_vfs::characters::Worn) -> Result<chomp_render::Model, String> {
    let mut kept = ModelTextures::new(lib);
    let parts = worn_parts(lib, &mut kept, (vec![worn.clone()], Vec::new()), &HashMap::new());
    if parts.is_empty() {
        return Err(tr("No part could be read").into());
    }
    parts_model_posed(lib, &mut kept, &parts, None, None, None).map(|m| m.0)
}

/// An assembly put together as one model, in its parts' shared space: a
/// character in its default outfit, a vehicle's body.
fn load_assembly(lib: &Library, asm: &chomp_vfs::assembly::Assembly) -> Result<(chomp_render::Model, Vec<ModelTex>), String> {
    load_assembly_outfit(lib, &mut ModelTextures::new(lib), asm, None, &HashMap::new())
}

/// [`load_assembly_outfit`] for the model on screen: its textures stay for
/// its next outfit.
fn show_assembly_outfit(
    lib: &Library,
    asm: &chomp_vfs::assembly::Assembly,
    selected: Option<(u32, u32)>,
    chosen: &HashMap<u32, SlotOverride>,
) -> Result<(chomp_render::Model, Vec<ModelTex>), String> {
    let mut kept = ModelTextures::take(lib);
    let model = load_assembly_outfit(lib, &mut kept, asm, selected, chosen);
    kept.keep(lib);
    model
}

fn load_assembly_outfit(
    lib: &Library,
    kept: &mut ModelTextures,
    asm: &chomp_vfs::assembly::Assembly,
    selected: Option<(u32, u32)>,
    chosen: &HashMap<u32, SlotOverride>,
) -> Result<(chomp_render::Model, Vec<ModelTex>), String> {
    let c = match asm.source {
        chomp_vfs::assembly::Source::Character(c) => c,
        chomp_vfs::assembly::Source::Vehicle(v) => {
            let body = lib.vehicles.get(v as usize).and_then(|v| v.lods.first()).and_then(|&k| lib.assets.get(k as usize)).ok_or("Vehicle not found")?;
            return load_model(lib, body);
        }
    };
    let c = lib.characters.list.get(c as usize).ok_or("Character not found")?;
    let parts = character_parts_for_selection(lib, kept, c, selected, chosen);
    parts_model_posed(lib, kept, &parts, character_head_shape(lib, c), Some((c, selected)), None)
}

/// The shape records and body skeleton for the same outfit as the preview.
fn character_body_shape_inputs(lib: &Library, c: &chomp_vfs::characters::Character, selected: Option<(u32, u32)>) -> Option<(Vec<(u32, bool)>, Vec<chomp_vfs::animation::Bone>)> {
    let from = |id: u32, outfit: Option<u32>| {
        let a = lib.assets.get(id as usize)?;
        let bytes = decoded_resource(lib, a).ok()?;
        if chomp_vfs::characters::outfit_with_decorations(&bytes, outfit).0.is_empty() { return None; }
        Some(chomp_vfs::characters::body_shapes(&bytes, outfit))
    };
    let records = selected.and_then(|(id, outfit)| from(id, Some(outfit)))
        .or_else(|| c.compositions.iter().find_map(|&id| from(id, None)))?;
    let ped = c.ped.filter(|p| p.human && p.fragment != 0)?;
    let skeleton = lib.assets.iter().filter(|a| a.hash64 == Some(ped.fragment) && a.format.contains("fragment"))
        .find_map(|a| crate::animation_playback::skeleton(&decoded_resource(lib, a).ok()?).ok())?;
    Some((records, skeleton))
}

/// Where the rigs put a character's worn parts, and the shape of its body.
struct WornShape {
    /// Each drawable's part and place in its file, in the order of `posed.own`.
    owner: Vec<(usize, usize)>,
    posed: chomp_vfs::body_shape::Posed,
}

impl WornShape {
    /// `decoded`: the drawn piece of each of `parts` (by number), with its
    /// bytes and the places of its drawables.
    fn of(lib: &Library, parts: &[(Vec<u32>, Look)], decoded: &[(usize, &Asset, Vec<u8>, Vec<usize>)], c: &chomp_vfs::characters::Character, selected: Option<(u32, u32)>) -> Option<Self> {
        let (records, skeleton) = character_body_shape_inputs(lib, c, selected)?;
        let resources = lib.body_shapes();
        let mut numbers = resources.data.numbers(&records);
        let (mut owner, mut wear) = (Vec::new(), Vec::new());
        for (piece, a, data, drawables) in decoded {
            let original = parts.get(*piece).and_then(|p| p.0.first()).and_then(|id| lib.assets.get(*id as usize)).and_then(|asset| asset.hash64);
            let hash = original.filter(|&h| !resources.data.rigs(h, &[]).is_empty()).or(a.hash64).unwrap_or(0);
            resources.data.add_numbers(parts.get(*piece).map_or(&[], |p| &p.1.numbers), &mut numbers);
            for &drawable in drawables {
                owner.push((*piece, drawable));
                wear.push(chomp_vfs::body_shape::Wear {
                    drawable: hash,
                    sets: parts.get(*piece).map(|p| p.1.rig_sets.clone()).unwrap_or_default(),
                    bones: chomp_vfs::body_shape::own_bones(data, drawable),
                    layer: parts.get(*piece).map_or(0, |p| p.1.layer),
                });
            }
        }
        let posed = chomp_vfs::body_shape::pose(&resources.data, &skeleton, &wear, &numbers, |entry| resources.record(entry));
        Some(Self { owner, posed })
    }

    /// Where the body's shape takes each vertex of its skin (layers 0 to 2)
    /// from: what hair grows on.
    fn skin_moves(&self, parts: &[(Vec<u32>, Look)], decoded: &[(usize, &Asset, Vec<u8>, Vec<usize>)]) -> Vec<([f32; 3], Option<glam::Mat4>)> {
        let mut out = Vec::new();
        for (piece, a, data, drawables) in decoded.iter().filter(|d| parts.get(d.0).is_some_and(|p| p.1.layer <= 2)) {
            for &drawable in drawables {
                let (Some((own, body)), Ok(raw)) = (self.moves(*piece, drawable), chomp_vfs::mesh::drawable_in(data, a.size as usize, drawable)) else { continue };
                let palettes: Vec<_> = chomp_vfs::mesh::layout_in(data, a.size as usize, drawable).map(|ls| ls.iter().map(|l| chomp_vfs::animation::model_bone_palette(data, l.model).unwrap_or_default()).collect()).unwrap_or_default();
                let moved = chomp_vfs::body_shape::vertex_moves(&raw, &palettes, own, body);
                out.extend(raw.positions.iter().copied().zip(moved.into_iter().map(|m| Some(m.unwrap_or(glam::Mat4::IDENTITY)))));
            }
        }
        out
    }

    /// A drawable's own bones' moves, and the body's.
    fn moves(&self, piece: usize, drawable: usize) -> Option<(&chomp_vfs::body_shape::Moves, &chomp_vfs::body_shape::Moves)> {
        let i = self.owner.iter().position(|x| *x == (piece, drawable))?;
        Some((self.posed.own.get(i)?, &self.posed.body))
    }
}

/// Worn parts as one model, with their hair grown, every part skinned to `pose` (bone moves
/// from rest, by bone name hash) when given; the hair follows the skin
/// under each guide's root.
fn parts_model_posed(lib: &Library, kept: &mut ModelTextures, parts: &[(Vec<u32>, Look)], head_shape: Option<(Vec<u8>, usize)>, character: Option<(&chomp_vfs::characters::Character, Option<(u32, u32)>)>, pose: Option<&chomp_vfs::body_shape::Moves>) -> Result<(chomp_render::Model, Vec<ModelTex>), String> {
    let all: Vec<Asset> = parts.iter().flat_map(|p| p.0.iter().filter_map(|&l| lib.assets.get(l as usize).cloned())).collect();
    let groups: Vec<usize> = parts.iter().map(|p| p.0.iter().filter(|&&l| (l as usize) < lib.assets.len()).count()).collect();
    let pieces = finest(lib, &all, &groups);
    use rayon::prelude::*;
    let decoded: Vec<_> = pieces.par_iter().enumerate().filter_map(|(piece, a)| {
        let data = decoded_resource(lib, a).ok()?;
        let drawables = glb_drawables(&data, a).ok()?;
        Some((piece, a, data, drawables))
    }).collect();
    let shape = character.filter(|_| pose.is_none()).and_then(|(c, selected)| WornShape::of(lib, parts, &decoded, c, selected));
    let mut meshes: Vec<chomp_vfs::mesh::Mesh> = Vec::new();
    let mut mesh_fabrics: Vec<Option<chomp_vfs::palettes::Fabric>> = Vec::new();
    let mut mesh_regions: Vec<Option<[chomp_vfs::palettes::Region; chomp_vfs::palettes::REGIONS]>> = Vec::new();
    let mut mesh_region_maps: Vec<Option<u64>> = Vec::new();
    let mut mesh_skin_recolors: Vec<Option<([u8; 3], [u8; 3])>> = Vec::new();
    let mut mesh_layers: Vec<u32> = Vec::new();
    let mut material_layers: Vec<u32> = Vec::new();
    let mut mesh_covers: Vec<Vec<u32>> = Vec::new();
    // Posed: the parts at rest. Posed or shaped: where each vertex hair
    // grows from went.
    let mut rest = Skin::default();
    let no_moves = chomp_vfs::body_shape::Moves::new();
    let mut followed = shape.as_ref().map(|s| s.skin_moves(parts, &decoded)).unwrap_or_default();
    for (piece, a, data, drawables) in &decoded {
        let first = meshes.len();
        let look = parts.get(*piece).map_or_else(Look::default, |p| p.1.clone());
        for &drawable in drawables {
            let moves = shape.as_ref().and_then(|s| s.moves(*piece, drawable)).or(pose.map(|p| (&no_moves, p)));
            let Ok(Some(mut mesh)) = shown_mesh(data, a.size as usize, drawable, &look, pieces.len() > 1, moves) else { continue };
            // The divided one is coarser, down to its buttons: the whole one's
            // are shown.
            let finer = whole_asset(lib, &look).filter(|_| pose.is_none()).and_then(|whole| {
                let still = shown_mesh(data, a.size as usize, drawable, &look, pieces.len() > 1, None).ok()??;
                let data = decoded_resource(lib, &whole).ok()?;
                Some(cloth_layers::finer_pieces(whole_mesh(&data, &whole, &look)?.1, &still, &mut mesh)?.0)
            });
            split_decorated_sheets(&mut mesh);
            if let Some(pose) = pose {
                // Where the skin was, for the hair to follow it.
                let palettes: Vec<_> = chomp_vfs::mesh::layout_in(data, a.size as usize, drawable).map(|ls| ls.iter().map(|l| chomp_vfs::animation::model_bone_palette(data, l.model).unwrap_or_default()).collect()).unwrap_or_default();
                if let (Ok(raw), Ok(Some(mut still))) = (chomp_vfs::mesh::drawable_in(data, a.size as usize, drawable), shown_mesh(data, a.size as usize, drawable, &look, pieces.len() > 1, None)) {
                    split_decorated_sheets(&mut still);
                    let moved = chomp_vfs::body_shape::vertex_moves(&raw, &palettes, &no_moves, pose);
                    if !meshes[first..].iter().any(|m| m.positions == mesh.positions && m.indices == mesh.indices) {
                        rest.add(&still, meshes.iter().map(|m| m.materials.len()).sum());
                        followed.extend(raw.positions.iter().copied().zip(moved));
                    }
                }
            }
            if a.name.to_ascii_lowercase().starts_with("head_mr1_base_")
                && let Some((shape, size)) = &head_shape {
                let _ = chomp_vfs::head_morph::apply(&mut mesh, shape, *size);
            }
            for mesh in std::iter::once(mesh).chain(finer) {
                if meshes[first..].iter().any(|m| m.positions == mesh.positions && m.indices == mesh.indices) {
                    continue;
                }
                mesh_fabrics.extend(std::iter::repeat(look.fabric).take(mesh.materials.len()));
                mesh_regions.extend(std::iter::repeat(look.regions).take(mesh.materials.len()));
                mesh_region_maps.extend(std::iter::repeat(look.region_map).take(mesh.materials.len()));
                mesh_skin_recolors.extend(std::iter::repeat(look.skin_recolor).take(mesh.materials.len()));
                mesh_layers.push(look.layer);
                material_layers.extend(std::iter::repeat(look.layer).take(mesh.materials.len()));
                mesh_covers.push(look.covers.clone());
                meshes.push(mesh);
            }
        }
    }
    if meshes.is_empty() {
        return Err(tr("No part could be read").into());
    }
    #[cfg(test)]
    if cloth_measure::measure(&mut meshes, &mesh_layers, &mesh_covers) {
        return Err(String::new());
    }
    hold_layers(&mut meshes, &mesh_layers, &mesh_covers);
    lift_necklaces(&mut meshes, &mesh_layers, &mesh_covers);
    // Fur takes the colour of the skin it grows from: where each mesh's
    // vertices are, with their texture coordinates and materials.
    let skin = parts.iter().any(|p| p.1.fur).then(|| if pose.is_some() { rest } else { Skin::of(&meshes) });
    let (head_grooms, body_grooms) = character_grooms_split(lib, parts);
    // What is worn over head hair; fur grows out of what it covers.
    let worn: Vec<_> = if head_grooms.is_empty() || skin.is_some() { Vec::new() } else { meshes.iter().map(|m| (m.positions.clone(), m.indices.clone())).collect() };
    let skins: Vec<bool> = mesh_layers.iter().map(|&l| SKIN.contains(&l)).collect();
    let mut m = chomp_vfs::gltf::assemble(meshes)?;
    // Hair shares no surface with anything: put after, not assembled.
    // Split head/facial grooms from body hair (arm/chest/leg) so body hair uses
    // much finer strands (~0.18 mm) and a softer lighter colour instead of thick dark lines.
    let hair_mat_start = m.materials.len();
    let colours = groom_colours(lib, parts);
    // The strands grow and are drawn on the GPU, shaded as one material
    // without triangles of its own.
    let hair = gpu_hair_and_grooms(lib, &head_grooms, &body_grooms, &colours, HAIR_STRANDS, hair_mat_start as u16);
    if hair.is_some() {
        let mut strands = chomp_vfs::mesh::Material::default();
        strands.tint = Some([255; 3]);
        strands.double_sided = true;
        m.materials.push(strands);
    }
    // Read per-material subsurface scattering strength and shader classification
    // before `render_model` consumes `m`:
    // - [`EYE_SHADER`]: keep sclera opaque & white.
    let ped_meta: Vec<(f32, bool)> = m.materials.iter()
        .map(|mat| {
            let is_eye = mat.shader_hash == EYE_SHADER;
            let sss = if is_eye {
                0.0
            } else {
                mat.constants.iter()
                    .find(|&&(h, _)| h == 0x48a8_92c5)
                    .and_then(|(_, w)| w.first().copied())
                    .map(f32::from_bits)
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0)
            };
            (sss, is_eye)
        })
        .collect();
    let id_maps: Vec<Option<u64>> = m.materials.iter().map(chomp_vfs::mesh::Material::garment_id_map).collect();
    let plain: Vec<bool> = m.materials.iter().map(chomp_vfs::mesh::Material::is_plain_ped).collect();
    let (mut model, used) = render_model_from(lib, m, None, VehicleVariantChoice::default(), kept);
    model.hair = hair.map(|(mut hair, grooms)| {
        if let Some(skin) = &skin {
            skin.colour(&mut hair, &grooms, &model.textures);
        }
        follow_skin(&mut hair, &followed);
        under_headwear(&mut hair, &worn, &skins, &grooms);
        Arc::new(hair)
    });
    // Decode preset fabric weave textures (`0xd2b5_98e5` from the Palettes PSO) once per hash.
    let ModelTextures { ttdb, remade: known, weaves, fabrics, .. } = kept;
    let ttdb = &*ttdb;
    // Keep ped `pbr_maps` (`speculartex`, now properly aligned after `shown_mesh`) for natural
    // roughness variation, while replacing the world detail atlas with the preset fabric weave
    // textures on clothing.
    model.details.resize(ped_meta.len(), None);
    for (mi, (detail, (sss, is_eye))) in model.details.iter_mut().zip(ped_meta).enumerate() {
        let is_hair = mi >= hair_mat_start;
        // Eye textures pack an iris mask in Alpha (sclera has A=0); force opaque so the
        // white sclera is not discarded by the fragment shader's alpha cutout.
        if is_eye {
            if let Some(Some(img)) = model.textures.get_mut(mi) {
                *img = remade(known, img, None, |rgba| rgba.par_chunks_exact_mut(4).for_each(|px| px[3] = 255));
            }
        } else if let Some((donor_rgb, target_rgb)) = mesh_skin_recolors.get(mi).copied().flatten() {
            // Rebalance a donor body skin texture from its catalog ABGR colour to the target's exact colour.
            if let Some(Some(img)) = model.textures.get_mut(mi) {
                *img = remade(known, img, Some((donor_rgb, target_rgb)), |rgba| recolour_skin(rgba, donor_rgb, target_rgb));
            }
        }
        let garment = mesh_regions.get(mi).copied().flatten().and_then(|regions| {
            let maps = [&mesh_region_maps, &id_maps].map(|maps| maps.get(mi).copied().flatten());
            let map = maps.into_iter().flatten().find_map(|hash| weave(ttdb, weaves, hash, WHOLE))?;
            Some(garment_regions(ttdb, &regions, map, weaves, fabrics))
        });
        let fabric = mesh_fabrics.get(mi).copied().flatten().filter(|_| garment.is_none());
        let weave_tex = fabric.and_then(|f| weave(ttdb, weaves, f.weave_tex, THREADS_SIDE));
        let (tiling, albedo, mask) = if let (Some(fab), Some(tex)) = (fabric, weave_tex) {
            (fab.tiling(), -1.0, Some(tex))
        } else {
            ([0.0, 0.0], 0.0, None)
        };
        let (translucent, emissive) = match detail {
            Some(d) => (d.translucent, d.emissive.clone()),
            None => (false, None),
        };
        *detail = Some(chomp_render::MaterialDetail {
            tiling,
            albedo,
            mask,
            translucent,
            emissive,
            subsurface: sss,
            // Eyes too: the automotive clearcoat veils the iris in studio blue.
            no_clearcoat: true,
            is_hair,
            garment,
            ..Default::default()
        });
        if plain.get(mi) == Some(&true) {
            metal(&mut model.normal_maps, &mut model.pbr_maps, detail.get_or_insert_default(), mi, material_layers.get(mi).copied().unwrap_or(0), known);
        }
    }
    Ok((model, used))
}

/// The ped eye shader: its colour's alpha is an iris mask, not a cutout.
const EYE_SHADER: u32 = 0x89a1_cf72;

/// Rebalances a donor's skin picture from its colour to the target's.
fn recolour_skin(rgba: &mut [u8], donor: [u8; 3], target: [u8; 3]) {
    use rayon::prelude::*;
    let to_lin = |c: u8| ((c as f32) / 255.0).powf(2.2);
    let to_srgb = |x: f32| (x.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0 + 0.5) as u8;
    let ratio = [0, 1, 2].map(|c| (to_lin(target[c]) / to_lin(donor[c]).max(0.005)).clamp(0.55, 1.85));
    let levels: [[u8; 256]; 3] = ratio.map(|r| std::array::from_fn(|v| to_srgb(to_lin(v as u8) * r)));
    rgba.par_chunks_exact_mut(4).for_each(|px| {
        for (value, levels) in px.iter_mut().zip(&levels) {
            *value = levels[usize::from(*value)];
        }
    });
}

/// Necklaces to watches, see `chomp_vfs::characters::layer`.
const JEWELLERY: std::ops::RangeInclusive<u32> = 8..=16;
/// The body's own layers, which clothes hide regions of.
const SKIN: std::ops::RangeInclusive<u32> = 0..=2;
/// How rough jewellery whose map the files lack is.
const USUAL_ROUGHNESS: u8 = 115;

/// Draws a character's metal as metal: a material whose PBR map says so, or
/// jewellery whose map the game's files lack. Of the pieces that have one
/// nearly all are metal throughout, about as rough.
fn metal(
    normals: &mut [Option<Arc<chomp_render::Image>>],
    pbr: &mut [Option<Arc<chomp_render::Image>>],
    detail: &mut chomp_render::MaterialDetail,
    material: usize,
    layer: u32,
    known: &mut Remade,
) {
    let flat = |rgb: [u8; 3]| Arc::new(chomp_render::Image { width: 1, height: 1, rgba: vec![rgb[0], rgb[1], rgb[2], 255] });
    // No maps are read at low quality.
    let (Some(normal), Some(map)) = (normals.get_mut(material), pbr.get_mut(material)) else { return };
    let made = match map {
        // The blue is nothing here, where a vehicle's is its occlusion.
        Some(image) if glb_look::has_metal(image) => {
            remade(known, image, None, |rgba| rgba.chunks_exact_mut(4).for_each(|p| p[2] = 255))
        }
        None if JEWELLERY.contains(&layer) => flat([255, USUAL_ROUGHNESS, 255]),
        _ => return,
    };
    *map = Some(made);
    normal.get_or_insert_with(|| flat([128, 128, 255]));
    detail.no_clearcoat = false;
    detail.subsurface = 0.0;
    detail.surface = Some(chomp_render::SurfaceRange { metalness: [0.0, 1.0], roughness: [0.0, 1.0], specular: None });
}

/// `image` changed by `change`, or as it came out the last time.
fn remade(
    made: &mut Remade,
    image: &Arc<chomp_render::Image>,
    with: Option<([u8; 3], [u8; 3])>,
    change: impl FnOnce(&mut [u8]),
) -> Arc<chomp_render::Image> {
    let make = || {
        let mut rgba = image.rgba.clone();
        change(&mut rgba);
        Arc::new(chomp_render::Image { width: image.width, height: image.height, rgba })
    };
    made.entry((Arc::as_ptr(image) as usize, with)).or_insert_with(|| [image.clone(), make()])[1].clone()
}

type Weaves = HashMap<(u64, u32), Option<Arc<chomp_render::WorldTexture>>>;

/// A garment's texture of its own (ID map, threads, print) at most `side`
/// wide, as it is kept.
fn weave(
    ttdb: &chomp_vfs::ttdb::Database,
    weaves: &mut Weaves,
    hash: u64,
    side: u32,
) -> Option<Arc<chomp_render::WorldTexture>> {
    weaves.entry((hash, side)).or_insert_with(|| {
        let (store, i) = ttdb.find(hash)?;
        let t = store.texture(i);
        let image = decode_model_texture(store, i, side.min(u32::from(t.width.max(t.height))))?;
        (image.width > 0 && image.height > 0).then(|| Arc::new(chomp_render::WorldTexture::from_image(image)))
    }).clone()
}

/// How large a fabric's threads and yarns are kept at most, a print on it,
/// and a garment's ID map: whole, as region numbers must not be averaged.
const THREADS_SIDE: u32 = 256;
const PRINT_SIDE: u32 = 1024;
const WHOLE: u32 = u32::MAX;

/// A garment by region for the preview: its ID map, and its regions'
/// colours, threads, yarns and prints.
fn garment_regions(
    ttdb: &chomp_vfs::ttdb::Database,
    regions: &[chomp_vfs::palettes::Region; chomp_vfs::palettes::REGIONS],
    id_map: Arc<chomp_render::WorldTexture>,
    weaves: &mut Weaves,
    fabrics: &mut HashMap<Vec<u64>, Option<Arc<chomp_render::DetailAtlas>>>,
) -> chomp_render::GarmentRegions {
    // Each distinct texture once, as one array layer.
    let mut hashes: Vec<u64> = Vec::new();
    let mut layers: Vec<Arc<chomp_render::WorldTexture>> = Vec::new();
    let mut layer = |hash: u64, side: u32| {
        if let Some(at) = hashes.iter().position(|&h| h == hash) {
            return at as i32;
        }
        let Some(tex) = weave(ttdb, weaves, hash, side) else { return -1 };
        hashes.push(hash);
        layers.push(tex);
        layers.len() as i32 - 1
    };
    let mut drawn = regions.map(|r| {
        let mut out = chomp_render::GarmentRegion { colour: linear(r.colour), printed: r.print.is_some(), ..Default::default() };
        let w = r.wear;
        out.wear = chomp_render::GarmentWear {
            seams: [w.seams, w.contrast, w.seam_level],
            mottle: [w.mottle, w.mottle_level],
            wash: w.wash,
            colour: linear(w.colour),
            yarns: std::array::from_fn(|k| {
                let [red, g, b, a] = linear(w.yarns[k]);
                [red, g, b, r.yarns[k].map_or(0.0, |y| a * y.amount)]
            }),
        };
        if let Some(t) = r.threads {
            out.threads = (layer(t.texture, THREADS_SIDE), t.uv);
            out.normal = layer(t.normal, THREADS_SIDE);
            (out.relief, out.roughness, out.metalness) = (t.relief, t.roughness, t.metalness);
        }
        for (out, y) in out.yarns.iter_mut().zip(r.yarns) {
            let Some(y) = y else { continue };
            let [r, g, b, a] = linear(y.colour);
            *out = (layer(y.mask, THREADS_SIDE), y.uv, y.inverted, [r, g, b, a * y.amount]);
        }
        if let Some(p) = r.print {
            out.yarns[0] = (layer(p.texture, PRINT_SIDE), p.uv, false, [0., 0., 0., p.amount]);
        }
        out
    });
    let textures = fabrics.entry(hashes).or_insert_with(|| fabric_atlas(&layers).map(Arc::new)).clone();
    if textures.is_none() {
        // Without the atlas no region has a texture.
        for r in &mut drawn {
            (r.threads.0, r.normal) = (-1, -1);
            r.yarns.iter_mut().for_each(|y| y.0 = -1);
        }
    }
    chomp_render::GarmentRegions { id_map, textures, regions: drawn }
}

/// An ARGB colour (sRGB) as linear red, green and blue, and its alpha.
fn linear(argb: u32) -> [f32; 4] {
    let [b, g, r, a] = argb.to_le_bytes().map(|c| f32::from(c) / 255.0);
    [linear_part(r), linear_part(g), linear_part(b), a]
}

/// A part of an sRGB colour as linear, both 0 to 1.
fn linear_part(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Fabric textures as one linear array, at the largest one's size, with
/// box-filtered mips.
fn fabric_atlas(layers: &[Arc<chomp_render::WorldTexture>]) -> Option<chomp_render::DetailAtlas> {
    let pixels = |t: &chomp_render::WorldTexture| match &t.data {
        chomp_render::WorldTextureData::Rgba(rgba) => Some(rgba.clone()),
        _ => None,
    };
    let side = layers.iter().map(|t| t.width.max(t.height)).max()?.next_power_of_two().max(1);
    let mut level = Vec::with_capacity((side * side * 4) as usize * layers.len());
    for t in layers {
        let rgba = pixels(t)?;
        if t.width == 0 || t.height == 0 {
            return None;
        }
        for y in 0..side {
            for x in 0..side {
                let at = (((y * t.height / side) * t.width + x * t.width / side) * 4) as usize;
                level.extend_from_slice(&rgba[at..at + 4]);
            }
        }
    }
    let count = layers.len() as u32;
    let mut mips = vec![level];
    let mut size = side;
    while size > 1 {
        let half = size / 2;
        let above = mips.last().unwrap();
        let mut next = Vec::with_capacity((half * half * 4 * count) as usize);
        for layer in 0..count {
            let plane = &above[(layer * size * size * 4) as usize..];
            for y in 0..half {
                for x in 0..half {
                    for c in 0..4 {
                        let texel = |dx: u32, dy: u32| u32::from(plane[(((2 * y + dy) * size + 2 * x + dx) * 4 + c) as usize]);
                        next.push(((texel(0, 0) + texel(1, 0) + texel(0, 1) + texel(1, 1) + 2) / 4) as u8);
                    }
                }
            }
        }
        mips.push(next);
        size = half;
    }
    Some(chomp_render::DetailAtlas { width: side, height: side, layers: count, mips })
}

/// The .glb of `pieces` (one asset, or those picked for an assembly) and how
/// many of its bones no skeleton had.
///
/// With `separate`, each piece stays its own object, named after it (a whole
/// character: the user picks which parts to show). `looks` holds, per
/// piece, the body regions its clothes hide and its hue (none past its end).
/// `hair`, when given, is its own object, "hair", on no bones.
#[cfg(test)]
fn encode_glb(lib: &Library, name: &str, pieces: &[Asset], skeleton_id: Option<u32>, separate: bool, looks: &[Look], hair: Option<chomp_vfs::mesh::Mesh>) -> Result<(Vec<u8>, usize), String> {
    encode_glb_with_variant(lib, name, pieces, skeleton_id, separate, looks, hair, VehicleVariantChoice::default(), None)
}

/// `shown`, for a character: its geometry as the preview shows it (its face,
/// the rigs that place what it wears, clothes held under one another and the
/// hair grown) instead of as the files store it.
#[allow(clippy::too_many_arguments)]
fn encode_glb_with_variant(lib: &Library, name: &str, pieces: &[Asset], skeleton_id: Option<u32>, separate: bool, looks: &[Look], hair: Option<chomp_vfs::mesh::Mesh>, variant: VehicleVariantChoice, shown: Option<&glb_look::AsShown>) -> Result<(Vec<u8>, usize), String> {
    use chomp_vfs::skin::{Joints, Skeleton};
    let mut skeleton = Skeleton::default();
    let reference = std::cell::OnceCell::new();
    // A mesh's joints as numbers into the skeleton, which takes in its bones.
    let bind = |skeleton: &mut Skeleton, mesh: &chomp_vfs::mesh::Mesh, data: &[u8], a: &Asset, drawable: usize| -> Result<Option<Vec<[u16; 8]>>, String> {
        if !mesh.weights.iter().any(|w| w.iter().any(|&x| x != 0)) {
            return Ok(None);
        }
        if reference.get().is_none() && let Some(id) = skeleton_id {
            let asset = lib.assets.get(id as usize).ok_or("Skeleton not found")?;
            let _ = reference.set(crate::animation_playback::skeleton(&decoded_resource(lib, asset)?)?);
        }
        let fragment = a.format.contains("fragment");
        let layouts = chomp_vfs::mesh::layout_in(data, a.size as usize, drawable)?;
        let own = layouts
            .iter()
            .find_map(|l| l.skeleton.checked_sub(0x5000_0000))
            .and_then(|at| chomp_vfs::animation::skeleton_at(data, at as usize).ok())
            .or_else(|| fragment.then(|| crate::animation_playback::skeleton(data).ok()).flatten());
        let kinds: Vec<Joints> = layouts
            .iter()
            .map(|l| match chomp_vfs::animation::model_bone_palette(data, l.model) {
                // What a fragment has there is not a palette.
                Ok(palette) if !fragment && !palette.is_empty() => Joints::Palette(palette),
                _ => Joints::Own,
            })
            .collect();
        skeleton.bind(mesh, &kinds, own.as_deref(), reference.get().map(Vec::as_slice)).map(Some)
    };
    let decoded = pieces.iter().enumerate().map(|(piece, a)| {
        let data = decoded_resource(lib, a)?;
        let drawables = glb_drawables(&data, a)?;
        Ok((piece, a, data, drawables))
    }).collect::<Result<Vec<_>, String>>()?;
    let character = shown.and_then(|s| lib.characters.list.get(s.character));
    let shape = shown.zip(character).and_then(|(s, c)| WornShape::of(lib, &s.parts, &decoded, c, s.selected));
    let skin_moves = shown.zip(shape.as_ref()).map(|(s, shape)| shape.skin_moves(&s.parts, &decoded)).unwrap_or_default();
    let head_shape = character.and_then(|c| character_head_shape(lib, c));
    let mut meshes: Vec<chomp_vfs::mesh::Mesh> = Vec::new();
    let mut mapped: Vec<Option<Vec<[u16; 8]>>> = Vec::new();
    // The piece each mesh came from.
    let mut owner: Vec<usize> = Vec::new();
    for (piece, a, data, drawables) in &decoded {
        let (piece, size) = (*piece, a.size as usize);
        let first = meshes.len();
        let look = looks.get(piece).cloned().unwrap_or_default();
        // This piece's meshes, as first read.
        let mut read: Vec<(Vec<[f32; 3]>, Vec<u32>)> = Vec::new();
        for &drawable in drawables {
            let moves = shape.as_ref().and_then(|s| s.moves(piece, drawable));
            let Some(mut mesh) = shown_mesh(data, size, drawable, &look, pieces.len() > 1, moves)? else { continue };
            // A dictionary may point at the same model more than once.
            if read.iter().any(|(positions, indices)| *positions == mesh.positions && *indices == mesh.indices) {
                continue;
            }
            read.push((mesh.positions.clone(), mesh.indices.clone()));
            let mut joints = bind(&mut skeleton, &mesh, data, a, drawable)?;
            // As `parts_model_posed` draws it.
            let mut finer = None;
            if shown.is_some() {
                if let Some(whole) = whole_asset(lib, &look) && let Some(still) = shown_mesh(data, size, drawable, &look, pieces.len() > 1, None)? {
                    let bytes = decoded_resource(lib, &whole)?;
                    if let Some((at, undivided)) = whole_mesh(&bytes, &whole, &look) {
                        let all = bind(&mut skeleton, &undivided, &bytes, &whole, at)?;
                        finer = cloth_layers::finer_pieces(undivided, &still, &mut mesh)
                            .map(|(m, kept)| (m, all.map(|all| kept.iter().map(|&v| all[v as usize]).collect::<Vec<_>>())));
                    }
                }
                if a.name.to_ascii_lowercase().starts_with("head_mr1_base_") && let Some((shape, size)) = &head_shape {
                    let _ = chomp_vfs::head_morph::apply(&mut mesh, shape, *size);
                }
            }
            split_decorated_sheets(&mut mesh);
            // Unseen helper geometry, catalog wheels (skinned to wheel bones) and the vehicle's look.
            mesh.parts.retain(|p| !mesh.materials.get(p.shader as usize).is_some_and(|mat| mat.is_unseen()));
            if piece == 0 && meshes.len() == first {
                let mut attached_ranges = attach_vehicle_wheels_with(lib, name, &mut mesh, variant);
                attached_ranges.extend(attach_selected_vehicle_overlays(lib, name, &mut mesh, variant));
                if !attached_ranges.is_empty() {
                    if let Some(ref mut mapped_joints) = joints {
                        mapped_joints.resize(mesh.positions.len(), [0; 8]);
                        for (bone_name, start, end) in attached_ranges {
                            if let Some(bi) = skeleton.bones.iter().position(|b| b.name == bone_name) {
                                let j = [bi as u16, 0, 0, 0, 0, 0, 0, 0];
                                for slot in &mut mapped_joints[start..end] {
                                    *slot = j;
                                }
                            }
                        }
                    }
                }
            }
            let signs = dress_vehicle(lib, name, &mut mesh, variant.paint);
            if let Some(joints) = &mut joints {
                let of_signs: Vec<_> = signs.iter().filter_map(|&i| joints.get(i as usize).copied()).collect();
                joints.extend(of_signs);
            }
            clear_glass(lib, &lib.ttdb.unopened(), &mut mesh);
            for (mesh, joints) in std::iter::once((mesh, joints)).chain(finer) {
                meshes.push(mesh);
                mapped.push(joints);
                owner.push(piece);
            }
        }
    }
    if shown.is_some() {
        let worn = |k: &usize| looks.get(*k);
        let layers: Vec<u32> = owner.iter().map(|k| worn(k).map_or(0, |l| l.layer)).collect();
        let covers: Vec<Vec<u32>> = owner.iter().map(|k| worn(k).map(|l| l.covers.clone()).unwrap_or_default()).collect();
        hold_layers(&mut meshes, &layers, &covers);
        lift_necklaces(&mut meshes, &layers, &covers);
    }
    // An assembly is one mesh, without the surfaces its pieces share.
    if !separate && pieces.len() > 1 && meshes.len() > 1 {
        let all: Vec<[u16; 8]> = meshes.iter().zip(&mapped).flat_map(|(m, j)| j.clone().unwrap_or_else(|| vec![[0; 8]; m.positions.len()])).collect();
        let skinned = mapped.iter().any(Option::is_some);
        meshes = vec![chomp_vfs::gltf::assemble(std::mem::take(&mut meshes))?];
        mapped = vec![skinned.then_some(all)];
        owner = vec![0];
    }
    let ttdb = lib.ttdb.unopened();
    let mut decoded = HashMap::new();
    let (mut weaves, mut fabrics, mut garments) = (HashMap::new(), HashMap::new(), HashMap::new());
    let mut pictures: Vec<Vec<Option<Arc<chomp_render::Image>>>> = Vec::with_capacity(meshes.len());
    for (mesh, &piece) in meshes.iter_mut().zip(&owner) {
        let look = looks.get(piece).filter(|_| separate);
        let mut woven = vec![false; mesh.materials.len()];
        let mut of_mesh = Vec::with_capacity(mesh.materials.len());
        for (k, mat) in mesh.materials.iter_mut().enumerate() {
            let mut image = preview_color_texture(lib, &ttdb, mat, &mut decoded, MODEL_TEXTURE_SIDE);
            let Some(look) = look else {
                of_mesh.push(image);
                continue;
            };
            let map = [look.region_map, mat.garment_id_map()].into_iter().flatten().find(|&hash| look.regions.is_some() && weave(&ttdb, &mut weaves, hash, WHOLE).is_some());
            if mat.shader_hash == EYE_SHADER {
                image = image.map(|i| {
                    let mut rgba = i.rgba.clone();
                    rgba.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
                    Arc::new(chomp_render::Image { width: i.width, height: i.height, rgba })
                });
            } else if let Some((donor, target)) = look.skin_recolor {
                image = image.map(|i| {
                    let mut rgba = i.rgba.clone();
                    recolour_skin(&mut rgba, donor, target);
                    Arc::new(chomp_render::Image { width: i.width, height: i.height, rgba })
                });
            }
            if let (Some(map), Some(regions)) = (map, &look.regions) {
                let base = image.as_ref().map(|i| Arc::as_ptr(i) as usize);
                let made = garments.entry((piece, map, mat.garment_detail(), base)).or_insert_with(|| {
                    let ids = weave(&ttdb, &mut weaves, map, WHOLE)?;
                    let garment = garment_regions(&ttdb, regions, ids, &mut weaves, &mut fabrics);
                    let own = mat.garment_detail().and_then(|hash| weave(&ttdb, &mut weaves, hash, MODEL_TEXTURE_SIDE));
                    glb_look::garment_picture(&garment, own.as_deref(), image.as_deref(), MODEL_TEXTURE_SIDE).map(Arc::new)
                }).clone();
                woven[k] = made.is_some();
                image = made.or(image);
            }
            mat.cutout = mat.render_bucket & 2 == 0 && image.as_ref().is_some_and(|i| i.rgba.iter().skip(3).step_by(4).any(|&a| f32::from(a) < glb_look::CUTOFF * 255.0));
            of_mesh.push(image);
        }
        // A garment's vertices do not colour it.
        if !mesh.world_tints.is_empty() && woven.contains(&true) {
            for p in mesh.parts.iter().filter(|p| woven.get(p.shader as usize) == Some(&true)) {
                for &v in &mesh.indices[p.start as usize..(p.start + p.count) as usize] {
                    if let Some(tint) = mesh.world_tints.get_mut(v as usize) {
                        *tint = [255; 4];
                    }
                }
            }
        }
        pictures.push(of_mesh);
    }
    // Hair stays an object of its own: its guides are lines, which an
    // assembly of triangles cannot hold.
    let grown = shown.and_then(|s| {
        let pictures: Vec<_> = pictures.iter().flatten().cloned().collect();
        let skins: Vec<bool> = owner.iter().map(|&k| looks.get(k).is_some_and(|l| SKIN.contains(&l.layer))).collect();
        glb_look::grown_hair(lib, &s.parts, &meshes, &skins, &mapped, &pictures, &skin_moves)
    });
    if let Some((hair, joints)) = grown.map(|(hair, joints)| (hair, Some(joints))).or(hair.map(|hair| (hair, None))) {
        meshes.push(hair);
        mapped.push(joints);
        owner.push(usize::MAX);
        pictures.push(vec![None]);
    }
    // The same picture is shared: made into PNG once.
    let encoded: HashMap<usize, Option<Vec<u8>>> = {
        use rayon::prelude::*;
        let distinct: HashMap<usize, &chomp_render::Image> = pictures.iter().flatten().flatten().map(|i| (Arc::as_ptr(i) as usize, &**i)).collect();
        distinct.into_par_iter().map(|(at, i)| (at, glb_look::png(i))).collect()
    };
    let textures: Vec<Vec<Option<Vec<u8>>>> = pictures.iter()
        .map(|of_mesh| of_mesh.iter().map(|i| encoded.get(&(Arc::as_ptr(i.as_ref()?) as usize))?.clone()).collect())
        .collect();
    // Without a picture a sign shows nothing.
    for (mesh, textures) in meshes.iter_mut().zip(&textures) {
        let chomp_vfs::mesh::Mesh { parts, materials, .. } = mesh;
        parts.retain(|p| materials.get(p.shader as usize).is_none_or(|mat| mat.sign.is_none()) || textures.get(p.shader as usize).is_some_and(Option::is_some));
    }
    let mut normals = HashMap::new();
    let normal_maps: Vec<Vec<Option<Vec<u8>>>> = meshes.iter().map(|mesh| {
        mesh.materials.iter().map(|material| {
            material.normal_map_candidates().find_map(|hash| {
                normals.entry(hash).or_insert_with(|| {
                    let (store, index) = ttdb.find(hash)?;
                    if !matches!(store.texture(index).format, 71 | 83 | 98) {
                        return None;
                    }
                    let image = decode_model_texture(store, index, MODEL_TEXTURE_SIDE)?;
                    let mut rgba = image.rgba;
                    // The preview reconstructs tangent-space Z from the packed RG slopes.
                    for pixel in rgba.chunks_exact_mut(4) {
                        let x = f32::from(pixel[0]) / 127.5 - 1.0;
                        let y = f32::from(pixel[1]) / 127.5 - 1.0;
                        let z = (1.0 - x * x - y * y).max(0.0).sqrt();
                        pixel[2] = ((z + 1.0) * 127.5).round() as u8;
                        pixel[3] = 255;
                    }
                    let rgba = image::RgbaImage::from_raw(image.width, image.height, rgba)?;
                    let mut png = std::io::Cursor::new(Vec::new());
                    image::DynamicImage::ImageRgba8(rgba).write_to(&mut png, image::ImageFormat::Png).ok()?;
                    Some(png.into_inner())
                }).clone()
            })
        }).collect()
    }).collect();
    let mut roughness = HashMap::new();
    // The export's textures, by the picture they are made of.
    let mut livery_maps: HashMap<usize, Option<Vec<u8>>> = HashMap::new();
    let mut surface_maps: HashMap<(u64, [u32; 4]), Option<Vec<u8>>> = HashMap::new();
    let roughness_maps: Vec<Vec<Option<Vec<u8>>>> = meshes.iter().zip(&owner).map(|(mesh, &piece)| {
        let layer = looks.get(piece).filter(|_| separate).map_or(0, |l| l.layer);
        mesh.materials.iter().map(|material| {
            if let Some(s) = &material.surface {
                if let Some(LiveryTextures { surface: made, specular, .. }) = livery_textures(&ttdb, material, s, &mut decoded, MODEL_TEXTURE_SIDE) {
                    return livery_maps.entry(Arc::as_ptr(&made) as usize).or_insert_with(|| {
                        // glTF's metals reflect their own colour: what
                        // reflects another is none.
                        let metal = |k: usize, m: u8| specular.as_ref().map_or(m, |s| (u32::from(m) * u32::from(255 - s.rgba[4 * k + 3]) / 255) as u8);
                        let rgba = made.rgba.chunks_exact(4).enumerate().flat_map(|(k, p)| [0, p[1], metal(k, p[0]), 255]).collect();
                        let mut png = std::io::Cursor::new(Vec::new());
                        image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(made.width, made.height, rgba)?).write_to(&mut png, image::ImageFormat::Png).ok()?;
                        Some(png.into_inner())
                    }).clone();
                }
                // Each end of the surface's ranges, along the mask: glTF has
                // roughness in green and metalness in blue.
                let hash = material.pbr_map()?;
                let metalness = if s.specular.is_some() { [0.0; 2] } else { s.metalness };
                let ends = [metalness, s.roughness].map(|r| r.map(f32::to_bits));
                return surface_maps.entry((hash, [ends[0][0], ends[0][1], ends[1][0], ends[1][1]])).or_insert_with(|| {
                    let (store, index) = ttdb.find(hash)?;
                    let image = decode_model_texture(store, index, MODEL_TEXTURE_SIDE)?;
                    let mut rgba = image.rgba;
                    for pixel in rgba.chunks_exact_mut(4) {
                        let along = |[lo, hi]: [f32; 2], at: u8| (255.0 * lo + (hi - lo) * f32::from(at)).round() as u8;
                        pixel.copy_from_slice(&[0, along(s.roughness, pixel[1]), along(metalness, pixel[0]), 255]);
                    }
                    let rgba = image::RgbaImage::from_raw(image.width, image.height, rgba)?;
                    let mut png = std::io::Cursor::new(Vec::new());
                    image::DynamicImage::ImageRgba8(rgba).write_to(&mut png, image::ImageFormat::Png).ok()?;
                    Some(png.into_inner())
                }).clone();
            }
            // Cloth shaders keep other things than roughness in theirs.
            if !material.is_plain_ped() || material.is_translucent() {
                return None;
            }
            let hash = material.pbr_map().filter(|&h| ttdb.find(h).is_some());
            roughness.entry((hash, hash.map_or(layer, |_| 0))).or_insert_with(|| {
                let map = hash.and_then(|h| ttdb.find(h)).and_then(|(store, index)| decode_model_texture(store, index, MODEL_TEXTURE_SIDE));
                glb_look::png(&glb_look::metal_picture(map, layer)?)
            }).clone()
        }).collect()
    }).collect();
    let mut specular_pngs: HashMap<usize, Option<Vec<u8>>> = HashMap::new();
    let specular_maps: Vec<Vec<Option<Vec<u8>>>> = meshes.iter().map(|mesh| {
        mesh.materials.iter().map(|material| {
            let made = livery_textures(&ttdb, material, material.surface.as_ref()?, &mut decoded, MODEL_TEXTURE_SIDE)?.specular?;
            specular_pngs.entry(Arc::as_ptr(&made) as usize).or_insert_with(|| {
                // Where the coats have none, what any surface reflects.
                let rgba = made.rgba.chunks_exact(4).flat_map(|p| {
                    let plain = 0.04 * (1.0 - f32::from(p[3]) / 255.0);
                    let [r, g, b] = [p[0], p[1], p[2]].map(|c| chomp_vfs::gltf::linear_to_srgb(chomp_vfs::gltf::srgb_to_linear(c) + plain));
                    [r, g, b, 255]
                }).collect();
                let mut png = std::io::Cursor::new(Vec::new());
                image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(made.width, made.height, rgba)?).write_to(&mut png, image::ImageFormat::Png).ok()?;
                Some(png.into_inner())
            }).clone()
        }).collect()
    }).collect();
    let names: Vec<String> = if separate {
        (0..meshes.len())
            .map(|i| {
                let Some(piece) = pieces.get(owner[i]) else { return "hair".to_string() };
                let base = piece.name.rsplit('/').next().unwrap_or_default();
                let first = owner.iter().position(|&o| o == owner[i]).unwrap_or(i);
                if owner.iter().filter(|&&o| o == owner[i]).count() == 1 { base.to_string() } else { format!("{base}_{}", i - first) }
            })
            .collect()
    } else {
        (0..meshes.len()).map(|i| if owner.get(i) == Some(&usize::MAX) { "hair".to_string() } else if owner.iter().filter(|&&o| o != usize::MAX).count() == 1 { name.to_string() } else { format!("{name}_{i}") }).collect()
    };
    let objects: Vec<chomp_vfs::gltf::Object> = (0..meshes.len())
        .map(|i| chomp_vfs::gltf::Object { name: &names[i], mesh: &meshes[i], textures: &textures[i], joints: mapped[i].as_deref() })
        .collect();
    let bound: Vec<(&chomp_vfs::mesh::Mesh, &[[u16; 8]])> = meshes.iter().zip(&mapped).filter_map(|(m, j)| Some((m, j.as_deref()?))).collect();
    skeleton.adopt_stand_ins(&bound);
    let bones = (!skeleton.bones.is_empty()).then_some(skeleton.bones.as_slice());
    Ok((chomp_vfs::gltf::glb_scene_with_material_maps(&objects, bones, &normal_maps, &roughness_maps, &specular_maps), skeleton.missing))
}

#[cfg(test)]
#[test]
#[ignore = "requires a local game installation and output path"]
fn wardrobe_from_install() {
    // CHOMP_CHARACTERS: assembly names, separated by commas; CHOMP_VERIFY_DIR:
    // where pictures of some parts and of each character wearing others go.
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let dir = std::path::PathBuf::from(std::env::var_os("CHOMP_VERIFY_DIR").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let t = std::time::Instant::now();
    lib.wardrobe();
    println!("wardrobe in {:.1} s", t.elapsed().as_secs_f32());
    let mut viewer = chomp_render::Viewer::new();
    let mut draw = |model: chomp_render::Model, file: String, yaw: f32| {
        let id = viewer.show(Arc::new(model));
        viewer.view(chomp_render::View { width: 384, height: 384, yaw, ..Default::default() });
        for _ in 0..2000 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            if let Some(mut f) = viewer.take_frame().filter(|f| f.model == id) {
                f.bgra.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
                image::RgbaImage::from_raw(f.width, f.height, f.bgra).unwrap().save(dir.join(file)).unwrap();
                return;
            }
        }
        panic!("no frame for {file}");
    };
    for name in std::env::var("CHOMP_CHARACTERS").unwrap().split(',') {
        let row = (lib.first_assembly as usize..lib.assets.len()).find(|&k| lib.assets[k].name.as_ref() == name).unwrap_or_else(|| panic!("no assembly {name}")) as u32;
        let Some(cv) = build_character_variants(&lib, row) else {
            println!("{name}: no wardrobe");
            continue;
        };
        for c in &cv.wardrobe {
            let own = c.pieces.iter().filter(|p| p.own).count();
            println!("{name}: {} {} parts ({own} own), first {:?}", c.label, c.pieces.len(), c.pieces.iter().take(3).map(|p| &p.label).collect::<Vec<_>>());
        }
        let hair = cv.wardrobe.iter().find(|c| c.id == chomp_vfs::characters::CATEGORY_HAIR).expect("hair");
        assert!(hair.pieces.len() > 50, "{name}: only {} hairstyles", hair.pieces.len());
        let mut chosen = HashMap::new();
        for c in cv.wardrobe.iter().take(4) {
            let p = c.pieces.iter().rfind(|p| !p.own).unwrap_or(&c.pieces[0]);
            let t = std::time::Instant::now();
            let model = piece_model(&lib, &p.worn).unwrap();
            println!("{name}: {} · {} in {} ms", c.label, p.name, t.elapsed().as_millis());
            draw(model, format!("{name}_{}_{}.png", c.label, p.label.replace(['/', '·', ' '], "_")), -std::f32::consts::FRAC_PI_2);
            chosen.insert(c.id, SlotOverride::Use(p.worn.clone()));
        }
        let asm = lib.assembly(row).unwrap();
        let (model, _) = load_assembly_outfit(&lib, &mut ModelTextures::new(&lib), asm, None, &chosen).unwrap();
        draw(model, format!("{name}_dressed.png"), -std::f32::consts::FRAC_PI_2);
    }
}

#[test]
#[ignore = "requires a local game installation and output path"]
fn export_character_glb_from_install() {
    let mut install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    install.archives.retain(|path| {
        let name = path.to_string_lossy();
        name.eq_ignore_ascii_case("packs.rpf") || name.eq_ignore_ascii_case("levels.rpf")
    });
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);

    let by_name = |name: &str| {
        lib.assets.iter().position(|a| a.name.as_ref() == name)
            .unwrap_or_else(|| panic!("Asset missing: {name}"))
    };
    let pieces: Vec<_> = ["83f1857f417c05d6", "4addfa36936b157d", "8b7ffbdfcadcae91"]
        .into_iter().map(|name| lib.assets[by_name(name)].clone()).collect();
    let rig = |name: &str| lib.assets.iter().position(|a| a.name.as_ref() == name && a.format.contains("fragment")).unwrap() as u32;

    // Another animal's skeleton: stand-ins take the bones it does not have.
    let (_, missing) = encode_glb(&lib, "other", &pieces, Some(rig("crm_rabbit_marsh_m_00")), false, &[], None).unwrap();
    assert!(missing > 0);
    let file = std::env::var_os("CHOMP_VERIFY_GLB").unwrap();
    let (glb, missing) = encode_glb(&lib, "Character validation", &pieces, Some(rig("ambient_malebody")), false, &[], None).unwrap();
    assert_eq!(missing, 0);
    let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    let json = std::str::from_utf8(&glb[20..20 + json_len]).unwrap();
    assert!(json.contains("SKEL_Spine_Root") && json.contains("JOINTS_0"));
    let image_count = json.matches("image/png").count();
    println!("Character GLB: {} bytes, {} embedded PNGs", glb.len(), image_count);
    std::fs::write(&file, glb).unwrap();
    if image_count == 0 {
        let mut candidates = lib.assets.iter().filter(|a| a.dir.starts_with("levels.rpf") && is_model(a) && a.size < 2_000_000);
        let (asset, glb) = candidates.find_map(|asset| {
            let (glb, _) = encode_glb(&lib, &asset.name, std::slice::from_ref(asset), None, false, &[], None).ok()?;
            let size = u32::from_le_bytes(glb[12..16].try_into().ok()?) as usize;
            let json = std::str::from_utf8(glb.get(20..20 + size)?).ok()?;
            json.contains("image/png").then_some((asset, glb))
        }).expect("no texture could be embedded from this installation");
        println!("Separate texture validation: {}", asset.name);
        std::fs::write(std::path::PathBuf::from(file).with_extension("textured.glb"), glb).unwrap();
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires a local game installation and output folder"]
fn export_found_vehicles_from_install() {
    // CHOMP_VEHICLES: names to export, or `name:look`, separated by commas;
    // CHOMP_VERIFY_DIR: where the .glb files go.
    let mut install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    install.archives.retain(|path| ["levels.rpf", "common.rpf", "data.rpf", "packs.rpf"].iter().any(|n| path.to_string_lossy().eq_ignore_ascii_case(n)));
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let dir = std::path::PathBuf::from(std::env::var_os("CHOMP_VERIFY_DIR").unwrap());
    println!("{} vehicles, {} assemblies", lib.vehicles.len(), lib.assemblies.len());
    assert!(lib.vehicles.iter().all(|v| !v.lods.is_empty()));
    println!("{} with wheels", lib.vehicles.iter().filter(|v| !v.wheels.is_empty()).count());
    for name in std::env::var("CHOMP_VEHICLES").unwrap().split(',') {
        let (name, look) = name.split_once(':').map_or((name, None), |(name, look)| (name, Some(look.parse().unwrap())));
        let row = (lib.first_assembly as usize..lib.assets.len()).find(|&k| lib.assets[k].name.as_ref() == name).unwrap_or_else(|| panic!("no assembly {name}")) as u32;
        let asm = lib.assembly(row).unwrap();
        assert_eq!(asm.kind(), "vehicle");
        let body = &lib.assets[asm.parts[0] as usize];
        println!("{name}: {} · {} ({}), catalog {}", lib.assets[row as usize].format, body.name, body.dir, lib.assets[asm.plans[0] as usize].name);
        let (model, _) = load_assembly(&lib, asm).unwrap();
        assert!(!model.indices.is_empty());
        println!("{name}: {} vertices, {} triangles, {} parts", model.positions.len(), model.indices.len() / 3, model.parts.len());
        let (glb, _) = encode_glb_with_variant(&lib, name, std::slice::from_ref(body), None, false, &[], None, VehicleVariantChoice { paint: look, ..Default::default() }, None).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.glb")), &glb).unwrap();
        println!("{name}: GLB {} bytes", glb.len());
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires a local game installation and output folder"]
fn export_found_characters_from_install() {
    // CHOMP_CHARACTERS: names to export, separated by commas;
    // CHOMP_VERIFY_DIR: where the .glb files go.
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let dir = std::path::PathBuf::from(std::env::var_os("CHOMP_VERIFY_DIR").unwrap());
    println!("{} characters, {} assemblies", lib.characters.len(), lib.assemblies.len());
    for name in std::env::var("CHOMP_CHARACTERS").unwrap().split(',') {
        let c = lib.characters.list.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no character {name}"));
        assert!(!c.pool);
        // Its own row in the search, as an assembly, standing for it.
        let row = (lib.first_assembly as usize..lib.assets.len()).find(|&k| lib.assets[k].name.as_ref() == name).unwrap_or_else(|| panic!("no assembly {name}")) as u32;
        assert_eq!(lib.assets[row as usize].kind, AssetKind::Character);
        assert_eq!(lib.character_of(row).map(|x| x.name.as_str()), Some(name));
        println!("{name}: assembly row {} · {}", lib.assets[row as usize].format, lib.assets[row as usize].dir);
        let (model, _) = load_assembly(&lib, lib.assembly(row).unwrap()).unwrap();
        assert!(!model.indices.is_empty());
        println!("{name}: assembled view {} vertices, {} triangles, {} parts", model.positions.len(), model.indices.len() / 3, model.parts.len());
        let parts = character_parts(&lib, c);
        println!("{name}: composition {:?}, {} parts of {} in catalogs", c.compositions.iter().map(|&k| lib.assets[k as usize].format.to_string()).collect::<Vec<_>>(), parts.len(), c.parts.len());
        let all: Vec<Asset> = parts.iter().flat_map(|p| p.0.iter().map(|&l| lib.assets[l as usize].clone())).collect();
        let pieces = finest(&lib, &all, &parts.iter().map(|p| p.0.len()).collect::<Vec<_>>());
        let hidden: Vec<Option<[[u8; 32]; 2]>> = parts.iter().map(|p| p.1.hidden).collect();
        println!("{name}: tints {:?}", parts.iter().map(|p| p.1.tint.map(|[r, g, b]| format!("{r:02x}{g:02x}{b:02x}"))).collect::<Vec<_>>());
        for (a, h) in pieces.iter().zip(&hidden) {
            let Some(h) = h else { continue };
            let data = decoded_resource(&lib, a).unwrap();
            let (mut all, mut gone) = (0, 0);
            for d in glb_drawables(&data, a).unwrap_or_default() {
                let mut m = chomp_vfs::mesh::drawable_in(&data, a.size as usize, d).unwrap();
                all += m.indices.len() / 3;
                gone += m.hide_regions(h);
            }
            println!("  {}: {gone} of {all} triangles hidden", a.name);
        }
        let started = std::time::Instant::now();
        let skeleton = character_skeleton(&lib, name, &pieces).or_else(|| crate::animation_playback::human_reference(&lib).map(|x| x.0));
        if std::env::var_os("CHOMP_PER_PART").is_some() {
            for p in &c.parts {
                println!("  {}", p.kind);
                for &l in &p.lods {
                    let a = &lib.assets[l as usize];
                    let data = decoded_resource(&lib, a).unwrap();
                    let counts: Vec<(usize, usize)> = glb_drawables(&data, a).unwrap_or_default().iter().filter_map(|&d| chomp_vfs::mesh::drawable_in(&data, a.size as usize, d).ok()).map(|m| (m.positions.len(), m.indices.len() / 3)).collect();
                    println!("    {} {} {} bytes, (vertices, triangles) {:?}", a.name, a.format, a.size, counts);
                }
            }
        }
        let grooms = character_grooms(&lib, &parts);
        let hair = hair_guides(&lib, &grooms, &groom_colours(&lib, &parts));
        let span = |m: &chomp_vfs::mesh::Mesh| [0, 1, 2].map(|c| (m.positions.iter().map(|p| p[c]).fold(f32::MAX, f32::min), m.positions.iter().map(|p| p[c]).fold(f32::MIN, f32::max)));
        match &hair {
            Some(h) => println!("{name}: {} grooms, hair {} guide segments, bounds {:?}", grooms.len(), h.indices.len() / 2, span(h)),
            None => println!("{name}: {} grooms, no hair read", grooms.len()),
        }
        for a in &pieces {
            let data = decoded_resource(&lib, a).unwrap();
            for d in glb_drawables(&data, a).unwrap_or_default() {
                if let Ok(m) = chomp_vfs::mesh::drawable_in(&data, a.size as usize, d) {
                    if m.indices.len() > 3 {
                        println!("  {} bounds {:?}", a.name, span(&m));
                    }
                }
            }
        }
        let has_hair = hair.is_some();
        let (glb, missing) = encode_glb(&lib, name, &pieces, skeleton, true, &parts.iter().map(|p| p.1.clone()).collect::<Vec<_>>(), hair).unwrap();
        let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&glb[20..20 + json_len]).unwrap();
        assert_eq!(json.contains("\"hair\""), has_hair);
        for (p, h) in pieces.iter().zip(&hidden) {
            // Single-triangle placeholders are left out, and what is all hidden.
            let data = decoded_resource(&lib, p).unwrap();
            if glb_drawables(&data, p).unwrap_or_default().iter().filter_map(|&d| chomp_vfs::mesh::drawable_in(&data, p.size as usize, d).ok()).all(|mut m| m.indices.len() <= 3 || h.is_some_and(|h| m.hide_regions(&h) > 0 && m.indices.is_empty())) {
                continue;
            }
            assert!(json.contains(p.name.rsplit('/').next().unwrap()), "{}: no object", p.name);
        }
        println!(
            "{name}: {} parts, skeleton {} ({:.1} s), {} bones missing, {} bytes, {} PNGs",
            pieces.len(),
            skeleton.map_or("none".into(), |k| lib.assets[k as usize].name.to_string()),
            started.elapsed().as_secs_f64(),
            missing,
            glb.len(),
            json.matches("image/png").count()
        );
        std::fs::write(dir.join(format!("{name}-mod.glb")), glb).unwrap();
        // As the preview shows it.
        let started = std::time::Instant::now();
        let character = lib.characters.list.iter().position(|x| x.name == name).unwrap();
        let looks: Vec<Look> = parts.iter().map(|p| p.1.clone()).collect();
        let shown = glb_look::AsShown { character, selected: None, parts };
        let (glb, missing) = encode_glb_with_variant(&lib, name, &pieces, skeleton, true, &looks, None, VehicleVariantChoice::default(), Some(&shown)).unwrap();
        println!("{name}: as shown in {:.1} s, {missing} bones missing, {} bytes", started.elapsed().as_secs_f64(), glb.len());
        std::fs::write(dir.join(format!("{name}.glb")), glb).unwrap();
    }
}

/// How an assembly's part is shown: the body regions its clothes hide in
/// it, the textures its outfit puts in place of its own (a skin's colour),
/// and its palette's hue for materials still without a colour texture.
#[derive(Clone, Default)]
struct Look {
    hidden: Option<[[u8; 32]; 2]>,
    /// The undivided drawables, when it is cut out of one divided for it.
    whole: Vec<u32>,
    textures: Vec<u64>,
    decorations: Vec<chomp_vfs::characters::DecorationLayer>,
    tint: Option<[u8; 3]>,
    /// Its slot's tint, for parts without a palette.
    paint: Option<Arc<chomp_vfs::palettes::SlotPaint>>,
    fabric: Option<chomp_vfs::palettes::Fabric>,
    /// Its palette's regions, for garments drawn by region.
    regions: Option<[chomp_vfs::palettes::Region; chomp_vfs::palettes::REGIONS]>,
    /// The region ID map the outfit puts in place of the garment's own.
    region_map: Option<u64>,
    skin_recolor: Option<([u8; 3], [u8; 3])>,
    /// The hair colour the outfit gives this part's kind of hair.
    hair: Option<Arc<chomp_vfs::hair_colour::Gradient>>,
    /// Its hair is a creature's fur, coloured by its name's preset: the
    /// game multiplies such strands by the skin under their roots.
    fur: bool,
    /// The rig sets and value records it brings (see [`chomp_vfs::body_shape`]).
    rig_sets: Vec<u32>,
    numbers: Vec<u32>,
    /// What its outfit trims its hair by.
    length_map: Option<Arc<chomp_vfs::groom::LengthMap>>,
    /// How far out it is worn ([`chomp_vfs::characters::layer`]).
    layer: u32,
    /// The layers it hides some of: those go under it.
    covers: Vec<u32>,
}

/// A character's parts, each as its drawables and how it looks: its
/// default outfit when it has a composition, else every part its catalogs
/// name.
#[cfg(test)]
fn character_parts(lib: &Library, c: &chomp_vfs::characters::Character) -> Vec<(Vec<u32>, Look)> {
    use chomp_vfs::characters::outfit_with_decorations;
    let (worn, hair, name) = c.compositions.iter().filter_map(|&k| lib.assets.get(k as usize)).filter_map(|a| Some((a, decoded_resource(lib, a).ok()?))).map(|(a, d)| (outfit_with_decorations(&d, None), chomp_vfs::characters::hair_presets(&d, None), a.name.clone())).find(|o| !o.0.0.is_empty()).unwrap_or_default();
    let parts = named_hair(lib, &name, worn_parts(lib, &mut ModelTextures::new(lib), worn, &hair));
    if parts.is_empty() {
        return c.parts.iter().map(|p| (p.lods.clone(), Look::default())).collect();
    }
    parts
}

fn worn_parts(lib: &Library, kept: &mut ModelTextures, (worn, presets): (Vec<chomp_vfs::characters::Worn>, Vec<u32>), hair: &HashMap<u32, u32>) -> Vec<(Vec<u32>, Look)> {
    let decorations: Vec<_> = (!presets.is_empty()).then(|| lib.decoration_atlases()).flatten()
        .into_iter().flat_map(|catalog| presets.iter().filter_map(|id| catalog.get(id))).collect();
    // The first-person body stands in for the full one; it is not worn too.
    let worn: Vec<_> = worn.into_iter().filter(|w| !w.first_person).collect();
    let hides = chomp_vfs::characters::hidden(&worn);
    let palettes = worn.iter().any(|w| w.palette != 0).then(|| lib.palettes()).flatten();
    let ttdb = &kept.ttdb;
    let (keys, parts): (Vec<u64>, Vec<(Vec<u32>, Look)>) = worn
        .iter()
        .zip(hides)
        .filter_map(|(w, hidden)| {
            let mut lods = lib.characters.entry(w.key)?.1.to_vec();
            // Skip tear-meniscus `eyecaps` (bucket=4, opaque over eyes) and `lashes` grooms
            // (whose interpolation mesh bridges across the eyeball and occludes the iris).
            let is_hidden_shell = lods.first().and_then(|&k| lib.assets.get(k as usize)).is_some_and(|a| {
                let l = a.name.to_ascii_lowercase();
                l.contains("eyecaps") || l.contains("lashes")
            });
            if is_hidden_shell {
                return None;
            }
            // Hair, brow, lash and beard cards that only carry the 16x16 neutral grey placeholder
            // (0x1ae2616f99a5e7ae) expect the hair shader's colour; tint them with the preset's.
            const HAIR_PLACEHOLDER: u64 = 0x1ae2_616f_99a5_e7ae;
            let uses_hair_placeholder = w.textures.first().copied() == Some(HAIR_PLACEHOLDER);
            let mut tint = palettes.and_then(|p| p.tint(w.palette));
            let hair = chomp_vfs::characters::hair_preset(hair, w.category).and_then(|preset| lib.hair_colours().gradient(preset)).map(Arc::new);
            let textures = if uses_hair_placeholder {
                if tint.is_none() {
                    tint = Some(hair.as_ref().map_or(HAIR_COLOUR, |g| g.middle()));
                }
                Vec::new()
            } else {
                w.textures.clone()
            };
            let decorations = decorations.iter().filter(|(category, _)| *category == w.category)
                .flat_map(|(_, textures)| textures.iter().copied()).collect();
            let fabric = palettes.and_then(|p| p.fabric(w.palette));
            let regions = palettes.and_then(|p| p.regions(w.palette));
            // Of the outfit's colour textures, the one-channel ones are region maps.
            let region_map = w.textures.first().copied().filter(|&h| regions.is_some() && ttdb.find(h).is_some_and(|(s, i)| {
                chomp_vfs::texture::Codec::of(s.texture(i).format) == Some(chomp_vfs::texture::Codec::Bc4)
            }));
            // Hair takes its own colours, by its preset.
            let paint = w.tint.filter(|_| w.palette == 0 && tint.is_none() && hair.is_none()).and_then(|t| {
                let &mask = w.textures.first().filter(|&&h| h != 0)?;
                let palette = lib.tint_palette(t.palette)?;
                chomp_vfs::palettes::SlotPaint::new(mask, &palette.0, palette.1, t.indices).map(Arc::new)
            });
            // What is hidden is cut out of the drawable divided for it,
            // which brings rigs of its own.
            let mut whole = Vec::new();
            if hidden.is_some() && let Some(cut) = lib.characters.drawable(w.cut) {
                whole = std::mem::replace(&mut lods, vec![cut]);
            }
            let length_map = lib.hair_colours().length_map(w.length_preset).and_then(|h| length_map(ttdb, h)).map(Arc::new);
            let look = Look { length_map, hidden, whole, textures, decorations, tint, paint, fabric, regions, region_map, skin_recolor: None, hair, fur: false, rig_sets: w.rig_sets.clone(), numbers: w.numbers.clone(), layer: chomp_vfs::characters::layer(w.group).unwrap_or(0), covers: w.hides.iter().filter_map(|h| chomp_vfs::characters::layer(h.0)).collect() };
            Some((w.key, (lods, look)))
        })
        .unzip();
    skin_fallback(lib, kept, parts, &keys)
}

/// A length preset's texture: its green channel.
fn length_map(ttdb: &chomp_vfs::ttdb::Database, hash: u64) -> Option<chomp_vfs::groom::LengthMap> {
    use chomp_vfs::texture;
    let (store, i) = ttdb.find(hash)?;
    let t = store.texture(i);
    let codec = texture::Codec::of(t.format)?;
    let pixels = texture::picture(&store.pixels(i, 64 << 20).ok()?, &t, codec, &texture::Layout::tiled(&t, codec).ok()?).ok()?;
    Some(chomp_vfs::groom::LengthMap { width: t.width as usize, height: t.height as usize, shares: pixels.iter().skip(1).step_by(4).copied().collect() })
}

/// The layouts ([`layout_of`]) of the textures the game puts on a part, or,
/// when it ships none of them, on the other parts of its slot.
fn part_layouts(lib: &Library, ttdb: &chomp_vfs::ttdb::Database, key: u64) -> Vec<Vec<f32>> {
    let worn = lib.worn_textures();
    let Some((category, own)) = worn.get(&key) else { return Vec::new() };
    let layouts: Vec<_> = own.iter().filter_map(|&h| layout_of(ttdb, h)).collect();
    if !layouts.is_empty() {
        return layouts;
    }
    worn.values().filter(|(c, _)| c == category).flat_map(|(_, t)| t).filter_map(|&h| layout_of(ttdb, h)).collect()
}

/// A colour texture's layout: 32 by 32 cells of its light over its median
/// light, so skins of any tone compare.
fn layout_of(ttdb: &chomp_vfs::ttdb::Database, hash: u64) -> Option<Vec<f32>> {
    const SIDE: usize = 32;
    let (store, i) = ttdb.find(hash)?;
    if !store.readable(i) {
        return None;
    }
    let image = decode_model_texture(store, i, 128)?;
    let (w, h) = (image.width as usize, image.height as usize);
    if w < SIDE || h < SIDE {
        return None;
    }
    let mut cells = vec![[0f32; 3]; SIDE * SIDE];
    let mut count = vec![0f32; SIDE * SIDE];
    for (k, texel) in image.rgba.chunks_exact(4).enumerate() {
        let cell = (k / w) * SIDE / h * SIDE + (k % w) * SIDE / w;
        count[cell] += 1.0;
        for c in 0..3 {
            cells[cell][c] += (f32::from(texel[c]) / 255.0).powf(2.2);
        }
    }
    for (cell, n) in cells.iter_mut().zip(count) {
        *cell = cell.map(|v| v / n);
    }
    let middle = [0, 1, 2].map(|c| {
        let mut all: Vec<f32> = cells.iter().map(|v| v[c]).collect();
        all.sort_by(f32::total_cmp);
        all[all.len() / 2].max(1e-4)
    });
    Some(cells.iter().flat_map(|v| [v[0] / middle[0], v[1] / middle[1], v[2] / middle[2]]).collect())
}

/// Resolves missing/unreadable ped skin textures:
/// 1. First checks the game's `0x4eeb_5ccd` ped skin texture catalogs to find
///    the closest-colour readable donor texture in the **same** body-part UV
///    catalog (preserving real collarbones, palms, nails and skin mottling),
///    laid out like the textures the game puts on that part (`keys`).
/// 2. For any remaining unresolved part, falls back to the neck-edge colour of
///    the character's face texture.
fn marks_of(ttdb: &chomp_vfs::ttdb::Database, hash: u64) -> f32 {
    let Some(image) = ttdb.find(hash).and_then(|(store, i)| decode_model_texture(store, i, 256)) else { return f32::MAX };
    let (w, h) = (image.width as usize, image.height as usize);
    let at = |x: usize, y: usize| f32::from(image.rgba[(y * w + x) * 4 + 1]).max(1.0);
    let mut sum = 0.0;
    for y in 2..h.saturating_sub(2) {
        for x in 2..w.saturating_sub(2) {
            let around = (at(x - 2, y) + at(x + 2, y) + at(x, y - 2) + at(x, y + 2)) / 4.0;
            sum += (at(x, y) / around - 1.0).abs();
        }
    }
    sum / (w * h).max(1) as f32
}

fn skin_fallback(lib: &Library, kept: &mut ModelTextures, mut parts: Vec<(Vec<u32>, Look)>, keys: &[u64]) -> Vec<(Vec<u32>, Look)> {
    let ModelTextures { side, ttdb, decoded, donors, .. } = kept;
    let ttdb = &*ttdb;
    let primary_missing_or_unreadable = |textures: &[u64]| {
        let Some(&first) = textures.iter().find(|&&h| h != 0) else { return false };
        match ttdb.find(first) {
            None => true,
            Some((s, i)) => is_srgb(s.texture(i).format) && !s.readable(i),
        }
    };
    let any_missing = parts.iter().any(|(_, look)| look.tint.is_none() && look.paint.is_none() && primary_missing_or_unreadable(&look.textures));
    if !any_missing {
        return parts;
    }
    // 1. Resolve against the ped skin texture catalogs (`0x4eeb_5ccd` PSOs).
    let catalogs = lib.skin_catalogs();
    for ((_, look), key) in parts.iter_mut().zip(keys) {
        if look.tint.is_some() || look.paint.is_some() || !primary_missing_or_unreadable(&look.textures) {
            continue;
        }
        let Some((idx, &first)) = look.textures.iter().enumerate().find(|(_, h)| **h != 0) else { continue };
        let mut known: Option<Vec<Vec<f32>>> = None;
        if let Some(m) = *donors.entry((first, *key)).or_insert_with(|| catalogs.resolve(first, |h| ttdb.find(h).is_some_and(|(s, i)| s.readable(i)), |h| {
            let known = known.get_or_insert_with(|| part_layouts(lib, ttdb, *key));
            let Some(layout) = layout_of(ttdb, h) else { return (f32::MAX, 0.0) };
            let unlike = known.iter().map(|k| k.iter().zip(&layout).map(|(a, b)| (a - b).abs().min(1.0)).sum::<f32>()).fold(f32::MAX, f32::min);
            (unlike, marks_of(ttdb, h))
        })) {
            look.textures[idx] = m.donor_hash;
            if m.distance_sq > 0 {
                look.skin_recolor = Some((m.donor_rgb, m.target_rgb));
            }
        }
    }
    // 2. If everything resolved to a real donor texture, no flat fallback is needed.
    if !parts.iter().any(|(_, look)| look.tint.is_none() && look.paint.is_none() && primary_missing_or_unreadable(&look.textures)) {
        return parts;
    }
    // Prefer the `head_*` face skin texture (skipping teeth/eyes/eyecaps/nails, which
    // can be larger than a 256x256 NPC head texture and would tint the body pink/grey).
    let mut best_head: Option<Arc<chomp_render::Image>> = None;
    let mut best_any: Option<Arc<chomp_render::Image>> = None;
    for (lods, look) in parts.iter().filter(|p| p.1.tint.is_none() && !p.1.textures.is_empty()) {
        if primary_missing_or_unreadable(&look.textures) {
            continue;
        }
        let name = lods.first()
            .and_then(|&k| lib.assets.get(k as usize))
            .map(|a| a.name.to_ascii_lowercase())
            .unwrap_or_default();
        if name.contains("teeth") || name.contains("eye") || name.contains("nail") {
            continue;
        }
        if let Some(image) = color_texture_at_size(lib, ttdb, &look.textures, decoded, *side) {
            if name.starts_with("head_")
                && best_head.as_ref().is_none_or(|b| image.width * image.height > b.width * b.height)
            {
                best_head = Some(image.clone());
            }
            if best_any.as_ref().is_none_or(|b| image.width * image.height > b.width * b.height) {
                best_any = Some(image);
            }
        }
    }
    let Some(image) = best_head.or(best_any) else { return parts };
    // Sample the lower-neck / cheek skin band (bottom 20% of the head texture, skipping dark
    // shadows/lips/borders) so a missing body diffuse blends seamlessly into the neck collar.
    let w = image.width as usize;
    let h = image.height as usize;
    let y0 = (h * 78) / 100;
    let y1 = (h * 96) / 100;
    let mut sum = [0u64; 3];
    let mut count = 0u64;
    for y in y0..y1 {
        for x in (w / 4)..(w * 3 / 4) {
            let k = (y * w + x) * 4;
            if k + 2 < image.rgba.len() {
                let (r, g, b) = (image.rgba[k], image.rgba[k + 1], image.rgba[k + 2]);
                if r > 35 && g > 25 && b > 20 {
                    sum[0] += u64::from(r);
                    sum[1] += u64::from(g);
                    sum[2] += u64::from(b);
                    count += 1;
                }
            }
        }
    }
    let skin = if count > 0 {
        [(sum[0] / count) as u8, (sum[1] / count) as u8, (sum[2] / count) as u8]
    } else {
        let n = (image.rgba.len() / 4).max(1) as u64;
        let mean = |k: usize| (image.rgba.iter().skip(k).step_by(4).map(|&x| u64::from(x)).sum::<u64>() / n) as u8;
        [mean(0), mean(1), mean(2)]
    };
    for (_, look) in &mut parts {
        if look.tint.is_none() && look.paint.is_none() && primary_missing_or_unreadable(&look.textures) {
            look.tint = Some(skin);
        }
    }
    parts
}

/// About how many hair strands a character is drawn with, all its grooms
/// together, how wide one is and the colour hair is given when its outfit
/// names none.
const HAIR_STRANDS: usize = 300_000;
const HAIR_WIDTH: f32 = 0.00024;
const HAIR_COLOUR: [u8; 3] = [0x33, 0x24, 0x1a];

/// The strand hair (grooms) of a character's parts: for each part, that of
/// the first of its levels of detail that has some.
fn character_grooms(lib: &Library, parts: &[(Vec<u32>, Look)]) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    for (lods, _) in parts {
        for &g in lods.iter().find_map(|l| lib.grooms.get(l)).into_iter().flatten() {
            if !out.contains(&g) {
                out.push(g);
            }
        }
    }
    out
}

/// The colour of each groom of the parts, and what its strands are made of.
fn groom_colours(lib: &Library, parts: &[(Vec<u32>, Look)]) -> GroomColours {
    let mut out = GroomColours::new();
    for (lods, look) in parts {
        let Some(grooms) = lods.iter().find_map(|l| lib.grooms.get(l)) else { continue };
        // Fur's material goes by its colour's name; a hairdo's drawable names its own.
        let fibres = look.hair.as_ref().and_then(|c| c.1).or_else(|| {
            let shapes = &lib.body_shapes().data;
            lods.iter().filter_map(|&l| lib.assets.get(l as usize)?.hash64)
                .flat_map(|h| shapes.lists(h)).find_map(|&id| lib.hair_colours().fibres(id))
        });
        for &g in grooms {
            out.entry(g).or_insert_with(|| GroomLook { colour: look.hair.clone(), fibres, hidden: look.hidden, length_map: look.length_map.clone() });
        }
    }
    out
}

/// What a groom's strands are drawn with, where known.
#[derive(Clone, Default)]
struct GroomLook {
    colour: Option<Arc<chomp_vfs::hair_colour::Gradient>>,
    fibres: Option<[chomp_vfs::hair_colour::Fibre; 4]>,
    /// The regions of it what is worn over it hides.
    hidden: Option<[[u8; 32]; 2]>,
    /// What it is trimmed by.
    length_map: Option<Arc<chomp_vfs::groom::LengthMap>>,
}

type GroomColours = HashMap<u32, GroomLook>;

fn character_grooms_split(lib: &Library, parts: &[(Vec<u32>, Look)]) -> (Vec<u32>, Vec<u32>) {
    let mut head = Vec::new();
    let mut body = Vec::new();
    for (lods, _) in parts {
        let is_body_hair = lods.first().and_then(|&k| lib.assets.get(k as usize)).is_some_and(|a| {
            let l = a.name.to_ascii_lowercase();
            l.contains("bodyhair")
                || l.contains("chesthair")
                || l.contains("leghair")
                || l.contains("armhair")
                || l.contains("genitalhair")
        });
        let target = if is_body_hair { &mut body } else { &mut head };
        for &g in lods.iter().find_map(|l| lib.grooms.get(l)).into_iter().flatten() {
            if !target.contains(&g) {
                target.push(g);
            }
        }
    }
    (head, body)
}

/// The grooms that can be read, each with its colour.
fn read_grooms(lib: &Library, grooms: &[u32], colours: &GroomColours) -> (Vec<chomp_vfs::groom::Groom>, Vec<GroomLook>) {
    grooms.iter().filter_map(|&g| Some((chomp_vfs::groom::parse(&decoded_resource(lib, lib.assets.get(g as usize)?).ok()?)?, colours.get(&g).cloned().unwrap_or_default()))).unzip()
}

/// A character's grooms for export: their guide strands exactly as stored,
/// as lines (what modding tools take as hair curves). Nothing is grown:
/// the full hair is the game's own work at run time. None when none can be
/// read.
fn hair_guides(lib: &Library, grooms: &[u32], colours: &GroomColours) -> Option<chomp_vfs::mesh::Mesh> {
    let (read, looks) = read_grooms(lib, grooms, colours);
    let colours: Vec<_> = looks.into_iter().map(|l| l.colour).collect();
    Some(chomp_vfs::groom::guides(&read, &colours)).filter(|m| !m.indices.is_empty())
}

/// Each groom's middle: the middle of the roots of every groom within
/// 0.28 m of its own (so head hair, brows, lashes and beard share the
/// skull's, while chest and leg hair keep their own).
fn groom_centres(read: &[chomp_vfs::groom::Groom]) -> Vec<[f32; 3]> {
    let means: Vec<[f32; 3]> = read
        .iter()
        .map(|g| {
            let roots: Vec<[f32; 3]> = g.strands.iter().filter_map(|s| s.points.first().copied()).collect();
            let n = roots.len().max(1) as f32;
            [0, 1, 2].map(|c| roots.iter().map(|p| p[c]).sum::<f32>() / n)
        })
        .collect();
    means
        .iter()
        .map(|me| {
            let mut bmin = [f32::INFINITY; 3];
            let mut bmax = [f32::NEG_INFINITY; 3];
            for (oj, og) in read.iter().enumerate() {
                let d2: f32 = (0..3).map(|c| (means[oj][c] - me[c]).powi(2)).sum();
                if d2 <= 0.28 * 0.28 {
                    for r in og.strands.iter().filter_map(|s| s.points.first()) {
                        for c in 0..3 {
                            bmin[c] = bmin[c].min(r[c]);
                            bmax[c] = bmax[c].max(r[c]);
                        }
                    }
                }
            }
            [0, 1, 2].map(|c| 0.5 * (bmin[c] + bmax[c]))
        })
        .collect()
}

/// Strand hair for the GPU to grow and draw: the head's grooms `head` (at
/// most `budget` strands, as many as the game grows below that) and the
/// body's `body`, shaded with `material`. Grooms that grow nothing are
/// drawn as their guides. With the grooms its strands name, in order.
fn gpu_hair_and_grooms(lib: &Library, head: &[u32], body: &[u32], colours: &GroomColours, budget: usize, material: u16) -> Option<(chomp_render::Hair, Vec<chomp_vfs::groom::Groom>)> {
    use chomp_render::{HairGroom, HairStrand};
    let mut kept = Vec::new();
    let places = std::array::from_fn(|k| {
        let [[a, b], [c, d]] = [2 * k, 2 * k + 1].map(|k| chomp_vfs::groom::DISCS[k]);
        [a, b, c, d]
    });
    let mut hair = chomp_render::Hair { guides: Vec::new(), grooms: Vec::new(), strands: Vec::new(), places, material };
    let sets: [(&[u32], usize, f32, [u8; 3]); 2] = [(head, budget, HAIR_WIDTH, HAIR_COLOUR), (body, 8_000, 0.00012, [0x96, 0x76, 0x5c])];
    for (grooms, budget, width, plain) in sets {
        if grooms.is_empty() {
            continue;
        }
        let (mut read, looks) = read_grooms(lib, grooms, colours);
        read.iter_mut().zip(&looks).for_each(|(g, look)| if let Some(h) = &look.hidden { g.hide(h) });
        read.iter_mut().zip(&looks).for_each(|(g, look)| g.length_map = look.length_map.clone());
        let expected: usize = read.iter().map(|g| g.shown()).sum();
        let scale = if expected == 0 { 1. } else { (budget as f32 / expected as f32).min(1.) };
        let centres = groom_centres(&read);
        for (gi, g) in read.iter().enumerate() {
            let number = hair.grooms.len() as u32;
            let first = hair.guides.len() as u32;
            let grows = g.grows();
            let (per_guide, strands): (usize, Vec<HairStrand>) = if grows {
                hair.guides.extend(g.rest.iter().map(|p| [p[0], p[1], p[2], 0.]));
                let strands = chomp_vfs::groom::plan(g, scale)
                    .into_iter()
                    .map(|p| HairStrand {
                        groom: number,
                        corners: p.corners.map(|c| c as u32),
                        weights: p.weights,
                        length: p.length,
                        clump: p.clump.map_or([0.; 3], |([x, y], r)| [x, y, r]),
                        shade: u32::from(p.shade),
                        drift: p.drift,
                        seed: p.seed,
                        _pad: 0,
                    })
                    .collect();
                (g.per_guide, strands)
            } else {
                let per = g.strands.iter().map(|s| s.points.len()).max().unwrap_or(0).min(chomp_render::HAIR_POINTS);
                if per < 2 {
                    continue;
                }
                for s in &g.strands {
                    let last = s.points.last().copied().unwrap_or_default();
                    hair.guides.extend((0..per).map(|k| {
                        let p = s.points.get(k).copied().unwrap_or(last);
                        [p[0], p[1], p[2], 0.]
                    }));
                }
                let strands = g
                    .strands
                    .iter()
                    .enumerate()
                    .map(|(k, s)| HairStrand { groom: number, corners: [k as u32; 3], weights: [1., 0., 0.], length: f32::MAX, clump: [0.; 3], shade: u32::from(s.shade), drift: [0.; 2], seed: 0, _pad: 0 })
                    .collect();
                (per, strands)
            };
            if strands.is_empty() {
                continue;
            }
            let mut gradient = [0u32; 64];
            for (k, stop) in gradient.iter_mut().enumerate() {
                let [r, g, b] = looks[gi].colour.as_ref().map_or(plain, |c| c.0[k / 16][k % 16]);
                *stop = u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16;
            }
            let profile: [u32; 4] = std::array::from_fn(|k| u32::from_le_bytes(g.profile[4 * k..4 * k + 4].try_into().unwrap()));
            // As thick and rough as the material says; fewer are thicker.
            let fibres = looks[gi].fibres;
            hair.grooms.push(HairGroom {
                first,
                per_guide: per_guide as u32,
                flags: (g.flags & 1) | if grows { 0 } else { 2 },
                longest: g.longest(),
                centre: centres[gi],
                width,
                // Short facial grooms (brows, stubble) can sit just inside
                // the base head: lifted 0.9 mm off it.
                lift: if per_guide <= 6 { 0.0009 } else { 0. },
                pressed: g.pressed,
                _pad: 0,
                profile,
                gradient,
                thickness: fibres.map_or([0.; 4], |f| f.map(|f| f.thickness / scale)),
                stray: if grows { g.stray.map(|s| [s.drift, s.from, s.wander, s.wander_rate, s.wind, s.wind_rate, 0., 0.]) } else { [[0.; 8]; 2] },
                roughness: fibres.map_or([0.; 4], |f| f.map(|f| f.roughness)),
                taper: fibres.map_or([[0; 4]; 4], |f| f.map(|f| std::array::from_fn(|k| u32::from_le_bytes(std::array::from_fn(|b| (f.taper[4 * k + b] * 63.).round().clamp(0., 126.) as u8))))),
            });
            hair.strands.extend(strands);
            kept.push(g.clone());
        }
    }
    // Any first share of them spread over every groom: what is drawn from afar.
    let mut order: Vec<(u32, HairStrand)> = hair.strands.iter().enumerate().map(|(k, s)| {
        let mut h = (k as u32).wrapping_mul(0x9e37_79b9);
        h ^= h >> 15;
        h = h.wrapping_mul(0x2c1b_3c6d);
        h ^= h >> 12;
        (h, *s)
    }).collect();
    order.sort_by_key(|(h, _)| *h);
    hair.strands = order.into_iter().map(|(_, s)| s).collect();
    (!hair.strands.is_empty()).then_some((hair, kept))
}

#[cfg(test)]
#[test]
#[ignore = "requires a local game installation"]
fn the_gpu_grows_hair_as_the_cpu_does() {
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let index = chomp_vfs::index_with_saved_names(&install, &chomp_vfs::Captures::default());
    let lib = Library::build(install, index);
    let name = std::env::var("CHOMP_CHARACTERS").unwrap_or_else(|_| "player_story000_00".into());
    let row = (lib.first_assembly as usize..lib.assets.len()).find(|&k| lib.assets[k].name.as_ref() == name).unwrap() as u32;
    let c = lib.character_of(row).unwrap();
    let parts = character_parts(&lib, c);
    let (head, body) = character_grooms_split(&lib, &parts);
    let colours = groom_colours(&lib, &parts);
    let (hair, grooms) = gpu_hair_and_grooms(&lib, &head, &body, &colours, HAIR_STRANDS, 0).unwrap();
    let (per, grown) = chomp_render::grow_hair(&hair).unwrap();
    let (mut worst, mut short) = (0f32, 0usize);
    let checked = hair.strands.len().min(20_000);
    for (k, s) in hair.strands.iter().take(checked).enumerate() {
        let g = &grooms[s.groom as usize];
        // Lifted off the skin on purpose.
        if hair.grooms[s.groom as usize].lift > 0. {
            continue;
        }
        let expected = if g.grows() {
            let planned = chomp_vfs::groom::Planned {
                corners: s.corners.map(|c| c as usize),
                weights: s.weights,
                length: s.length,
                clump: (s.clump[2] > 0.).then_some(([s.clump[0], s.clump[1]], s.clump[2])),
                shade: s.shade as u8,
                drift: s.drift,
                seed: s.seed,
            };
            chomp_vfs::groom::follow(g, &planned, g.longest()).points
        } else {
            g.strands[s.corners[0] as usize].points.clone()
        };
        let got = &grown[k * per..(k + 1) * per];
        if expected.len() > per {
            short += 1;
            continue;
        }
        for (q, p) in expected.iter().enumerate() {
            let d = (0..3).map(|i| (got[q][i] - p[i]).powi(2)).sum::<f32>().sqrt();
            worst = worst.max(d);
        }
        // The tip repeats past the last point.
        let tip = expected.last().unwrap();
        let d = (0..3).map(|i| (got[per - 1][i] - tip[i]).powi(2)).sum::<f32>().sqrt();
        worst = worst.max(d);
    }
    eprintln!("{} strands, {} checked, {per} points each; worst point off by {worst} m; {short} longer than kept", hair.strands.len(), checked);
    assert!(worst < 1e-5 && short == 0, "worst {worst}, {short} cut short");
}



/// Of each run of `groups` pieces (one part's levels of detail), the one
/// with the most triangles.
fn finest(lib: &Library, pieces: &[Asset], groups: &[usize]) -> Vec<Asset> {
    use rayon::prelude::*;
    let triangles = |a: &Asset| -> usize {
        let Ok(data) = decoded_resource(lib, a) else { return 0 };
        glb_drawables(&data, a).unwrap_or_default().iter().filter_map(|&d| chomp_vfs::mesh::drawable_in(&data, a.size as usize, d).ok()).map(|m| m.indices.len() / 3).sum()
    };
    let counts: Vec<usize> = pieces.par_iter().with_max_len(1).map(triangles).collect();
    let mut out = Vec::new();
    let mut at = 0;
    for &n in groups {
        if let Some(best) = (at..at + n).max_by_key(|&k| counts[k]).map(|k| &pieces[k]) {
            // Named as the part is (only its first drawable has a name).
            let mut best = best.clone();
            best.name = pieces[at].name.clone();
            out.push(best);
        }
        at += n;
    }
    out
}

/// The rig the pieces were made on: of the rigs with the fewest of the
/// bones their palettes name left out, the one whose bones sit closest to
/// the vertices they move (a woman's clothes against a man's rig of the
/// same bone names are off by inches), then one named after the character.
fn character_skeleton(lib: &Library, character: &str, pieces: &[Asset]) -> Option<u32> {
    use rayon::prelude::*;
    let mut wanted: HashSet<u32> = HashSet::new();
    // (bone, vertex) for vertices moved mostly by one bone.
    let mut samples: Vec<(u32, glam::Vec3)> = Vec::new();
    for a in pieces {
        let Ok(data) = decoded_resource(lib, a) else { continue };
        for drawable in glb_drawables(&data, a).unwrap_or_default() {
            let layouts = chomp_vfs::mesh::layout_in(&data, a.size as usize, drawable).unwrap_or_default();
            let palettes: Vec<Vec<u32>> = layouts.iter().map(|l| chomp_vfs::animation::model_bone_palette(&data, l.model).unwrap_or_default()).collect();
            palettes.iter().for_each(|p| wanted.extend(p));
            let Ok(mesh) = chomp_vfs::mesh::drawable_in(&data, a.size as usize, drawable) else { continue };
            if mesh.parts.len() != palettes.len() {
                continue;
            }
            for (part, palette) in mesh.parts.iter().zip(&palettes) {
                let Some(indices) = mesh.indices.get(part.start as usize..(part.start + part.count) as usize) else { continue };
                let step = (indices.len() / 200).max(1);
                for &v in indices.iter().step_by(step) {
                    let v = v as usize;
                    let (Some(w), Some(j), Some(p)) = (mesh.weights.get(v), mesh.joints.get(v), mesh.positions.get(v)) else { continue };
                    let k = (0..8).max_by_key(|&k| w[k]).unwrap_or(0);
                    if w[k] >= 200 {
                        if let Some(&bone) = palette.get(j[k] as usize) {
                            samples.push((bone, glam::Vec3::from_array(*p)));
                        }
                    }
                }
            }
        }
    }
    if wanted.is_empty() {
        return None;
    }
    let rigs = lib.rigs.get_or_init(|| {
        let ids: Vec<u32> = lib.assets.iter().enumerate().filter(|(_, a)| a.format.contains("fragment") && a.size <= 64 << 20).map(|(k, _)| k as u32).collect();
        ids.into_par_iter()
            .filter_map(|id| {
                let data = decoded_resource(lib, &lib.assets[id as usize]).ok()?;
                let bones = crate::animation_playback::skeleton(&data).ok()?;
                Some((id, bones.iter().map(|b| chomp_vfs::rpf9::joaat(&b.name)).collect()))
            })
            .collect()
    });
    let left_out = |bones: &HashSet<u32>| wanted.iter().filter(|h| !bones.contains(h)).count();
    let fewest = rigs.iter().map(|(_, b)| left_out(b)).min()?;
    let mut tied: Vec<(usize, u32)> = rigs.iter().filter(|(_, b)| left_out(b) == fewest).map(|(id, b)| (b.len(), *id)).collect();
    tied.sort();
    tied.truncate(64);
    let prefix = format!("{character}_");
    tied.par_iter()
        .filter_map(|&(size, id)| {
            let a = &lib.assets[id as usize];
            let bones = crate::animation_playback::skeleton(&decoded_resource(lib, a).ok()?).ok()?;
            // Each bone's place in the model, from the root down.
            let mut world: Vec<glam::Mat4> = Vec::with_capacity(bones.len());
            for b in &bones {
                let local = glam::Mat4::from_scale_rotation_translation(glam::Vec3::from_array(b.scale), glam::Quat::from_array(b.rotation), glam::Vec3::from_array(b.translation));
                let parent = b.parent.and_then(|p| world.get(p).copied()).unwrap_or(glam::Mat4::IDENTITY);
                world.push(parent * local);
            }
            let at: HashMap<u32, glam::Vec3> = bones.iter().zip(&world).map(|(b, m)| (chomp_vfs::rpf9::joaat(&b.name), m.w_axis.truncate())).collect();
            let near: Vec<f32> = samples.iter().filter_map(|(bone, p)| at.get(bone).map(|b| b.distance(*p))).collect();
            let fit = if near.is_empty() { f32::MAX } else { near.iter().sum::<f32>() / near.len() as f32 };
            let own = a.name.as_ref() == character || a.name.starts_with(&prefix);
            Some(((fit * 1000.0) as u32, !own, size, id))
        })
        .min()
        .map(|x| x.3)
}

fn is_model(a: &Asset) -> bool {
    a.format.contains("drawable") || a.format.contains("fragment")
}

/// Reads and decodes a whole drawable or fragment, with its materials'
/// color textures.
fn load_model(lib: &Library, a: &Asset) -> Result<(chomp_render::Model, Vec<ModelTex>), String> {
    load_model_level(lib, a, 0).map(|(model, used, _)| (model, used))
}

/// One detail level of a model, the textures its materials use, and the
/// levels the drawable has.
fn load_model_level(lib: &Library, a: &Asset, level: usize) -> Result<(chomp_render::Model, Vec<ModelTex>, Vec<usize>), String> {
    load_model_level_with(lib, a, level, VehicleVariantChoice::default()).map(|(m, u, l, _)| (m, u, l))
}

fn load_model_level_with(
    lib: &Library,
    a: &Asset,
    level: usize,
    choice: VehicleVariantChoice,
) -> Result<(chomp_render::Model, Vec<ModelTex>, Vec<usize>, Option<VehicleVariants>), String> {
    let b = a.read(&lib.file_path(a)).map_err(|e| tr_error(&e.0))?;
    let fragment = a.format.contains("fragment");
    let levels = chomp_vfs::mesh::drawable_levels(&b, a.size as usize, fragment);
    let m = chomp_vfs::mesh::drawable_level(&b, a.size as usize, fragment, level).map_err(|e| tr_error(&e))?;
    let variants = build_vehicle_variants(lib, &a.name, &m, choice);
    let (model, used) = render_model_with_variant(lib, m, Some(&a.name), choice);
    Ok((model, used, levels, variants))
}

fn billboard_view_yaw(model: &chomp_render::Model) -> Option<f32> {
    use glam::{Vec2, Vec3};
    model.indices.chunks_exact(3).filter_map(|triangle| {
        let [i, j, k] = [triangle[0] as usize, triangle[1] as usize, triangle[2] as usize];
        let p = Vec3::from(*model.positions.get(i)?);
        let a = Vec3::from(*model.positions.get(j)?) - p;
        let b = Vec3::from(*model.positions.get(k)?) - p;
        let uv = Vec2::from(*model.uvs.get(i)?);
        let x = Vec2::from(*model.uvs.get(j)?) - uv;
        let y = Vec2::from(*model.uvs.get(k)?) - uv;
        let determinant = x.perp_dot(y);
        if determinant.abs() < 1e-8 {
            return None;
        }
        let right = ((a * y.y - b * x.y) / determinant).truncate().try_normalize()?;
        Some((a.cross(b).length_squared(), (-right.x).atan2(right.y)))
    }).max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, yaw)| yaw)
}
#[test]
#[ignore = "requires local North Beach assets and a GPU"]
fn resident_sign_palette_in_world_and_preview() {
    let root = std::env::var_os("CHOMP_GAME_ROOT").expect("CHOMP_GAME_ROOT");
    let install = chomp_vfs::open_install(root).unwrap();
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let sign = lib.assets.iter().find(|a| a.name.as_ref() == "prefab_am_sign_ramp2_e1_00d" && is_model(a)).unwrap();
    let (model, _) = load_model(&lib, sign).unwrap();
    let data = decoded_resource(&lib, sign).unwrap();
    let world = chomp_vfs::mesh::world_drawable(&data, sign.size as usize, false, None).unwrap();
    assert_eq!(model.tints.len(), model.positions.len());
    assert_eq!(model.tints.len(), world.world_tints.len());
    assert!(model.tints.iter().zip(&world.world_tints).all(|(a, b)| a[..3] == b[..3]));
    let green = [0, 101, 71];
    let green_triangles = model.indices.chunks_exact(3)
        .filter(|tri| tri.iter().all(|&i| model.tints[i as usize][..3] == green))
        .count();
    assert_eq!(green_triangles, 36);
    let mut viewer = chomp_render::Viewer::new();
    let id = viewer.show(Arc::new(model));
    // Inspect both sides since the backing is a separate surface.
    for yaw in [-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2] {
        viewer.view(chomp_render::View { width: 640, height: 480, yaw, pitch: 0., ..Default::default() });
        let deadline = Instant::now() + Duration::from_secs(20);
        let frame = loop {
            if let Some(f) = viewer.take_frame().filter(|f| f.model == id && f.view.yaw == yaw) { break f; }
            assert!(Instant::now() < deadline && viewer.error().is_none(), "{:?}", viewer.error());
            std::thread::sleep(Duration::from_millis(8));
        };
        let greens = frame.bgra.chunks_exact(4).filter(|p| p[1] > 30 && p[1] > p[0].saturating_add(8) && p[1] > p[2].saturating_add(20)).count();
        if greens > 500 {
            if let Some(path) = std::env::var_os("CHOMP_SIGN_CAPTURE") {
                let mut rgba = frame.bgra;
                rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
                image::save_buffer(path, &rgba, frame.width, frame.height, image::ColorType::Rgba8).unwrap();
            }
            return;
        }
    }
    panic!("No green sign face in either rendered view");
}

#[test]
#[ignore = "requires a local installation containing the billboard and a GPU"]
fn billboard_art_in_model_preview() {
    let root = std::env::var_os("CHOMP_GAME_ROOT").expect("CHOMP_GAME_ROOT");
    let install = chomp_vfs::open_install(root).unwrap();
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let asset = lib.assets.iter().find(|a| a.name.as_ref() == "ss_03_bbd_01b" && is_model(a)).unwrap();
    let (model, _) = load_model(&lib, asset).unwrap();
    let picture = model.textures[model.parts[0].2 as usize].as_ref().expect("billboard artwork");
    assert!(picture.width >= 128 && picture.height >= 64);
    assert!(picture.rgba.chunks_exact(4).any(|p| p[0].abs_diff(p[2]) > 40));
    let yaw = billboard_view_yaw(&model).expect("nondegenerate billboard UVs");
    let mut viewer = chomp_render::Viewer::new();
    let id = viewer.show(Arc::new(model));
    viewer.view(chomp_render::View { width: 1024, height: 640, yaw, pitch: 0., ..Default::default() });
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let frame = loop {
        if let Some(frame) = viewer.take_frame().filter(|f| f.model == id) { break frame; }
        assert!(std::time::Instant::now() < deadline && viewer.error().is_none(), "{:?}", viewer.error());
        std::thread::sleep(Duration::from_millis(8));
    };
    if let Some(output) = std::env::var_os("CHOMP_BILLBOARD_CAPTURE") {
        let mut rgba = frame.bgra;
        rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        image::save_buffer(output, &rgba, frame.width, frame.height, image::ColorType::Rgba8).unwrap();
    }
}

#[test]
#[ignore = "requires a local game installation and a GPU"]
fn outfits_switch_in_model_preview() {
    // CHOMP_CHARACTERS: assembly names, separated by commas.
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let mut viewer = chomp_render::Viewer::new();
    let t = std::time::Instant::now();
    game_data::ensure_detail_atlas(&lib);
    lib.prepare_characters();
    println!("ready in {} ms", t.elapsed().as_millis());
    for name in std::env::var("CHOMP_CHARACTERS").unwrap().split(',') {
        let row = (lib.first_assembly as usize..lib.assets.len()).find(|&k| lib.assets[k].name.as_ref() == name).unwrap_or_else(|| panic!("no assembly {name}")) as u32;
        let outfits: Vec<_> = build_character_variants(&lib, row).map(|v| v.options.iter().map(|o| o.outfit).collect()).unwrap_or_default();
        println!("{name}: {} outfits", outfits.len());
        // The first again at last: everything it needs was read.
        for outfit in outfits.iter().take(5).chain(outfits.first()) {
            let t = std::time::Instant::now();
            let (model, _) = show_assembly_outfit(&lib, lib.assembly(row).unwrap(), *outfit, &HashMap::new()).unwrap();
            let read = t.elapsed();
            let model = Arc::new(model);
            let id = viewer.show(model.clone());
            viewer.view(chomp_render::View { width: 640, height: 640, ..Default::default() });
            while viewer.take_frame().is_none_or(|f| f.model != id) {
                assert!(t.elapsed() < Duration::from_secs(60) && viewer.error().is_none(), "{:?}", viewer.error());
                std::thread::sleep(Duration::from_millis(2));
            }
            println!("{name} {outfit:x?}: read in {} ms, drawn in {} ms", read.as_millis(), t.elapsed().as_millis());
            // What was kept must not show: the same as read anew.
            let (anew, _) = load_assembly_outfit(&lib, &mut ModelTextures::new(&lib), lib.assembly(row).unwrap(), *outfit, &HashMap::new()).unwrap();
            assert!(model.positions == anew.positions && model.parts == anew.parts, "{name} {outfit:x?}: shape");
            for (what, kept, anew) in [("colour", &model.textures, &anew.textures), ("normal", &model.normal_maps, &anew.normal_maps), ("gloss", &model.pbr_maps, &anew.pbr_maps)] {
                assert_eq!(kept.len(), anew.len());
                for (k, (a, b)) in kept.iter().zip(anew).enumerate() {
                    assert!(a.as_ref().map(|i| (i.width, i.height, &i.rgba)) == b.as_ref().map(|i| (i.width, i.height, &i.rgba)), "{name} {outfit:x?}: {what} {k}");
                }
            }
        }
    }
}

#[test]
#[ignore = "requires a local game installation, an output folder and a GPU"]
fn vehicles_in_model_preview() {
    // CHOMP_VEHICLES: names, or `name:look`, separated by commas; CHOMP_VERIFY_DIR: where
    // each view and the body's material slots go.
    let mut install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    // The vehicles are in levels.rpf, their colours in another archive.
    install.archives.retain(|path| ["levels.rpf", "common.rpf", "data.rpf", "packs.rpf"].iter().any(|n| path.to_string_lossy().eq_ignore_ascii_case(n)));
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let dir = std::path::PathBuf::from(std::env::var_os("CHOMP_VERIFY_DIR").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let ttdb = lib.ttdb.unopened();
    // CHOMP_RENDERED: light them as the rendered mode does.
    let shading = if std::env::var_os("CHOMP_RENDERED").is_some() { chomp_render::Shading::Rendered } else { Default::default() };
    let mut viewer = chomp_render::Viewer::new();
    let t = std::time::Instant::now();
    println!("looks complete: {}, {:.1} s", lib.vehicle_looks().is_complete(), t.elapsed().as_secs_f32());
    for name in std::env::var("CHOMP_VEHICLES").unwrap().split(',') {
        let (name, chosen) = name.split_once(':').map_or((name, 0), |(name, look)| (name, look.parse().unwrap()));
        let Some(row) = (lib.first_assembly as usize..lib.assets.len()).find(|&k| lib.assets[k].name.as_ref() == name) else {
            let some: Vec<&str> = (lib.first_assembly as usize..lib.assets.len()).filter(|&k| lib.assembly(k as u32).is_some_and(|a| a.kind() == "vehicle")).take(60).map(|k| lib.assets[k].name.as_ref()).collect();
            panic!("no assembly {name}; some: {some:?}");
        };
        let asm = lib.assembly(row as u32).unwrap();
        let body = &lib.assets[asm.parts[0] as usize];
        let data = decoded_resource(&lib, body).unwrap();
        let mut log = String::new();
        for d in glb_drawables(&data, body).unwrap_or_default() {
            let Ok(m) = chomp_vfs::mesh::drawable_in(&data, body.size as usize, d) else { continue };
            let look = lib.vehicle_looks().look(chomp_vfs::rpf9::joaat(name), chosen);
            let mut bare: std::collections::BTreeMap<u16, usize> = Default::default();
            for p in m.parts.iter().filter(|p| m.materials[p.shader as usize].is_vehicle_paint()) {
                for t in m.indices[p.start as usize..(p.start + p.count) as usize].chunks_exact(3) {
                    let slot = m.vehicle_slots[t[0] as usize];
                    if look.as_ref().is_none_or(|l| l.surface(slot).is_none()) { *bare.entry(slot).or_default() += 1; }
                }
            }
            log += &format!("triangles of parts the first look leaves bare: {bare:?}\n");
            for p in &m.parts {
                let vs: Vec<usize> = m.indices[p.start as usize..(p.start + p.count) as usize].iter().map(|&i| i as usize).collect();
                let span = |set: &Vec<[f32; 2]>| if set.is_empty() { String::from("-") } else {
                    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
                    for &v in &vs { for c in 0..2 { lo[c] = lo[c].min(set[v][c]); hi[c] = hi[c].max(set[v][c]); } }
                    format!("{lo:.3?}..{hi:.3?}")
                };
                let mut tints: Vec<[u8; 4]> = vs.iter().filter_map(|&v| m.world_tints.get(v).copied()).collect();
                tints.sort(); tints.dedup();
                log += &format!("part shader {} tris {} uv {} | {} | {} | {} tints {:?}\n", p.shader, p.count / 3, span(&m.uv_sets[0]), span(&m.uv_sets[1]), span(&m.uv_sets[2]), span(&m.uv_sets[3]), &tints[..tints.len().min(12)]);
            }
            for (k, mat) in m.materials.iter().enumerate() {
                log += &format!("material {k} shader {:08x} bucket {}\n", mat.shader_hash, mat.render_bucket);
                for (p, &h) in mat.texture_parameters.iter().zip(&mat.textures) {
                    let what = ttdb.find(h).map(|(s, i)| { let t = s.texture(i); format!("{}x{} f{} mips {}", t.width, t.height, t.format, t.mips) });
                    log += &format!("  t {p:08x} {h:016x} {}\n", what.unwrap_or_default());
                    if std::env::var_os("CHOMP_VEHICLE_TEXTURES").is_some() && let Some((s, i)) = ttdb.find(h) {
                        let out = dir.join(format!("{name}_{p:08x}_{h:016x}.png"));
                        if !out.exists() && let Some(image) = decode_model_texture(s, i, 512) {
                            image::save_buffer(out, &image.rgba, image.width, image.height, image::ColorType::Rgba8).unwrap();
                        }
                    }
                }
                for (p, v) in &mat.constants {
                    log += &format!("  c {p:08x} {:?}\n", v.iter().map(|w| f32::from_bits(*w)).collect::<Vec<_>>());
                }
            }
        }
        std::fs::write(dir.join(format!("{name}.txt")), log).unwrap();
        let choice = VehicleVariantChoice { paint: Some(chosen), keep_textures: true, ..Default::default() };
        let t = std::time::Instant::now();
        let (model, ..) = load_model_level_with(&lib, body, 0, choice).unwrap();
        println!("{name}:{chosen} read in {} ms", t.elapsed().as_millis());
        let id = viewer.show(Arc::new(model));
        for (k, yaw) in [0.8f32, 2.4, 4.0].into_iter().enumerate() {
            viewer.view(chomp_render::View { width: 1024, height: 640, yaw, pitch: 0.25, shading, ..Default::default() });
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            let frame = loop {
                if let Some(f) = viewer.take_frame().filter(|f| f.model == id && f.view.yaw == yaw) { break f; }
                assert!(std::time::Instant::now() < deadline && viewer.error().is_none(), "{:?}", viewer.error());
                std::thread::sleep(Duration::from_millis(8));
            };
            let mut rgba = frame.bgra;
            rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            image::save_buffer(dir.join(format!("{name}_{chosen}_{k}.png")), &rgba, frame.width, frame.height, image::ColorType::Rgba8).unwrap();
        }
    }
}

#[test]
#[ignore = "requires a local game installation, an output folder and a GPU"]
fn characters_in_model_preview() {
    // CHOMP_CHARACTERS: names, separated by commas; CHOMP_VERIFY_DIR: where
    // each view, the material log and the GLB go; `name:outfit` takes
    // another outfit than the first (its place in the list). CHOMP_VIEWS: optional
    // `yaw:pitch:zoom:pan_x:pan_y` views separated by `;`.
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let dir = std::path::PathBuf::from(std::env::var_os("CHOMP_VERIFY_DIR").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let views: Vec<[f32; 5]> = std::env::var("CHOMP_VIEWS")
        .unwrap_or_else(|_| "0:0.05:1:0:0;0:0.05:0.16:0:0.78".into())
        .split(';')
        .map(|v| {
            let n: Vec<f32> = v.split(':').map(|x| x.parse().unwrap()).collect();
            [n[0], n[1], n[2], n[3], n[4]]
        })
        .collect();
    let ttdb = lib.ttdb.unopened();
    let mut viewer = chomp_render::Viewer::new();
    for named in std::env::var("CHOMP_CHARACTERS").unwrap().split(',') {
        let (name, chosen) = named.split_once(':').map_or((named, None), |(name, k)| (name, Some(k.parse::<usize>().unwrap())));
        let row = (lib.first_assembly as usize..lib.assets.len()).find(|&k| lib.assets[k].name.as_ref() == name).unwrap_or_else(|| panic!("no assembly {name}")) as u32;
        let c = lib.character_of(row).unwrap_or_else(|| panic!("{name} is no character"));
        let outfits: Vec<_> = build_character_variants(&lib, row).map(|v| v.options.iter().map(|o| o.outfit).collect()).unwrap_or_default();
        let outfit = chosen.and_then(|k| outfits[k]);
        let parts = match outfit {
            Some(_) => character_parts_for_selection(&lib, &mut ModelTextures::new(&lib), c, outfit, &HashMap::new()),
            None => character_parts(&lib, c),
        };
        let name = &named.replace(':', "_");
        let mut log = format!("outfits {}\n", outfits.len());
        for &k in &c.compositions {
            let a = &lib.assets[k as usize];
            let worn = decoded_resource(&lib, a).map(|d| chomp_vfs::characters::outfit_with_decorations(&d, None).0.len());
            log += &format!("composition {} {} {} worn {worn:?}\n", a.name, a.dir, a.format);
        }
        log += &format!("ped {:?}\n", c.ped);
        for (lods, look) in &parts {
            let Some(a) = lods.first().map(|&l| &lib.assets[l as usize]) else { continue };
            log += &format!("part {} ({}) layer {} covers {:?} hidden {} paint {:?} tint {:?} decorations {}\n", a.name, a.dir, look.layer, look.covers, look.hidden.is_some(), look.paint.as_ref().map(|p| p.colour([0, 128, 0, 255])), look.tint, look.decorations.len());
            for (k, r) in look.regions.iter().flatten().enumerate().filter(|(_, r)| r.colour != 0) {
                log += &format!(" region {k} {:08x} threads {:x?} yarns {:x?} print {:x?}\n", r.colour, r.threads.map(|t| t.texture), r.yarns.map(|y| y.map(|y| y.mask)), r.print.map(|p| p.texture));
            }
            for h in look.textures.iter().copied().chain(look.decorations.iter().map(|d| d.texture)) {
                let what = ttdb.find(h).map(|(s, i)| { let t = s.texture(i); format!("{}x{}x{} f{} readable {}", t.width, t.height, t.depth, t.format, s.readable(i)) });
                log += &format!(" look {h:016x} {}\n", what.unwrap_or_else(|| "MISSING".into()));
                if std::env::var_os("CHOMP_CHARACTER_TEXTURES").is_some() && let Some((s, i)) = ttdb.find(h) {
                    let out = dir.join(format!("{name}_look_{h:016x}.png"));
                    if !out.exists() && let Some(image) = decode_model_texture(s, i, 2048) {
                        image::save_buffer(out, &image.rgba, image.width, image.height, image::ColorType::Rgba8).unwrap();
                    }
                }
            }
            let Ok(data) = decoded_resource(&lib, a) else { continue };
            for d in glb_drawables(&data, a).unwrap_or_default() {
                let Ok(m) = chomp_vfs::mesh::drawable_in(&data, a.size as usize, d) else { continue };
                for (k, mat) in m.materials.iter().enumerate() {
                    log += &format!(" material {k} shader {:08x} bucket {}\n", mat.shader_hash, mat.render_bucket);
                    for (p, &h) in mat.texture_parameters.iter().zip(&mat.textures) {
                        let what = ttdb.find(h).map(|(s, i)| { let t = s.texture(i); format!("{}x{}x{} f{} mips {}", t.width, t.height, t.depth, t.format, t.mips) });
                        log += &format!("  t {p:08x} {h:016x} {}\n", what.unwrap_or_default());
                        if std::env::var_os("CHOMP_CHARACTER_TEXTURES").is_some() && let Some((s, i)) = ttdb.find(h) {
                            let out = dir.join(format!("{name}_{p:08x}_{h:016x}.png"));
                            if !out.exists() && let Some(image) = decode_model_texture(s, i, 2048) {
                                image::save_buffer(out, &image.rgba, image.width, image.height, image::ColorType::Rgba8).unwrap();
                            }
                        }
                    }
                    for (p, v) in &mat.constants {
                        log += &format!("  c {p:08x} {:?}\n", v.iter().map(|w| f32::from_bits(*w)).collect::<Vec<_>>());
                    }
                }
            }
        }
        std::fs::write(dir.join(format!("{name}.txt")), log).unwrap();
        let (mut model, _) = load_assembly_outfit(&lib, &mut ModelTextures::new(&lib), lib.assembly(row).unwrap(), outfit, &HashMap::new()).unwrap();
        // CHOMP_KEEP_MATERIALS: optional material numbers (commas) to draw alone.
        if let Ok(keep) = std::env::var("CHOMP_KEEP_MATERIALS") {
            let keep: Vec<u16> = keep.split(',').filter_map(|k| k.parse().ok()).collect();
            model.parts.retain(|p| keep.contains(&p.2));
        }
        if std::env::var_os("CHOMP_CHARACTER_TEXTURES").is_some() {
            for (k, image) in model.textures.iter().enumerate() {
                if let Some(image) = image.as_ref().filter(|i| i.width >= 512) {
                    image::save_buffer(dir.join(format!("{name}_material_{k}.png")), &image.rgba, image.width, image.height, image::ColorType::Rgba8).unwrap();
                }
            }
        }
        // CHOMP_RENDERED: light them as the rendered mode does.
        let shading = if std::env::var_os("CHOMP_RENDERED").is_some() { chomp_render::Shading::Rendered } else { Default::default() };
        let id = viewer.show(Arc::new(model));
        for (k, &[yaw, pitch, zoom, px, py]) in views.iter().enumerate() {
            viewer.view(chomp_render::View { width: 1280, height: 1280, yaw, pitch, zoom, pan: [px, py], shading, ..Default::default() });
            let deadline = std::time::Instant::now() + Duration::from_secs(90);
            let frame = loop {
                if let Some(f) = viewer.take_frame().filter(|f| f.model == id && f.view.yaw == yaw && f.view.zoom == zoom && f.view.pan == [px, py] && (f.view.shading != chomp_render::Shading::Rendered || f.passes == chomp_render::STILL_PASSES)) { break f; }
                assert!(std::time::Instant::now() < deadline && viewer.error().is_none(), "{:?}", viewer.error());
                std::thread::sleep(Duration::from_millis(8));
            };
            let mut rgba = frame.bgra;
            rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            println!("{name}_{k} gpu {:?} ms, thread {:.1} ms", frame.gpu_ms, frame.ms);
            image::save_buffer(dir.join(format!("{name}_{k}.png")), &rgba, frame.width, frame.height, image::ColorType::Rgba8).unwrap();
        }
        if std::env::var_os("CHOMP_CHARACTER_GLB").is_some() {
            let all: Vec<Asset> = parts.iter().flat_map(|p| p.0.iter().map(|&l| lib.assets[l as usize].clone())).collect();
            let pieces = finest(&lib, &all, &parts.iter().map(|p| p.0.len()).collect::<Vec<_>>());
            let skeleton = character_skeleton(&lib, name, &pieces).or_else(|| crate::animation_playback::human_reference(&lib).map(|x| x.0));
            let hair = hair_guides(&lib, &character_grooms(&lib, &parts), &groom_colours(&lib, &parts));
            let (glb, missing) = encode_glb(&lib, name, &pieces, skeleton, true, &parts.iter().map(|p| p.1.clone()).collect::<Vec<_>>(), hair).unwrap();
            println!("{name}: GLB {} bytes, missing {missing:?}", glb.len());
            std::fs::write(dir.join(format!("{name}.glb")), &glb).unwrap();
        }
    }
}

/// Formats an underscore-separated token like `"police_sport"` into `"Police Sport"`.
fn title_words(s: &str) -> String {
    s.split('_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Discovers livery (`*_sign_mesh_*`) and wear/rust (`*_overlay`) mesh groups belonging to `vehicle`
/// in the vehicle's archive, preferring `_hi` drawables/fragments and deduplicating LODs.
fn discover_vehicle_overlays(
    lib: &Library,
    vehicle: &chomp_vfs::vehicles::Vehicle,
) -> (Vec<VehicleOverlayGroup>, Vec<VehicleOverlayGroup>) {
    let Some(&lod0) = vehicle.lods.first() else { return (Vec::new(), Vec::new()) };
    let Some(body_asset) = lib.assets.get(lod0 as usize) else { return (Vec::new(), Vec::new()) };
    let arch = body_asset.archive;
    let prefix = format!("{}_", vehicle.name.to_ascii_lowercase());

    // Deduplicate base name -> (is_hi, asset_id) so `_hi` always wins over base LOD.
    let mut best: HashMap<String, (bool, u32)> = HashMap::new();
    for (idx, a) in lib.assets.iter().enumerate() {
        if a.archive != arch || (!a.format.contains("fragment") && !a.format.contains("drawable")) {
            continue;
        }
        let l = a.name.to_ascii_lowercase();
        if !l.starts_with(&prefix) || l.ends_with("_mid") || l.ends_with("_lo") {
            continue;
        }
        if !l.contains("_sign_mesh_") && !l.contains("_overlay") {
            continue;
        }
        let (base, is_hi) = match l.strip_suffix("_hi") {
            Some(b) => (b.to_string(), true),
            None => (l, false),
        };
        let entry = best.entry(base).or_insert((is_hi, idx as u32));
        if is_hi && !entry.0 {
            *entry = (true, idx as u32);
        }
    }

    let mut livery_map: std::collections::BTreeMap<String, Vec<u32>> = std::collections::BTreeMap::new();
    let mut wear_map: std::collections::BTreeMap<(String, u8, String), Vec<u32>> = std::collections::BTreeMap::new();

    const PART_STOPS: &[&str] = &[
        "body", "bodyshell", "wing", "door", "bumper", "bumf", "bumr", "roof", "boot", "bonnet",
        "fender", "trunk", "side", "front", "rear", "left", "right", "tailgate", "cab", "bed", "int",
    ];

    for (base, (_, asset_id)) in best {
        if let Some(after) = base.split_once("_sign_mesh_").map(|(_, a)| a) {
            let tokens: Vec<&str> = after.split('_').collect();
            let mut group_tokens = Vec::new();
            for &tok in &tokens {
                if PART_STOPS.contains(&tok) || tok.chars().all(|c| c.is_ascii_digit()) {
                    break;
                }
                group_tokens.push(tok);
            }
            let key = if group_tokens.is_empty() {
                tokens.first().copied().unwrap_or("livery").to_string()
            } else {
                group_tokens.join("_")
            };
            livery_map.entry(key).or_default().push(asset_id);
        } else if base.contains("_overlay") {
            let tokens: Vec<&str> = base.split('_').collect();
            let style = ["rusty", "worn", "tarnished", "dirty", "mud", "scratched", "weathered"]
                .into_iter()
                .find(|s| tokens.contains(s))
                .unwrap_or("overlay");
            let (level_rank, level_name) = if tokens.contains(&"light") {
                (0u8, Some("Light"))
            } else if tokens.contains(&"medium") {
                (1u8, Some("Medium"))
            } else if tokens.contains(&"heavy") {
                (2u8, Some("Heavy"))
            } else {
                (3u8, None)
            };
            let label = match level_name {
                Some(lv) => format!("{} · {}", title_words(style), lv),
                None => title_words(style),
            };
            wear_map.entry((style.to_string(), level_rank, label)).or_default().push(asset_id);
        }
    }

    let ttdb = lib.ttdb.unopened();
    let has_real_color_tex = |asset_id: u32| -> bool {
        let Some(asset) = lib.assets.get(asset_id as usize) else { return false };
        let Ok(data) = decoded_resource(lib, asset) else { return false };
        let frag = asset.format.contains("fragment");
        let Ok(piece) = chomp_vfs::mesh::drawable_level(&data, asset.size as usize, frag, 0) else { return false };
        piece.materials.iter().any(|mat| {
            mat.base_color_slots
                .iter()
                .filter_map(|&slot| mat.textures.get(slot))
                .any(|&h| h != 0 && ttdb.find(h).is_some())
        })
    };

    let liveries = livery_map
        .into_iter()
        .filter_map(|(k, mut assets)| {
            assets.sort_unstable();
            // Skip runtime-injected decal placeholders whose base color texture does not exist in TTDB
            // (otherwise they render as blank white rectangles on the vehicle body).
            assets.first().copied().is_some_and(has_real_color_tex).then(|| VehicleOverlayGroup {
                label: title_words(&k),
                assets,
            })
        })
        .collect();
    let wears = wear_map
        .into_iter()
        .filter_map(|((_, _, label), mut assets)| {
            assets.sort_unstable();
            assets.first().copied().is_some_and(has_real_color_tex).then(|| VehicleOverlayGroup {
                label,
                assets,
            })
        })
        .collect();
    (liveries, wears)
}

/// Attaches the selected livery (`*_sign_mesh_*`) and/or wear (`*_overlay`) meshes to `m`,
/// transforming each piece by the matching vehicle skeleton bone (`door_pside_f`, `wing_lf`,
/// `bumper_r`, `bodyshell`, etc.) and returning `(bone_name, start_vert, end_vert)` ranges for GLB skinning.
fn attach_selected_vehicle_overlays(
    lib: &Library,
    name: &str,
    m: &mut chomp_vfs::mesh::Mesh,
    choice: VehicleVariantChoice,
) -> Vec<(String, usize, usize)> {
    let mut attached = Vec::new();
    if choice.livery == 0 && choice.wear == 0 {
        return attached;
    }
    let Some(vehicle) = lib.vehicles.iter().find(|v| {
        v.name == name
            || v.lods.iter().any(|&k| lib.assets.get(k as usize).is_some_and(|a| a.name.as_ref() == name))
    }) else {
        return attached;
    };
    let (liveries, wears) = discover_vehicle_overlays(lib, vehicle);
    let mut asset_ids: Vec<u32> = Vec::new();
    if let Some(g) = choice.livery.checked_sub(1).and_then(|i| liveries.get(i)) {
        asset_ids.extend_from_slice(&g.assets);
    }
    if let Some(g) = choice.wear.checked_sub(1).and_then(|i| wears.get(i)) {
        asset_ids.extend_from_slice(&g.assets);
    }
    if asset_ids.is_empty() {
        return attached;
    }

    // Load vehicle skeleton bind-pose transforms so door/wing/bumper decals sit on their bone.
    let mut bones: Vec<chomp_vfs::animation::Bone> = Vec::new();
    let mut world: Vec<glam::Mat4> = Vec::new();
    if let Some(body_asset) = vehicle.lods.first().and_then(|&k| lib.assets.get(k as usize)) {
        if let Ok(body_bytes) = decoded_resource(lib, body_asset) {
            let layout = chomp_vfs::mesh::layout(&body_bytes, body_asset.size as usize, true).unwrap_or_default();
            if let Some(skel_ptr) = layout.iter().find_map(|l| (l.skeleton != 0).then_some(l.skeleton)) {
                if let Ok(b) = chomp_vfs::animation::skeleton_at(&body_bytes, (skel_ptr & 0x0fff_ffff) as usize) {
                    world = vec![glam::Mat4::IDENTITY; b.len()];
                    for (i, bone) in b.iter().enumerate() {
                        let local = glam::Mat4::from_scale_rotation_translation(
                            glam::Vec3::from(bone.scale),
                            glam::Quat::from_array(bone.rotation).normalize(),
                            glam::Vec3::from(bone.translation),
                        );
                        world[i] = match bone.parent {
                            Some(p) if (p as usize) < i => world[p as usize] * local,
                            _ => local,
                        };
                    }
                    bones = b;
                }
            }
        }
    }

    let bone_for_piece = |piece_name: &str| -> (glam::Mat4, String) {
        let lower = format!("_{}_", piece_name.to_ascii_lowercase());
        let mut best: Option<(usize, usize)> = None;
        for (i, b) in bones.iter().enumerate() {
            let bn = b.name.to_ascii_lowercase();
            if bn.len() < 3 || bn == "chassis" || bn == "bodyshell" {
                continue;
            }
            if lower.contains(&format!("_{bn}_")) {
                if best.is_none_or(|(len, _)| bn.len() > len) {
                    best = Some((bn.len(), i));
                }
            }
        }
        if let Some((_, bi)) = best {
            return (world[bi], bones[bi].name.clone());
        }
        let root_name = bones.first().map(|b| b.name.clone()).unwrap_or_else(|| "chassis".to_string());
        (glam::Mat4::IDENTITY, root_name)
    };

    for asset_id in asset_ids {
        let Some(asset) = lib.assets.get(asset_id as usize) else { continue };
        let Ok(data) = decoded_resource(lib, asset) else { continue };
        let frag = asset.format.contains("fragment");
        let Ok(piece) = chomp_vfs::mesh::drawable_level(&data, asset.size as usize, frag, 0) else { continue };
        if piece.positions.is_empty() || piece.indices.is_empty() {
            continue;
        }
        let (xform, bone_name) = bone_for_piece(&asset.name);
        let start = append_piece(m, &piece, xform, |p| p, [255; 4]);
        attached.push((bone_name, start, m.positions.len()));
    }
    attached
}

/// The looks, wheels and overlays a vehicle body can be shown with.
fn build_vehicle_variants(
    lib: &Library,
    name: &str,
    m: &chomp_vfs::mesh::Mesh,
    choice: VehicleVariantChoice,
) -> Option<VehicleVariants> {
    use rayon::prelude::*;
    let vehicle = lib.vehicles.iter().find(|v| {
        v.name == name
            || v.lods.iter().any(|&k| lib.assets.get(k as usize).is_some_and(|a| a.name.as_ref() == name))
    })?;
    let body_asset = *vehicle.lods.first()?;
    let looks = lib.vehicle_looks();
    let hash = chomp_vfs::rpf9::joaat(&vehicle.name);
    // How much of the body each part number covers, the largest first.
    let mut area: HashMap<u16, f32> = HashMap::new();
    for part in m.parts.iter().filter(|p| m.materials.get(p.shader as usize).is_some_and(|m| m.is_vehicle_paint())) {
        for t in m.indices[part.start as usize..(part.start + part.count) as usize].chunks_exact(3) {
            let Some(&slot) = m.vehicle_slots.get(t[0] as usize) else { continue };
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| glam::Vec3::from(m.positions[i as usize]));
            *area.entry(slot).or_default() += (b - a).cross(c - a).length();
        }
    }
    let mut area: Vec<(u16, f32)> = area.into_iter().collect();
    area.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut paints: Vec<VehiclePaintOption> = Vec::new();
    let mut seen = Vec::new();
    let all: Vec<_> = (0..looks.count(hash)).into_par_iter().map(|n| Some((looks.look(hash, n)?, looks.fitted(hash, n)))).collect();
    for (look, l) in all.into_iter().enumerate() {
        let Some((l, fitted)) = l else { continue };
        // Looks may differ only in what the model does not show (extras).
        let worn: Vec<_> = area.iter().map(|&(slot, _)| l.surface(slot).cloned()).collect();
        let shown = (worn, l.glass, l.signs.clone(), fitted);
        if shown.0.iter().all(Option::is_none) || seen.contains(&shown) {
            continue;
        }
        seen.push(shown);
        // The two colours that cover the most.
        let mut covers: Vec<([u8; 3], f32)> = Vec::new();
        for &(slot, n) in &area {
            let Some(chomp_vfs::vehicle_looks::Surface { paint: chomp_vfs::vehicle_looks::Paint::Colour(rgb), .. }) = l.surface(slot) else { continue };
            match covers.iter_mut().find(|c| c.0.iter().zip(rgb).map(|(&a, &b)| a.abs_diff(b) as u32).sum::<u32>() < 42) {
                Some(c) => c.1 += n,
                None => covers.push((*rgb, n)),
            }
        }
        covers.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut swatches: Vec<[u8; 3]> = covers.iter().take(2).map(|c| c.0).collect();
        if swatches.is_empty() {
            swatches.push([128, 130, 136]);
        }
        paints.push(VehiclePaintOption { look, label: trf("Look {}", &[&(paints.len() + 1).to_string()]), swatches });
    }
    let has_wheels = !vehicle.wheel_specs.is_empty();
    let (liveries, wears) = discover_vehicle_overlays(lib, vehicle);
    if paints.is_empty() && !has_wheels && liveries.is_empty() && wears.is_empty() {
        return None;
    }
    let paint_idx = paints
        .iter()
        .position(|p| Some(p.look) == choice.paint)
        .unwrap_or(0);
    let livery_idx = choice.livery.min(liveries.len());
    let wear_idx = choice.wear.min(wears.len());
    Some(VehicleVariants {
        body_asset,
        paints,
        paint_idx,
        has_wheels,
        wheel_idx: choice.wheel_style.min(WHEEL_STYLES.len() - 1),
        liveries,
        livery_idx,
        wears,
        wear_idx,
        busy: false,
    })
}

/// Dresses a vehicle in one of its looks, its first unless `paint` names
/// another. `name` is the model's: the vehicle is the one with that name or
/// level of detail. Called once its wheels are on: the look covers them too.
/// Returns what [`chomp_vfs::mesh::Mesh::wear`] does.
fn dress_vehicle(lib: &Library, name: &str, m: &mut chomp_vfs::mesh::Mesh, paint: Option<usize>) -> Vec<u32> {
    if m.vehicle_slots.iter().all(|&s| s == chomp_vfs::mesh::NO_VEHICLE_SLOT) {
        return Vec::new();
    }
    let vehicle = lib.vehicles.iter().find(|v| v.name == name || v.lods.iter().any(|&k| lib.assets.get(k as usize).is_some_and(|a| a.name.as_ref() == name)));
    let hash = chomp_vfs::rpf9::joaat(vehicle.map_or(name, |v| v.name.as_str()));
    let looks = lib.vehicle_looks();
    let look = looks.look(hash, paint.unwrap_or(0)).or_else(|| {
        let catalog = vehicle?.catalog;
        let beside: Vec<u32> = lib.vehicles.iter().filter(|v| v.catalog == catalog).map(|v| chomp_vfs::rpf9::joaat(&v.name)).collect();
        looks.class_look(hash, &beside)
    });
    look.map_or_else(Vec::new, |look| m.wear(&look))
}

/// Adds `piece` to `m`, each position moved by `shape` and then placed `at`.
/// Returns the first vertex added.
fn append_piece(m: &mut chomp_vfs::mesh::Mesh, piece: &chomp_vfs::mesh::Mesh, at: glam::Mat4, shape: impl Fn(glam::Vec3) -> glam::Vec3, tint: [u8; 4]) -> usize {
    use chomp_vfs::mesh::NO_VEHICLE_SLOT;
    fn join<T: Copy>(to: &mut Vec<T>, of: &[T], start: usize, end: usize, none: T) {
        if !(to.is_empty() && of.is_empty()) {
            to.resize(start, none);
            to.extend(of);
            to.resize(end, none);
        }
    }
    let start = m.positions.len();
    let end = start + piece.positions.len();
    let materials = m.materials.len() as u16;
    let turn = glam::Mat3::from_mat4(at).inverse().transpose();
    m.positions.extend(piece.positions.iter().map(|&p| at.transform_point3(shape(p.into())).to_array()));
    m.normals.resize(start, [0., 0., 1.]);
    m.normals.extend((0..piece.positions.len()).map(|i| (turn * glam::Vec3::from(piece.normals.get(i).copied().unwrap_or([0., 0., 1.]))).normalize_or_zero().to_array()));
    join(&mut m.uvs, &piece.uvs, start, end, [0.; 2]);
    for (set, of) in m.uv_sets.iter_mut().zip(&piece.uv_sets) {
        join(set, of, start, end, [0.; 2]);
    }
    m.world_tints.resize(start, [255; 4]);
    m.world_tints.resize(end, tint);
    join(&mut m.vehicle_slots, &piece.vehicle_slots, start, end, NO_VEHICLE_SLOT);
    join(&mut m.sign_areas, &piece.sign_areas, start, end, NO_VEHICLE_SLOT);
    join(&mut m.glass_at, &piece.glass_at, start, end, [0; 3]);
    if !m.joints.is_empty() {
        m.joints.resize(end, [0; 8]);
    }
    if !m.weights.is_empty() {
        m.weights.resize(end, [255, 0, 0, 0, 0, 0, 0, 0]);
    }
    if !m.regions.is_empty() {
        m.regions.resize(end, [0; 2]);
    }
    let first = m.indices.len() as u32;
    m.indices.extend(piece.indices.iter().map(|&i| i + start as u32));
    if at.determinant() < 0. {
        for t in m.indices[first as usize..].chunks_exact_mut(3) {
            t.swap(1, 2);
        }
    }
    m.materials.extend(piece.materials.iter().cloned());
    m.parts.extend(piece.parts.iter().map(|p| chomp_vfs::mesh::Part { start: p.start + first, shader: p.shader + materials, bones: 0, count: p.count }));
    start
}

/// Every bone's place in the vehicle or part a skeleton is of.
fn bind_pose(bones: &[chomp_vfs::animation::Bone]) -> Vec<glam::Mat4> {
    let mut world: Vec<glam::Mat4> = Vec::with_capacity(bones.len());
    for b in bones {
        let local = glam::Mat4::from_scale_rotation_translation(b.scale.into(), glam::Quat::from_array(b.rotation).normalize(), b.translation.into());
        world.push(b.parent.and_then(|p| world.get(p)).map_or(local, |p| *p * local));
    }
    world
}

/// A model with its skeleton, and the bone each vertex follows.
fn boned_model(lib: &Library, asset: &Asset) -> Option<(chomp_vfs::mesh::Mesh, Vec<chomp_vfs::animation::Bone>, Vec<u16>)> {
    let data = decoded_resource(lib, asset).ok()?;
    let fragment = asset.format.contains("fragment");
    let mesh = chomp_vfs::mesh::drawable_level(&data, asset.size as usize, fragment, 0).ok()?;
    let layouts = chomp_vfs::mesh::layout(&data, asset.size as usize, fragment).unwrap_or_default();
    let bones = layouts.iter().find_map(|l| (l.skeleton != 0).then_some(l.skeleton)).and_then(|s| chomp_vfs::animation::skeleton_at(&data, (s & 0x0fff_ffff) as usize).ok()).unwrap_or_default();
    let of = if fragment { chomp_vfs::mesh::vertex_bones(&data, &layouts, &mesh) } else { Vec::new() };
    Some((mesh, bones, of))
}

/// Puts on a vehicle the models its look is made of: its wheels and brakes,
/// and the parts that come in several kinds (a pickup's bed, bumpers,
/// roofs). Returns the vertices each added and the body's bone they follow,
/// and whether the wheels are among them: not when the look has none, or the
/// choice names others.
fn fit_vehicle_models(lib: &Library, name: &str, m: &mut chomp_vfs::mesh::Mesh, choice: VehicleVariantChoice) -> (Vec<(String, usize, usize)>, bool) {
    use rayon::prelude::*;
    let none = (Vec::new(), false);
    let named = |k: u32| lib.assets.get(k as usize).is_some_and(|a| a.name.as_ref() == name);
    let Some(vehicle) = lib.vehicles.iter().find(|v| v.name == name || v.lods.iter().any(|&k| named(k))) else { return none };
    let own: Vec<u64> = vehicle.lods.iter().filter_map(|&k| lib.assets.get(k as usize)?.hash64).collect();
    let mut fitted = lib.vehicle_looks().fitted(chomp_vfs::rpf9::joaat(&vehicle.name), choice.paint.unwrap_or(0));
    fitted.retain(|f| !own.contains(&f.model));
    if fitted.is_empty() {
        return none;
    }
    let wheels: HashSet<u32> = vehicle.wheel_specs.iter().map(|w| w.bone).collect();
    let is_wheel = |f: &chomp_vfs::vehicle_looks::Fitted| f.at.iter().any(|s| wheels.contains(&s.bone));
    let own_wheels = choice.wheel_style == 0 && fitted.iter().any(is_wheel);
    if choice.wheel_style != 0 {
        fitted.retain(|f| !is_wheel(f));
    }
    let Some(body) = vehicle.lods.iter().find(|&&k| named(k)).or(vehicle.lods.first()).and_then(|&k| lib.assets.get(k as usize)) else { return none };
    // Found before the reading is shared out: the first search shares its own.
    let found: HashMap<u64, u32> = fitted.iter().filter_map(|f| Some((f.model, lib.vehicle_model(f.model)?))).collect();
    let (read, models) = rayon::join(
        || boned_model(lib, body),
        || found.par_iter().filter_map(|(&h, &k)| Some((h, boned_model(lib, lib.assets.get(k as usize)?)?))).collect::<HashMap<_, _>>(),
    );
    let Some((shape, bones, follows)) = read.filter(|r| !r.1.is_empty()) else { return none };
    // What other models stand in for goes.
    let replaced: HashSet<u32> = fitted.iter().filter(|f| models.contains_key(&f.model)).flat_map(|f| f.replaces.iter().copied()).collect();
    if !replaced.is_empty() && shape.positions.len() == m.positions.len() {
        let mut gone: Vec<bool> = Vec::with_capacity(bones.len());
        for b in &bones {
            gone.push(replaced.contains(&chomp_vfs::rpf9::joaat(&b.name)) || b.parent.and_then(|p| gone.get(p)).is_some_and(|&g| g));
        }
        for part in &mut m.parts {
            let range = part.start as usize..(part.start + part.count) as usize;
            let kept: Vec<u32> = m.indices[range.clone()].chunks_exact(3).filter(|t| !t.iter().all(|&v| follows.get(v as usize).is_some_and(|&b| gone.get(b as usize).is_some_and(|&g| g)))).flatten().copied().collect();
            m.indices[range.start..range.start + kept.len()].copy_from_slice(&kept);
            part.count = kept.len() as u32;
        }
    }
    // Where each bone is, and the body's bone that carries it.
    let world = bind_pose(&bones);
    let mut seats: HashMap<u32, (glam::Mat4, usize)> = HashMap::new();
    for (k, b) in bones.iter().enumerate() {
        seats.entry(chomp_vfs::rpf9::joaat(&b.name)).or_insert((world[k], k));
    }
    let hubs: Vec<(glam::Vec3, chomp_vfs::vehicles::WheelSpec)> = vehicle.wheel_specs.iter().filter_map(|w| Some((seats.get(&w.bone)?.0.w_axis.truncate(), *w))).collect();
    let mut attached = Vec::new();
    // A part may sit on another: those whose bone is there yet go first.
    let mut left: Vec<_> = fitted.iter().filter_map(|f| Some((f, models.get(&f.model)?))).collect();
    while !left.is_empty() {
        let waiting = left.len();
        left.retain(|(f, (piece, own, _))| {
            let mut placed = false;
            for seat in &f.at {
                let (at, carrier) = match seats.get(&seat.bone) {
                    Some(s) => *s,
                    None if seat.bone == 0 => (glam::Mat4::IDENTITY, 0),
                    None => continue,
                };
                placed = true;
                if piece.positions.is_empty() || piece.indices.is_empty() {
                    continue;
                }
                let side = if seat.turned {
                    glam::Mat4::from_rotation_z(std::f32::consts::PI)
                } else if seat.mirrored {
                    glam::Mat4::from_scale(glam::Vec3::new(-1., 1., 1.))
                } else {
                    glam::Mat4::IDENTITY
                };
                let hub = at.w_axis.truncate();
                let wheel = hubs.iter().min_by(|a, b| a.0.distance(hub).total_cmp(&b.0.distance(hub))).filter(|_| f.placed);
                let start = match wheel {
                    Some((_, spec)) if wheels.contains(&seat.bone) => {
                        // The rim is as big as the vehicle says, and the
                        // tyre goes from it to the tyre's own size.
                        let reach = |p: &[f32; 3]| p[1].hypot(p[2]);
                        let (inner, outer) = piece.positions.iter().map(reach).fold((f32::MAX, 0f32), |(a, b), r| (a.min(r), b.max(r)));
                        let tyre = inner > 0.4 && outer > 0.5;
                        let sized = |p: glam::Vec3| {
                            let r = p.y.hypot(p.z);
                            let to = if tyre && r > 0.5 { spec.rim_radius + (r - 0.5) / (outer - 0.5) * (spec.radius - spec.rim_radius) } else { r * 2. * spec.rim_radius };
                            let k = if r > 0. { to / r } else { 0. };
                            glam::Vec3::new(p.x * 2. * if tyre { spec.width } else { spec.rim_width }, p.y * k, p.z * k)
                        };
                        append_piece(m, piece, at * side, sized, [255; 4])
                    }
                    Some((_, spec)) => {
                        let Some(radius) = spec.brake_radius else { continue };
                        append_piece(m, piece, at * side * glam::Mat4::from_scale(glam::Vec3::splat(2. * radius)), |p| p, [255; 4])
                    }
                    None => append_piece(m, piece, at * side, |p| p, [255; 4]),
                };
                attached.push((bones[carrier].name.clone(), start, m.positions.len()));
                if !f.placed {
                    for (b, w) in own.iter().zip(bind_pose(own)) {
                        seats.entry(chomp_vfs::rpf9::joaat(&b.name)).or_insert((at * w, carrier));
                    }
                }
            }
            !placed
        });
        if left.len() == waiting {
            break;
        }
    }
    (attached, own_wheels)
}

/// Puts on a vehicle its look's models ([`fit_vehicle_models`]). Where they
/// name no wheels, or the user chose others, attaches rim + tyre wheel meshes to a vehicle body's skeleton wheel bones
/// (`wheel_lf`, `wheel_rf`, `wheel_lr`, `wheel_rr`, etc.) using the native per-wheel
/// width, tyre radius and rim radius from the vehicle catalog PSO.
/// Returns `(bone_name, start_vertex, end_vertex)` ranges for every attached wheel piece
/// so GLB export can skin each wheel to its native wheel bone.
fn attach_vehicle_wheels_with(lib: &Library, name: &str, m: &mut chomp_vfs::mesh::Mesh, choice: VehicleVariantChoice) -> Vec<(String, usize, usize)> {
    let wheel_style = choice.wheel_style;
    let (mut attached, own_wheels) = fit_vehicle_models(lib, name, m, choice);
    if own_wheels {
        return attached;
    }
    let style_override = WHEEL_STYLES.get(wheel_style).and_then(|(_, tags)| *tags);
    if matches!(style_override, Some(None)) {
        return attached;
    }
    let Some(vehicle) = lib.vehicles.iter().find(|v| {
        v.name == name
            || v.lods.iter().any(|&k| lib.assets.get(k as usize).is_some_and(|a| a.name.as_ref() == name))
    }) else {
        return attached;
    };
    if vehicle.wheel_specs.is_empty() || vehicle.lods.is_empty() {
        return attached;
    }
    let Some(body_asset) = lib.assets.get(vehicle.lods[0] as usize) else { return attached };
    // Pick a rim and tyre drawable from the game's wheel catalog assets (preferring _hi and matching category + width).
    let (rim_tag, tyre_tag) = if let Some(Some(explicit)) = style_override {
        explicit
    } else {
        let cat_hint = lib
            .assets
            .get(vehicle.catalog as usize)
            .map(|a| a.name.to_ascii_lowercase())
            .unwrap_or_default();
        let vname = vehicle.name.to_ascii_lowercase();
        let avg_width = vehicle.wheel_specs.iter().map(|w| w.width).sum::<f32>()
            / vehicle.wheel_specs.len().max(1) as f32;
        if vname.contains("wheelchair") {
            ("wheelchair", "bicycle_road")
        } else if vname.contains("bmx") {
            ("bicycle", "bicycle_bmx")
        } else if avg_width <= 0.075 {
            ("bicycle", "bicycle_road")
        } else if cat_hint.contains("bicycle") || cat_hint.contains("scooter") || cat_hint.contains("mobility") {
            ("scooter", "motorbike")
        } else if cat_hint.contains("flyer") || cat_hint.contains("plane") || cat_hint.contains("heli") {
            ("steel", "aircraft")
        } else if cat_hint.contains("motorbike") {
            ("motorbike_street", "motorbike")
        } else if cat_hint.contains("quad") || cat_hint.contains("atv") {
            ("quad", "quad")
        } else if cat_hint.contains("train") {
            ("train", "train")
        } else if cat_hint.contains("suv") {
            ("suv", "car")
        } else if cat_hint.contains("sport") || cat_hint.contains("super") || cat_hint.contains("hyper") {
            ("highend", "lowpro")
        } else if cat_hint.contains("muscle") {
            ("muscle", "muscle")
        } else if cat_hint.contains("off-road") || cat_hint.contains("pickup") {
            ("offroad", "offroad")
        } else if cat_hint.contains("truck") || cat_hint.contains("industrial") || cat_hint.contains("commercial") || cat_hint.contains("utility") {
            ("industrial", "truck")
        } else {
            ("street", "car")
        }
    };

    let pick_wheel_part = |prefix: &str, tag: &str| -> Option<chomp_vfs::mesh::Mesh> {
        let mut best: Option<(u8, usize)> = None;
        for (idx, a) in lib.assets.iter().enumerate() {
            if !a.format.contains("drawable") {
                continue;
            }
            if !a.name.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix)) {
                continue;
            }
            let l = a.name.to_ascii_lowercase();
            let score = u8::from(l.ends_with("_hi")) * 4
                + u8::from(l.contains(tag)) * 2
                + u8::from(!l.ends_with("_mid") && !l.ends_with("_lo"));
            if best.is_none_or(|(bs, _)| score > bs) {
                best = Some((score, idx));
                if score == 7 {
                    break;
                }
            }
        }
        let (_, idx) = best?;
        let asset = &lib.assets[idx];
        let data = decoded_resource(lib, asset).ok()?;
        chomp_vfs::mesh::drawable(&data, asset.size as usize).ok()
    };

    let read_body = || decoded_resource(lib, body_asset).ok();
    let read_wheel = || {
        rayon::join(
            || pick_wheel_part("rim_", rim_tag),
            || (tyre_tag != "train").then(|| pick_wheel_part("tyre_", tyre_tag)).flatten(),
        )
    };
    let (body_bytes, (rim, tyre)) = rayon::join(read_body, read_wheel);
    let Some(body_bytes) = body_bytes else { return attached };
    let layout = chomp_vfs::mesh::layout(&body_bytes, body_asset.size as usize, true).unwrap_or_default();
    let Some(skel_ptr) = layout.iter().find_map(|l| (l.skeleton != 0).then_some(l.skeleton)) else { return attached };
    let Ok(bones) = chomp_vfs::animation::skeleton_at(&body_bytes, (skel_ptr & 0x0fff_ffff) as usize) else { return attached };

    // Accumulate bind-pose world matrices for every bone.
    let mut world = vec![glam::Mat4::IDENTITY; bones.len()];
    for (i, b) in bones.iter().enumerate() {
        let local = glam::Mat4::from_scale_rotation_translation(
            glam::Vec3::from(b.scale),
            glam::Quat::from_array(b.rotation).normalize(),
            glam::Vec3::from(b.translation),
        );
        world[i] = match b.parent {
            Some(p) if (p as usize) < i => world[p as usize] * local,
            _ => local,
        };
    }

    if rim.is_none() && tyre.is_none() {
        return attached;
    }

    let bounds_half = |mesh: &chomp_vfs::mesh::Mesh| -> (f32, f32) {
        let (mut hx, mut hyz) = (0.0f32, 0.0f32);
        for p in &mesh.positions {
            hx = hx.max(p[0].abs());
            hyz = hyz.max(p[1].abs()).max(p[2].abs());
        }
        (hx.max(0.005), hyz.max(0.005))
    };

    let mut append_piece = |piece: &chomp_vfs::mesh::Mesh, pos: glam::Vec3, right_side: bool, scale_x: f32, scale_yz: f32, tint: [u8; 4], bone_name: &str| {
        let turn = if right_side { glam::Quat::from_rotation_z(std::f32::consts::PI) } else { glam::Quat::IDENTITY };
        let at = glam::Mat4::from_rotation_translation(turn, pos) * glam::Mat4::from_scale(glam::Vec3::new(scale_x, scale_yz, scale_yz));
        let start = append_piece(m, piece, at, |p| p, tint);
        attached.push((bone_name.to_string(), start, m.positions.len()));
    };

    let rim_half = rim.as_ref().map(&bounds_half);
    let tyre_half = tyre.as_ref().map(&bounds_half);

    for spec in &vehicle.wheel_specs {
        let Some(bi) = bones.iter().position(|b| chomp_vfs::rpf9::joaat(&b.name) == spec.bone) else {
            continue;
        };
        let pos = world[bi].w_axis.truncate();
        let right_side = pos.x > 0.0;
        let bname = bones[bi].name.as_str();
        if let (Some(t), Some((hx, hyz))) = (&tyre, tyre_half) {
            append_piece(t, pos, right_side, (spec.width * 0.5) / hx, spec.radius / hyz, [26, 28, 32, 255], bname);
        }
        if let (Some(r), Some((hx, hyz))) = (&rim, rim_half) {
            append_piece(r, pos, right_side, (spec.width * 0.48) / hx, spec.rim_radius / hyz, [95, 100, 108, 255], bname);
        }
    }
    attached
}

/// What the textures of the model on screen were made from, so that another
/// of its looks does not read and decode it all again.
pub(crate) struct ModelTextures {
    side: u32,
    /// The pictures a mod had in their place.
    pictures: HashMap<u64, std::path::PathBuf>,
    ttdb: chomp_vfs::ttdb::Database,
    decoded: HashMap<u64, Option<Arc<chomp_render::Image>>>,
    /// The smaller normal, gloss and mask pictures ([`preview_maps`]).
    maps: HashMap<u64, Option<Arc<chomp_render::Image>>>,
    /// Pictures made from those read (tinted, tattooed), by what they were
    /// made from.
    made: HashMap<u64, Option<Arc<chomp_render::Image>>>,
    /// Pictures changed as a whole ([`remade`]).
    remade: Remade,
    /// Fabric weaves and region maps (whole), and the atlases of the weaves.
    weaves: Weaves,
    fabrics: HashMap<Vec<u64>, Option<Arc<chomp_render::DetailAtlas>>>,
    /// What stands in for a part's missing skin, by its texture and the part.
    donors: HashMap<(u64, u64), Option<chomp_vfs::palettes::SkinMatch>>,
}

/// Pictures changed as a whole, by where the first was in memory and what
/// was done to it. Each keeps the first, so no other takes its place there.
type Remade = HashMap<(usize, Option<([u8; 3], [u8; 3])>), [Arc<chomp_render::Image>; 2]>;

/// What a picture is made from, as a number to keep it by.
fn made_from(parts: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::hash::DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

impl ModelTextures {
    fn new(lib: &Library) -> Self {
        Self {
            side: model_texture_side(settings::fidelity("model_fidelity")),
            pictures: lib.mod_pictures.lock().unwrap().clone(),
            ttdb: lib.ttdb.unopened(),
            decoded: HashMap::new(),
            maps: HashMap::new(),
            made: HashMap::new(),
            remade: HashMap::new(),
            weaves: HashMap::new(),
            fabrics: HashMap::new(),
            donors: HashMap::new(),
        }
    }

    /// Those of the model on screen, where they still hold.
    fn take(lib: &Library) -> Self {
        let kept = lib.model_textures.lock().unwrap().take();
        kept.filter(|k| k.side == model_texture_side(settings::fidelity("model_fidelity")) && k.pictures == *lib.mod_pictures.lock().unwrap())
            .unwrap_or_else(|| Self::new(lib))
    }

    /// Leaves them for the next look.
    fn keep(mut self, lib: &Library) {
        self.bound();
        *lib.model_textures.lock().unwrap() = Some(self);
    }

    /// Reads the colour pictures `materials` will ask for, all at once.
    fn read_ahead(&mut self, lib: &Library, materials: &[chomp_vfs::mesh::Material]) {
        use rayon::prelude::*;
        let mut wanted: Vec<u64> = Vec::new();
        for m in materials.iter().filter(|m| m.surface.is_none() && m.sign.is_none() && !m.is_vehicle_paint()) {
            let mask = m.slot_paint.as_ref().map(|p| p.mask);
            let chosen = mask.filter(|_| m.slot_paint.as_ref().is_some_and(|p| p.chosen));
            let own = || m.base_color_slots.iter().filter_map(|&slot| m.textures.get(slot)).copied()
                .find(|&h| h != 0 && self.ttdb.find(h).is_some_and(|(s, i)| is_srgb(s.texture(i).format)));
            wanted.extend(chosen.or_else(own).or(mask));
            wanted.extend(m.decoration_atlases.iter().map(|d| d.texture));
        }
        wanted.sort_unstable();
        wanted.dedup();
        wanted.retain(|h| !self.decoded.contains_key(h));
        let (ttdb, side) = (&self.ttdb, self.side);
        let read: Vec<_> = wanted.par_iter().filter_map(|&h| {
            let (store, i) = ttdb.find(h).filter(|(s, i)| s.readable(*i))?;
            Some((h, read_color_image(lib, h, store, i, side)))
        }).collect();
        self.decoded.extend(read);
    }

    /// Past a limit, only what the model itself holds stays.
    fn bound(&mut self) {
        const LIMIT: usize = 512 << 20;
        let held = |images: &HashMap<u64, Option<Arc<chomp_render::Image>>>| images.values().flatten().map(|i| i.rgba.len()).sum::<usize>();
        let remade = self.remade.values().map(|[_, i]| i.rgba.len()).sum::<usize>();
        if held(&self.decoded) + held(&self.maps) + held(&self.made) + remade > LIMIT {
            self.remade.retain(|_, [_, i]| Arc::strong_count(i) > 1);
            for images in [&mut self.decoded, &mut self.maps, &mut self.made] {
                images.retain(|_, i| i.as_ref().is_some_and(|i| Arc::strong_count(i) > 1));
            }
            self.weaves.retain(|_, w| w.as_ref().is_some_and(|w| Arc::strong_count(w) > 1));
            self.fabrics.retain(|_, f| f.as_ref().is_some_and(|f| Arc::strong_count(f) > 1));
        }
    }
}

/// A mesh as the viewer draws it, and the textures it uses.
fn render_model_with_variant(lib: &Library, m: chomp_vfs::mesh::Mesh, asset_name: Option<&str>, choice: VehicleVariantChoice) -> (chomp_render::Model, Vec<ModelTex>) {
    let mut textures = if choice.keep_textures { ModelTextures::take(lib) } else { ModelTextures::new(lib) };
    let made = render_model_from(lib, m, asset_name, choice, &mut textures);
    if choice.keep_textures {
        textures.keep(lib);
    }
    made
}

fn render_model_from(lib: &Library, mut m: chomp_vfs::mesh::Mesh, asset_name: Option<&str>, choice: VehicleVariantChoice, kept: &mut ModelTextures) -> (chomp_render::Model, Vec<ModelTex>) {
    use rayon::prelude::*;
    if let Some(name) = asset_name {
        attach_vehicle_wheels_with(lib, name, &mut m, choice);
        attach_selected_vehicle_overlays(lib, name, &mut m, choice);
        dress_vehicle(lib, name, &mut m, choice.paint);
    }
    // Helper geometry is never seen.
    m.parts.retain(|p| !m.materials.get(p.shader as usize).is_some_and(|mat| mat.is_unseen()));
    let fidelity = settings::fidelity("model_fidelity");
    kept.read_ahead(lib, &m.materials);
    let side = kept.side;
    let ModelTextures { ttdb, decoded, maps, made, .. } = kept;
    let ttdb = &*ttdb;
    clear_glass(lib, ttdb, &mut m);
    let billboard: HashMap<_, _> = asset_name.into_iter().flat_map(|name| {
        m.materials.iter().enumerate().filter_map(move |(slot, material)| {
            material.billboard_art(name).map(|(hash, uv)| (slot, (hash, uv)))
        })
    }).filter_map(|(slot, (hash, uv))| {
        let (store, index) = ttdb.find(hash)?;
        let picture = model_color_image(lib, hash, store, index, decoded, side)?;
        Some((slot, (picture, uv)))
    }).collect();
    for part in &m.parts {
        let Some((_, uv)) = billboard.get(&(part.shader as usize)) else { continue };
        let indices = &m.indices[part.start as usize..(part.start + part.count) as usize];
        for &index in indices {
            if let (Some(target), Some(&source)) =
                (m.uvs.get_mut(index as usize), m.uv_sets[*uv].get(index as usize))
            {
                *target = source;
            }
        }
    }
    // A liveried part is drawn by its livery's coordinates.
    for part in &m.parts {
        let Some(pattern) = m.materials.get(part.shader as usize).and_then(|mat| mat.surface.as_ref()?.pattern.as_ref()) else { continue };
        for &index in &m.indices[part.start as usize..(part.start + part.count) as usize] {
            if let (Some(target), Some(source)) = (m.uvs.get_mut(index as usize), m.uv_sets[pattern.uv_set()].get(index as usize)) {
                *target = source.map(|c| c * pattern.tiling());
            }
        }
    }
    // A material without a colour texture takes its tint, as a plain picture.
    // Vehicle paint no look covers has only its vertices' colour, so it takes a
    // 1x1 white albedo to keep PBR/normal maps active.
    let white_1x1 = Arc::new(chomp_render::Image {
        width: 1,
        height: 1,
        rgba: vec![255, 255, 255, 255],
    });
    // Those tinted or tattooed are made side by side, from what was read.
    let mut to_make: HashMap<u64, &chomp_vfs::mesh::Material> = m.materials.iter().enumerate()
        .filter(|(slot, _)| !billboard.contains_key(slot))
        .filter_map(|(_, mat)| Some((made_colour(mat)?, mat))).collect();
    to_make.retain(|key, _| !made.contains_key(key));
    let read = &*decoded;
    let new: Vec<_> = to_make.into_par_iter().map(|(key, mat)| (key, preview_color_texture(lib, ttdb, mat, &mut read.clone(), side))).collect();
    made.extend(new);
    let textures: Vec<Option<Arc<chomp_render::Image>>> = m
        .materials
        .iter()
        .enumerate()
        .map(|(slot, mat)| {
            billboard.get(&slot).map(|(picture, _)| picture.clone())
                .or_else(|| match made_colour(mat) {
                    Some(key) => made.get(&key).cloned().flatten(),
                    None => preview_color_texture(lib, ttdb, mat, decoded, side),
                })
                .or_else(|| mat.tint.map(|[r, g, b]| Arc::new(chomp_render::Image {
                    width: 1,
                    height: 1,
                    rgba: vec![r, g, b, 255],
                })))
                .or_else(|| mat.is_vehicle_paint().then(|| white_1x1.clone()))
        })
        .collect();
    let mut used: Vec<ModelTex> = Vec::new();
    for &h in m.materials.iter().flat_map(|mat| mat.textures.iter()) {
        if h == 0 || used.iter().any(|t| t.hash == h) {
            continue;
        }
        let Some((store, i)) = ttdb.find(h) else { continue };
        let t = store.texture(i);
        let format = chomp_vfs::texture::Codec::of(t.format).map_or("?", |c| c.name());
        used.push(ModelTex { hash: h, materials: m.materials.iter().enumerate().filter_map(|(slot, material)| material.textures.contains(&h).then_some(slot as u16)).collect(), width: t.width, height: t.height, format, color: is_srgb(t.format), readable: store.readable(i) });
    }
    // Color textures first, the biggest first.
    used.sort_by_key(|t| (!t.color, std::cmp::Reverse(t.width as u64 * t.height as u64)));
    let (mut normal_maps, mut pbr_maps) = if fidelity == settings::Fidelity::High
        || std::env::var_os("CHOMP_EXPERIMENTAL_MODEL_NORMALS").is_some()
    {
        (preview_maps(ttdb, maps, &m.materials, &[0x1e77_bf4c, 0xd7c3_8241, 0x84c6_9350], true), preview_maps(ttdb, maps, &m.materials, &[0xc6f4_6e79, 0x4d56_d7fe], false))
    } else {
        (Vec::new(), Vec::new())
    };
    // Detail needs the bump map, so it comes with it; glass/translucent flags always apply.
    let mut details: Vec<Option<chomp_render::MaterialDetail>> = if normal_maps.is_empty() {
        m.materials
            .iter()
            .map(|mat| {
                (mat.render_bucket & 2 != 0).then(|| chomp_render::MaterialDetail {
                    translucent: true,
                    ..Default::default()
                })
            })
            .collect()
    } else {
        game_data::ensure_detail_atlas(lib);
        let masks = preview_maps(ttdb, maps, &m.materials, &[0x739e_3d0d], false);
        let emissives = preview_maps(ttdb, maps, &m.materials, &[0x8e0d_63ee], false);
        m.materials.iter().zip(masks).zip(emissives).map(|((material, mask), em_img)| {
            let to_wtex = |image: Arc<chomp_render::Image>| {
                Arc::new(chomp_render::WorldTexture::from_image(chomp_render::Image {
                    width: image.width,
                    height: image.height,
                    rgba: image.rgba.clone(),
                }))
            };
            let mask = mask.map(&to_wtex);
            let emissive = material.emissive().zip(em_img.map(&to_wtex));
            let translucent = material.render_bucket & 2 != 0;
            if let Some(d) = material.detail() {
                let mut md = game_data::material_detail(&d, mask, None, emissive);
                md.translucent = translucent;
                Some(md)
            } else if emissive.is_some() || translucent {
                Some(chomp_render::MaterialDetail {
                    emissive: emissive.map(|(em, tex)| game_data::material_emissive(&em, tex)),
                    translucent,
                    ..Default::default()
                })
            } else {
                None
            }
        }).collect()
    };
    // A vehicle part's surface is its look's, over the range its mask covers:
    // halfway, and unshaded, without one.
    if m.materials.iter().any(|mat| mat.surface.is_some()) {
        let flat = |rgb: [u8; 3]| Arc::new(chomp_render::Image { width: 1, height: 1, rgba: vec![rgb[0], rgb[1], rgb[2], 255] });
        let (no_bump, no_mask) = (flat([128, 128, 255]), flat([128, 128, 255]));
        normal_maps.resize(m.materials.len(), None);
        pbr_maps.resize(m.materials.len(), None);
        for (k, (mat, detail)) in m.materials.iter().zip(&mut details).enumerate() {
            let Some(s) = &mat.surface else { continue };
            if let Some(made) = livery_textures(ttdb, mat, s, decoded, side) {
                normal_maps[k] = Some(no_bump.clone());
                pbr_maps[k] = Some(made.surface);
                let detail = detail.get_or_insert_default();
                detail.surface = Some(chomp_render::SurfaceRange { metalness: [0.0, 1.0], roughness: [0.0, 1.0], specular: None });
                detail.specular_map = made.specular.map(|s| Arc::new(chomp_render::WorldTexture::from_image(chomp_render::Image { width: s.width, height: s.height, rgba: s.rgba.clone() })));
                continue;
            }
            normal_maps[k].get_or_insert_with(|| no_bump.clone());
            pbr_maps[k].get_or_insert_with(|| no_mask.clone());
            let specular = s.specular.map(|rgb| rgb.map(|c| {
                let c = f32::from(c) / 255.0;
                if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
            }));
            detail.get_or_insert_default().surface = Some(chomp_render::SurfaceRange { metalness: s.metalness, roughness: s.roughness, specular });
        }
    }
    for (detail, mat) in details.iter_mut().zip(&m.materials) {
        if mat.clear {
            detail.get_or_insert_default().glass = true;
        }
        if mat.sign.is_some() {
            detail.get_or_insert_default().sign = true;
        }
    }
    // Without a picture a sign shows nothing.
    m.parts.retain(|p| m.materials.get(p.shader as usize).is_none_or(|mat| mat.sign.is_none()) || textures.get(p.shader as usize).is_some_and(Option::is_some));
    let model = chomp_render::Model { hair: None, normal_maps, pbr_maps, details, tints: m.world_tints, positions: m.positions, normals: m.normals, uvs: m.uvs, indices: m.indices, parts: m.parts.iter().map(|p| (p.start, p.count, p.shader)).collect(), textures };
    (model, used)
}

fn is_srgb(format: u32) -> bool {
    matches!(format, 29 | 72 | 78 | 99)
}

/// Largest side a model's texture is kept at.
const MODEL_TEXTURE_SIDE: u32 = 2048;

pub(crate) fn model_texture_side(fidelity: settings::Fidelity) -> u32 {
    if fidelity == settings::Fidelity::Low { 512 } else { MODEL_TEXTURE_SIDE }
}

/// What a character's tinted or decorated colour picture is made from. None
/// for a material whose picture is one that was read, or a vehicle's.
fn made_colour(m: &chomp_vfs::mesh::Material) -> Option<u64> {
    if m.surface.is_some() || m.sign.is_some() || m.is_vehicle_paint() || (m.slot_paint.is_none() && m.decoration_atlases.is_empty()) {
        return None;
    }
    let decorations: Vec<_> = m.decoration_atlases.iter().map(|d| (d.texture, d.colours, d.opacity.to_bits(), d.place.map(|row| row.map(f32::to_bits)))).collect();
    let uvs: Vec<u32> = m.decoration_uvs.iter().flatten().flatten().map(|x| x.to_bits()).collect();
    Some(made_from((&m.textures, &m.texture_parameters, &m.base_color_slots, m.tint, m.slot_paint.as_ref().map(|p| p.key()), decorations, uvs)))
}

pub(crate) fn preview_color_texture(
    lib: &Library,
    ttdb: &chomp_vfs::ttdb::Database,
    material: &chomp_vfs::mesh::Material,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Option<Arc<chomp_render::Image>> {
    let base = undecorated_color_texture(lib, ttdb, material, decoded, side);
    if material.decoration_atlases.is_empty() {
        return base;
    }
    // Each picture with its preset's say, and whether it is a mask.
    let layers: Vec<_> = material.decoration_atlases.iter().filter_map(|layer| {
        let (store, index) = ttdb.find(layer.texture)?;
        Some((model_color_image(lib, layer.texture, store, index, decoded, side)?, layer, !is_srgb(store.texture(index).format)))
    }).collect();
    let Some((first, ..)) = layers.first() else { return base };
    let (mut width, mut height) = (first.width, first.height);
    if let Some(base) = &base {
        width = width.max(base.width);
        height = height.max(base.height);
    }
    // A small picture on a large part needs texels to be drawn with.
    let finest = layers.iter().map(|(image, layer, _)| image.width as f32 * layer.scale()).fold(0.0, f32::max);
    while (width as f32) < finest && width.max(height) < side.min(2048) {
        (width, height) = (width * 2, height * 2);
    }
    let resize = |image: &chomp_render::Image| {
        let image = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())?;
        Some(if image.dimensions() == (width, height) {
            image
        } else {
            image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle)
        })
    };
    let mut color = match base {
        Some(base) => resize(&base)?,
        None => {
            let [r, g, b] = material.tint?;
            image::RgbaImage::from_pixel(width, height, image::Rgba([r, g, b, 255]))
        }
    };
    // The game's decoration bake (`PS_BakeDecorations`) samples sRGB colour
    // views and composites its layers in linear RGB; the result tints the skin
    // as ink under it, so a layer's colour multiplies the skin by its coverage:
    // a dark teal ink darkens the skin most in red, as the captures show,
    // instead of painting teal over it. Straight sRGB is written back for the
    // exported base-colour PNG; the skin's own alpha is kept.
    let linear: [f32; 256] = std::array::from_fn(|value| {
        let srgb = value as f32 / 255.0;
        if srgb <= 0.04045 { srgb / 12.92 } else { ((srgb + 0.055) / 1.055).powf(2.4) }
    });
    let to_srgb = |value: f32| if value <= 0.0031308 { value * 12.92 } else { 1.055 * value.powf(1.0 / 2.4) - 0.055 };
    let ink = |dst: &mut [u8], src: [u8; 4]| {
        if src[3] == 0 {
            return;
        }
        let coverage = f32::from(src[3]) / 255.0;
        for channel in 0..3 {
            let ink = 1.0 - coverage + coverage * linear[usize::from(src[channel])];
            dst[channel] = (255.0 * to_srgb(linear[usize::from(dst[channel])] * ink)).round() as u8;
        }
    };
    use rayon::prelude::*;
    match decoration_lookup(&material.decoration_uvs, width, height) {
        // Only the texels the triangles reach take ink.
        Some(texels) => {
            for (image, layer, mask) in layers {
                let inked: Vec<(u32, [u8; 4])> = texels.par_iter().filter_map(|&(at, [u, v])| {
                    let [u, v] = layer.at(u, v)?;
                    let src = layer.colour(sample_bilinear(&image, u, v), mask);
                    (src[3] != 0).then_some((at, src))
                }).collect();
                let rgba: &mut [u8] = &mut color;
                for (at, src) in inked {
                    let at = 4 * at as usize;
                    ink(&mut rgba[at..at + 4], src);
                }
            }
        }
        None => {
            for (image, layer, mask) in layers {
                // Each texel alone: a row at a time, at once.
                color.par_chunks_mut(4 * width as usize).enumerate().for_each(|(row, texels)| {
                    for (x, dst) in texels.chunks_exact_mut(4).enumerate() {
                        if let Some([u, v]) = layer.at((x as f32 + 0.5) / width as f32, (row as f32 + 0.5) / height as f32) {
                            ink(dst, layer.colour(sample_bilinear(&image, u, v), mask));
                        }
                    }
                });
            }
        }
    }
    Some(Arc::new(chomp_render::Image { width, height, rgba: color.into_raw() }))
}

/// The texels of a `width` x `height` colour texture the triangles reach
/// (row-major index), each with where it lies on the decoration atlases
/// (their UV): the triangles' second-set UV at the texel, from their
/// first-set UV around it. Texels just outside take a neighbour's, a few
/// texels out, so filtering across UV seams finds ink; the rest stay bare.
/// `None` when no triangles are known: the atlases then share the colour
/// texture's UV.
fn decoration_lookup(triangles: &[[[f32; 2]; 6]], width: u32, height: u32) -> Option<Vec<(u32, [f32; 2])>> {
    if triangles.is_empty() {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    // Where each texel's entry is, if it has one.
    let mut slot = vec![u32::MAX; w * h];
    let mut out: Vec<(u32, [f32; 2])> = Vec::new();
    for t in triangles {
        let p = [0, 1, 2].map(|k| [t[k][0] * width as f32, t[k][1] * height as f32]);
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if area.abs() < 1e-12 {
            continue;
        }
        let lo = |c: usize| (p.iter().map(|q| q[c]).fold(f32::MAX, f32::min).floor().max(0.0)) as usize;
        let hi = |c: usize, n: usize| (p.iter().map(|q| q[c]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(n);
        for y in lo(1)..hi(1, h) {
            for x in lo(0)..hi(0, w) {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let edge = |a: [f32; 2], b: [f32; 2]| ((b[0] - a[0]) * (py - a[1]) - (px - a[0]) * (b[1] - a[1])) / area;
                let b = [edge(p[1], p[2]), edge(p[2], p[0]), edge(p[0], p[1])];
                if b.iter().any(|&b| b < -1e-4) {
                    continue;
                }
                let uv = [0, 1].map(|c| b[0] * t[3][c] + b[1] * t[4][c] + b[2] * t[5][c]);
                let at = (y * w + x) as u32;
                match slot[at as usize] {
                    u32::MAX => {
                        slot[at as usize] = out.len() as u32;
                        out.push((at, uv));
                    }
                    k => out[k as usize].1 = uv,
                }
            }
        }
    }
    // Four rings out, each from the texels the last one reached.
    let mut ring = 0..out.len();
    for _ in 0..4 {
        let end = out.len();
        for k in ring {
            let (at, uv) = out[k];
            let (x, y) = (at as usize % w, at as usize / w);
            let near = [(x.wrapping_sub(1), y), (x + 1, y), (x, y.wrapping_sub(1)), (x, y + 1)];
            for (nx, ny) in near.into_iter().filter(|&(nx, ny)| nx < w && ny < h) {
                let n = (ny * w + nx) as u32;
                if slot[n as usize] == u32::MAX {
                    slot[n as usize] = out.len() as u32;
                    out.push((n, uv));
                }
            }
        }
        ring = end..out.len();
    }
    Some(out)
}

/// The image at UV (`u`, `v`), filtered between its four nearest texels.
fn sample_bilinear(image: &chomp_render::Image, u: f32, v: f32) -> [u8; 4] {
    let (w, h) = (image.width, image.height);
    let x = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let y = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x.floor() as u32, y.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let texel = |x: u32, y: u32| {
        let at = 4 * (y * w + x) as usize;
        image.rgba.get(at..at + 4).map_or([0; 4], |t| [t[0], t[1], t[2], t[3]])
    };
    let [a, b, c, d] = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| texel(x, y));
    std::array::from_fn(|k| {
        let top = a[k] as f32 + (b[k] as f32 - a[k] as f32) * fx;
        let bottom = c[k] as f32 + (d[k] as f32 - c[k] as f32) * fx;
        (top + (bottom - top) * fy).round() as u8
    })
}

fn undecorated_color_texture(
    lib: &Library,
    ttdb: &chomp_vfs::ttdb::Database,
    material: &chomp_vfs::mesh::Material,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Option<Arc<chomp_render::Image>> {
    if let Some(sign) = &material.sign {
        return sign_texture(ttdb, &sign.design, decoded, side);
    }
    if let Some(surface) = &material.surface {
        if let Some(made) = livery_textures(ttdb, material, surface, decoded, side) {
            return Some(made.colour);
        }
        return Some(vehicle_surface_texture(lib, ttdb, material, surface.paint, decoded, side));
    }
    // A vehicle's paint colours are its look's; falling back to auxiliary
    // textures (livery/damage masks) darkens the paint.
    if material.is_vehicle_paint() {
        return material.base_color_slots.iter()
            .filter_map(|&slot| material.textures.get(slot))
            .find_map(|hash| color_texture_at_size(lib, ttdb, std::slice::from_ref(hash), decoded, side));
    }
    if let Some(paint) = material.slot_paint.as_ref().filter(|p| p.chosen) && let Some(painted) = painted_texture(lib, ttdb, paint, decoded, side) {
        return Some(painted);
    }
    // Walk explicit base_color_slots in priority order: if the primary sRGB base-color texture
    // is missing from TTDB (when `material.tint` provides a skin fallback) or unreadable (BCPack),
    // stop immediately so `mat.tint` is used instead of falling through to secondary masks.
    const HAIR_PLACEHOLDER: u64 = 0x1ae2_616f_99a5_e7ae;
    for &slot in &material.base_color_slots {
        let Some(&hash) = material.textures.get(slot) else { continue };
        if hash == 0 {
            continue;
        }
        if hash == HAIR_PLACEHOLDER && material.tint.is_some() {
            return None;
        }
        match ttdb.find(hash) {
            Some((store, i)) if is_srgb(store.texture(i).format) => {
                if !store.readable(i) {
                    return None;
                }
                return model_color_image(lib, hash, store, i, decoded, side);
            }
            None if material.tint.is_some() => return None,
            _ => {}
        }
    }
    if let Some(painted) = material.slot_paint.as_ref().and_then(|p| painted_texture(lib, ttdb, p, decoded, side)) {
        return Some(painted);
    }
    // Failing those, any colour texture but the ones the shader reads
    // otherwise than as the surface's colour.
    let others: Vec<u64> = material.textures.iter().enumerate()
        .filter(|&(slot, _)| !material.texture_parameters.get(slot).is_some_and(|p| chomp_vfs::mesh::NOT_COLOUR.contains(p)))
        .map(|(_, &hash)| hash)
        .collect();
    color_texture_at_size(lib, ttdb, &others, decoded, side)
}

/// An outfit's tint through its mask. A mask the game did not ship leaves
/// the first layer's colour alone. None when what stands in the mask's
/// place is a colour texture: nothing is left to tint.
fn painted_texture(
    lib: &Library,
    ttdb: &chomp_vfs::ttdb::Database,
    paint: &chomp_vfs::palettes::SlotPaint,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Option<Arc<chomp_render::Image>> {
    let plain = || Some(Arc::new(chomp_render::Image { width: 1, height: 1, rgba: paint.colour([0, 128, 0, 255]).to_vec() }));
    let Some((store, i)) = ttdb.find(paint.mask) else { return plain() };
    if is_srgb(store.texture(i).format) {
        return None;
    }
    let Some(mask) = model_color_image(lib, paint.mask, store, i, decoded, side) else { return plain() };
    use rayon::prelude::*;
    let mut rgba = mask.rgba.clone();
    rgba.par_chunks_exact_mut(4).with_min_len(1 << 12).for_each(|t| {
        let colour = paint.colour([t[0], t[1], t[2], t[3]]);
        t.copy_from_slice(&colour);
    });
    Some(Arc::new(chomp_render::Image { width: mask.width, height: mask.height, rgba }))
}

/// A material's color texture: the first of its textures stored in sRGB.
/// The others are normals and packed masks, not color; a material without
/// one takes its color from elsewhere (its parameters).
fn color_texture_at_size(
    lib: &Library,
    ttdb: &chomp_vfs::ttdb::Database,
    slots: &[u64],
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Option<Arc<chomp_render::Image>> {
    let found: Vec<(u64, &chomp_vfs::ttdb::Store, usize)> = slots.iter().filter(|&&h| h != 0).filter_map(|&h| ttdb.find(h).map(|(s, i)| (h, s, i))).collect();
    let &(hash, store, i) = found.iter().find(|(_, s, i)| is_srgb(s.texture(*i).format))?;
    model_color_image(lib, hash, store, i, decoded, side)
}

/// A vehicle part's colour as a picture: the colour itself, or the palette
/// row's gradient at the G of the material's shade texture, as the vehicle
/// shaders read it (halfway along without one). Cutout and glass keep the
/// shade texture's alpha.
fn vehicle_surface_texture(
    lib: &Library,
    ttdb: &chomp_vfs::ttdb::Database,
    material: &chomp_vfs::mesh::Material,
    paint: chomp_vfs::vehicle_looks::Paint,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Arc<chomp_render::Image> {
    use chomp_vfs::vehicle_looks::Paint;
    use rayon::prelude::*;
    use std::hash::{Hash, Hasher};
    let covered = material.render_bucket & !1 != 0;
    let shade = material.vehicle_shade().filter(|_| covered || matches!(paint, Paint::Palette { .. })).and_then(|hash| {
        let (store, index) = ttdb.find(hash)?;
        Some((hash, model_color_image(lib, hash, store, index, decoded, side)?))
    });
    // The picture is of these alone: kept with the textures, shared.
    let mut key = std::hash::DefaultHasher::new();
    (paint, covered, shade.as_ref().map(|s| s.0), material.vehicle_palette()).hash(&mut key);
    let key = key.finish();
    if let Some(Some(made)) = decoded.get(&key) {
        return made.clone();
    }
    let at = paint_gradient(ttdb, material, paint, decoded);
    let made = Arc::new(match &shade {
        Some((_, image)) => {
            let mut rgba = image.rgba.clone();
            rgba.par_chunks_exact_mut(4).with_min_len(1 << 14).for_each(|p| {
                let rgb = at[p[1] as usize];
                p[..3].copy_from_slice(&rgb);
                if !covered {
                    p[3] = 255;
                }
            });
            chomp_render::Image { width: image.width, height: image.height, rgba }
        }
        None => {
            let [r, g, b] = at[128];
            chomp_render::Image { width: 1, height: 1, rgba: vec![r, g, b, 255] }
        }
    });
    decoded.insert(key, Some(made.clone()));
    made
}

/// A paint's colour by the G it is read at.
fn paint_gradient(
    ttdb: &chomp_vfs::ttdb::Database,
    material: &chomp_vfs::mesh::Material,
    paint: chomp_vfs::vehicle_looks::Paint,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
) -> [[u8; 3]; 256] {
    use chomp_vfs::vehicle_looks::Paint;
    let ramp = match paint {
        Paint::Colour(rgb) => return [rgb; 256],
        Paint::Palette { row, layer } => material.vehicle_palette().and_then(|hash| palette_row(ttdb, hash, row, layer, decoded)).unwrap_or_else(|| vec![[128; 3]]),
    };
    // Texels are centred; the sampler clamps at the ends.
    std::array::from_fn(|g| {
        let x = (g as f32 / 255.0 * ramp.len() as f32 - 0.5).clamp(0.0, (ramp.len() - 1) as f32);
        let (a, b) = (ramp[x as usize], ramp[(x as usize + 1).min(ramp.len() - 1)]);
        std::array::from_fn(|c| (a[c] as f32 + (b[c] as f32 - a[c] as f32) * x.fract()).round() as u8)
    })
}

/// A sign's picture, as the vehicle shaders mix it. Where the design has no
/// colours and its texture holds none either, there is nothing to show.
fn sign_texture(
    ttdb: &chomp_vfs::ttdb::Database,
    design: &chomp_vfs::vehicle_looks::Design,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Option<Arc<chomp_render::Image>> {
    use rayon::prelude::*;
    use std::hash::{Hash, Hasher};
    let mut key = std::hash::DefaultHasher::new();
    ("sign", design.texture, design.tints).hash(&mut key);
    decoded.entry(key.finish()).or_insert_with(|| {
        let (store, index) = ttdb.find(design.texture)?;
        if design.tints.is_none() && !is_srgb(store.texture(index).format) {
            return None;
        }
        let image = decode_model_texture(store, index, side)?;
        let mut rgba = image.rgba;
        rgba.par_chunks_exact_mut(4).with_min_len(1 << 12).for_each(|p| {
            let cover = f32::from(p[3]) / 255.0;
            match design.tints {
                Some(tints) => {
                    let amounts: [f32; 3] = std::array::from_fn(|k| f32::from(p[k]) / 255.0 * f32::from(tints[k][3]) / 255.0);
                    let mixed = |c: usize| (0..3).map(|k| amounts[k] * f32::from(tints[k][c])).sum::<f32>() * cover;
                    let made = [mixed(0), mixed(1), mixed(2), amounts.iter().sum::<f32>().min(1.0) * cover * 255.0];
                    p.copy_from_slice(&made.map(|c| c.round().min(255.0) as u8));
                }
                None => {
                    for c in &mut p[..3] {
                        *c = chomp_vfs::gltf::linear_to_srgb(chomp_vfs::gltf::srgb_to_linear(*c) * cover);
                    }
                }
            }
        });
        Some(Arc::new(chomp_render::Image { width: image.width, height: image.height, rgba }))
    }).clone()
}

/// A liveried part's pictures, over one repeat of its livery.
struct LiveryTextures {
    colour: Arc<chomp_render::Image>,
    /// R metalness, G roughness.
    surface: Arc<chomp_render::Image>,
    /// The specular colour by how far it takes the place of the surface's
    /// own reflectance, which A says. None where no coat has one.
    specular: Option<Arc<chomp_render::Image>>,
}

/// Each layer's coats over the part's own paint. A surface is taken halfway
/// along its ranges: the part's mask follows other coordinates.
fn livery_textures(
    ttdb: &chomp_vfs::ttdb::Database,
    material: &chomp_vfs::mesh::Material,
    own: &chomp_vfs::vehicle_looks::Surface,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Option<LiveryTextures> {
    use chomp_vfs::vehicle_looks::{region, Surface};
    use rayon::prelude::*;
    use std::hash::{Hash, Hasher};
    let pattern = own.pattern.as_deref()?;
    let coats = pattern.layers.iter().flat_map(|l| &l.coats).flatten().flat_map(|c| &c.stops);
    let reflects = coats.clone().chain([own]).any(|s| s.specular.is_some());
    let mut keys = [0u64; 3];
    for (k, key) in keys.iter_mut().enumerate() {
        let mut h = std::hash::DefaultHasher::new();
        (material.vehicle_palette(), k).hash(&mut h);
        let mut surface = |s: &Surface| (s.paint, s.specular, [s.metalness, s.roughness].map(|r| r.map(f32::to_bits))).hash(&mut h);
        surface(own);
        coats.clone().for_each(&mut surface);
        for l in &pattern.layers {
            (l.texture, l.uv_set, l.fade.is_some(), l.tiling.to_bits(), l.coats.each_ref().map(|c| c.as_ref().map(|c| c.raised))).hash(&mut h);
        }
        pattern.spread.iter().flatten().flatten().for_each(|c| c.to_bits().hash(&mut h));
        *key = h.finish();
    }
    if !decoded.contains_key(&keys[0]) {
        let mut wear = |s: &Surface| {
            let halfway = |[lo, hi]: [f32; 2]| ((lo + hi) * 127.5).round();
            let opaque = |[r, g, b]: [u8; 3]| [r, g, b, 255].map(f32::from);
            (paint_gradient(ttdb, material, s.paint, decoded).map(opaque), [halfway(s.metalness), halfway(s.roughness), 255.0, 255.0], s.specular.map_or([0.0; 4], opaque))
        };
        let mix = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] { std::array::from_fn(|c| a[c] + (b[c] - a[c]) * t) };
        let layers: Vec<_> = pattern.layers.iter().filter_map(|l| {
            let (store, index) = ttdb.find(l.texture)?;
            let image = decode_model_texture(store, index, side)?;
            // Each region's colour and surface by the texel's G.
            let coats: Vec<Option<Vec<[[f32; 4]; 3]>>> = l.coats.iter().map(|c| {
                let stops = c.as_ref()?.stops.each_ref().map(&mut wear);
                Some((0..256).map(|g| {
                    let at = g as f32 / 127.5;
                    let (k, t) = if at < 1.0 { (0, at) } else { (1, at - 1.0) };
                    [mix(stops[k].0[g], stops[k + 1].0[g], t), mix(stops[k].1, stops[k + 1].1, t), mix(stops[k].2, stops[k + 1].2, t)]
                }).collect())
            }).collect();
            Some((l, image, coats))
        }).collect();
        let [width, height] = [|i: &chomp_render::Image| i.width, |i: &chomp_render::Image| i.height].map(|f| layers.iter().map(|l| f(&l.1)).max());
        // A fade has no texture to take its size from.
        let least = if pattern.fade().is_some() { side.min(1024) } else { 1 };
        let (width, height) = (width?.max(least), height?.max(least));
        let (paint, surface, specular) = wear(own);
        let whole = pattern.tiling();
        let spread = (!pattern.spread.is_empty()).then(|| spread_map(&pattern.spread, width, height));
        let texels: Vec<[[u8; 4]; 3]> = (0..width * height).into_par_iter().map(|i| {
            let mut made = [paint[128], surface, specular];
            for (layer, image, coats) in &layers {
                // A layer on the other set goes where that set has the texel.
                let place = spread.as_ref().map(|map| map[i as usize]);
                let at = match place {
                    Some([x, y, _]) if layer.uv_set != pattern.uv_set() => [x, y],
                    _ => [(i % width) as f32 + 0.5, (i / width) as f32 + 0.5],
                };
                let along_fade = place.map(|p| p[2]).filter(|_| layer.fade.is_some());
                if at[0].is_nan() || along_fade.is_some_and(f32::is_nan) {
                    continue;
                }
                let along = |at: f32, size: u32, texels: u32| {
                    let at = at / size as f32 * (layer.tiling / whole);
                    ((at.rem_euclid(1.0) * texels as f32) as u32).min(texels - 1)
                };
                let texel = 4 * (along(at[1], height, image.height) * image.width + along(at[0], width, image.width)) as usize;
                let [r, g, b] = [0, 1, 2].map(|c| image.rgba[texel + c]);
                let g = along_fade.map_or(g, |t| (t.clamp(0.0, 1.0) * 255.0).round() as u8);
                if let (Some(coat), Some(wears)) = (&layer.coats[region(b)], &coats[region(b)]) {
                    let t = coat.coverage(r);
                    made = std::array::from_fn(|k| mix(made[k], wears[g as usize][k], t));
                }
            }
            made.map(|m| m.map(|c| c.round() as u8))
        }).collect();
        for (k, key) in keys.into_iter().enumerate() {
            let rgba = texels.iter().flat_map(|t| t[k]).collect();
            decoded.insert(key, Some(Arc::new(chomp_render::Image { width, height, rgba })));
        }
    }
    let [colour, surface, specular] = keys.map(|k| decoded.get(&k).cloned().flatten());
    Some(LiveryTextures { colour: colour?, surface: surface?, specular: specular.filter(|_| reflects) })
}

/// Gives the vertices of glass the light it passes, by their place in its
/// palette.
fn clear_glass(lib: &Library, ttdb: &chomp_vfs::ttdb::Database, m: &mut chomp_vfs::mesh::Mesh) {
    if m.glass_at.is_empty() {
        return;
    }
    let mut decoded = HashMap::new();
    for part in &m.parts {
        let Some(material) = m.materials.get_mut(part.shader as usize) else { continue };
        let Some(glass) = material.glass() else { continue };
        let Some((store, index)) = ttdb.find(glass.palette) else { continue };
        let Some(palette) = model_color_image(lib, glass.palette, store, index, &mut decoded, MODEL_TEXTURE_SIDE).filter(|p| p.height == 4) else { continue };
        material.clear = true;
        m.world_tints.resize(m.positions.len(), [255; 4]);
        for &v in &m.indices[part.start as usize..(part.start + part.count) as usize] {
            let Some(&at) = m.glass_at.get(v as usize) else { continue };
            let (passed, scattered) = glass.light(&palette.rgba, at, m.glass_tints[usize::from(at[2]).min(m.glass_tints.len() - 1)]);
            let [r, g, b] = passed.map(chomp_vfs::gltf::linear_to_srgb);
            let kept = 1.0 - scattered.iter().sum::<f32>() / 3.0;
            m.world_tints[v as usize] = [r, g, b, (kept * 255.0).round() as u8];
        }
    }
}

/// For each texel of a picture on one set of coordinates, its place on the
/// other (in texels too) and along the fade, by the triangles on both; NaN
/// where there are none near.
fn spread_map(triangles: &[[[f32; 5]; 3]], width: u32, height: u32) -> Vec<[f32; 3]> {
    let (w, h) = (width as i32, height as i32);
    let mut map = vec![[f32::NAN; 3]; (width * height) as usize];
    let at = |x: i32, y: i32| (y.rem_euclid(h) * w + x.rem_euclid(w)) as usize;
    for t in triangles {
        let [a, b, c] = t.map(|[x, y, u, v, f]| [x * width as f32, y * height as f32, u * width as f32, v * height as f32, f]);
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        // Broken coordinates would cover the picture many times over.
        let range = |k: usize, size: u32| {
            let (lo, hi) = (a[k].min(b[k]).min(c[k]), a[k].max(b[k]).max(c[k]));
            (hi - lo <= 2.0 * size as f32).then(|| lo.floor() as i32..=hi.ceil() as i32)
        };
        let (Some(xs), Some(ys)) = (range(0, width), range(1, height)) else { continue };
        if area.abs() < 1e-6 {
            continue;
        }
        for y in ys {
            for x in xs.clone() {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let side = |m: [f32; 5], n: [f32; 5]| ((n[0] - m[0]) * (p[1] - m[1]) - (n[1] - m[1]) * (p[0] - m[0])) / area;
                let [i, j, k] = [side(b, c), side(c, a), side(a, b)];
                if i.min(j).min(k) >= 0.0 {
                    map[at(x, y)] = [2, 3, 4].map(|n| a[n] * i + b[n] * j + c[n] * k);
                }
            }
        }
    }
    // A few texels past the edges, for the sampler's filter.
    for _ in 0..4 {
        let from = map.clone();
        for y in 0..h {
            for x in 0..w {
                if from[at(x, y)][0].is_nan()
                    && let Some(near) = [(1, 0), (-1, 0), (0, 1), (0, -1)].iter().map(|d| from[at(x + d.0, y + d.1)]).find(|p| !p[0].is_nan())
                {
                    map[at(x, y)] = near;
                }
            }
        }
    }
    map
}

/// One row of a palette texture's array layer, sRGB.
fn palette_row(
    ttdb: &chomp_vfs::ttdb::Database,
    hash: u64,
    row: u8,
    layer: u8,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
) -> Option<Vec<[u8; 3]>> {
    use chomp_vfs::texture;
    use std::hash::{Hash, Hasher};
    let mut key = std::hash::DefaultHasher::new();
    ("palette", hash, layer).hash(&mut key);
    let palette = decoded.entry(key.finish()).or_insert_with(|| {
        let (store, index) = ttdb.find(hash)?;
        let t = store.texture(index);
        let codec = texture::Codec::of(t.format)?;
        // The sampler clamps to the layers there are.
        let layout = texture::Layout::tiled(&t, codec).ok()?.layer(u32::from(layer).min(t.depth - 1));
        let rgba = texture::picture(&store.pixels(index, 256 << 20).ok()?, &t, codec, &layout).ok()?;
        Some(Arc::new(chomp_render::Image { width: t.width, height: t.height, rgba }))
    }).clone()?;
    let start = palette.width as usize * 4 * row as usize;
    Some(palette.rgba.get(start..start + palette.width as usize * 4)?.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect())
}

fn model_color_image(
    lib: &Library,
    hash: u64,
    store: &chomp_vfs::ttdb::Store,
    i: usize,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Option<Arc<chomp_render::Image>> {
    decoded.entry(hash).or_insert_with(|| read_color_image(lib, hash, store, i, side)).clone()
}

/// A colour texture's picture, or the one a mod has in its place.
fn read_color_image(lib: &Library, hash: u64, store: &chomp_vfs::ttdb::Store, i: usize, side: u32) -> Option<Arc<chomp_render::Image>> {
    let picture = lib.mod_pictures.lock().unwrap().get(&hash).cloned();
    let t = store.texture(i);
    match picture.and_then(|p| mods::picture(&p, t.width, t.height).ok()) {
        Some((rgba, _)) => Some(shrink(rgba, t.width, t.height, side)),
        None => decode_model_texture(store, i, side),
    }
    .map(Arc::new)
}

fn decode_model_texture(store: &chomp_vfs::ttdb::Store, i: usize, side: u32) -> Option<chomp_render::Image> {
    use chomp_vfs::texture;
    let t = store.texture(i);
    let codec = texture::Codec::of(t.format)?;
    if t.width.max(t.height) > side {
        for level in 1..u32::from(t.mips).min(32) {
            let mip = texture::mip(&t, level);
            if mip.width.max(mip.height) > side {
                continue;
            }
            if let Some(rgba) = decode_texture_level(store, i, &t, codec, level, &mip, 32 << 20) {
                return Some(chomp_render::Image { width: mip.width, height: mip.height, rgba });
            }
        }
    }
    let layout = texture::Layout::tiled(&t, codec).ok()?;
    let pixels = store.pixels(i, 256 << 20).ok()?;
    let rgba = texture::picture(&pixels, &t, codec, &layout).ok()?;
    Some(shrink(rgba, t.width, t.height, side))
}

/// Each material's first texture bound to one of `parameters`, decoded
/// linear; `two_channel` keeps only BC5-style normal map formats. Those
/// decoded stay in `maps`.
fn preview_maps(
    ttdb: &chomp_vfs::ttdb::Database,
    maps: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    materials: &[chomp_vfs::mesh::Material],
    parameters: &[u32],
    two_channel: bool,
) -> Vec<Option<Arc<chomp_render::Image>>> {
    use chomp_vfs::texture;
    use rayon::prelude::*;
    const MAX_SIDE: u32 = 512;
    let level_of = |hash: u64| {
        let (store, index) = ttdb.find(hash)?;
        let header = store.texture(index);
        if (two_channel && !matches!(header.format, 71 | 83 | 98)) || header.width.max(header.height) <= 4 {
            return None;
        }
        let codec = texture::Codec::of(header.format)?;
        let level = (0..header.mips.min(32)).find(|&level| header.width.max(header.height) >> level <= MAX_SIDE)?;
        let mip = texture::mip(&header, level);
        Some((store, index, header, codec, level, mip))
    };
    let read = |hash: u64| {
        let (store, index, header, codec, level, mip) = level_of(hash)?;
        let rgba = decode_texture_level(store, index, &header, codec, level, &mip, 4 << 20)?;
        Some(Arc::new(chomp_render::Image { width: mip.width, height: mip.height, rgba }))
    };
    let mut remaining = 16 << 20;
    // Those that will do, read at once.
    let mut wanted: Vec<u64> = materials.iter().filter_map(|m| {
        m.texture_parameters.iter().zip(&m.textures).find(|&(p, &h)| h != 0 && parameters.contains(p) && level_of(h).is_some()).map(|(_, &h)| h)
    }).collect();
    let mut seen = HashSet::new();
    let mut ahead = remaining;
    wanted.retain(|&h| seen.insert(h) && level_of(h).is_some_and(|(.., mip)| {
        let bytes = mip.width as usize * mip.height as usize * 4;
        let fits = bytes <= ahead;
        if fits {
            ahead -= bytes;
        }
        fits
    }) && !maps.contains_key(&h));
    let found: Vec<_> = wanted.par_iter().map(|&h| (h, read(h))).collect();
    maps.extend(found);
    let mut images = HashMap::new();
    materials.iter().map(|material| {
        material.texture_parameters.iter().zip(&material.textures)
            .filter(|&(parameter, &hash)| hash != 0 && parameters.contains(parameter))
            .find_map(|(_, &hash)| {
                images.entry(hash).or_insert_with(|| {
                    let (.., mip) = level_of(hash)?;
                    let bytes = mip.width as usize * mip.height as usize * 4;
                    if bytes > remaining {
                        return None;
                    }
                    let image = maps.entry(hash).or_insert_with(|| read(hash)).clone()?;
                    remaining -= bytes;
                    Some(image)
                }).clone()
            })
    }).collect()
}

fn decode_texture_level(
    store: &chomp_vfs::ttdb::Store,
    index: usize,
    header: &chomp_vfs::texture::Texture,
    codec: chomp_vfs::texture::Codec,
    level: u32,
    mip: &chomp_vfs::texture::Texture,
    byte_limit: usize,
) -> Option<Vec<u8>> {
    use chomp_vfs::texture;
    let layout = texture::Layout::level(header, codec, level).ok()?;
    let bytes = layout.data_end()?;
    if bytes > byte_limit {
        return None;
    }
    let pixels = store.pixels_prefix(index, bytes as u64).ok()?;
    texture::picture(&pixels, mip, codec, &layout).ok()
}

/// Halves a picture (box filter) until it fits [`MODEL_TEXTURE_SIDE`], to bound memory.
fn shrink(mut rgba: Vec<u8>, mut w: u32, mut h: u32, side: u32) -> chomp_render::Image {
    while w.max(h) > side && w > 1 && h > 1 {
        (rgba, w, h) = chomp_vfs::texture::halve(&rgba, w, h);
    }
    chomp_render::Image { width: w, height: h, rgba }
}

impl Chomp {
    fn drop_model(&mut self) {
        if let Some(m) = self.model.take() {
            self.stale.extend(m.image);
            if let Some(TextureInspection::Image(image)) = m.tex_inspection {
                self.stale.push(image);
            }
            self.stale.extend(m.tex_previews.into_iter().filter_map(|(_, image)| image));
        }
    }

    /// Frees what the last model left for the next one: its textures, and
    /// what it has on the graphics card. The device itself stays, as it takes
    /// a second to make.
    fn release_model(&mut self) {
        if let Some(lib) = self.lib.as_ref() {
            *lib.model_textures.lock().unwrap() = None;
        }
        if let Some(r) = self.renderer.as_ref() {
            r.clear();
        }
    }

    /// Decodes the model off the UI thread, hands it to the renderer, then
    /// keeps the renderer told of the view and takes its pictures.
    fn start_model(&mut self, id: u32, lib: Arc<Library>, cx: &mut Context<Self>) {
        let area = Rc::new(Cell::new(Default::default()));
        // For a BVH, the view keeps its id and decodes the model it covers.
        let (source, bvh) = bvh_ui::open(&lib, id);
        let reference = source != id;
        let mut view = chomp_render::View::default();
        if reference {
            view.shading = chomp_render::Shading::Clay;
        }
        self.model = Some(ModelView {
            mesh: None,
            bvh,
            source,
            viewer: Default::default(),
            vehicle_variants: None,
            character_variants: None,
            id,
            info: None,
            shown: 0,
            billboard_yaw: None,
            view,
            sent: None,
            image: None,
            ms: 0.,
            playback: None,
            playback_error: None,
            error: None,
            area: area.clone(),
            drag: None,
            textures: Vec::new(),
            tex_sel: 0, tex_inspection: None, tex_previews: Default::default(), tex_previews_busy: false,
            tex_override: Vec::new(), tex_request: 0,
            seek: Default::default(),
        });
        cx.spawn(async move |this, cx| {
            let variants_lib = lib.clone();
            let character = !reference && matches!(lib.assembly(source).map(|a| &a.source), Some(chomp_vfs::assembly::Source::Character(_)));
            let a = lib.assets[source as usize].clone();
            let billboard = a.name.contains("_bbd_");
            let decoded = cx.background_executor().spawn(async move {
                match lib.assembly(source) {
                    Some(asm) => match asm.source {
                        chomp_vfs::assembly::Source::Vehicle(v) => {
                            let body = lib.vehicles.get(v as usize).and_then(|v| v.lods.first()).and_then(|&k| lib.assets.get(k as usize)).ok_or_else(|| "Vehicle not found".to_string())?;
                            load_model_level_with(&lib, body, 0, VehicleVariantChoice { keep_textures: true, ..Default::default() }).map(|(m, u, l, vv)| (m, u, l, vv, None))
                        }
                        chomp_vfs::assembly::Source::Character(_) => {
                            show_assembly_outfit(&lib, asm, None, &HashMap::new()).map(|(model, used)| (model, used, Vec::new(), None, None))
                        }
                    },
                    None => load_model_level_with(&lib, &a, 0, VehicleVariantChoice { keep_textures: true, ..Default::default() }).map(|(m, u, l, vv)| (m, u, l, vv, None)),
                }
            }).await;
            let ok = this
                .update(cx, |this, cx| {
                    let Some(m) = this.model.as_mut().filter(|m| Rc::ptr_eq(&m.area, &area)) else { return false };
                    let ok = decoded.is_ok();
                    match decoded {
                        Ok((model, used, levels, variants, char_variants)) => {
                            // A reference model's textures are not for replacing from here.
                            m.textures = if reference { Vec::new() } else { used };
                            m.vehicle_variants = if reference { None } else { variants };
                            m.character_variants = if reference { None } else { char_variants };
                            m.info = Some(Ok((model.positions.len(), model.indices.len() / 3, model.parts.len())));
                            m.viewer.set_model(&model, levels, 0);
                            if billboard && let Some(yaw) = billboard_view_yaw(&model) {
                                m.billboard_yaw = Some(yaw);
                                m.view.yaw = yaw;
                                m.view.pitch = 0.;
                            }
                            let model = Arc::new(model);
                            m.mesh = m.bvh.is_some().then(|| model.clone());
                            m.shown = this.renderer.get_or_insert_with(chomp_render::Viewer::new).show(model);
                            if m.bvh.as_ref().is_some_and(|o| o.on) {
                                this.load_bvh(cx);
                            }
                        }
                        Err(e) => {
                            m.info = Some(Err(e.into()));
                            this.release_model();
                        }
                    }
                    this.request_piece_previews(cx);
                    cx.notify();
                    ok
                })
                .unwrap_or(false);
            if !ok {
                return;
            }
            // Global wardrobe construction can read every character's
            // composition. Let the requested model appear first.
            if character {
                let variant_area = area.clone();
                let _ = this.update(cx, |_, cx| {
                    cx.spawn(async move |this, cx| {
                        let variants = cx.background_executor().spawn(async move {
                            build_character_variants(&variants_lib, source)
                        }).await;
                        let _ = this.update(cx, |this, cx| {
                            let Some(model) = this.model.as_mut().filter(|m| Rc::ptr_eq(&m.area, &variant_area)) else { return };
                            model.character_variants = variants;
                            this.request_piece_previews(cx);
                            cx.notify();
                        });
                    }).detach();
                });
            }
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(8)).await;
                if !this.update(cx, |this, cx| {
                    this.model.as_ref().is_some_and(|m| Rc::ptr_eq(&m.area, &area)) && this.poll_model(id, cx)
                }).unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Plays the selected clip on the reference skeleton and model, `after`
    /// a wait that another selection cuts short.
    fn start_animation(&mut self, after: Duration, cx: &mut Context<Self>) {
        let (Some(id), Some(lib)) = (self.current_id(), self.lib.clone()) else { return };
        self.drop_model();
        let area = Rc::new(Cell::new(Default::default()));
        self.model = Some(ModelView {
            id, info: None, shown: 0,
            billboard_yaw: None,
            view: chomp_render::View { zoom: 1.5, ..Default::default() },
            sent: None, image: None, ms: 0., playback: None, playback_error: None,
            error: None, area: area.clone(), drag: None, textures: Vec::new(), tex_sel: 0, tex_inspection: None, tex_previews: Default::default(), tex_previews_busy: false, tex_override: Vec::new(), tex_request: 0, mesh: None, bvh: None, source: id, viewer: Default::default(), vehicle_variants: None, character_variants: None,
            seek: Default::default(),
        });
        let chosen = self.anim_ref;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            // The rig is read only now: a load just finished may have left it.
            let Ok(Some(cached)) = this.update(cx, |this, _| {
                this.model.as_ref().is_some_and(|m| Rc::ptr_eq(&m.area, &area)).then(|| this.anim_rig.clone())
            }) else { return };
            let source = lib.clone();
            let scene = is_scene(&lib.assets[id as usize]);
            let loaded = cx.background_executor().spawn(async move {
                if scene { crate::animation_playback::cutscene::load(source, id, cached) } else { crate::animation_playback::load(&source, id, chosen, cached) }
            }).await;
            let ok = this.update(cx, |this, cx| {
                // Kept even if the selection moved on, unless the folder changed.
                if let Ok((rig, ..)) = &loaded
                    && this.lib.as_ref().is_some_and(|l| Arc::ptr_eq(l, &lib))
                {
                    this.anim_rig = Some(rig.clone());
                }
                let Some(m) = this.model.as_mut().filter(|m| Rc::ptr_eq(&m.area, &area)) else { return false };
                let ok = loaded.is_ok();
                match loaded {
                    Ok((_, model, player)) => {
                        m.info = Some(Ok((model.positions.len(), model.indices.len()/3, model.parts.len())));
                        m.shown = this.renderer.get_or_insert_with(chomp_render::Viewer::new).show(model);
                        m.playback = Some(player);
                    }
                    Err(e) => m.info = Some(Err(tr_error(&e).into())),
                }
                cx.notify(); ok
            }).unwrap_or(false);
            if !ok { return; }
            loop {
                cx.background_executor().timer(Duration::from_millis(8)).await;
                if !this.update(cx, |this, cx| {
                    this.model.as_ref().is_some_and(|m| Rc::ptr_eq(&m.area, &area)) && this.poll_model(id, cx)
                }).unwrap_or(false) { break; }
            }
        }).detach();
    }

    /// The clip's controls: pause, position in time, and which clip of the
    /// dictionary.
    fn transport(&self, t: &Theme, m: &ModelView, player: &crate::animation_playback::Playback, cx: &mut Context<Self>) -> Div {
        let (name, time, duration, index, count, error) = {
            let s = player.latest.lock().unwrap();
            (s.name.clone(), s.time, s.duration, s.index, s.count, s.error.clone())
        };
        let frac = if duration > 0. { (time / duration).clamp(0., 1.) } else { 0. };
        let bar = m.seek.clone();
        let step = |id: &'static str, label: &'static str, k: &'static str, by: isize, cx: &mut Context<Self>| {
            ui::button(t, id, label, Variant::Ghost).child(ui::key(t, k))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.step_side(by, cx)))
        };
        let line = |text: SharedString, color| div().text_size(px(11.)).text_color(color).overflow_hidden().whitespace_nowrap().text_ellipsis().child(text);
        let label: SharedString = if count > 1 { trf("{} of {} · {}", &[&(index + 1), &count, &name]).into() } else { name.into() };
        div().flex().flex_col().gap(px(6.))
            .child(div().flex().items_center().gap(px(10.))
                .child(ui::button(t, "animation-pause", if player.paused { tr("Play") } else { tr("Pause") }, Variant::Secondary)
                    .child(ui::key(t, tr("Space")))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_play(cx))))
                .child(div().id("animation-seek").relative().flex_1().h(px(8.)).rounded(px(4.)).bg(t.bg_raised).cursor_pointer()
                    .child(div().absolute().left_0().top_0().h_full().rounded(px(4.)).bg(t.accent).w(relative(frac)))
                    .child({
                        let bar = bar.clone();
                        canvas(move |b, _, _| bar.set(b), |_, _, _, _| ()).absolute().size_full()
                    })
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                        let b = bar.get();
                        let w = f32::from(b.size.width);
                        if w > 0. && let Some(p) = this.model.as_ref().and_then(|m| m.playback.as_ref()) {
                            p.seek(f32::from(e.position.x - b.origin.x) / w);
                            cx.notify();
                        }
                    })))
                .child(ui::mono(t, format!("{time:.1} / {duration:.1} s")).text_size(px(11.)).text_color(t.text_faint)))
            .child(div().flex().items_center().gap(px(6.))
                .child(line(label, t.text_muted).flex_1().min_w_0())
                .when(count > 1, |d| d
                    .child(step("animation-prev", tr("Previous"), "←", -1, cx))
                    .child(step("animation-next", tr("Next"), "→", 1, cx))))
            .children(error.map(|e| div().flex().flex_col()
                .child(div().text_size(px(11.)).text_color(t.danger).child(SharedString::from(tr_error(&e))))
                .child(div().text_size(px(11.)).text_color(t.text_faint).child(tr("Another skeleton or model can be picked under Animation reference.")))))
    }

    /// Sends the view if it changed and takes a new picture; false once the
    /// model is no longer shown.
    fn poll_model(&mut self, id: u32, cx: &mut Context<Self>) -> bool {
        let Some(m) = self.model.as_mut().filter(|m| m.id == id) else { return false };
        let Some(r) = self.renderer.as_ref() else { return false };
        let (b, scale, bg) = m.area.get();
        let mut v = m.view;
        v.width = ((f32::from(b.size.width) * scale).round() as u32).min(4096);
        v.height = ((f32::from(b.size.height) * scale).round() as u32).min(4096);
        v.background = bg;
        v.floor_grid = true;
        if m.sent != Some(v) {
            r.view(v);
            m.sent = Some(v);
        }
        let mut changed = false;
        if let Some(player) = m.playback.as_mut() {
            let mut state = player.latest.lock().unwrap();
            if state.error.is_some() { player.paused = true; }
            if let Some(pose) = state.pose.take() {
                r.pose(m.shown, pose);
                changed = true;
            }
            // A cutscene looks through its own camera.
            if let Some(shot) = state.camera {
                let back = -glam::Vec3::from(shot.forward).normalize_or(glam::Vec3::Y);
                m.view.look_from = Some(shot.eye);
                m.view.yaw = back.y.atan2(back.x);
                m.view.pitch = back.z.clamp(-1., 1.).asin();
                m.view.fov = shot.fov.to_radians();
            }
            if state.error != m.playback_error {
                m.playback_error = state.error.clone();
                changed = true;
            }
        }
        if let Some(mut f) = r.take_frame().filter(|f| f.model == m.shown) {
            // The empty background goes clear, for the stage's grid and PNG captures.
            let key = bg.map(|c| (c * 255.).round() as i32);
            for p in f.bgra.chunks_exact_mut(4) {
                p.swap(0, 2); // BGRA -> RGBA for wgpui RenderImage
                if (0..3).all(|k| (i32::from(p[k]) - key[k]).abs() <= 1) {
                    p.copy_from_slice(&[0; 4]);
                }
            }
            if let Some(img) = image::RgbaImage::from_raw(f.width, f.height, f.bgra) {
                if let Some(old) = m.image.replace(Arc::new(RenderImage::new(vec![image::Frame::new(img)]))) {
                    self.stale.push(old);
                }
                m.ms = f.ms;
                changed = true;
            }
        }
        if m.error.is_none()
            && let Some(e) = r.error()
        {
            m.error = Some(e.into());
            changed = true;
        }
        if changed {
            cx.notify();
        }
        self.request_strip_previews(cx);
        true
    }
}

struct TexView {
    id: u32,
    index: usize,
    /// Which layer of an array or cube map, and which mip.
    layer: u32,
    mip: u32,
    /// Blue rebuilt from red and green.
    normal: bool,
    /// The channel and normal map choice the picture was made with.
    shown: (channels_ui::Channel, bool),
    /// The decoded layer: RGBA, width, height.
    rgba: Option<Arc<(Vec<u8>, u32, u32)>>,
    /// The picture once decoded, or why it was not.
    image: Option<Result<Arc<RenderImage>, SharedString>>,
}

struct Sounds {
    id: u32,
    bank: Option<Arc<sound::Bank>>,
    error: Option<SharedString>,
    index: usize,
    /// All the bank's tracks are shown, as one.
    together: bool,
    /// The shown sound, once decoded (or why it was not).
    clip: Option<Result<Arc<Clip>, SharedString>>,
    peaks: Vec<(f32, f32)>,
    voice: Option<Voice>,
    /// Where the waveform was painted, for clicks.
    wave: Rc<Cell<Bounds<Pixels>>>,
    /// Position (1/30 s) and paused as last drawn.
    seen: (u64, bool),
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

impl Chomp {
    /// Into and out of full screen, for the selected entry's video.
    fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_video = self.video.as_ref().is_some_and(|v| Some(v.id) == self.current_id() && v.player.is_some());
        self.fullscreen = !self.fullscreen && has_video;
        if window.is_fullscreen() != self.fullscreen {
            window.toggle_fullscreen();
        }
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    fn video_view(&self, t: &Theme, v: &Video, box_h: f32, full: bool, cx: &mut Context<Self>) -> Div {
        let screen = div().h(px(box_h)).rounded(px(4.)).border_1().border_color(t.border).bg(gpui::black()).overflow_hidden();
        let error = v.error.clone().or_else(|| v.player.as_ref().and_then(|p| p.error()).map(Into::into));
        if let Some(e) = error {
            return div().child(screen.p(px(12.)).child(div().text_color(t.danger).text_size(px(12.)).child(e)));
        }
        let Some(p) = v.player.as_ref() else { return div() };
        let info = p.info().unwrap_or_default();
        let fps = if info.fps > 0. { info.fps } else { 30. };
        let pos = p.position();
        let frac = if info.frames > 1 { pos as f32 / (info.frames - 1) as f32 } else { 0. };
        let img = v.image.clone();
        let picture = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let Some(img) = img else { return };
                let sz = img.size(0);
                let (iw, ih) = (i32::from(sz.width) as f32, i32::from(sz.height) as f32);
                let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                if iw <= 0. || ih <= 0. {
                    return;
                }
                // Fit inside, centered.
                let k = (bw / iw).min(bh / ih);
                let (w, h) = (iw * k, ih * k);
                let origin = point(bounds.origin.x + px((bw - w) / 2.), bounds.origin.y + px((bh - h) / 2.));
                let _ = window.paint_image(Bounds::new(origin, size(px(w), px(h))), Corners::default(), img, 0, false);
            },
        )
        .size_full();
        let bar = v.bar.clone();
        let frames = info.frames;
        let playing = !p.paused();
        let label = if p.ended() { tr("Replay") } else if playing { tr("Pause") } else { tr("Play") };
        let color = t.kind_color(AssetKind::Video);
        // Full screen sits over the picture, where the eye already is.
        let expand = ui::plate(t)
            .id("fullscreen")
            .absolute()
            .top(px(8.))
            .right(px(8.))
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(26.))
            .px(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .child(ui::display(t, if full { tr("Exit full screen") } else { tr("Full screen") }, 11.))
            .child(ui::key_dim(t, "F"))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_fullscreen(window, cx)));
        // One frame back or forward; it pauses first, so the picture stays.
        let step = |id: &'static str, icon: &'static str, by: i64, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(28.))
                .rounded(px(2.))
                .border_1()
                .border_color(t.border_strong)
                .cursor_pointer()
                .hover(|s| s.bg(t.bg_raised))
                .child(ui::icon(icon, 14., t.text))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(p) = this.video.as_ref().and_then(|v| v.player.as_ref()) {
                        if !p.paused() && !p.ended() {
                            p.toggle();
                        }
                        let last = p.info().map_or(0, |i| i.frames.saturating_sub(1)) as i64;
                        p.seek((p.position() as i64 + by).clamp(0, last) as u32);
                    }
                    cx.notify();
                }))
        };
        let seek = div()
            .id("seek")
            .relative()
            .w_full()
            .h(px(14.))
            .flex()
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(6.))
                    .rounded(px(3.))
                    .bg(t.bg_overlay)
                    .child(div().absolute().left_0().top_0().h_full().rounded(px(3.)).bg(color).w(relative(frac))),
            )
            .child(div().absolute().top(px(1.)).h(px(12.)).w(px(12.)).rounded(px(6.)).bg(t.text).left(relative(frac)).ml(px(-6.)))
            .child({
                let bar = bar.clone();
                canvas(move |b, _, _| bar.set(b), |_, _, _, _| ()).absolute().size_full()
            })
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    let b = bar.get();
                    let w = f32::from(b.size.width);
                    if w <= 0. || frames == 0 {
                        return;
                    }
                    let f = (f32::from(e.position.x - b.origin.x) / w).clamp(0., 1.);
                    if let Some(p) = this.video.as_ref().and_then(|v| v.player.as_ref()) {
                        p.seek((f * (frames - 1) as f32).round() as u32);
                    }
                    cx.notify();
                }),
            );
        let row = |label: &str, value: String| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .py(px(6.))
                .border_b_1()
                .border_color(t.border)
                .child(ui::display(t, label, 12.).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint))
                .child(ui::mono(t, value).min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(screen.relative().child(picture).children(self.subtitle_overlay(v, pos as f64 / fps, box_h)).child(expand))
            .child(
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
                            .justify_between()
                            .child(
                                ui::mono(t, format!("{} / {}", clock(pos as f64 / fps), clock(frames as f64 / fps)))
                                    .text_size(px(11.))
                                    .text_color(t.text_faint),
                            )
                            .child(ui::mono(t, trf("Frame {} / {}", &[&group(pos as usize), &group(frames as usize)])).text_size(px(11.)).text_color(color)),
                    )
                    .child(seek)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(step("frame-back", "icons/chevron-left.svg", -1, cx))
                            .child(
                                ui::button(t, "play", label, Variant::Neutral)
                                    .h(px(28.))
                                    .px(px(10.))
                                    .bg(t.text)
                                    .text_color(t.text_on_light)
                                    .hover(|s| s.bg(t.text_muted))
                                    .child(ui::key(t, tr("Space")).bg(t.text_on_light).text_color(t.text))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_play(cx))),
                            )
                            .child(step("frame-forward", "icons/chevron-right.svg", 1, cx))
                            .child(ui::spacer())
                            .children(self.subtitle_controls(t, v, cx)),
                    )
                    .child(self.video_controls(t, cx)),
            )
            .when(!full, |d| {
                d.child(row(
                    tr("Video"),
                    trf("{}×{} · {} fps · {} frames", &[&info.width, &info.height, &dec(fps as f64, 2), &group(frames as usize)]),
                ))
                .child(row(
                    tr("Audio track"),
                    match info.audio {
                        Some((rate, ch)) => trf("{} Hz, {} channels", &[&rate, &ch]),
                        None => tr("no audio").into(),
                    },
                ))
            })
    }
}

impl Chomp {
    fn sound_view(&self, t: &Theme, s: &Sounds, box_h: f32, cx: &mut Context<Self>) -> Div {
        let fill = self.pane_h[Pane::Tracks as usize].is_some() && s.bank.as_ref().is_some_and(|b| b.sounds.len() > 1);
        // A wave reads at any height; a tall one only pushes the controls down.
        let frame = || {
            let frame = div().overflow_hidden();
            if fill { frame.flex_1().min_h(px(80.)).max_h(px(WAVE_H)) } else { frame.h(px(box_h.min(WAVE_H))) }
        };
        let panel = || div().flex().flex_col().gap(px(8.)).p(px(12.)).rounded(px(4.)).border_1().border_color(t.border).bg(t.bg_app);
        let note = |text: SharedString, color| frame().p(px(4.)).child(div().text_color(color).text_size(px(12.)).child(text));
        if let Some(e) = s.error.clone() {
            return div().child(panel().child(note(e, t.danger)));
        }
        let Some(bank) = s.bank.as_ref() else { return div().child(panel().child(note(tr("Opening sound bank…").into(), t.text_faint))) };
        let n = bank.sounds.len();
        let snd = &bank.sounds[s.index];
        let wave: AnyElement = match &s.clip {
            None => note(tr("Decoding…").into(), t.text_faint).into_any_element(),
            Some(Err(e)) => note(e.clone(), t.danger).into_any_element(),
            Some(Ok(_)) => {
                let peaks = s.peaks.clone();
                let frac = s.voice.as_ref().map_or(0., |v| (v.secs() / v.clip.secs().max(1e-9)) as f32);
                let (fg, played, head) = (t.border_strong, t.kind_color(AssetKind::Audio), t.accent);
                let (cell, segment) = (s.wave.clone(), self.segment);
                frame()
                    .id("wave")
                    .cursor_pointer()
                    .child(
                        canvas(
                            move |b, _, _| cell.set(b),
                            move |bounds, _, window, _| {
                                let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                                if peaks.is_empty() || bw <= 0. {
                                    return;
                                }
                                let mid = bh / 2.;
                                let top = peaks.iter().fold(1e-6f32, |m, &(lo, hi)| m.max(-lo).max(hi));
                                // Bars 4 px wide, 2 px apart, each as tall as the loudest peak it covers.
                                let cols = ((bw / 6.) as usize).max(1);
                                for x in 0..cols {
                                    let from = x * peaks.len() / cols;
                                    let to = ((x + 1) * peaks.len() / cols).clamp(from + 1, peaks.len());
                                    let amp = peaks[from..to].iter().fold(0f32, |m, &(lo, hi)| m.max(-lo).max(hi)) / top;
                                    let h = (amp * (bh - 14.)).max(3.);
                                    let color = if (x as f32 + 0.5) / cols as f32 <= frac { played } else { fg };
                                    let o = point(bounds.origin.x + px(x as f32 * 6.), bounds.origin.y + px(mid - h / 2.));
                                    window.paint_quad(gpui::fill(Bounds::new(o, size(px(4.), px(h))), color));
                                }
                                if let Some((a, b)) = segment {
                                    let from = point(bounds.origin.x + px(a * bw), bounds.origin.y);
                                    window.paint_quad(gpui::fill(Bounds::new(from, size(px((b - a) * bw), px(bh))), head.opacity(0.2)));
                                }
                                let o = point(bounds.origin.x + px(frac * bw - 1.), bounds.origin.y);
                                window.paint_quad(gpui::fill(Bounds::new(o, size(px(2.), px(bh))), head));
                                let mut dot = gpui::fill(Bounds::new(point(o.x - px(4.), o.y), size(px(10.), px(10.))), head);
                                dot.corner_radii = Corners::all(px(5.));
                                window.paint_quad(dot);
                            },
                        )
                        .size_full(),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                            let Some(s) = this.sounds.as_ref() else { return };
                            let b = s.wave.get();
                            let w = f32::from(b.size.width);
                            if let (Some(v), true) = (s.voice.as_ref(), w > 0.) {
                                v.seek(f32::from(e.position.x - b.origin.x) / w);
                                cx.notify();
                            }
                        }),
                    )
                    .into_any_element()
            }
        };
        let (pos, len, label) = match s.voice.as_ref() {
            Some(v) => (v.secs(), v.clip.secs(), if v.ended() { tr("Replay") } else if v.paused.load(std::sync::atomic::Ordering::Relaxed) { tr("Play") } else { tr("Pause") }),
            None => (0., 0., tr("Play")),
        };
        let together = s.together;
        let info = match &s.clip {
            Some(Ok(c)) if together => trf("{} tracks together · {} Hz · {} s", &[&n, &c.rate, &dec(c.secs() as f64, 1)]),
            Some(Ok(c)) => format!("{} · {} Hz · {} · {} s", sound::codec_name(snd.codec), c.rate, if c.channels == 2 { tr("stereo") } else { "mono" }, dec(c.secs() as f64, 1)),
            _ => format!("{} · {} Hz", sound::codec_name(snd.codec), snd.rate),
        };
        let tracks = (n > 1).then(|| self.track_list(t, s, bank.clone(), cx));
        let step = |id: &'static str, icon: &'static str, by: isize, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(2.))
                .border_1()
                .border_color(t.border_strong)
                .cursor_pointer()
                .hover(|d| d.bg(t.bg_raised))
                .child(ui::icon(icon, 14., t.text))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.step_sound(by, cx)))
        };
        let row = |label: &str, value: String| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .py(px(6.))
                .border_b_1()
                .border_color(t.border)
                .child(ui::display(t, label, 12.).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint))
                .child(ui::mono(t, value).min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .child(
                panel()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(ui::mono(t, tr("Click the wave to seek")).text_size(px(11.)).text_color(t.text_muted))
                            .child(
                                ui::mono(t, format!("{} / {}", clock(pos), clock(len))).text_size(px(11.)).text_color(t.text_faint),
                            ),
                    )
                    .child(wave),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.bg_app)
                    .child(
                        ui::button(t, "play", label, Variant::Neutral)
                            .h(px(32.))
                            .px(px(12.))
                            .bg(t.text)
                            .text_color(t.text_on_light)
                            .hover(|s| s.bg(t.text_muted))
                            .child(ui::key(t, tr("Space")).bg(t.text_on_light).text_color(t.text))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_play(cx))),
                    )
                    .child(ui::spacer())
                    .children((n > 1).then(|| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child(tr("Sound in the bank")))
                            .child(step("prev-sound", "icons/chevron-left.svg", -1, cx))
                            .child(ui::mono(t, format!("{} / {}", group(s.index + 1), group(n))))
                            .child(step("next-sound", "icons/chevron-right.svg", 1, cx))
                    })),
            )
            .child(self.audio_controls(t, cx))
            .child(
                div()
                    .child(row(tr("Format"), info))
                    .child(row(tr("Sound id"), format!("{:08x}", snd.id))),
            )
            .children(tracks.into_iter().flatten())
    }

    /// The bank's sounds, to pick one; where they are tracks, all together too.
    fn track_list(&self, t: &Theme, s: &Sounds, bank: Arc<sound::Bank>, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let first = usize::from(bank.channels);
        let rows = bank.sounds.len() + first;
        let shown = if s.together { 0 } else { s.index + first };
        let (text, faint, picked_bg, picked_text, hover) = (t.text, t.text_faint, t.text, t.text_on_light, t.bg_overlay);
        let mono = t.font_mono.clone();
        let list = uniform_list(
            "tracks",
            rows,
            cx.processor(move |_this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|row| {
                        let picked = row == shown;
                        let track = row.checked_sub(first);
                        let (name, about): (String, String) = match track {
                            None => (tr("All tracks").into(), trf("{} together", &[&group(bank.sounds.len())])),
                            Some(i) => {
                                let sound = &bank.sounds[i];
                                let (channels, secs) = sound::shape(&bank.bytes, sound);
                                let stereo = if channels == 2 { tr("stereo") } else { "mono" };
                                (format!("{:>3}  {:08x}", i + 1, sound.id), format!("{} · {} · {}", sound::codec_name(sound.codec), stereo, clock(secs)))
                            }
                        };
                        div()
                            .id(("track", row))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .w_full()
                            .h(px(26.))
                            .px(px(8.))
                            .rounded(px(2.))
                            .cursor_pointer()
                            .text_size(px(11.))
                            .font_family(mono.clone())
                            .whitespace_nowrap()
                            .when(picked, |d| d.bg(picked_bg))
                            .when(!picked, |d| d.hover(move |s| s.bg(hover)))
                            .child(div().flex_1().min_w_0().overflow_hidden().text_color(if picked { picked_text } else { text }).child(name))
                            .child(div().flex_none().text_color(if picked { picked_text } else { faint }).child(about))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let Some(s) = this.sounds.as_mut() else { return };
                                let together = track.is_none();
                                let i = track.unwrap_or(s.index);
                                if s.together == together && (together || s.index == i) {
                                    this.toggle_play(cx);
                                } else {
                                    s.together = together;
                                    this.pick_sound(i, cx);
                                }
                            }))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.tracks_scroll)
        .size_full()
        .p(px(4.))
        .pr(px(12.));
        self.pane(t, Pane::Tracks, None, list, cx)
    }
}

/// A count short enough for a card: 940, 12.4k, 223k, 1.2M.
fn compact(n: usize) -> String {
    let (v, unit) = match n {
        1_000_000.. => (n as f64 / 1e6, "M"),
        1_000.. => (n as f64 / 1e3, "k"),
        _ => return group(n),
    };
    let s = if v < 10. { format!("{v:.1}") } else { format!("{v:.0}") };
    let s = if i18n::lang() == i18n::Lang::Pt { s.replace('.', ",") } else { s };
    format!("{s}{unit}")
}

fn cancel_index_button(t: &Theme, id: &'static str, cx: &mut Context<Chomp>) -> Stateful<Div> {
    ui::button(t, id, tr("Cancel indexing"), Variant::Secondary)
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_indexing(cx)))
}

/// About how long the steps of opening an installation take, in
/// milliseconds: only their ratios matter, for one progress bar over all.
const PREPARE_MS: f32 = 1500.;
const CATALOG_MS: f32 = 2000.;

/// Reading `bytes` of archives, `cached` of them with their formats kept: about
/// 0.65 s for 150 GB kept, 30 s for 150 GB not.
fn archive_ms(cached: u64, bytes: u64) -> f32 {
    const MB: f32 = (1u64 << 20) as f32;
    let fresh = bytes.saturating_sub(cached);
    cached as f32 / MB * 0.0042 + fresh as f32 / MB * 0.195
}

/// The tallest a sound's wave is drawn.
const WAVE_H: f32 = 160.;

fn loading_track(t: &Theme, animation_id: &'static str, progress: Option<f32>) -> Div {
    let fill = progress.filter(|&value| value > 0.);
    div()
        .w_full()
        .h(px(12.))
        .overflow_hidden()
        .bg(t.border)
        .child(
            div()
                .relative()
                .h_full()
                .w(relative(fill.unwrap_or(1.)))
                .overflow_hidden()
                .when(fill.is_some(), |bar| bar.bg(t.accent))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .h_full()
                        .w(relative(0.32))
                        .bg(if fill.is_some() { t.accent_hover } else { t.accent })
                        .with_animation(
                            animation_id,
                            Animation::new(Duration::from_millis(1550)).repeat(),
                            |bar, progress| bar.left(relative(progress * 1.32 - 0.32)),
                        ),
                ),
        )
}

fn empty(t: &Theme, icon: &'static str, title: &str, body: &str) -> Div {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .p(px(24.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(56.))
                .rounded(px(28.))
                .bg(t.icon_disc)
                .child(ui::icon(icon, 26., t.text_muted)),
        )
        .child(ui::display(t, title, 20.))
        .child(div().text_color(t.text_muted).text_size(px(13.)).child(body.to_string()))
}



/// The start of the word before `at` (spaces before it skipped), for ctrl+left.
fn word_start(q: &str, at: usize) -> usize {
    let s = q[..at].trim_end();
    s.rfind(' ').map_or(0, |i| i + 1)
}

/// The end of the word after `at` (spaces before it skipped), for ctrl+right.
fn word_end(q: &str, at: usize) -> usize {
    let rest = &q[at..];
    let skip = rest.len() - rest.trim_start().len();
    at + skip + rest[skip..].find(' ').unwrap_or(rest.len() - skip)
}

#[cfg(test)]
mod tests {
    #[test]
    fn caret_jumps_by_words() {
        let q = "texto: suspect  bicycle";
        assert_eq!(super::word_start(q, q.len()), 16);
        assert_eq!(super::word_start(q, 16), 7);
        assert_eq!(super::word_start(q, 3), 0);
        assert_eq!(super::word_end(q, 0), 6);
        assert_eq!(super::word_end(q, 6), 14);
        assert_eq!(super::word_end(q, 14), q.len());
    }

    #[test]
    fn reads_bytes() {
        let b = [0x41, 0x00, 0x00, 0x80, 0x3f, 0, 0, 0];
        let v = super::inspect(&b, 1);
        assert_eq!(v[0].1, "0x1 · 1");
        assert!(v.iter().any(|(k, s)| *k == "float" && s.starts_with("1 (LE)")));
        assert_eq!(super::inspect(&b, 7).len(), 3); // offset, byte, text
    }

    #[test]
    fn splits_text() {
        let l = super::text_lines(b"\xef\xbb\xbfa\tb\r\nsecond").unwrap();
        assert_eq!(l, vec!["a    b".into(), gpui::SharedString::from("second")]);
        assert!(super::text_lines(&[0u8, 1, 2, 3]).is_none());
    }
}

/// 49197 -> "49k", 813 -> "813".
fn short_count(n: usize) -> String {
    if n >= 10_000 { format!("{}k", n / 1000) } else { n.to_string() }
}



#[test]
fn spreads_one_set_of_coordinates_over_another() {
    // The lower left half of the picture, shown twice as large on the other set.
    let map = spread_map(&[[[0.0, 0.0, 0.0, 0.0, 0.0], [0.5, 0.0, 1.0, 0.0, 1.0], [0.0, 0.5, 0.0, 1.0, 0.0]]], 32, 32);
    assert_eq!(map[2 * 32 + 3], [7.0, 5.0, 0.21875]);
    assert!(map[31 * 32 + 20][0].is_nan() && map[12 * 32 + 12][0].is_nan());
    assert!(!map[18][0].is_nan());
}
