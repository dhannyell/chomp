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
mod bvh_ui;
mod channels_ui;
mod export_ui;
mod floating_preview;
mod mods_ui;
mod search_ui;
mod subs_ui;
mod texture_export_ui;
mod thumbnails;

actions!(chomp, [SelectPrev, SelectNext, PageUp, PageDown, FocusSearch, Escape, Open, Replace, Extract, FindInGame, TogglePlay, ToggleFullscreen, WorldFullscreen, WorldMap, PrevSound, NextSound]);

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
        KeyBinding::new("space", TogglePlay, Some("Results")),
        KeyBinding::new("f", WorldFullscreen, Some("World")),
        KeyBinding::new("m", WorldMap, Some("World")),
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
    /// A scrollbar's thumb: which list, the pointer's y and the list's offset when grabbed.
    Thumb(Bar, f32, f32),
    /// Selecting in the search box.
    Search,
    FloatingPreview { start: gpui::Point<Pixels>, bounds: floating_preview::PreviewBounds, resize: bool },
    /// The edge above a viewer's list: the pointer's y and the list's height
    /// when grabbed.
    Pane(Pane, f32, f32),
}

/// A list under a viewer, whose height the user can drag.
#[derive(Clone, Copy, PartialEq)]
enum Pane {
    /// A sound bank's sounds.
    Tracks,
    /// A dictionary's textures.
    Textures,
    /// The textures a model in the 3D view uses.
    ModelTextures,
}

impl Pane {
    /// What the height is saved as.
    fn name(self) -> &'static str {
        match self {
            Pane::Tracks => "tracks",
            Pane::Textures => "textures",
            Pane::ModelTextures => "model-textures",
        }
    }
}

/// The least a list under a viewer keeps: three rows.
const PANE_MIN: f32 = 90.;

#[derive(Clone, Copy, PartialEq)]
enum Bar {
    Results,
    Viewer,
    Pane(Pane),
}

/// Panel widths and what fits, from the window width. Panels shrink in steps
/// and drop what does not fit instead of being cut at the window edge.
#[derive(Clone, Copy)]
struct Layout {
    w: f32,
    tree: Option<f32>,
    detail: f32,
    /// The results list's width.
    list: f32,
    col_size: bool,
    col_format: bool,
}

impl Layout {
    /// `tree` and `detail` are the widths the user dragged the panels to.
    fn of(window: &Window, tree_pref: Option<f32>, detail_pref: Option<f32>) -> Self {
        let w = f32::from(window.viewport_size().width);
        let tree = if w >= 1500. {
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
        let room = |tree: Option<f32>, detail: f32| w - RAIL - tree.unwrap_or(0.) - detail - 2. * SPLIT;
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
    model_textures_scroll: UniformListScrollHandle,
    /// The heights the user dragged the viewers' lists to, and where each
    /// list was last painted.
    pane_h: [Option<f32>; 3],
    pane_box: [Rc<Cell<Bounds<Pixels>>>; 3],
    /// The selected model's 3D view, and the GPU thread that draws it
    /// (started on the first model, kept for the next ones).
    model: Option<ModelView>,
    renderer: Option<chomp_render::Viewer>,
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
    /// The format menu is open.
    formats_open: bool,
    view_options_open: bool,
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
    /// Where the clock slider was last laid out.
    map_hour_bar: Rc<Cell<Bounds<Pixels>>>,
    map_water: bool,
    map_resolution: u8,
    map_aa: u8,
    map_shadows: u8,
    map_gtao: bool,
    map_clouds: bool,
    map_vsync: bool,
    map_show_interiors: bool,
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
    refs_busy: bool,
    /// The text inside the entries, once read (cached per archive file).
    text: Option<Arc<chomp_vfs::textindex::TextIndex>>,
    text_busy: bool,
    /// With a `text:` search: each result's first matching line.
    text_hits: HashMap<u32, u32>,
    counts: Counts,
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
            model_textures_scroll: UniformListScrollHandle::new(),
            pane_h: [Pane::Tracks, Pane::Textures, Pane::ModelTextures].map(|p| settings::height(p.name())),
            pane_box: Default::default(),
            model: None,
            renderer: None,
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
            drag: None,
            cols: 1,
            grid: false,
            list_size: DEFAULT_THUMB_SIZE,
            grid_size: DEFAULT_THUMB_SIZE,
            sort_by: SortBy::Archive,
            sort_descending: false,
            thumbnails: Default::default(),
            formats_open: false,
            view_options_open: false,
            export_menu: None,
            glb_pieces: Vec::new(),
            world: None,
            map_fidelity: settings::fidelity("map_fidelity"),
            map_time_of_day: 0,
            map_weather: 0,
            map_hour: lighting::PRESET_HOURS[0],
            map_weather_name: lighting::PRESET_WEATHERS[0].to_string(),
            map_hour_bar: Default::default(),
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
            text: None,
            text_busy: false,
            text_hits: HashMap::new(),
            counts: Counts::default(),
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
                    let text = chomp_vfs::textindex::Job::new(&ix, &settings::text_langs());
                    if cancel_worker.load(Ordering::Relaxed) {
                        return Ok(None);
                    }
                    Ok(Some((Library::build_with(install, ix, &progress.catalog), job, text)))
                })
                .await;
            this.update(cx, |this, cx| {
                if !this.indexing.as_ref().is_some_and(|job| Arc::ptr_eq(&job.cancelled, &cancelled)) {
                    return;
                }
                this.indexing = None;
                match lib {
                    Ok(Some((lib, job, text))) => {
                        if remember {
                            let _ = settings::set_game_dir(&lib.install.root);
                        }
                        this.clear_thumbnails();
                        let first_installation = this.lib.is_none();
                        this.lib = Some(Arc::new(lib));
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
                        this.refs = None;
                        this.start_refs(job, cx);
                        this.text = None;
                        this.text_hits.clear();
                        this.start_text(text, cx);
                        this.selected = None;
                        this.tree_sel = None;
                        this.expanded.clear();
                        this.set_preview(None, cx);
                        // A fresh catalog may reuse the same entry IDs.
                        this.clear_media();
                        this.renderer = None;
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

    /// Finds which entries cite which, off the UI thread (cached after the first time).
    fn start_refs(&mut self, job: chomp_vfs::refs::Job, cx: &mut Context<Self>) {
        let lib = self.lib.clone();
        self.refs_busy = true;
        cx.spawn(async move |this, cx| {
            let t = Instant::now();
            let refs = cx.background_executor().spawn(async move { job.run() }).await;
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

    fn scope_name(&self) -> SharedString {
        match (self.tree_sel, &self.lib) {
            (Some(n), Some(l)) => l.tree.nodes[n as usize].name.clone(),
            _ => tr("All archives").into(),
        }
    }

    /// Plain substring search plus `tipo:` filters, over every row. The time
    /// is shown in the prompt bar: this is the budget the real index has to beat.
    fn refilter(&mut self) {
        self.anchor = None;
        let t = Instant::now();
        let mut kind = None;
        let mut family: Option<Option<u16>> = None;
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
                family = Some(self.family_of(f).map(|i| i as u16));
            } else if let Some(k) = Word::Type.value(&w) {
                kind = kind_of_word(k);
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
        let text_on = text_words.as_ref().is_some_and(|w| !w.is_empty());
        if let (Some(tw), Some(text)) = (text_words.as_ref().filter(|w| !w.is_empty()), &self.text) {
            for h in text.search(tw) {
                self.text_hits.entry(h.item).or_insert(h.line);
            }
        }
        for (i, a) in self.assets().iter().enumerate() {
            if !words.is_empty() && self.lib.as_ref().is_some_and(|lib| !lib.matches_words(a, &words)) {
                continue;
            }
            if text_on && !self.text_hits.contains_key(&(i as u32)) {
                continue;
            }
            let kind_ok = kind.is_none_or(|k| a.kind == k);
            let family_ok = family.is_none_or(|f| f == Some(a.family));
            let in_scope = range.contains(&a.archive);
            if in_scope && family_ok {
                counts.kinds[a.kind as usize] += 1;
            }
            if in_scope && kind_ok {
                if let Some(c) = counts.families.get_mut(a.family as usize) {
                    *c += 1;
                }
            }
            if kind_ok && family_ok {
                if let Some(c) = per_node.get_mut(a.archive as usize) {
                    *c += 1;
                }
                if in_scope {
                    hits.push(i as u32);
                }
            }
        }
        if kind.is_some() || family.is_some() || !words.is_empty() || text_on {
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
    }

    /// The family a query word names, in either language.
    fn family_of(&self, word: &str) -> Option<usize> {
        self.lib.as_ref()?.families.iter().position(|x| x.slug == word || slug(&tr_label(&x.name)) == word)
    }

    /// Sets the query's `word` to `value`, or removes it when it already is.
    fn toggle_query_word(&mut self, word: Word, value: &str) {
        let tag = format!("{}{value}", word.prefix());
        let had = self.query.split_whitespace().any(|w| w.to_lowercase() == tag.to_lowercase());
        let mut words: Vec<String> = self.query.split_whitespace().filter(|w| word.value(&w.to_lowercase()).is_none()).map(String::from).collect();
        if !had {
            words.push(tag);
        }
        self.query = words.join(" ");
        self.refilter();
    }

    fn layout(&self, window: &Window) -> Layout {
        Layout::of(window, self.tree_w, self.detail_w)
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
            Drag::Tree => self.tree_w = Some((x - RAIL - SPLIT / 2.).clamp(160., 600.)),
            Drag::Detail => self.detail_w = Some((w - x - SPLIT / 2.).clamp(300., 1400.)),
            Drag::Search => self.search_drag(e.position),
            Drag::FloatingPreview { start, bounds, resize } => {
                self.floating_preview = Some(bounds.dragged(e.position - start, resize, window.viewport_size()));
            }
            Drag::Pane(pane, grab, start) => self.pane_h[pane as usize] = Some((start + grab - f32::from(e.position.y)).clamp(PANE_MIN, 2000.)),
            Drag::Thumb(bar, grab, start) => {
                let h = self.bar_handle(bar).0.borrow().base_handle.clone();
                let (view, max) = (f32::from(h.bounds().size.height), f32::from(h.max_offset().height));
                if view > 0. && max > 0. {
                    let thumb = (view * view / (view + max)).max(24.);
                    let k = max / (view - thumb).max(1.);
                    let y = (start + (f32::from(e.position.y) - grab) * k).clamp(0., max);
                    h.set_offset(point(h.offset().x, px(-y)));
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
            _ => {}
        }
    }

    fn bar_handle(&self, bar: Bar) -> &UniformListScrollHandle {
        match bar {
            Bar::Results => &self.list,
            Bar::Viewer => &self.viewer_scroll,
            Bar::Pane(Pane::Tracks) => &self.tracks_scroll,
            Bar::Pane(Pane::Textures) => &self.textures_scroll,
            Bar::Pane(Pane::ModelTextures) => &self.model_textures_scroll,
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

    /// A vertical scrollbar over the right edge of a list: shows where the
    /// view is, and its thumb or track can be dragged or clicked.
    fn scrollbar(&self, t: &Theme, bar: Bar, cx: &mut Context<Self>) -> AnyElement {
        let h = self.bar_handle(bar).0.borrow().base_handle.clone();
        let (view, max, off) = (f32::from(h.bounds().size.height), f32::from(h.max_offset().height), -f32::from(h.offset().y));
        if view <= 0. || max <= 0. {
            return div().into_any_element();
        }
        let thumb = (view * view / (view + max)).max(24.);
        let top = off / max * (view - thumb);
        let held = matches!(self.drag, Some(Drag::Thumb(b, ..)) if b == bar);
        div()
            .id(match bar {
                Bar::Results => "bar-results",
                Bar::Viewer => "bar-viewer",
                Bar::Pane(Pane::Tracks) => "bar-tracks",
                Bar::Pane(Pane::Textures) => "bar-textures",
                Bar::Pane(Pane::ModelTextures) => "bar-model-textures",
            })
            .absolute()
            .top_0()
            .right_0()
            .w(px(10.))
            .h_full()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                    let h = this.bar_handle(bar).0.borrow().base_handle.clone();
                    let b = h.bounds();
                    let (view, max) = (f32::from(b.size.height), f32::from(h.max_offset().height));
                    let thumb = (view * view / (view + max)).max(24.);
                    let off = -f32::from(h.offset().y);
                    let top = off / max.max(1.) * (view - thumb);
                    let y = f32::from(e.position.y - b.origin.y);
                    // On the track: jump so the thumb centers there, then drag.
                    let start = if y < top || y > top + thumb {
                        let o = ((y - thumb / 2.) / (view - thumb).max(1.) * max).clamp(0., max);
                        h.set_offset(point(h.offset().x, px(-o)));
                        o
                    } else {
                        off
                    };
                    this.drag = Some(Drag::Thumb(bar, f32::from(e.position.y), start));
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .right(px(2.))
                    .top(px(top))
                    .w(px(6.))
                    .h(px(thumb))
                    .rounded(px(3.))
                    .bg(if held { t.text_muted } else { t.text_faint.opacity(0.6) }),
            )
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
        self.selected.and_then(|s| self.hits.get(s)).map(|&i| &self.assets()[i as usize])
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
    /// What the text is, when it is not the file as is.
    note: Option<SharedString>,
    error: Option<SharedString>,
    /// Formats drawn as a picture (heightmaps), with a caption.
    picture: Option<(Arc<RenderImage>, SharedString)>,
    /// A texture dictionary's textures; `bytes` holds their pixels.
    textures: Option<Arc<Vec<chomp_vfs::texture::Texture>>>,
}

const KINDS: [AssetKind; 8] = [AssetKind::Texture, AssetKind::Model, AssetKind::Assembly, AssetKind::Animation, AssetKind::Audio, AssetKind::Video, AssetKind::Data, AssetKind::Archive];

/// The query's filter words, "type:texture" and "format:clip-dictionary",
/// read in either language and written in the interface's.
#[derive(Clone, Copy)]
enum Word {
    Type,
    Format,
    Text,
}

impl Word {
    fn prefixes(self) -> [&'static str; 2] {
        match self {
            Word::Type => ["type:", "tipo:"],
            Word::Format => ["format:", "formato:"],
            Word::Text => ["text:", "texto:"],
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
        AssetKind::Assembly => tr("assembly"),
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
        "assembly" | "conjunto" => AssetKind::Assembly,
        _ => return None,
    })
}

/// How many entries each filter choice would show, as of the last filtering.
#[derive(Default)]
struct Counts {
    /// Per type, in the scope, with the other filters.
    kinds: [u32; 8],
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

impl Preview {
    fn load(path: std::path::PathBuf, a: &Asset, limit: u64) -> Self {
        let want = a.size.min(limit);
        let whole = want == a.size;
        let raw_len = if whole { a.stored } else { a.stored.min(want + want / 4 + 64) };
        let decoded = chomp_vfs::read_stored(&path, a.offset, raw_len)
            .map_err(|e| e.to_string())
            .and_then(|raw| chomp_vfs::decode(&raw, want).map_err(|e| tr_error(&e.0)));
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
                let (lines, note) = if a.format.contains("clip dictionary") {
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
                Self { bytes: Arc::new(b), whole, lines: lines.map(Arc::new), note, error: None, picture, textures }
            }
            Err(e) => Self { bytes: Default::default(), whole: false, lines: None, note: None, error: Some(e.into()), picture: None, textures: None },
        }
    }
}

/// A PSO file's sections, one per line.
fn pso_lines(b: &[u8]) -> Vec<SharedString> {
    let mut out = vec![tr("PSO metadata (the RAGE parser's binary format)").into()];
    if let Some(r) = chomp_vfs::pso::root(b) {
        out.push(trf("Root structure: {}", &[&format!("{r:#010x}")]).into());
    }
    out.push("".into());
    for s in chomp_vfs::pso::sections(b) {
        out.push(format!("{}  {:#08x}  {:>10}  {}", s.tag, s.offset, human_size(s.size as u64), tr_label(chomp_vfs::pso::describe(&s.tag))).into());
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
            self.renderer = None;
            return;
        };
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
            self.renderer = None;
        }
        if lib.assets[id as usize].format.as_ref() == "Bink 2" {
            self.start_video(id, lib.clone(), cx);
        }
        if lib.assets[id as usize].format.ends_with("audio") {
            self.start_sounds(id, lib.clone(), cx);
        }
        cx.spawn(async move |this, cx| {
            let a = lib.assets[id as usize].clone();
            let path = lib.file_path(&a);
            let p = cx.background_executor().spawn(async move { Preview::load(path, &a, PREVIEW_BYTES) }).await;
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
        self.drop_texture();
        // The list keeps the shown texture in sight.
        self.textures_scroll.scroll_to_item(index, ScrollStrategy::Top);
        self.decode_texture(index, 0, false, cx);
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
            let path = lib.file_path(&a);
            let p = cx.background_executor().spawn(async move { Preview::load(path, &a, FULL_BYTES) }).await;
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
            let source = cx.background_executor().spawn(async move { Source::open(&path, a.offset, a.stored, a.size) }).await;
            let ok = this
                .update(cx, |this, cx| {
                    if this.preview_generation != generation {
                        return false;
                    }
                    this.video = Some(match source {
                        Ok(s) => Video { id, player: Some(Player::start(s)), image: None, error: None, bar: Default::default(), seen: Default::default(), subtitles: Vec::new() },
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
            let bank = cx.background_executor().spawn(async move { sound::Bank::open(&path, a.offset, a.stored, a.size) }).await;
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
        self.save_as(&asset, file, cx, move |_, dest, cx| Self::write_glb(lib, a, pieces, skeleton_id, None, None, dest, cx));
    }

    /// Saves every part of the character the current entry belongs to, each
    /// its own object, on the character's own skeleton when it has one.
    fn export_character_glb(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(lib)) = (self.current_id(), self.lib.clone()) else { return };
        // A vehicle: its body, named after it.
        if let Some(asm) = lib.assembly(id).filter(|a| matches!(a.source, chomp_vfs::assembly::Source::Vehicle(_))) {
            let pieces: Vec<Asset> = asm.parts.iter().filter_map(|&k| lib.assets.get(k as usize).cloned()).collect();
            let Some(mut named) = pieces.first().cloned() else { return };
            named.name = asm.name.clone().into();
            let a = lib.assets[id as usize].clone();
            let file = format!("{}.glb", asm.name);
            self.save_as(&a, file, cx, move |_, dest, cx| Self::write_glb(lib, named, pieces, None, None, None, dest, cx));
            return;
        }
        let Some(c) = lib.character_of(id) else { return };
        // The character's rig is looked for when writing (see write_glb).
        let skeleton_id = self.anim_ref[0].or_else(|| crate::animation_playback::human_reference(&lib).map(|x| x.0));
        // Each part's finest drawable is picked when writing.
        let parts = character_parts(&lib, c);
        let pieces: Vec<Asset> = parts.iter().flat_map(|p| p.0.iter().filter_map(|&l| lib.assets.get(l as usize).cloned())).collect();
        let groups: Vec<usize> = parts.iter().map(|p| p.0.iter().filter(|&&l| (l as usize) < lib.assets.len()).count()).collect();
        let looks: Vec<Look> = parts.iter().map(|p| p.1.clone()).collect();
        let grooms = character_grooms(&lib, &parts);
        let file = format!("{}.glb", c.name);
        let a = lib.assets[id as usize].clone();
        let mut named = a.clone();
        named.name = c.name.clone().into();
        self.save_as(&a, file, cx, move |_, dest, cx| Self::write_glb(lib, named, pieces, skeleton_id, Some((groups, looks)), Some(grooms), dest, cx));
    }

    /// With `groups` (a whole character), `pieces` holds each part's levels
    /// of detail, `groups` how many each and how each looks (the body
    /// regions hidden in it, its hue); the finest of each is written, as its own object.
    fn write_glb(lib: Arc<Library>, a: Asset, pieces: Vec<Asset>, skeleton_id: Option<u32>, groups: Option<(Vec<usize>, Vec<Look>)>, grooms: Option<Vec<u32>>, dest: std::path::PathBuf, cx: &mut Context<Self>) {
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
                let (bytes, missing) = encode_glb(&lib, &a.name, &pieces, skeleton_id, separate, &looks, grooms.and_then(|g| hair_mesh(&lib, &g)))?;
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
                    let source = Source::open(&path, a.offset, a.stored, a.size)?;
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
                    let raw = chomp_vfs::read_stored(&path, a.offset, a.stored).map_err(|e| tr_error(&e.to_string()))?;
                    let data = chomp_vfs::decode(&raw, a.size).map_err(|e| tr_error(&e.0))?;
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
                    .child(self.video_view(&t, v, (h - 120.).max(120.), true, cx))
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
                    } else if !this.dismiss_world_selection(cx) {
                        this.toggle_world_fullscreen(window, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &WorldFullscreen, window, cx| this.toggle_world_fullscreen(window, cx)))
                .on_action(cx.listener(|this, _: &WorldMap, window, cx| this.toggle_world_map(window, cx)))
                .child(self.world_screen(&t, window, cx))
                .child(div().absolute().right(px(16.)).bottom(px(16.)).bg(t.bg_surface).child(
                    ui::button(&t, "world-exit-fullscreen", tr("Exit fullscreen"), Variant::Secondary)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.toggle_world_fullscreen(window, cx);
                        }))
                ))
                .into_any_element();
        }
        let body = match self.screen {
            Screen::Home => self.home(&t, l, cx).into_any_element(),
            Screen::Browser => self.browser(&t, l, cx).into_any_element(),
            Screen::World => div().key_context("World").flex().flex_1().min_h_0()
                .on_action(cx.listener(|this, _: &WorldFullscreen, window, cx| this.toggle_world_fullscreen(window, cx)))
                .on_action(cx.listener(|this, _: &WorldMap, window, cx| this.toggle_world_map(window, cx)))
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
                } else if this.screen == Screen::Browser && !this.search_focus.is_focused(window)
                    && this.inspected_model().is_some() {
                    this.close_texture_inspection();
                } else if this.screen == Screen::Browser && !this.search_focus.is_focused(window)
                    && this.floating_preview.is_some() {
                    this.dock_floating_preview(cx);
                } else if this.screen == Screen::World && this.world.as_ref().is_some_and(|w| w.cartographic) {
                    this.close_cartography(window, cx);
                } else if this.screen == Screen::World && this.dismiss_world_selection(cx) {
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
                if this.screen == Screen::Home && this.lib.is_none() {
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
            .on_action(cx.listener(|this, _: &FindInGame, _, cx| this.say(tr("Find in game: needs the live bridge."), cx)))
            .child(self.titlebar(&t, l, window, cx))
            .child(div().flex().flex_1().min_h_0().child(self.rail(&t, cx)).child(div().flex_1().min_w_0().flex().child(body)))
            .child(self.prompt_bar(&t, l, window))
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

    fn prompt_bar(&self, t: &Theme, l: Layout, window: &Window) -> Div {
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
        let prompts: Vec<(&str, &str)> = match self.screen {
            Screen::Home if self.assets_ready() => vec![(tr("Search"), "Ctrl K"), (tr("Open"), "⏎")],
            Screen::Home => Vec::new(),
            Screen::Browser if self.search_focus.is_focused(window) => vec![(tr("Results"), "⏎"), (tr("Clear"), "Esc")],
            Screen::Browser => self.selection_prompts(),
            Screen::World if self.world.as_ref().is_some_and(|w| w.cartographic) => vec![(tr("Map"), "M"), (tr("Back"), "Esc")],
            Screen::World => vec![(tr("Fullscreen"), "F"), (tr("Map"), "M"), (tr("Back"), "Esc")],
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
        let page = |body: Div| {
            div()
                .id("home")
                .flex_1()
                .min_w_0()
                .flex()
                .px(px(if roomy { 56. } else { 28. }))
                .py(px(if roomy { 40. } else { 28. }))
                .overflow_y_scroll()
                .child(body.flex_1().min_w_0().max_w(px(1180.)).flex().flex_col())
        };
        match self.lib.as_ref().filter(|_| self.assets_ready()) {
            Some(lib) => page(div().gap(px(18.)).child(self.home_header(t, lib, cx)).child(self.home_body(t, lib, roomy, cx))),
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
    fn home_body(&self, t: &Theme, lib: &Library, roomy: bool, cx: &mut Context<Self>) -> Div {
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
                .children((chunk.len()..per_row).map(|_| div().flex_1().min_w_0()))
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
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child(trf("{} of {} · the rest shows as hash", &[&group(lib.named), &group(total)]))),
                    )
                    .child(div().h(px(6.)).bg(t.text.opacity(0.07)).child(div().h_full().w(gpui::relative(frac.clamp(0., 1.))).bg(t.mint))),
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
            .child(content)
            .child(reading)
            .children(known);
        let side = div().flex().flex_col().flex_none().when(roomy, |d| d.w(px(320.))).gap(px(18.)).child(shortcuts);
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
                    .child(ui::section(t, "Archives"))
                    .child(ui::spacer())
                    .child(ui::mono(t, group(total)).text_color(t.text_faint)),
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
                    .when(self.tree_sel.is_none(), |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(self.tree_sel.is_some(), |d| d.hover(|s| s.bg(t.bg_raised)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.tree_sel = None;
                        this.refilter();
                        cx.notify();
                    }))
                    .child(ui::icon("icons/library.svg", 16., if self.tree_sel.is_none() { t.text_on_light } else { t.text_muted }))
                    .child(div().flex_1().child(tr("All archives")))
                    .children(self.counts.tree.as_ref().map(|r| {
                        ui::mono(t, group(*r.last().unwrap() as usize))
                            .text_size(px(11.))
                            .mr(px(4.))
                            .text_color(if self.tree_sel.is_none() { t.text_on_light } else { t.text_faint })
                    })),
            )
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

    fn active_word(&self, word: Word) -> Option<String> {
        self.query.split_whitespace().find_map(|w| word.value(&w.to_lowercase()).map(str::to_string))
    }

    fn active_kind(&self) -> Option<AssetKind> {
        self.active_word(Word::Type).and_then(|w| kind_of_word(&w))
    }

    /// Types and formats over the results, each with how many it would show.
    fn filter_bar(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let active_kind = self.active_kind();
        let any = self.active_word(Word::Type).is_some() || self.active_word(Word::Format).is_some();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .px(px(16.))
            .pb(px(10.))
            .children(KINDS.into_iter().map(|k| {
                let on = active_kind == Some(k);
                let n = self.counts.kinds[k as usize];
                ui::kind_tag(t, k)
                    .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(!on && n == 0, |d| d.opacity(0.45))
                    .when(!on, |d| d.hover(|s| s.text_color(t.text)))
                    .child(ui::mono(t, short_count(n as usize)).text_size(px(10.)).text_color(if on { t.text_on_light } else { t.text_faint }))
                    .id(("kind", k as usize))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        // One type at a time; a format of another type would show nothing.
                        this.toggle_query_word(Word::Type, kind_word(k));
                        if let Some(f) = this.active_word(Word::Format) {
                            let typed = this.active_word(Word::Type).is_some();
                            let fits = this.family_of(&f).is_some_and(|i| !typed || this.lib.as_ref().is_some_and(|l| l.families[i].kind == k));
                            if !fits {
                                this.toggle_query_word(Word::Format, &f);
                            }
                        }
                        cx.notify();
                    }))
            }))
            .child(div().w(px(1.)).h(px(16.)).mx(px(4.)).bg(t.border))
            .child(self.format_menu(t, cx))
            .when(any, |d| {
                d.child(
                    div()
                        .id("filters-clear")
                        .px(px(6.))
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(t.accent)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.query = this
                                .query
                                .split_whitespace()
                                .filter(|w| {
                                    let w = w.to_lowercase();
                                    Word::Type.value(&w).is_none() && Word::Format.value(&w).is_none()
                                })
                                .collect::<Vec<_>>()
                                .join(" ");
                            this.refilter();
                            cx.notify();
                        }))
                        .child(tr("Clear filters")),
                )
            })
    }

    /// "Format ▾": a menu of the format families of the chosen type,
    /// most entries first.
    fn format_menu(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.active_word(Word::Format).and_then(|f| self.family_of(&f));
        let lib = self.lib.as_ref();
        let active_name = active.and_then(|i| lib?.families.get(i)).map(|f| SharedString::from(tr_label(&f.name)));
        let on = active_name.is_some();
        let mut button = div()
            .id("formats")
            .relative()
            .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                if this.formats_open && !this.menu_area.get().contains(&e.position) {
                    this.formats_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("formats-button")
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(20.))
                    .pl(px(7.))
                    .pr(px(4.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .text_size(px(11.))
                    .bg(if on { t.text } else { t.bg_overlay })
                    .text_color(if on { t.text_on_light } else { t.text_muted })
                    .when(!on, |d| d.hover(|s| s.text_color(t.text)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.formats_open = !this.formats_open;
                        cx.notify();
                    }))
                    .child(active_name.clone().unwrap_or_else(|| tr("Format").into()))
                    .child(ui::icon("icons/chevron-down.svg", 12., if on { t.text_on_light } else { t.text_faint })),
            );
        if self.formats_open {
            let kind = self.active_kind();
            let mut fams: Vec<(usize, &crate::data::Family, u32)> = lib
                .map(|l| {
                    l.families
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| kind.is_none_or(|k| f.kind == k))
                        .map(|(i, f)| (i, f, self.counts.families.get(i).copied().unwrap_or(0)))
                        .collect()
                })
                .unwrap_or_default();
            fams.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.count.cmp(&a.1.count)));
            let row = |id: (&'static str, usize), label: SharedString, n: Option<u32>, chosen: bool| {
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .when(chosen, |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(!chosen, |d| d.text_color(if n == Some(0) { t.text_faint } else { t.text }).hover(|s| s.bg(t.bg_raised)))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(label))
                    .children(n.map(|n| ui::mono(t, group(n as usize)).text_size(px(11.)).text_color(if chosen { t.text_on_light } else { t.text_faint })))
            };
            let menu = div()
                .id("format-menu")
                .occlude()
                .absolute()
                .top(px(24.))
                .left_0()
                .w(px(300.))
                .rounded(px(3.))
                .border_1()
                .border_color(t.border)
                .bg(t.bg_surface)
                .shadow_lg()
                .child(self.menu_probe());
            let list = div()
                .id("format-list")
                .max_h(px(420.))
                .overflow_y_scroll()
                .p(px(4.))
                .child(row(("fmt-all", 0), tr("All formats").into(), None, !on).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(f) = this.active_word(Word::Format) {
                        this.toggle_query_word(Word::Format, &f);
                    }
                    this.formats_open = false;
                    cx.notify();
                })))
                .children(fams.into_iter().map(|(i, f, n)| {
                    let name = tr_label(&f.name);
                    let word = slug(&name);
                    let chosen = active == Some(i);
                    row(("fmt", i), name.into(), Some(n), chosen).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.active_word(Word::Format).and_then(|f| this.family_of(&f)) != Some(i) {
                            this.toggle_query_word(Word::Format, &word);
                        }
                        this.formats_open = false;
                        cx.notify();
                    }))
                }));
            button = button.child(gpui::deferred(menu.child(list)).with_priority(1));
        }
        button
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
                    .px(px(16.))
                    .py(px(12.))
                    .child(ui::display(t, self.scope_name(), 18.).flex_none())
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
                    .children(self.result_options(t, l, cx))
                    .child(self.view_switch(t, cx)),
            )
            .child(self.filter_bar(t, cx))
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
                        .child(div().w(px(THUMB_SIZES[self.thumb_size(self.list_size)].1)).flex_none())
                        .child(self.sort_header(t, SortBy::Name, "Name", cx).flex_1())
                        .child(header(tr("Type")).w(px(96.)).flex_none())
                        .children(l.col_size.then(|| self.sort_header(t, SortBy::Size, "Size", cx).w(px(82.)).flex_none()))
                        .children(l.col_format.then(|| header(tr("Format")).w(px(150.)).flex_none())),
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
        let family = self.active_word(Word::Format).and_then(|f| self.family_of(&f));
        let kind = self.active_kind().or_else(|| Some(self.lib.as_ref()?.families.get(family?)?.kind));
        matches!(kind, Some(AssetKind::Texture | AssetKind::Video))
    }

    /// The chosen thumbnail size, or the usual one where there are none.
    fn thumb_size(&self, chosen: usize) -> usize {
        if self.has_thumbnails() { chosen } else { DEFAULT_THUMB_SIZE }
    }

    /// Thumbnail size and sorting; None where neither has anything to offer.
    fn result_options(&self, t: &Theme, l: Layout, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let thumbs = self.has_thumbnails();
        // The list's headers sort too; only the menu restores the archive order.
        if !thumbs && !self.grid && l.col_size && self.sort_by == SortBy::Archive {
            return None;
        }
        let selected_size = if self.grid { self.grid_size } else { self.list_size };
        let row = |id: (&'static str, usize), label: String, selected: bool| {
            div().id(id).flex().items_center().h(px(27.)).px(px(8.)).rounded(px(2.))
                .cursor_pointer().text_size(px(12.))
                .bg(if selected { t.bg_raised } else { gpui::transparent_black() })
                .text_color(if selected { t.accent } else { t.text })
                .hover(|d| d.bg(t.bg_overlay))
                .child(label)
        };
        let mut dropdown = div().id("view-options").relative().flex_none()
            .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                if this.view_options_open && !this.menu_area.get().contains(&e.position) {
                    this.view_options_open = false;
                    cx.notify();
                }
            }))
            .child(
                div().id("view-options-trigger").h(px(26.)).px(px(8.)).rounded(px(2.))
                    .bg(t.bg_overlay).text_color(t.text_muted)
                    .flex().items_center().gap(px(5.)).cursor_pointer()
                    .hover(|d| d.text_color(t.text))
                    .child(if thumbs { tr("Thumbnail size") } else { tr("Sort") })
                    .child(ui::icon("icons/chevron-down.svg", 12., t.text_muted))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.view_options_open = !this.view_options_open;
                        cx.notify();
                    })),
            );

        if self.view_options_open {
            let menu = div().id("view-options-menu").occlude().absolute().top(px(30.)).right_0()
                .w(px(176.)).p(px(4.)).rounded(px(3.)).border_1().border_color(t.border)
                .bg(t.bg_surface).shadow_lg()
                .child(self.menu_probe())
                .children(THUMB_SIZES.iter().enumerate().take(if thumbs { THUMB_SIZES.len() } else { 0 }).map(|(index, &(label, ..))| {
                    row(("thumbnail-size", index), tr(label).to_owned(), index == selected_size)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            if this.grid {
                                this.grid_size = index;
                                this.cols = this.grid_cols(this.layout(window));
                            } else {
                                this.list_size = index;
                            }
                            this.view_options_open = false;
                            let row = this.selected.unwrap_or(0) / if this.grid { this.cols.max(1) } else { 1 };
                            this.list.scroll_to_item(row, ScrollStrategy::Top);
                            cx.notify();
                        }))
                }))
                .children(thumbs.then(|| div().border_t_1().border_color(t.border).my(px(4.))))
                .children([(SortBy::Archive, "Archive order"), (SortBy::Name, "Name"), (SortBy::Size, "Size")]
                    .into_iter().enumerate()
                    .filter(|(_, (order, _))| match order {
                        SortBy::Archive => true,
                        SortBy::Name => self.grid,
                        SortBy::Size => self.grid || !l.col_size,
                    })
                    .map(|(index, (order, label))| {
                        let active = self.sort_by == order;
                        let label = if active && order != SortBy::Archive {
                            format!("{} {}", tr(label), if self.sort_descending { "↓" } else { "↑" })
                        } else { tr(label).to_owned() };
                        row(("sort-results", index), label, active)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.view_options_open = false;
                                this.apply_sort(order, cx);
                            }))
                    }));
            dropdown = dropdown.child(gpui::deferred(menu).with_priority(1));
        }
        Some(dropdown)
    }

    /// Lista / Grade.
    fn view_switch(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        div().flex().flex_none().h(px(26.)).rounded(px(2.)).overflow_hidden().bg(t.bg_app).children([tr("List"), tr("Grid")].into_iter().enumerate().map(|(i, label)| {
            let on = (i == 1) == self.grid;
            div()
                .id(label)
                .flex()
                .items_center()
                .px(px(12.))
                .cursor_pointer()
                .bg(if on { t.text } else { gpui::transparent_black() })
                .text_color(if on { t.text_on_light } else { t.text_muted })
                .when(!on, |d| d.hover(|s| s.text_color(t.text)))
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
                .child(ui::display(t, label, 13.))
        }))
    }

    fn result_card(&self, t: &Theme, ix: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let a = &self.assets()[self.hits[ix] as usize];
        let sel = self.selected == Some(ix);
        let faint = if sel { gpui::rgb(0x4a4d66).into() } else { t.text_faint };
        let family_name = self.lib.as_ref().and_then(|l| l.families.get(a.family as usize)).map(|f| SharedString::from(tr_label(&f.name))).unwrap_or_default();
        div()
            .id(("card", ix))
            .w(px(THUMB_SIZES[self.thumb_size(self.grid_size)].3 - 8.))
            .h_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(2.))
            .border_1()
            .border_color(if sel { t.text } else { t.border })
            .text_color(if sel { t.text_on_light } else { t.text })
            .when(sel, |d| d.bg(t.text))
            .when(!sel, |d| d.bg(t.bg_surface).hover(|s| s.bg(t.bg_raised)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                window.focus(&this.list_focus, cx);
                this.select(ix, cx);
            }))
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
        let (fg, faint) = if sel { (t.text_on_light, gpui::rgb(0x4a4d66).into()) } else { (t.text, t.text_faint) };
        div()
            .id(("row", ix))
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(THUMB_SIZES[self.thumb_size(self.list_size)].2))
            .px(px(12.))
            .rounded(px(2.))
            .text_color(fg)
            .when(sel, |d| d.bg(t.text))
            .when(!sel, |d| d.hover(|s| s.bg(t.bg_raised)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                window.focus(&this.list_focus, cx);
                this.select(ix, cx);
            }))
            .child(div().w(px(THUMB_SIZES[self.thumb_size(self.list_size)].1)).h(px(THUMB_SIZES[self.thumb_size(self.list_size)].2 - 10.)).flex_none().flex().items_center().justify_center().child(
                self.thumbnails.image(self.hits[ix]).map_or_else(
                    || ui::icon(a.kind.icon(), 16., if sel { t.text_on_light } else { t.kind_color(a.kind) }).into_any_element(),
                    |picture| img(picture).w_full().h_full().object_fit(gpui::ObjectFit::Contain).into_any_element(),
                ),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(div().whitespace_nowrap().text_ellipsis().child(a.name.clone()))
                    .child(ui::mono(t, self.found_line(self.hits[ix]).unwrap_or_else(|| a.dir.clone())).text_size(px(11.)).text_color(faint).whitespace_nowrap().text_ellipsis()),
            )
            .child(div().w(px(96.)).flex_none().flex().child(if a.modified {
                ui::tag(t, tr("Modified"), if sel { t.text_on_light } else { t.accent })
            } else if sel {
                ui::kind_tag(t, a.kind).bg(t.text_on_light.opacity(0.1)).text_color(t.text_on_light)
            } else {
                ui::kind_tag(t, a.kind)
            }))
            .children(l.col_size.then(|| ui::mono(t, human_size(a.size)).w(px(82.)).flex_none().text_color(if sel { fg } else { t.text_muted })))
            .children(l.col_format.then(|| {
                ui::mono(t, tr_label(&a.format)).w(px(150.)).flex_none().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(faint)
            }))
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
                            .gap(px(10.))
                            .child(ui::display(t, a.name.clone(), 19.).flex_1().min_w_0().overflow_hidden())
                            .children(a.modified.then(|| ui::tag(t, tr("Modified"), t.accent)))
                            .children(self.floating_preview.is_none().then(|| {
                                ui::button(t, "float-preview", tr("Float preview"), Variant::Ghost)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.open_floating_preview(window, cx);
                                    }))
                            })),
                    )
                    .child(
                        ui::mono(t, format!("{} · {}", a.dir, tr_label(&a.format)))
                            .text_color(t.text_faint)
                            .mt(px(4.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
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
            .child(
                div()
                    .px(px(16.))
                    .pb(px(8.))
                    .child(
                        ui::mono(t, trf("{} · {} in archive · offset {}", &[&human_size(a.size), &human_size(a.stored), &format!("{:#x}", a.offset)]))
                            .text_size(px(11.))
                            .text_color(t.text_faint)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    ),
            )
            .child(if wide {
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(16.))
                    .py(px(14.))
                    .border_t_1()
                    .border_color(t.border)
                    .child(self.export_button(t, false, cx))
                    .children(self.export_cancel_buttons(t, cx))
                    .child(ui::spacer())
                    .children(replaceable.then(|| replace(cx)))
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
            .child(tab(1, "Hex".into(), cx))
            .child(tab(2, self.relations_label(), cx))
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
        let box_h = (width * 9. / 16.).clamp(180., 640.);
        let frame = || div().flex_1().min_h(px(160.)).rounded(px(2.)).bg(t.bg_raised).overflow_hidden();
        let note = |text: SharedString, color| frame().p(px(12.)).child(div().text_color(color).text_size(px(12.)).child(text)).into_any_element();
        if let Some(asm) = id.and_then(|id| self.lib.as_ref()?.assembly(id)) {
            if let Some(m) = self.model.as_ref().filter(|m| Some(m.id) == id && tab == 0) {
                return self.model_view(t, m, cx);
            }
            if matches!(asm.source, chomp_vfs::assembly::Source::Vehicle(_)) {
                return note(tr("A vehicle's body, from its category's catalog. Relations lists both; Export GLB saves the body. Wheels and parts are not placed yet.").into(), t.text_muted);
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
            (0, Some(lines)) => self.text_view(t, lines.clone(), p.note.clone(), cx),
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
        match (&self.refs, self.current_id()) {
            (Some(r), Some(id)) => {
                let n = r.used_by(id).len() + r.uses(id).len();
                if n > 0 { trf("Relations {}", &[&short_count(n)]).into() } else { tr("Relations").into() }
            }
            _ => tr("Relations").into(),
        }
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
        let waiting = (self.refs.is_none() && assembly.is_none()).then(|| if self.refs_busy { tr("Finding the relations between files… (only the first time is slow)") } else { tr("Relations unavailable") });
        let note = |msg: &'static str| div().p(px(12.)).text_size(px(12.)).text_color(t.text_faint).child(msg);
        if let Some(msg) = waiting
            && linked.is_empty()
        {
            return frame.child(note(msg)).into_any_element();
        }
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
                    .children(waiting.map(note))
                    .children(self.refs.as_ref().filter(|_| assembly.is_none()).map(|refs| {
                        div().flex().flex_col().child(section(tr("Used by"), refs.used_by(id), "used-by", cx)).child(section(tr("Uses"), refs.uses(id), "uses", cx))
                    })),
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

    /// A dictionary's textures one at a time: arrows to step, the picture
    /// over a checkerboard (for alpha), and what it is.
    fn texture_view(&self, t: &Theme, texs: Arc<Vec<chomp_vfs::texture::Texture>>, cx: &mut Context<Self>) -> AnyElement {
        let frame = div().flex_1().min_h(px(160.)).rounded(px(2.)).bg(t.bg_raised).overflow_hidden().flex().flex_col();
        if texs.is_empty() {
            return frame.p(px(12.)).text_size(px(12.)).text_color(t.text_faint).child(tr("Empty dictionary")).into_any_element();
        }
        let view = self.tex.as_ref();
        let i = view.map_or(0, |v| v.index).min(texs.len() - 1);
        let tx = &texs[i];
        let codec = chomp_vfs::texture::Codec::of(tx.format).map_or_else(|| format!("DXGI {}", tx.format), |c| c.name().to_string());
        let hash = tx.hash.map_or_else(|| tr("unnamed").to_string(), |h| format!("{h:08x}"));
        let mut info = format!("{}×{} · {codec} · {} mips", tx.width, tx.height, tx.mips);
        match tx.shape {
            chomp_vfs::texture::Shape::Cube => info += tr(" · cube map"),
            chomp_vfs::texture::Shape::Volume => info += tr(" · volume"),
            chomp_vfs::texture::Shape::Flat if tx.depth > 1 => info += &trf(" · {} layers", &[&tx.depth]),
            chomp_vfs::texture::Shape::Flat => {}
        }
        let arrow = |id: &'static str, icon: &'static str, by: isize, on: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(2.))
                .when(on, |d| {
                    d.cursor_pointer().hover(|s| s.bg(t.bg_overlay)).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.step_texture(by, cx)))
                })
                .child(ui::icon(icon, 14., if on { t.text } else { t.text_faint }))
        };
        let picture: AnyElement = match view.and_then(|v| v.image.clone()) {
            None => div().flex_1().flex().items_center().justify_center().text_size(px(12.)).text_color(t.text_faint).child(tr("Decoding…")).into_any_element(),
            Some(Err(e)) => div().flex_1().p(px(12.)).text_size(px(12.)).text_color(t.danger).child(e).into_any_element(),
            Some(Ok(img)) => {
                let (light, dark) = (t.bg_overlay, t.bg_raised);
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let sz = img.size(0);
                        let (iw, ih) = (i32::from(sz.width) as f32, i32::from(sz.height) as f32);
                        let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                        if iw <= 0. || ih <= 0. {
                            return;
                        }
                        // Fit inside, no larger than 4× the texture.
                        let k = (bw / iw).min(bh / ih).min(4.);
                        let (w, h) = (iw * k, ih * k);
                        let (x0, y0) = (bounds.origin.x + px((bw - w) / 2.), bounds.origin.y + px((bh - h) / 2.));
                        const SQ: f32 = 12.;
                        window.paint_quad(gpui::fill(Bounds::new(point(x0, y0), size(px(w), px(h))), dark));
                        let (nx, ny) = ((w / SQ).ceil() as i32, (h / SQ).ceil() as i32);
                        for cy in 0..ny {
                            for cxx in 0..nx {
                                if (cxx + cy) % 2 == 0 {
                                    let (qx, qy) = (cxx as f32 * SQ, cy as f32 * SQ);
                                    let q = Bounds::new(point(x0 + px(qx), y0 + px(qy)), size(px(SQ.min(w - qx)), px(SQ.min(h - qy))));
                                    window.paint_quad(gpui::fill(q, light));
                                }
                            }
                        }
                        let _ = window.paint_image(Bounds::new(point(x0, y0), size(px(w), px(h))), Corners::default(), img.clone(), 0, false);
                    },
                )
                .flex_1()
                .min_h(px(120.))
                .m(px(8.))
                .into_any_element()
            }
        };
        let shown = frame
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(8.))
                    .pt(px(8.))
                    .child(arrow("tex-prev", "icons/chevron-left.svg", -1, i > 0, cx))
                    .child(ui::mono(t, format!("{} / {}", i + 1, texs.len())).text_size(px(12.)))
                    .child(arrow("tex-next", "icons/chevron-right.svg", 1, i + 1 < texs.len(), cx))
                    .child(ui::mono(t, hash).text_size(px(12.)).text_color(t.text_muted).ml(px(6.)))
                    .child(ui::spacer())
                    .child(ui::mono(t, info).text_size(px(11.)).text_color(t.text_faint).overflow_hidden().whitespace_nowrap().text_ellipsis())
            )
            .child(self.texture_controls(t, tx, cx))
            .child(picture);
        if texs.len() < 2 {
            return shown.into_any_element();
        }
        let list = self.texture_list(t, texs.clone(), i, cx);
        div().flex_1().min_h_0().flex().flex_col().child(shown).children(list).into_any_element()
    }

    /// The dictionary's textures, to pick one.
    fn texture_list(&self, t: &Theme, texs: Arc<Vec<chomp_vfs::texture::Texture>>, shown: usize, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let (text, faint, picked_bg, picked_text, hover) = (t.text, t.text_faint, t.text, t.text_on_light, t.bg_overlay);
        let mono = t.font_mono.clone();
        let list = uniform_list(
            "textures",
            texs.len(),
            cx.processor(move |_this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let picked = i == shown;
                        let tx = &texs[i];
                        let codec = chomp_vfs::texture::Codec::of(tx.format).map_or_else(|| format!("DXGI {}", tx.format), |c| c.name().to_string());
                        let hash = tx.hash.map_or_else(|| tr("unnamed").to_string(), |h| format!("{h:08x}"));
                        div()
                            .id(("texture-row", i))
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
                            .child(div().flex_1().min_w_0().overflow_hidden().text_color(if picked { picked_text } else { text }).child(format!("{:>3}  {hash}", i + 1)))
                            .child(div().flex_none().text_color(if picked { picked_text } else { faint }).child(format!("{}×{} · {codec}", tx.width, tx.height)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if this.tex.as_ref().is_none_or(|v| v.index != i) {
                                    this.show_texture(i, cx);
                                    cx.notify();
                                }
                            }))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.textures_scroll)
        .size_full()
        .p(px(4.))
        .pr(px(12.));
        // Six rows until dragged: the picture matters more.
        self.pane(t, Pane::Textures, Some(166.), list, cx)
    }

    fn line_h(&self) -> f32 {
        (self.view_font * 1.45).round()
    }

    /// Text, virtualized line by line, scrolling both ways.
    fn text_view(&self, t: &Theme, lines: Arc<Vec<SharedString>>, note: Option<SharedString>, cx: &mut Context<Self>) -> AnyElement {
        let (fs, lh) = (self.view_font, self.line_h());
        let digits = lines.len().max(1).to_string().len();
        let gutter = (digits as f32 + 1.) * fs * 0.62;
        let (muted, faint) = (t.text_muted, t.text_faint);
        let mono = t.font_mono.clone();
        div()
            .flex_1()
            .min_h(px(160.))
            .flex()
            .flex_col()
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
                                    div()
                                        .flex()
                                        .h(px(lh))
                                        .font_family(mono.clone())
                                        .text_size(px(fs))
                                        .line_height(px(lh))
                                        .whitespace_nowrap()
                                        .child(div().flex_none().w(px(gutter)).mr(px(10.)).text_right().text_color(faint).child((i + 1).to_string()))
                                        .child(div().flex_none().text_color(muted).child(lines[i].clone()))
                                })
                                .collect::<Vec<_>>()
                        })
                        .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
                        .track_scroll(&self.viewer_scroll)
                        .size_full()
                        .p(px(8.)),
                    )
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
        let kind = self.active_kind();
        let family = self.active_word(Word::Format).and_then(|f| self.family_of(&f));
        i18n::set_lang(l);
        let _ = settings::set_lang(l);
        self.query = self.query.split_whitespace().filter(|w| Word::Type.value(&w.to_lowercase()).is_none() && Word::Format.value(&w.to_lowercase()).is_none()).collect::<Vec<_>>().join(" ");
        if let Some(k) = kind {
            self.toggle_query_word(Word::Type, kind_word(k));
        }
        if let Some(name) = family.and_then(|i| self.lib.as_ref().map(|lib| lib.families[i].name.clone())) {
            self.toggle_query_word(Word::Format, &slug(&tr_label(&name)));
        }
        cx.notify();
    }

    fn fidelity_setting(&self, map: bool, t: &Theme, cx: &mut Context<Self>) -> Div {
        let (key, label, current) = if map {
            ("map_fidelity", tr("Map fidelity"), self.map_fidelity)
        } else {
            ("model_fidelity", tr("Model fidelity"), self.model_fidelity)
        };
        div().flex().items_center().gap(px(12.))
            .child(div().flex_1().child(ui::display(t, label, 18.)))
            .children((if map { &settings::Fidelity::MAP[..] } else { &settings::Fidelity::MODEL[..] }).iter().copied().enumerate().map(|(index, value)| {
                ui::button(t, (key, index), value.label(), if value == current { Variant::Primary } else { Variant::Secondary })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if settings::set_fidelity(key, value).is_ok() {
                            if map {
                                this.map_fidelity = value;
                                this.world = None;
                            } else {
                                this.model_fidelity = value;
                                this.preview_for = None;
                            }
                        }
                        cx.notify();
                    }))
            }))
    }

    fn settings(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let folder: SharedString = match (&self.indexing, &self.lib, &self.folder_error) {
            (Some(job), _, _) => job.dir.display().to_string().into(),
            (None, Some(lib), _) => lib.install.root.display().to_string().into(),
            (None, None, Some(e)) => e.clone(),
            (None, None, None) => tr("None").into(),
        };
        div()
            .id("settings-scroll")
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .px(px(56.))
            .py(px(44.))
            .child(ui::section(t, tr("Settings")))
            .child(div().w(px(56.)).h(px(2.)).bg(t.accent).mt(px(12.)).mb(px(22.)))

            .child(div().flex().flex_col().gap(px(12.)).mb(px(18.)).max_w(px(820.)).p(px(16.)).bg(t.bg_surface)
                .rounded(px(4.)).border_1().border_color(t.border)
                .child(self.fidelity_setting(false, t, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .max_w(px(820.))
                    .p(px(16.))
                    .bg(t.bg_surface)
                    .rounded(px(4.))
                    .border_1()
                    .border_color(t.border)
                    .child(
                        div().flex().items_center().gap(px(12.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(ui::display(t, if self.indexing.is_some() { tr("Indexing game files…") } else { tr("Game folder") }, 18.))
                                    .child(ui::mono(t, folder).text_color(t.text_faint).mt(px(6.)).overflow_hidden().whitespace_nowrap().text_ellipsis()),
                            )
                            .children(self.indexing.as_ref().map(|_| cancel_index_button(t, "settings-cancel-indexing", cx)))
                            .child(
                                ui::button(t, "settings-choose", tr("Choose folder…"), Variant::Secondary)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.choose_folder(cx))),
                            ),
                    )
                    .children(self.indexing.as_ref().map(|_| loading_track(t, "indexing-progress", None))),
            )
            .child(div().mt(px(14.)).max_w(px(820.)).text_size(px(12.)).text_color(t.text_faint).child(
                tr("Chomp only reads the chosen folder. Plain indexes of signed archives can go in %LOCALAPPDATA%\\chomp\\toc."),
            ))
            .child(
                div()
                    .mt(px(22.))
                    .max_w(px(820.))
                    .p(px(16.))
                    .bg(t.bg_surface)
                    .rounded(px(4.))
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(div().flex_1().child(ui::display(t, tr("Language"), 18.)).child(
                        div().mt(px(6.)).text_size(px(12.)).text_color(t.text_faint).child(tr("The interface's language. Names and file contents stay as the game has them.")),
                    ))
                    .child(div().flex().flex_none().h(px(26.)).rounded(px(2.)).overflow_hidden().bg(t.bg_app).children(i18n::Lang::ALL.into_iter().map(|l| {
                        let on = i18n::lang() == l;
                        div()
                            .id(l.code())
                            .flex()
                            .items_center()
                            .px(px(12.))
                            .cursor_pointer()
                            .bg(if on { t.text } else { gpui::transparent_black() })
                            .text_color(if on { t.text_on_light } else { t.text_muted })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_lang(l, cx)))
                            .child(ui::display(t, l.name(), 13.))
                    }))),
            )
            .child(
                div()
                    .mt(px(22.))
                    .max_w(px(820.))
                    .p(px(16.))
                    .bg(t.bg_surface)
                    .rounded(px(4.))
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(div().flex_1().child(ui::display(t, tr("When extracting"), 18.)).child(
                                div().mt(px(6.)).text_size(px(12.)).text_color(t.text_faint).child(if self.extract_asks {
                                    tr("Each file asks where to save, starting in the output folder.")
                                } else {
                                    tr("Files go to the output folder, in folders named after the archive's path.")
                                }),
                            ))
                            .child(div().flex().flex_none().h(px(26.)).rounded(px(2.)).overflow_hidden().bg(t.bg_app).children(
                                [(tr("Ask where to save"), true), (tr("Use the output folder"), false)].into_iter().map(|(label, ask)| {
                                    let on = self.extract_asks == ask;
                                    div()
                                        .id(label)
                                        .flex()
                                        .items_center()
                                        .px(px(12.))
                                        .cursor_pointer()
                                        .bg(if on { t.text } else { gpui::transparent_black() })
                                        .text_color(if on { t.text_on_light } else { t.text_muted })
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.extract_asks = ask;
                                            let _ = settings::set_extract_asks(ask);
                                            cx.notify();
                                        }))
                                        .child(ui::display(t, label, 13.))
                                }),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(ui::display(t, tr("Output folder"), 18.))
                                    .child(ui::mono(t, self.extract_dir.display().to_string()).text_color(t.text_faint).mt(px(6.)).overflow_hidden().whitespace_nowrap().text_ellipsis()),
                            )
                            .child(
                                ui::button(t, "extract-choose", tr("Choose folder…"), Variant::Secondary)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.choose_extract_dir(cx))),
                            ),
                    ),
            )
            .child(
                div()
                    .mt(px(22.))
                    .max_w(px(820.))
                    .p(px(16.))
                    .bg(t.bg_surface)
                    .rounded(px(4.))
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ui::display(t, tr("Cache"), 18.))
                            .child(
                                div()
                                    .mt(px(6.))
                                    .text_size(px(12.))
                                    .text_color(t.text_faint)
                                    .child(tr("Map indexes, file format caches, text search and references. Settings, mods and name lists are kept.")),
                            )
                            .children(self.cache_status.as_ref().map(|status| {
                                ui::mono(t, status.clone())
                                    .text_color(t.text_muted)
                                    .mt(px(6.))
                            })),
                    )
                    .child(
                        ui::button(t, "settings-clear-cache", tr("Clear cache"), Variant::Secondary)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                let (files, bytes) = world_catalog::clear_all_caches();
                                this.world = None;
                                this.refs = None;
                                this.text = None;
                                this.text_hits.clear();
                                this.cache_status = Some(if files == 0 {
                                    tr("Cache is already empty.").into()
                                } else {
                                    trf(
                                        "Cleared {} files ({}). Caches will rebuild automatically as needed.",
                                        &[&files.to_string(), &crate::data::human_size(bytes)],
                                    )
                                    .into()
                                });
                                cx.notify();
                            })),
                    ),
            )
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
    let raw = chomp_vfs::read_stored(&lib.file_path(a), a.offset, a.stored).map_err(|e| e.to_string())?;
    chomp_vfs::decode(&raw, a.size).map_err(|e| e.0)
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

/// A drawable as an assembly shows it: without the body regions its
/// clothes hide, normals that face away repaired, and none for a lone
/// triangle among other pieces (a placeholder for hair and brows drawn by
/// other means, not a surface).
fn shown_mesh(data: &[u8], size: usize, drawable: usize, look: &Look, among_others: bool) -> Result<Option<chomp_vfs::mesh::Mesh>, String> {
    let mut mesh = chomp_vfs::mesh::drawable_in(data, size, drawable)?;
    if let Some(h) = look.hidden {
        mesh.hide_regions(&h);
    }
    // The outfit's textures come first: a colour one among them wins.
    for m in &mut mesh.materials {
        m.textures.splice(0..0, look.textures.iter().copied());
        m.tint = m.tint.or(look.tint);
    }
    mesh.repair_normals();
    Ok((!(among_others && mesh.indices.len() <= 3)).then_some(mesh))
}

/// An assembly put together as one model, in its parts' shared space: a
/// character in its default outfit, a vehicle's body.
fn load_assembly(lib: &Library, asm: &chomp_vfs::assembly::Assembly) -> Result<(chomp_render::Model, Vec<ModelTex>), String> {
    let c = match asm.source {
        chomp_vfs::assembly::Source::Character(c) => c,
        chomp_vfs::assembly::Source::Vehicle(v) => {
            let body = lib.vehicles.get(v as usize).and_then(|v| v.lods.first()).and_then(|&k| lib.assets.get(k as usize)).ok_or("Vehicle not found")?;
            return load_model(lib, body);
        }
    };
    let c = lib.characters.list.get(c as usize).ok_or("Character not found")?;
    let parts = character_parts(lib, c);
    let all: Vec<Asset> = parts.iter().flat_map(|p| p.0.iter().filter_map(|&l| lib.assets.get(l as usize).cloned())).collect();
    let groups: Vec<usize> = parts.iter().map(|p| p.0.iter().filter(|&&l| (l as usize) < lib.assets.len()).count()).collect();
    let pieces = finest(lib, &all, &groups);
    let mut meshes: Vec<chomp_vfs::mesh::Mesh> = Vec::new();
    for (piece, a) in pieces.iter().enumerate() {
        let Ok(data) = decoded_resource(lib, a) else { continue };
        let first = meshes.len();
        for drawable in glb_drawables(&data, a).unwrap_or_default() {
            let Ok(Some(mesh)) = shown_mesh(&data, a.size as usize, drawable, &parts.get(piece).map_or_else(Look::default, |p| p.1.clone()), pieces.len() > 1) else { continue };
            if !meshes[first..].iter().any(|m| m.positions == mesh.positions && m.indices == mesh.indices) {
                meshes.push(mesh);
            }
        }
    }
    if meshes.is_empty() {
        return Err(tr("No part could be read").into());
    }
    let mut m = chomp_vfs::gltf::assemble(meshes)?;
    // Hair shares no surface with anything: put after, not assembled.
    if let Some(hair) = hair_mesh(lib, &character_grooms(lib, &parts)) {
        append(&mut m, hair);
    }
    Ok(render_model(lib, m, None))
}

/// The .glb of `pieces` (one asset, or those picked for an assembly) and how
/// many of its bones no skeleton had.
///
/// With `separate`, each piece stays its own object, named after it (a whole
/// character: the user picks which parts to show). `looks` holds, per
/// piece, the body regions its clothes hide and its hue (none past its end).
/// `hair`, when given, is its own object, "hair", on no bones.
fn encode_glb(lib: &Library, name: &str, pieces: &[Asset], skeleton_id: Option<u32>, separate: bool, looks: &[Look], hair: Option<chomp_vfs::mesh::Mesh>) -> Result<(Vec<u8>, usize), String> {
    use chomp_vfs::skin::{Joints, Skeleton};
    let mut skeleton = Skeleton::default();
    let mut reference = None;
    let mut meshes: Vec<chomp_vfs::mesh::Mesh> = Vec::new();
    let mut mapped: Vec<Option<Vec<[u16; 8]>>> = Vec::new();
    // The piece each mesh came from.
    let mut owner: Vec<usize> = Vec::new();
    for (piece, a) in pieces.iter().enumerate() {
        let data = decoded_resource(lib, a)?;
        let size = a.size as usize;
        let fragment = a.format.contains("fragment");
        let first = meshes.len();
        for drawable in glb_drawables(&data, a)? {
            let Some(mesh) = shown_mesh(&data, size, drawable, &looks.get(piece).cloned().unwrap_or_default(), pieces.len() > 1)? else { continue };
            // A dictionary may point at the same model more than once.
            if meshes[first..].iter().any(|m| m.positions == mesh.positions && m.indices == mesh.indices) {
                continue;
            }
            let joints = if mesh.weights.iter().any(|w| w.iter().any(|&x| x != 0)) {
                if reference.is_none() {
                    if let Some(id) = skeleton_id {
                        let asset = lib.assets.get(id as usize).ok_or("Skeleton not found")?;
                        reference = Some(crate::animation_playback::skeleton(&decoded_resource(lib, asset)?)?);
                    }
                }
                let layouts = chomp_vfs::mesh::layout_in(&data, size, drawable)?;
                let own = layouts
                    .first()
                    .and_then(|l| l.skeleton.checked_sub(0x5000_0000))
                    .and_then(|at| chomp_vfs::animation::skeleton_at(&data, at as usize).ok())
                    .or_else(|| fragment.then(|| crate::animation_playback::skeleton(&data).ok()).flatten());
                let kinds: Vec<Joints> = layouts
                    .iter()
                    .map(|l| match chomp_vfs::animation::model_bone_palette(&data, l.model) {
                        // What a fragment has there is not a palette.
                        Ok(palette) if !fragment && !palette.is_empty() => Joints::Palette(palette),
                        _ => Joints::Own,
                    })
                    .collect();
                Some(skeleton.bind(&mesh, &kinds, own.as_deref(), reference.as_deref())?)
            } else {
                None
            };
            meshes.push(mesh);
            mapped.push(joints);
            owner.push(piece);
        }
    }
    if let Some(hair) = hair {
        meshes.push(hair);
        mapped.push(None);
        owner.push(usize::MAX);
    }
    // An assembly is one mesh, without the surfaces its pieces share.
    if !separate && pieces.len() > 1 && meshes.len() > 1 {
        let all: Vec<[u16; 8]> = meshes.iter().zip(&mapped).flat_map(|(m, j)| j.clone().unwrap_or_else(|| vec![[0; 8]; m.positions.len()])).collect();
        let skinned = mapped.iter().any(Option::is_some);
        meshes = vec![chomp_vfs::gltf::assemble(std::mem::take(&mut meshes))?];
        mapped = vec![skinned.then_some(all)];
    }
    let ttdb = lib.ttdb.unopened();
    let mut decoded = HashMap::new();
    let mut encoded: HashMap<usize, Option<Vec<u8>>> = HashMap::new();
    let textures: Vec<Vec<Option<Vec<u8>>>> = meshes
        .iter()
        .map(|mesh| {
            mesh.materials
                .iter()
                .map(|mat| {
                    let image = color_texture(lib, &ttdb, &mat.textures, &mut decoded)?;
                    // The same picture is shared: made into PNG once.
                    encoded
                        .entry(Arc::as_ptr(&image) as usize)
                        .or_insert_with(|| {
                            let mut png = std::io::Cursor::new(Vec::new());
                            image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())?).write_to(&mut png, image::ImageFormat::Png).ok()?;
                            Some(png.into_inner())
                        })
                        .clone()
                })
                .collect()
        })
        .collect();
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
        (0..meshes.len()).map(|i| if meshes.len() == 1 { name.to_string() } else { format!("{name}_{i}") }).collect()
    };
    let objects: Vec<chomp_vfs::gltf::Object> = (0..meshes.len())
        .map(|i| chomp_vfs::gltf::Object { name: &names[i], mesh: &meshes[i], textures: &textures[i], joints: mapped[i].as_deref() })
        .collect();
    let bound: Vec<(&chomp_vfs::mesh::Mesh, &[[u16; 8]])> = meshes.iter().zip(&mapped).filter_map(|(m, j)| Some((m, j.as_deref()?))).collect();
    skeleton.adopt_stand_ins(&bound);
    let bones = (!skeleton.bones.is_empty()).then_some(skeleton.bones.as_slice());
    Ok((chomp_vfs::gltf::glb_scene(&objects, bones), skeleton.missing))
}

#[cfg(test)]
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
    // CHOMP_VEHICLES: names to export, separated by commas;
    // CHOMP_VERIFY_DIR: where the .glb files go.
    let mut install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    install.archives.retain(|path| path.to_string_lossy().eq_ignore_ascii_case("levels.rpf"));
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let dir = std::path::PathBuf::from(std::env::var_os("CHOMP_VERIFY_DIR").unwrap());
    println!("{} vehicles, {} assemblies", lib.vehicles.len(), lib.assemblies.len());
    assert!(lib.vehicles.iter().all(|v| !v.lods.is_empty()));
    println!("{} with wheels", lib.vehicles.iter().filter(|v| !v.wheels.is_empty()).count());
    for name in std::env::var("CHOMP_VEHICLES").unwrap().split(',') {
        let row = (lib.first_assembly as usize..lib.assets.len()).find(|&k| lib.assets[k].name.as_ref() == name).unwrap_or_else(|| panic!("no assembly {name}")) as u32;
        let asm = lib.assembly(row).unwrap();
        assert_eq!(asm.kind(), "vehicle");
        let body = &lib.assets[asm.parts[0] as usize];
        println!("{name}: {} · {} ({}), catalog {}", lib.assets[row as usize].format, body.name, body.dir, lib.assets[asm.plans[0] as usize].name);
        let (model, _) = load_assembly(&lib, asm).unwrap();
        assert!(!model.indices.is_empty());
        println!("{name}: {} vertices, {} triangles, {} parts", model.positions.len(), model.indices.len() / 3, model.parts.len());
        let (glb, _) = encode_glb(&lib, name, std::slice::from_ref(body), None, false, &[], None).unwrap();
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
    let mut install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    install.archives.retain(|path| {
        let name = path.to_string_lossy();
        name.eq_ignore_ascii_case("packs.rpf") || name.eq_ignore_ascii_case("levels.rpf") || name.eq_ignore_ascii_case("data.rpf")
    });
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
        assert_eq!(lib.assets[row as usize].kind, AssetKind::Assembly);
        assert_eq!(lib.character_of(row).map(|x| x.name.as_str()), Some(name));
        println!("{name}: assembly row {} · {}", lib.assets[row as usize].format, lib.assets[row as usize].dir);
        let (model, _) = load_assembly(&lib, lib.assembly(row).unwrap()).unwrap();
        assert!(!model.indices.is_empty());
        println!("{name}: assembled view {} vertices, {} triangles, {} parts", model.positions.len(), model.indices.len() / 3, model.parts.len());
        let parts = character_parts(&lib, c);
        println!("{name}: composition {:?}, {} parts of {} in catalogs", c.compositions.iter().map(|&k| lib.assets[k as usize].format.to_string()).collect::<Vec<_>>(), parts.len(), c.parts.len());
        let all: Vec<Asset> = parts.iter().flat_map(|p| p.0.iter().map(|&l| lib.assets[l as usize].clone())).collect();
        let pieces = finest(&lib, &all, &parts.iter().map(|p| p.0.len()).collect::<Vec<_>>());
        let hidden: Vec<Option<[u8; 32]>> = parts.iter().map(|p| p.1.hidden).collect();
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
        let hair = hair_mesh(&lib, &grooms);
        let span = |m: &chomp_vfs::mesh::Mesh| [0, 1, 2].map(|c| (m.positions.iter().map(|p| p[c]).fold(f32::MAX, f32::min), m.positions.iter().map(|p| p[c]).fold(f32::MIN, f32::max)));
        match &hair {
            Some(h) => println!("{name}: {} grooms, hair {} triangles, bounds {:?}", grooms.len(), h.indices.len() / 3, span(h)),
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
        for p in &pieces {
            // Single-triangle placeholders are left out.
            let data = decoded_resource(&lib, p).unwrap();
            if glb_drawables(&data, p).unwrap_or_default().iter().filter_map(|&d| chomp_vfs::mesh::drawable_in(&data, p.size as usize, d).ok()).all(|m| m.indices.len() <= 3) {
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
        std::fs::write(dir.join(format!("{name}.glb")), glb).unwrap();
    }
}

/// How an assembly's part is shown: the body regions its clothes hide in
/// it, the textures its outfit puts in place of its own (a skin's colour),
/// and its palette's hue for materials still without a colour texture.
#[derive(Clone, Default)]
struct Look {
    hidden: Option<[u8; 32]>,
    textures: Vec<u64>,
    tint: Option<[u8; 3]>,
}

/// A character's parts, each as its drawables and how it looks: its
/// default outfit when it has a composition, else every part its catalogs
/// name.
fn character_parts(lib: &Library, c: &chomp_vfs::characters::Character) -> Vec<(Vec<u32>, Look)> {
    use chomp_vfs::characters::{hidden, outfit};
    let worn = c.compositions.iter().filter_map(|&k| lib.assets.get(k as usize)).filter_map(|a| decoded_resource(lib, a).ok()).map(|d| outfit(&d)).find(|o| !o.is_empty()).unwrap_or_default();
    // The first-person body stands in for the full one; it is not worn too.
    let worn: Vec<_> = worn.into_iter().filter(|w| !w.first_person).collect();
    let hides = hidden(&worn);
    let palettes = worn.iter().any(|w| w.palette != 0).then(|| lib.palettes()).flatten();
    let parts: Vec<(Vec<u32>, Look)> = worn
        .iter()
        .filter_map(|w| {
            let look = Look { hidden: hides.get(&w.group).copied().filter(|_| w.group != 0), textures: w.textures.clone(), tint: palettes.and_then(|p| p.tint(w.palette)) };
            Some((lib.characters.entry(w.key)?.1.to_vec(), look))
        })
        .collect();
    if parts.is_empty() {
        return c.parts.iter().map(|p| (p.lods.clone(), Look::default())).collect();
    }
    skin_fallback(lib, parts)
}

/// Gives a part whose colour texture cannot be read (stored with BCPack)
/// the average colour of the biggest colour texture that can, among the
/// parts without a palette: the face's, for a body whose skin is BCPack.
fn skin_fallback(lib: &Library, mut parts: Vec<(Vec<u32>, Look)>) -> Vec<(Vec<u32>, Look)> {
    let ttdb = lib.ttdb.unopened();
    let mut decoded = HashMap::new();
    let unreadable_colour = |textures: &[u64]| {
        textures.iter().filter_map(|&h| ttdb.find(h)).any(|(s, i)| is_srgb(s.texture(i).format) && !s.readable(i))
    };
    let mut best: Option<Arc<chomp_render::Image>> = None;
    for (_, look) in parts.iter().filter(|p| p.1.tint.is_none() && !p.1.textures.is_empty()) {
        if let Some(image) = color_texture(lib, &ttdb, &look.textures, &mut decoded) {
            if best.as_ref().is_none_or(|b| image.width * image.height > b.width * b.height) {
                best = Some(image);
            }
        }
    }
    let Some(image) = best else { return parts };
    let n = (image.rgba.len() / 4).max(1) as u64;
    let mean = |k: usize| (image.rgba.iter().skip(k).step_by(4).map(|&x| u64::from(x)).sum::<u64>() / n) as u8;
    let skin = [mean(0), mean(1), mean(2)];
    for (_, look) in &mut parts {
        if look.tint.is_none() && color_texture(lib, &ttdb, &look.textures, &mut decoded).is_none() && unreadable_colour(&look.textures) {
            look.tint = Some(skin);
        }
    }
    parts
}

/// About how many hair strands a character is drawn with, all its grooms
/// together, how wide one is and the colour hair is given (the game's
/// own is not known yet).
const HAIR_STRANDS: usize = 25_000;
const HAIR_WIDTH: f32 = 0.0016;
/// Segments a strand is drawn with, at most.
const HAIR_SEGMENTS: usize = 12;
const HAIR_COLOUR: [u8; 3] = [0x3a, 0x2a, 0x1f];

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

/// Grooms as one mesh: their guide strands and strands grown between them,
/// as thin ribbons that face away from the middle of each groom's roots
/// (a head's, an arm's). None when none can be read.
fn hair_mesh(lib: &Library, grooms: &[u32]) -> Option<chomp_vfs::mesh::Mesh> {
    use chomp_vfs::groom;
    let read: Vec<groom::Groom> = grooms.iter().filter_map(|&g| groom::parse(&decoded_resource(lib, lib.assets.get(g as usize)?).ok()?)).collect();
    let guides: usize = read.iter().map(|g| g.strands.len()).sum();
    if guides == 0 {
        return None;
    }
    let groups: Vec<groom::Grown> = read
        .iter()
        .map(|g| {
            let roots: Vec<[f32; 3]> = g.strands.iter().filter_map(|s| s.points.first().copied()).collect();
            let centre = [0, 1, 2].map(|c| roots.iter().map(|p| p[c]).sum::<f32>() / roots.len().max(1) as f32);
            // The budget shared by the grooms' guides.
            groom::Grown { strands: groom::grow(g, HAIR_STRANDS * g.strands.len() / guides, HAIR_SEGMENTS), centre, triangles: g.triangles.clone() }
        })
        .collect();
    Some(groom::ribbons(&groups, HAIR_WIDTH, HAIR_COLOUR)).filter(|m| !m.indices.is_empty())
}

/// `other`'s geometry and materials added to `m`'s.
fn append(m: &mut chomp_vfs::mesh::Mesh, other: chomp_vfs::mesh::Mesh) {
    let base = m.positions.len() as u32;
    let start = m.indices.len() as u32;
    let shader = m.materials.len() as u16;
    if !other.world_tints.is_empty() {
        m.world_tints.resize(m.positions.len(), [255; 4]);
        m.world_tints.extend(other.world_tints);
    }
    m.positions.extend(other.positions);
    m.normals.extend(other.normals);
    m.uvs.extend(other.uvs);
    for (set, more) in m.uv_sets.iter_mut().zip(other.uv_sets) {
        set.extend(more);
    }
    m.joints.extend(other.joints);
    m.weights.extend(other.weights);
    m.regions.extend(other.regions);
    m.indices.extend(other.indices.iter().map(|i| i + base));
    m.parts.extend(other.parts.into_iter().map(|p| chomp_vfs::mesh::Part { start: p.start + start, shader: p.shader + shader, ..p }));
    m.materials.extend(other.materials);
}

/// Of each run of `groups` pieces (one part's levels of detail), the one
/// with the most triangles.
fn finest(lib: &Library, pieces: &[Asset], groups: &[usize]) -> Vec<Asset> {
    let triangles = |a: &Asset| -> usize {
        let Ok(data) = decoded_resource(lib, a) else { return 0 };
        glb_drawables(&data, a).unwrap_or_default().iter().filter_map(|&d| chomp_vfs::mesh::drawable_in(&data, a.size as usize, d).ok()).map(|m| m.indices.len() / 3).sum()
    };
    let mut out = Vec::new();
    let mut at = 0;
    for &n in groups {
        if let Some(best) = pieces[at..at + n].iter().max_by_key(|a| triangles(a)) {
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
    let raw = chomp_vfs::read_stored(&lib.file_path(a), a.offset, a.stored).map_err(|e| e.to_string())?;
    let b = chomp_vfs::decode(&raw, a.size).map_err(|e| tr_error(&e.0))?;
    let m = if a.format.contains("fragment") { chomp_vfs::mesh::fragment(&b, a.size as usize) } else { chomp_vfs::mesh::drawable(&b, a.size as usize) }.map_err(|e| tr_error(&e))?;
    Ok(render_model(lib, m, Some(&a.name)))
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
#[ignore = "requires a local game installation, an output folder and a GPU"]
fn vehicles_in_model_preview() {
    // CHOMP_VEHICLES: names, separated by commas; CHOMP_VERIFY_DIR: where
    // each view and the body's material slots go.
    let mut install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    // The vehicles are in levels.rpf, their colours in another archive.
    install.archives.retain(|path| ["levels.rpf", "common.rpf"].iter().any(|n| path.to_string_lossy().eq_ignore_ascii_case(n)));
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    let dir = std::path::PathBuf::from(std::env::var_os("CHOMP_VERIFY_DIR").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let ttdb = lib.ttdb.unopened();
    let mut viewer = chomp_render::Viewer::new();
    for name in std::env::var("CHOMP_VEHICLES").unwrap().split(',') {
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
        let (model, _) = load_assembly(&lib, asm).unwrap();
        let id = viewer.show(Arc::new(model));
        for (k, yaw) in [0.8f32, 2.4].into_iter().enumerate() {
            viewer.view(chomp_render::View { width: 1024, height: 640, yaw, pitch: 0.25, ..Default::default() });
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            let frame = loop {
                if let Some(f) = viewer.take_frame().filter(|f| f.model == id && f.view.yaw == yaw) { break f; }
                assert!(std::time::Instant::now() < deadline && viewer.error().is_none(), "{:?}", viewer.error());
                std::thread::sleep(Duration::from_millis(8));
            };
            let mut rgba = frame.bgra;
            rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
            image::save_buffer(dir.join(format!("{name}_{k}.png")), &rgba, frame.width, frame.height, image::ColorType::Rgba8).unwrap();
        }
    }
}

/// Colours a vehicle's vertices with its most even look (see
/// [`chomp_vfs::recipe_tints::RecipeTints::even`]). `name` is the model's:
/// the vehicle is the one with that name or level of detail.
fn vehicle_tints(lib: &Library, name: &str, m: &mut chomp_vfs::mesh::Mesh) {
    if m.vehicle_slots.iter().all(|&s| s == chomp_vfs::mesh::NO_VEHICLE_SLOT) {
        return;
    }
    let vehicle = lib.vehicles.iter().find(|v| v.name == name || v.lods.iter().any(|&k| lib.assets.get(k as usize).is_some_and(|a| a.name.as_ref() == name)));
    let mut used: HashMap<u16, usize> = HashMap::new();
    for &s in m.vehicle_slots.iter().filter(|&&s| s != chomp_vfs::mesh::NO_VEHICLE_SLOT) {
        *used.entry(s).or_default() += 1;
    }
    let used: Vec<(u16, usize)> = used.into_iter().collect();
    let Some(combo) = lib.recipe_tints().and_then(|t| t.even(vehicle.map_or(name, |v| v.name.as_str()), &used)) else { return };
    m.world_tints.resize(m.positions.len(), [255; 4]);
    for (tint, &slot) in m.world_tints.iter_mut().zip(&m.vehicle_slots) {
        if let Some([r, g, b]) = combo.colour(slot) {
            *tint = [r, g, b, 255];
        }
    }
}

/// A mesh as the viewer draws it, and the textures it uses.
fn render_model(lib: &Library, mut m: chomp_vfs::mesh::Mesh, asset_name: Option<&str>) -> (chomp_render::Model, Vec<ModelTex>) {
    let fidelity = settings::fidelity("model_fidelity");
    let side = model_texture_side(fidelity);
    let ttdb = lib.ttdb.unopened();
    let mut decoded = HashMap::new();
    let billboard: HashMap<_, _> = asset_name.into_iter().flat_map(|name| {
        m.materials.iter().enumerate().filter_map(move |(slot, material)| {
            material.billboard_art(name).map(|(hash, uv)| (slot, (hash, uv)))
        })
    }).filter_map(|(slot, (hash, uv))| {
        let (store, index) = ttdb.find(hash)?;
        let picture = model_color_image(lib, hash, store, index, &mut decoded, side)?;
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
    // A material without a colour texture takes its tint, as a plain picture.
    let textures = m
        .materials
        .iter()
        .enumerate()
        .map(|(slot, mat)| {
            billboard.get(&slot).map(|(picture, _)| picture.clone())
                .or_else(|| preview_color_texture(lib, &ttdb, mat, &mut decoded, side))
                .or_else(|| mat.tint.map(|[r, g, b]| Arc::new(chomp_render::Image {
                    width: 1,
                    height: 1,
                    rgba: vec![r, g, b, 255],
                })))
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
    let (normal_maps, pbr_maps) = if fidelity == settings::Fidelity::High
        || std::env::var_os("CHOMP_EXPERIMENTAL_MODEL_NORMALS").is_some()
    {
        (preview_maps(&ttdb, &m.materials, &[0x1e77_bf4c, 0xd7c3_8241], true), preview_maps(&ttdb, &m.materials, &[0xc6f4_6e79, 0x4d56_d7fe], false))
    } else {
        (Vec::new(), Vec::new())
    };
    // Detail needs the bump map, so it comes with it.
    let details = if normal_maps.is_empty() {
        Vec::new()
    } else {
        game_data::ensure_detail_atlas(lib);
        let masks = preview_maps(&ttdb, &m.materials, &[0x739e_3d0d], false);
        m.materials.iter().zip(masks).map(|(material, mask)| {
            let mask = mask.map(|image| Arc::new(chomp_render::WorldTexture::from_image(chomp_render::Image { width: image.width, height: image.height, rgba: image.rgba.clone() })));
            material.detail().map(|d| game_data::material_detail(&d, mask, None))
        }).collect()
    };
    if let Some(name) = asset_name {
        vehicle_tints(lib, name, &mut m);
    }
    let model = chomp_render::Model { normal_maps, pbr_maps, details, tints: m.world_tints, positions: m.positions, normals: m.normals, uvs: m.uvs, indices: m.indices, parts: m.parts.iter().map(|p| (p.start, p.count, p.shader)).collect(), textures };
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

pub(crate) fn preview_color_texture(
    lib: &Library,
    ttdb: &chomp_vfs::ttdb::Database,
    material: &chomp_vfs::mesh::Material,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Option<Arc<chomp_render::Image>> {
    // Failing those, any colour texture but the ones the shader reads
    // otherwise than as the surface's colour.
    let others: Vec<u64> = material.textures.iter().enumerate()
        .filter(|&(slot, _)| !material.texture_parameters.get(slot).is_some_and(|p| chomp_vfs::mesh::NOT_COLOUR.contains(p)))
        .map(|(_, &hash)| hash)
        .collect();
    material.base_color_slots.iter()
        .filter_map(|&slot| material.textures.get(slot))
        .find_map(|hash| color_texture_at_size(lib, ttdb, std::slice::from_ref(hash), decoded, side))
        .or_else(|| color_texture_at_size(lib, ttdb, &others, decoded, side))
}

/// A material's color texture: the first of its textures stored in sRGB.
/// The others are normals and packed masks, not color; a material without
/// one takes its color from elsewhere (its parameters).
fn color_texture(
    lib: &Library,
    ttdb: &chomp_vfs::ttdb::Database,
    slots: &[u64],
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
) -> Option<Arc<chomp_render::Image>> {
    color_texture_at_size(lib, ttdb, slots, decoded, MODEL_TEXTURE_SIDE)
}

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

fn model_color_image(
    lib: &Library,
    hash: u64,
    store: &chomp_vfs::ttdb::Store,
    i: usize,
    decoded: &mut HashMap<u64, Option<Arc<chomp_render::Image>>>,
    side: u32,
) -> Option<Arc<chomp_render::Image>> {
    decoded.entry(hash).or_insert_with(|| {
        let picture = lib.mod_pictures.lock().unwrap().get(&hash).cloned();
        let t = store.texture(i);
        match picture.and_then(|p| mods::picture(&p, t.width, t.height).ok()) {
            Some((rgba, _)) => Some(shrink(rgba, t.width, t.height, side)),
            None => decode_model_texture(store, i, side),
        }
        .map(Arc::new)
    }).clone()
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
/// linear; `two_channel` keeps only BC5-style normal map formats.
fn preview_maps(
    ttdb: &chomp_vfs::ttdb::Database,
    materials: &[chomp_vfs::mesh::Material],
    parameters: &[u32],
    two_channel: bool,
) -> Vec<Option<Arc<chomp_render::Image>>> {
    use chomp_vfs::texture;
    const MAX_SIDE: u32 = 512;
    let mut remaining = 16 << 20;
    let mut images = HashMap::new();
    materials.iter().map(|material| {
        material.texture_parameters.iter().zip(&material.textures)
            .filter(|&(parameter, &hash)| hash != 0 && parameters.contains(parameter))
            .find_map(|(_, &hash)| {
                images.entry(hash).or_insert_with(|| {
                    let (store, index) = ttdb.find(hash)?;
                    let header = store.texture(index);
                    if (two_channel && !matches!(header.format, 71 | 83 | 98)) || header.width.max(header.height) <= 4 {
                        return None;
                    }
                    let codec = texture::Codec::of(header.format)?;
                    let level = (0..header.mips.min(32)).find(|&level| header.width.max(header.height) >> level <= MAX_SIDE)?;
                    let mip = texture::mip(&header, level);
                    let bytes = mip.width as usize * mip.height as usize * 4;
                    if bytes > remaining {
                        return None;
                    }
                    let rgba = decode_texture_level(store, index, &header, codec, level, &mip, 4 << 20)?;
                    remaining -= bytes;
                    Some(Arc::new(chomp_render::Image { width: mip.width, height: mip.height, rgba }))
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
            let a = lib.assets[source as usize].clone();
            let billboard = a.name.contains("_bbd_");
            let decoded = cx.background_executor().spawn(async move {
                match lib.assembly(source) {
                    Some(asm) => load_assembly(&lib, asm),
                    None => load_model(&lib, &a),
                }
            }).await;
            let ok = this
                .update(cx, |this, cx| {
                    let Some(m) = this.model.as_mut().filter(|m| Rc::ptr_eq(&m.area, &area)) else { return false };
                    let ok = decoded.is_ok();
                    match decoded {
                        Ok((model, used)) => {
                            // A reference model's textures are not for replacing from here.
                            m.textures = if reference { Vec::new() } else { used };
                            m.info = Some(Ok((model.positions.len(), model.indices.len() / 3, model.parts.len())));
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
                        Err(e) => m.info = Some(Err(e.into())),
                    }
                    cx.notify();
                    ok
                })
                .unwrap_or(false);
            if !ok {
                return;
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
            error: None, area: area.clone(), drag: None, textures: Vec::new(), tex_sel: 0, tex_inspection: None, tex_previews: Default::default(), tex_previews_busy: false, tex_override: Vec::new(), tex_request: 0, mesh: None, bvh: None,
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
            for p in f.bgra.chunks_exact_mut(4) {
                p.swap(0, 2); // BGRA -> RGBA for wgpui RenderImage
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
        true
    }

    fn model_view(&self, t: &Theme, m: &ModelView, cx: &mut Context<Self>) -> AnyElement {
        let frame = || div().flex_1().min_h(px(160.)).rounded(px(2.)).bg(t.bg_raised).overflow_hidden();
        let note = |text: SharedString, color| frame().p(px(12.)).child(div().text_color(color).text_size(px(12.)).child(text)).into_any_element();
        let (verts, tris, parts) = match &m.info {
            None => return note(tr("Reading model…").into(), t.text_faint),
            Some(Err(e)) => return note(e.clone(), t.danger),
            Some(Ok(n)) => *n,
        };
        if let Some(e) = m.error.clone() {
            return note(trf("3D preview unavailable: {}", &[&e]).into(), t.danger);
        }
        let img = m.image.clone();
        let area = m.area.clone();
        let bg = gpui::Rgba::from(t.bg_raised);
        let bg = [bg.r, bg.g, bg.b];
        let picture = canvas(
            move |b, window, _| area.set((b, window.scale_factor(), bg)),
            move |bounds, _, window, _| {
                let Some(img) = img else { return };
                let sz = img.size(0);
                let (iw, ih) = (i32::from(sz.width) as f32, i32::from(sz.height) as f32);
                let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                if iw <= 0. || ih <= 0. {
                    return;
                }
                // While resizing the picture lags a frame: fit it, centered.
                let k = (bw / iw).min(bh / ih);
                let (w, h) = (iw * k, ih * k);
                let origin = point(bounds.origin.x + px((bw - w) / 2.), bounds.origin.y + px((bh - h) / 2.));
                let _ = window.paint_image(Bounds::new(origin, size(px(w), px(h))), Corners::default(), img, 0, false);
            },
        )
        .size_full();
        let grab = |this: &mut Self, e: &gpui::MouseDownEvent, _: &mut Window, _: &mut Context<Self>| {
            if let Some(m) = this.model.as_mut() {
                m.drag = Some(e.position);
            }
        };
        let release = |this: &mut Self, _: &gpui::MouseUpEvent, _: &mut Window, _: &mut Context<Self>| {
            if let Some(m) = this.model.as_mut() {
                m.drag = None;
            }
        };
        use chomp_render::Shading;
        let next = match m.view.shading {
            Shading::Textured => Shading::Materials,
            Shading::Materials => Shading::Clay,
            Shading::Clay => Shading::Textured,
        };
        let label = match next {
            Shading::Textured => tr("Textures"),
            Shading::Materials => tr("Color by material"),
            Shading::Clay => tr("Plain"),
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(8.))
            .min_h(px(200.))
            .child(
                frame()
                    .id("model")
                    .child(picture)
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(grab))
                    .on_mouse_down(gpui::MouseButton::Right, cx.listener(grab))
                    .on_mouse_up(gpui::MouseButton::Left, cx.listener(release))
                    .on_mouse_up(gpui::MouseButton::Right, cx.listener(release))
                    .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                        let Some(m) = this.model.as_mut() else { return };
                        let (Some(last), Some(button)) = (m.drag, e.pressed_button) else {
                            m.drag = None;
                            return;
                        };
                        m.drag = Some(e.position);
                        let (dx, dy) = (f32::from(e.position.x - last.x), f32::from(e.position.y - last.y));
                        match button {
                            gpui::MouseButton::Left => {
                                m.view.yaw -= dx * 0.01;
                                m.view.pitch = (m.view.pitch + dy * 0.01).clamp(-1.55, 1.55);
                            }
                            gpui::MouseButton::Right => {
                                // Radii per pixel at the point looked at (40° field of view).
                                let k = 2.13 * m.view.zoom / f32::from(m.area.get().0.size.height).max(1.);
                                m.view.pan[0] -= dx * k;
                                m.view.pan[1] += dy * k;
                            }
                            _ => return,
                        }
                        let id = m.id;
                        this.poll_model(id, cx);
                    }))
                    .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                        let Some(m) = this.model.as_mut() else { return };
                        let dy = f32::from(e.delta.pixel_delta(px(20.)).y);
                        m.view.zoom = (m.view.zoom * (-dy * 0.002).exp()).clamp(0.02, 20.);
                        let id = m.id;
                        this.poll_model(id, cx);
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(ui::button(t, "model-reset", tr("Reset view"), Variant::Secondary).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(m) = this.model.as_mut() {
                            m.view = chomp_render::View { shading: m.view.shading, ..Default::default() };
                            if let Some(yaw) = m.billboard_yaw {
                                m.view.yaw = yaw;
                                m.view.pitch = 0.;
                            }
                            let id = m.id;
                            this.poll_model(id, cx);
                        }
                    })))
                    .child(
                        ui::button(t, "model-materials", label, Variant::Ghost).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(m) = this.model.as_mut() {
                                m.view.shading = next;
                                let id = m.id;
                                this.poll_model(id, cx);
                            }
                        })),
                    )
                    .child(div().flex_1().text_size(px(11.)).text_color(t.text_faint).child(tr("Drag to turn · right-drag to move · wheel to zoom"))),
            )
            .children(m.playback.as_ref().map(|player| self.transport(t, m, player, cx)))
            .children(self.bvh_controls(t, m, tris, cx))
            .child(
                ui::mono(t, trf("{} vertices · {} triangles · {} parts · {} ms", &[&group(verts), &group(tris), &group(parts), &dec(m.ms as f64, 1)]))
                    .text_size(px(11.))
                    .text_color(t.text_faint),
            )
            .children(self.model_textures(t, m, cx))
            .into_any_element()
    }
}

struct TexView {
    id: u32,
    index: usize,
    /// Which layer of an array or cube map.
    layer: u32,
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
        let screen = div().h(px(box_h)).rounded(px(2.)).bg(gpui::black()).overflow_hidden();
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
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(screen.relative().child(picture).children(self.subtitle_overlay(v, pos as f64 / fps, box_h)))
            // The seek bar has its own row: the buttons would squeeze it out.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .id("seek")
                            .relative()
                            .flex_1()
                            .h(px(8.))
                            .rounded(px(4.))
                            .bg(t.bg_raised)
                            .cursor_pointer()
                            .child(div().absolute().left_0().top_0().h_full().rounded(px(4.)).bg(t.accent).w(relative(frac)))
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
                            ),
                    )
                    .child(
                        ui::mono(t, format!("{} / {}", clock(pos as f64 / fps), clock(frames as f64 / fps)))
                            .text_size(px(11.))
                            .text_color(t.text_faint),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(10.))
                    .child(
                        ui::button(t, "play", label, Variant::Secondary)
                            .child(ui::key(t, tr("Space")))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_play(cx))),
                    )
                    .child(
                        ui::button(t, "fullscreen", if full { tr("Exit full screen") } else { tr("Full screen") }, Variant::Ghost)
                            .child(ui::key(t, "F"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_fullscreen(window, cx))),
                    )
                    .children(self.subtitle_controls(t, v, cx)),
            )
            .child(
                ui::mono(
                    t,
                    trf(
                        "{}×{} · {} fps · {} frames · {}",
                        &[
                            &info.width,
                            &info.height,
                            &dec(fps as f64, 2),
                            &group(frames as usize),
                            &match info.audio {
                                Some((rate, ch)) => trf("audio {} Hz, {} channels", &[&rate, &ch]),
                                None => tr("no audio").into(),
                            },
                        ],
                    ),
                )
                .text_size(px(11.))
                .text_color(t.text_faint),
            )
    }
}

impl Chomp {
    fn sound_view(&self, t: &Theme, s: &Sounds, box_h: f32, cx: &mut Context<Self>) -> Div {
        let fill = self.pane_h[Pane::Tracks as usize].is_some() && s.bank.as_ref().is_some_and(|b| b.sounds.len() > 1);
        let frame = || {
            let frame = div().rounded(px(2.)).bg(t.bg_raised).overflow_hidden();
            if fill { frame.flex_1().min_h(px(80.)) } else { frame.h(px(box_h)) }
        };
        let note = |text: SharedString, color| frame().p(px(12.)).child(div().text_color(color).text_size(px(12.)).child(text));
        if let Some(e) = s.error.clone() {
            return div().child(note(e, t.danger));
        }
        let Some(bank) = s.bank.as_ref() else { return div().child(note(tr("Opening sound bank…").into(), t.text_faint)) };
        let n = bank.sounds.len();
        let snd = &bank.sounds[s.index];
        let wave: AnyElement = match &s.clip {
            None => note(tr("Decoding…").into(), t.text_faint).into_any_element(),
            Some(Err(e)) => note(e.clone(), t.danger).into_any_element(),
            Some(Ok(_)) => {
                let peaks = s.peaks.clone();
                let frac = s.voice.as_ref().map_or(0., |v| (v.secs() / v.clip.secs().max(1e-9)) as f32);
                let (fg, played, head) = (t.text_faint, t.accent, t.text);
                let cell = s.wave.clone();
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
                                let cols = (bw as usize).max(1);
                                for x in 0..cols {
                                    let (lo, hi) = peaks[x * peaks.len() / cols];
                                    let (y0, y1) = (mid - hi / top * (mid - 6.), mid - lo / top * (mid - 6.));
                                    let color = if (x as f32) < frac * bw { played } else { fg };
                                    let o = point(bounds.origin.x + px(x as f32), bounds.origin.y + px(y0));
                                    window.paint_quad(gpui::fill(Bounds::new(o, size(px(1.), px((y1 - y0).max(1.)))), color));
                                }
                                let o = point(bounds.origin.x + px(frac * bw), bounds.origin.y);
                                window.paint_quad(gpui::fill(Bounds::new(o, size(px(1.), px(bh))), head));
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
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.))
            .child(wave)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        ui::button(t, "play", label, Variant::Secondary)
                            .child(ui::key(t, tr("Space")))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_play(cx))),
                    )
                    .child(
                        ui::button(t, "prev-sound", tr("Previous"), Variant::Ghost)
                            .child(ui::key(t, "←"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.step_sound(-1, cx))),
                    )
                    .child(
                        ui::button(t, "next-sound", tr("Next"), Variant::Ghost)
                            .child(ui::key(t, "→"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.step_sound(1, cx))),
                    )
                    .child(div().flex_1())
                    .child(ui::mono(t, format!("{} / {}", clock(pos), clock(len))).text_size(px(11.)).text_color(t.text_faint)),
            )
            .child(
                ui::mono(t, trf("sound {} of {} · id {} · {}", &[&group(s.index + 1), &group(n), &format!("{:08x}", snd.id), &info]))
                    .text_size(px(11.))
                    .text_color(t.text_faint),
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
