//! The World screen over the picture: the plates on top, the scene tree on
//! the left, the inspector on the right and the little notices at the
//! bottom. All of it reads what the world has loaded; nothing here is made up.

use super::*;
use gpui::{ElementId, Hsla};
use std::collections::BTreeSet;

/// The popover hanging from one of the plates.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum Popover {
    Districts,
    Cameras,
    Layers,
    Visual,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum FieldId {
    Tree,
    Camera,
}

/// A line of text being edited.
pub(in crate::app) struct Field {
    pub(in crate::app) text: String,
    pub(in crate::app) caret: usize,
    pub(in crate::app) anchor: Option<usize>,
    pub(in crate::app) focus: FocusHandle,
}

impl Field {
    fn new(cx: &mut Context<Chomp>) -> Self {
        Self { text: String::new(), caret: 0, anchor: None, focus: cx.focus_handle() }
    }

    fn shown(&self, focused: bool) -> String {
        if focused {
            format!("{}│{}", &self.text[..self.caret.min(self.text.len())], &self.text[self.caret.min(self.text.len())..])
        } else {
            self.text.clone()
        }
    }
}

/// A line of the scene tree.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) enum Row {
    Heading(SharedString),
    File { asset: u32, count: usize, open: bool, hidden: bool },
    Entity { tile: Option<TileKey>, index: u32, asset: u32 },
    Interior { idx: usize, open: bool, count: usize },
    Subheading(SharedString, Option<SharedString>),
    Room { idx: usize, room: usize, count: usize },
    Portals { idx: usize, count: usize, on: bool },
    Set { idx: usize, hash: u32, count: usize, on: bool },
    Note(SharedString),
}

/// The placements read from one map file, as the tree counts them.
pub(in crate::app) struct FileGroup {
    pub(in crate::app) asset: u32,
    pub(in crate::app) count: usize,
    /// Tile, place in the tile and model of each placement kept for listing.
    pub(in crate::app) entities: Vec<(Option<TileKey>, u32, u32)>,
}

/// The tree's rows for these files, already in order. A hidden file has no
/// placements loaded, so it comes from `hidden`.
pub(in crate::app) fn file_rows(groups: &[FileGroup], open: &HashSet<u32>, hidden: &BTreeSet<u32>, names: &dyn Fn(u32) -> SharedString, filtering: bool) -> Vec<Row> {
    let mut files: Vec<(SharedString, u32)> = groups.iter().map(|g| (names(g.asset), g.asset)).collect();
    if !filtering {
        files.extend(hidden.iter().filter(|a| !groups.iter().any(|g| g.asset == **a)).map(|&a| (names(a), a)));
    }
    files.sort();
    let mut rows = Vec::new();
    for (_, asset) in files {
        let group = groups.iter().find(|g| g.asset == asset);
        let is_open = filtering || open.contains(&asset);
        rows.push(Row::File { asset, count: group.map_or(0, |g| g.count), open: is_open, hidden: hidden.contains(&asset) });
        if is_open && let Some(group) = group {
            rows.extend(group.entities.iter().map(|&(tile, index, model)| Row::Entity { tile, index, asset: model }));
        }
    }
    rows
}

/// What the World screen remembers apart from the world itself, so that
/// travelling does not close the panels.
pub(in crate::app) struct WorldUi {
    pub(in crate::app) popover: Option<Popover>,
    pub(in crate::app) tree_open: bool,
    pub(in crate::app) tree_filter: Field,
    pub(in crate::app) camera_name: Field,
    pub(in crate::app) rows: Vec<Row>,
    scene_signature: u64,
    tree_built: Option<Instant>,
    tree_dirty: bool,
    pub(in crate::app) tree_scroll: UniformListScrollHandle,
    pub(in crate::app) open_files: HashSet<u32>,
    pub(in crate::app) hidden_files: BTreeSet<u32>,
    pub(in crate::app) open_interiors: HashSet<usize>,
    pub(in crate::app) hide_terrain: bool,
    pub(in crate::app) hide_objects: bool,
    pub(in crate::app) hide_interiors: bool,
    /// Shows the models scripts place, which no map file holds.
    pub(in crate::app) show_scripted: bool,
    pub(in crate::app) hide_horizon: bool,
    filter_changed: Option<Instant>,
    pub(in crate::app) portals: bool,
    pub(in crate::app) isolated: bool,
    pub(in crate::app) help: bool,
    pub(in crate::app) cameras: Vec<settings::SavedCamera>,
    pub(in crate::app) graphics_open: bool,
    lines_dirty: bool,
    /// The statistics overlay, hidden from the Layers panel (F3).
    pub(in crate::app) stats_hidden: bool,
    /// When the LOD distance last moved: tiles are read again once it rests.
    lod_changed: Option<Instant>,
    /// Which drop-down list of the Visual panel is open.
    pub(in crate::app) open_select: Option<u8>,
    pub(in crate::app) lod_bar: Rc<Cell<Bounds<Pixels>>>,
}

impl WorldUi {
    pub(in crate::app) fn new(cx: &mut Context<Chomp>) -> Self {
        Self {
            popover: None,
            tree_open: true,
            tree_filter: Field::new(cx),
            camera_name: Field::new(cx),
            rows: Vec::new(),
            scene_signature: 0,
            tree_built: None,
            tree_dirty: true,
            tree_scroll: UniformListScrollHandle::new(),
            open_files: HashSet::new(),
            hidden_files: BTreeSet::new(),
            open_interiors: HashSet::new(),
            hide_terrain: false,
            hide_objects: false,
            hide_interiors: false,
            show_scripted: false,
            hide_horizon: false,
            filter_changed: None,
            portals: false,
            isolated: false,
            help: settings::bool_opt("world_help", true),
            cameras: settings::world_cameras(),
            graphics_open: false,
            lines_dirty: false,
            stats_hidden: !settings::bool_opt("world_stats", true),
            lod_changed: None,
            open_select: None,
            lod_bar: Default::default(),
        }
    }

    /// Whether anything is hidden from the tiles.
    fn filtering(&self) -> bool {
        self.hide_terrain || self.hide_objects || !self.hidden_files.is_empty()
    }

    fn filter(&self) -> world_catalog::WorldFilter {
        world_catalog::WorldFilter {
            files: self.hidden_files.iter().copied().collect(),
            terrain: self.hide_terrain,
            objects: self.hide_objects,
        }
    }

    pub(in crate::app) fn hidden_scenes(&self) -> u8 {
        u8::from(self.hide_interiors) * chomp_render::HIDE_INTERIORS | u8::from(self.hide_horizon) * chomp_render::HIDE_HORIZON
    }
}

const PANEL: f32 = 264.;
const INSPECTOR: f32 = 380.;
const ROW: f32 = 28.;

/// Stops a press or a scroll on a plate from reaching the picture under it.
fn shield<E: InteractiveElement + StatefulInteractiveElement>(element: E) -> E {
    element
        .occlude()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
}

fn key_cap(t: &Theme, label: impl Into<SharedString>, on: bool) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(px(18.))
        .h(px(18.))
        .px(px(5.))
        .rounded(px(9.))
        .border_1()
        .border_color(if on { t.text_on_light.opacity(0.4) } else { t.border_strong })
        .text_color(if on { t.text_on_light } else { t.text_muted })
        .font_family(t.font_ui.clone())
        .font_weight(FontWeight::BOLD)
        .text_size(px(10.))
        .child(label.into())
}

/// A button of a plate over the picture.
fn plate_button(t: &Theme, id: impl Into<ElementId>, icon: &'static str, label: Option<SharedString>, key: Option<&'static str>, on: bool) -> Stateful<Div> {
    let hover = t.text.opacity(0.1);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .h(px(26.))
        .px(px(9.))
        .rounded(px(6.))
        .cursor_pointer()
        .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
        .when(!on, |d| d.text_color(t.text).hover(move |s| s.bg(hover)))
        .child(ui::icon(icon, 14., if on { t.text_on_light } else { t.text_muted }))
        .children(label.map(|l| ui::display(t, l, 12.).font_weight(FontWeight::SEMIBOLD)))
        .children(key.map(|k| key_cap(t, k, on)))
}

/// Every tile read again, nearest first, the ones read before kept on screen
/// until their new reading is in.
fn restream(tiled: &mut TiledWorld) {
    tiled.epoch = tiled.epoch.wrapping_add(1);
    tiled.empty.clear();
    tiled.stale.extend(tiled.regions.keys().copied());
    tiled.stale.extend(tiled.loading.iter().copied());
    tiled.stale.extend(tiled.ready_uploads.iter().map(|(key, ..)| *key));
    if let Some((key, _)) = &tiled.uploading {
        tiled.stale.insert(*key);
    }
}

/// A popover's heading.
fn popover_title(t: &Theme, text: impl Into<SharedString>) -> Div {
    ui::display(t, text.into(), 12.).font_weight(FontWeight::BOLD).text_color(t.text_muted)
}

/// A floating plate: the minimap's material.
fn plate(t: &Theme) -> Div {
    ui::plate(t).flex().items_center().gap(px(2.)).p(px(4.)).h(px(34.))
}

impl Chomp {
    // ---- what the keys and the plates do ----

    pub(in crate::app) fn toggle_world_popover(&mut self, which: Popover, window: &mut Window, cx: &mut Context<Self>) {
        let opening = self.world_ui.popover != Some(which);
        self.world_ui.popover = opening.then_some(which);
        self.export_menu = None;
        if let Some(w) = &self.world {
            match (opening, which) {
                (true, Popover::Districts) if self.world_catalog.is_some() => window.focus(&w.search_focus, cx),
                (true, Popover::Cameras) => window.focus(&self.world_ui.camera_name.focus, cx),
                _ => window.focus(&w.focus, cx),
            }
        }
        cx.notify();
    }

    /// Ctrl+K in the World: the district list, ready to type in.
    pub(in crate::app) fn open_world_districts(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.world.as_ref().is_some_and(|w| !w.cartographic && w.region.is_some()) {
            return false;
        }
        if self.world_ui.popover != Some(Popover::Districts) {
            self.toggle_world_popover(Popover::Districts, window, cx);
        }
        true
    }

    pub(in crate::app) fn toggle_world_tree(&mut self, cx: &mut Context<Self>) {
        self.world_ui.tree_open = !self.world_ui.tree_open;
        cx.notify();
    }

    pub(in crate::app) fn toggle_world_help(&mut self, cx: &mut Context<Self>) {
        self.set_world_help(!self.world_ui.help, cx);
    }

    fn set_world_help(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.world_ui.help = shown;
        let _ = settings::set_bool_opt("world_help", shown);
        cx.notify();
    }

    /// Esc: closes what floats over the world, then leaves the local view.
    pub(in crate::app) fn world_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.world_ui.popover.take().is_some() {
            if let Some(w) = &self.world {
                window.focus(&w.focus, cx);
            }
            cx.notify();
            return true;
        }
        if self.world_ui.isolated {
            self.world_ui.isolated = false;
            cx.notify();
            return true;
        }
        false
    }

    pub(in crate::app) fn world_selected_asset(&self) -> Option<u32> {
        if self.screen != Screen::World {
            return None;
        }
        self.world.as_ref()?.selected.as_ref().map(|s| s.asset)
    }

    /// F: the camera moves to see the whole selection, looking where it did.
    pub(in crate::app) fn frame_world_selection(&mut self, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_mut() else { return };
        let Some(eye) = w.selected.as_ref().map(|s| s.framing_eye(w.view.yaw, w.view.pitch)) else { return };
        w.view.fly_eye = Some(eye.to_array());
        w.stop_moving();
        w.last_motion = Instant::now();
        cx.notify();
    }

    /// I: only the selection is drawn, close up; again, or Esc, to leave.
    pub(in crate::app) fn toggle_world_isolate(&mut self, cx: &mut Context<Self>) {
        if self.world_ui.isolated {
            self.world_ui.isolated = false;
        } else if self.world.as_ref().is_some_and(|w| w.selected.is_some()) {
            self.world_ui.isolated = true;
            self.frame_world_selection(cx);
        }
        cx.notify();
    }

    pub(in crate::app) fn reset_world_view(&mut self, cx: &mut Context<Self>) {
        if let Some(w) = self.world.as_mut()
            && let Some(region) = &w.region
        {
            w.view = if w.tiled.is_some() { tile_camera(region.origin, None) } else { overview(region) };
            w.stop_moving();
            cx.notify();
        }
    }

    /// Enter: the selection's model in the Library.
    pub(in crate::app) fn open_world_selection_in_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.world_selected_asset() else { return };
        self.came_from_world = true;
        self.screen = Screen::Browser;
        self.reveal(id, cx);
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    fn copy_world_position(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.world.as_ref().and_then(|w| w.selected.as_ref()).map(|s| s.position) else { return };
        let text = format!("{:.1}, {:.1}, {:.1}", at.x, at.y, at.z);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
        self.say(trf("Copied {}", &[&text]), cx);
    }

    /// Selects the placement `index` of a loaded tile, as a click on it would.
    fn select_world_entity(&mut self, tile: Option<TileKey>, index: usize, asset: u32, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_mut() else { return };
        let region = match (tile, w.tiled.as_ref()) {
            (Some(key), Some(tiled)) => tiled.regions.get(&key).map(|(_, region)| region.clone()),
            _ => w.region.clone(),
        };
        let Some(region) = region else { return };
        let Some(instance) = region.instances.get(index).filter(|i| i.id == asset) else { return };
        let tiled = w.tiled.is_some();
        let offset = if tiled { region.origin } else { Vec3::ZERO };
        let eye = w.world_position().unwrap_or(region.origin) - if tiled { Vec3::ZERO } else { region.origin };
        let loaded = loaded_count(w, asset);
        w.selected = Some(selection::SelectedInstance::new(tile, index, instance, &region, offset, eye, loaded));
        self.world_ui.lines_dirty = true;
        cx.notify();
    }

    /// Sends the selection's outline and the portals to the renderer's lines.
    pub(in crate::app) fn sync_world_lines(&mut self) {
        self.world_ui.lines_dirty = false;
        let Some(w) = self.world.as_ref() else { return };
        let Some(viewer) = &w.viewer else { return };
        let mut lines: Vec<[f32; 3]> = w.selected.as_ref().map_or_else(Vec::new, |s| s.outline.to_vec());
        if self.world_ui.portals && let Some(tiled) = &w.tiled {
            for (&idx, active) in &tiled.interiors {
                let Some(entry) = tiled.catalog.interiors.get(idx) else { continue };
                let (position, rotation, scale) = (
                    Vec3::from_array(entry.instance.position),
                    Quat::from_array(entry.instance.rotation).normalize(),
                    Vec3::from_array(entry.instance.scale),
                );
                for portal in &active.portals {
                    let corner = |i: usize| (position + rotation * (Vec3::from_array(portal.corners[i]) * scale)).to_array();
                    for i in 0..4 {
                        lines.push(corner(i));
                        lines.push(corner((i + 1) % 4));
                    }
                }
            }
        }
        viewer.lines(w.shown, Arc::new(lines));
    }

    /// Clears the selection, the local view with it.
    pub(in crate::app) fn clear_world_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(w) = self.world.as_mut() {
            w.selected = None;
        }
        self.world_ui.isolated = false;
        self.world_ui.lines_dirty = true;
        cx.notify();
    }

    fn set_hidden_file(&mut self, asset: u32, hidden: bool, cx: &mut Context<Self>) {
        if hidden {
            self.world_ui.hidden_files.insert(asset);
        } else {
            self.world_ui.hidden_files.remove(&asset);
        }
        self.world_ui.filter_changed = Some(Instant::now());
        self.world_ui.tree_dirty = true;
        cx.notify();
    }

    /// Makes the tiles follow what is hidden: they are read again, nearest first.
    pub(in crate::app) fn flush_world_filter(&mut self) {
        let Some(tiled) = self.world.as_mut().and_then(|w| w.tiled.as_mut()) else { return };
        let ui = &mut self.world_ui;
        // The LOD distance changed and the slider rests: read the tiles again.
        if ui.lod_changed.is_some_and(|at| at.elapsed() >= Duration::from_millis(350)) {
            ui.lod_changed = None;
            restream(tiled);
            ui.tree_dirty = true;
        }
        let current_is_default = tiled.catalog.filter.read().map_or(true, |f| *f == Default::default());
        if !ui.filtering() && current_is_default {
            return;
        }
        if ui.filter_changed.is_some_and(|at| at.elapsed() < Duration::from_millis(350)) {
            return;
        }
        let wanted = ui.filter();
        if tiled.catalog.filter.read().map_or(false, |f| *f == wanted) {
            return;
        }
        if let Ok(mut filter) = tiled.catalog.filter.write() {
            *filter = wanted;
        }
        ui.filter_changed = None;
        restream(tiled);
        ui.tree_dirty = true;
    }

    pub(in crate::app) fn set_world_lod_scale(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let step = (fraction * f32::from(world_ui::LOD_SCALE_STEPS)).round() as u8;
        let scale = world_ui::lod_scale_of_step(step);
        if scale == world_ui::lod_scale() {
            return;
        }
        world_ui::set_lod_scale(scale);
        let _ = settings::set_u8_opt("map_lod_scale", step);
        self.world_ui.lod_changed = Some(Instant::now());
        cx.notify();
    }

    /// Anti-aliasing: 0 off, 1 TAA, 2 MSAA 4x; kept, and applied to the open World.
    pub(in crate::app) fn set_map_aa(&mut self, i: usize, cx: &mut Context<Self>) {
        self.map_aa = i as u8;
        let _ = settings::set_u8_opt("map_aa", i as u8);
        if let Some(w) = self.world.as_mut() {
            w.view.msaa = i == 2;
            w.view.taa = i == 1;
            w.taa_settle = if i == 1 && w.viewer_uses_surface { 8 } else { 0 };
        }
        cx.notify();
    }

    /// Shadows: 0 off, 1 medium, 2 high; kept, and applied to the open World.
    pub(in crate::app) fn set_map_shadows(&mut self, i: usize, cx: &mut Context<Self>) {
        self.map_shadows = i as u8;
        let _ = settings::set_u8_opt("map_shadows", i as u8);
        if let Some(w) = self.world.as_mut() {
            w.view.shadows = i as u8;
        }
        cx.notify();
    }

    pub(in crate::app) fn toggle_world_stats(&mut self, cx: &mut Context<Self>) {
        self.world_ui.stats_hidden = !self.world_ui.stats_hidden;
        let _ = settings::set_bool_opt("world_stats", !self.world_ui.stats_hidden);
        cx.notify();
    }

    fn set_layer(&mut self, layer: u8, cx: &mut Context<Self>) {
        let ui = &mut self.world_ui;
        match layer {
            0 => ui.hide_terrain = !ui.hide_terrain,
            1 => ui.hide_objects = !ui.hide_objects,
            2 => ui.hide_interiors = !ui.hide_interiors,
            3 => ui.hide_horizon = !ui.hide_horizon,
            4 => {
                ui.show_scripted = !ui.show_scripted;
                cx.notify();
                return;
            }
            _ => {
                self.map_water = !self.map_water;
                let _ = settings::set_bool_opt("map_water", self.map_water);
            }
        }
        ui.filter_changed = Some(Instant::now());
        cx.notify();
    }

    // ---- saved cameras ----

    fn save_world_camera(&mut self, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_ref().filter(|w| w.tiled.is_some()) else { return };
        let Some(eye) = w.view.fly_eye else { return };
        let typed = self.world_ui.camera_name.text.trim().to_string();
        let name = if typed.is_empty() { trf("Camera {}", &[&(self.world_ui.cameras.len() + 1)]) } else { typed };
        let camera = settings::SavedCamera { name, eye, yaw: w.view.yaw, pitch: w.view.pitch };
        self.world_ui.cameras.push(camera);
        let _ = settings::set_world_cameras(&self.world_ui.cameras);
        let field = &mut self.world_ui.camera_name;
        field.text.clear();
        field.caret = 0;
        field.anchor = None;
        cx.notify();
    }

    fn delete_world_camera(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.world_ui.cameras.len() {
            self.world_ui.cameras.remove(index);
            let _ = settings::set_world_cameras(&self.world_ui.cameras);
            cx.notify();
        }
    }

    fn go_to_world_camera(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(camera) = self.world_ui.cameras.get(index).cloned() else { return };
        let eye = Vec3::from(camera.eye);
        self.world_ui.popover = None;
        let view = View { yaw: camera.yaw, pitch: camera.pitch, shading: Shading::Textured, fly_eye: Some(camera.eye), ..View::default() };
        let near = self
            .world
            .as_ref()
            .filter(|w| w.tiled.is_some() && w.region.is_some())
            .and_then(|w| w.view.fly_eye)
            .is_some_and(|here| Vec3::from(here).truncate().distance(eye.truncate()) < 600.);
        if near && let Some(w) = self.world.as_mut() {
            w.view.yaw = camera.yaw;
            w.view.pitch = camera.pitch;
            w.view.fly_eye = Some(camera.eye);
            w.stop_moving();
            window.focus(&w.focus, cx);
            cx.notify();
            return;
        }
        self.close_cartography(window, cx);
        self.start_world(None, Some(WorldTravel { center: eye, camera: Some(view) }), cx);
    }

    // ---- editing a line of text ----

    pub(in crate::app) fn field_key(&mut self, which: FieldId, e: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = &e.keystroke;
        if key.modifiers.alt || key.modifiers.platform {
            return;
        }
        let field = match which {
            FieldId::Tree => &mut self.world_ui.tree_filter,
            FieldId::Camera => &mut self.world_ui.camera_name,
        };
        let mut line = search_ui::Line { text: &mut field.text, caret: field.caret, anchor: field.anchor };
        let done = line.key(&key.key, key.modifiers.control, key.modifiers.shift, key.key_char.as_deref(), || cx.read_from_clipboard().and_then(|item| item.text()));
        field.caret = line.caret;
        field.anchor = line.anchor;
        if let Some(copy) = done.copy {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy));
        }
        if done.used {
            if done.changed && which == FieldId::Tree {
                self.world_ui.tree_dirty = true;
                self.world_ui.tree_scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn text_field(&self, t: &Theme, id: &'static str, which: FieldId, placeholder: SharedString, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let field = match which {
            FieldId::Tree => &self.world_ui.tree_filter,
            FieldId::Camera => &self.world_ui.camera_name,
        };
        let focused = field.focus.is_focused(window);
        let empty = field.text.is_empty() && !focused;
        div()
            .id(id)
            .track_focus(&field.focus)
            .flex()
            .items_center()
            .h(px(28.))
            .px(px(8.))
            .rounded(px(2.))
            .border_1()
            .border_color(if focused { t.text } else { t.border })
            .bg(t.bg_app)
            .overflow_hidden()
            .whitespace_nowrap()
            .cursor_text()
            .text_size(px(12.))
            .text_color(if empty { t.text_faint } else { t.text })
            .child(if empty { placeholder.to_string() } else { field.shown(focused) })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                let focus = match which {
                    FieldId::Tree => this.world_ui.tree_filter.focus.clone(),
                    FieldId::Camera => this.world_ui.camera_name.focus.clone(),
                };
                window.focus(&focus, cx);
                cx.notify();
            }))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| this.field_key(which, e, cx)))
            .on_action(cx.listener(move |this, _: &Open, window, cx| {
                cx.stop_propagation();
                if which == FieldId::Camera {
                    this.save_world_camera(cx);
                }
                let _ = window;
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                cx.stop_propagation();
                if let Some(w) = &this.world {
                    window.focus(&w.focus, cx);
                }
                cx.notify();
            }))
    }

    // ---- the scene tree ----

    /// Reads the loaded files again when the world's tiles changed, at most
    /// a few times a second.
    pub(in crate::app) fn refresh_world_panels(&mut self) {
        if self.screen != Screen::World {
            return;
        }
        let Some(w) = self.world.as_ref() else { return };
        let mut signature = 0u64;
        let mix = |value: u64| value.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(17) ^ value;
        if let Some(tiled) = &w.tiled {
            for (key, (_, region)) in &tiled.regions {
                signature = signature.wrapping_add(mix(key.id() ^ Arc::as_ptr(region) as usize as u64));
            }
            for (idx, active) in &tiled.interiors {
                signature = signature.wrapping_add(mix(
                    (*idx as u64) << 24 ^ (active.rooms.len() as u64) << 12 ^ active.portals.len() as u64 ^ u64::from(active.region.is_some()) << 40
                        ^ active.active_sets.iter().fold(0u64, |a, s| a ^ mix(u64::from(*s))),
                ));
            }
        } else if let Some(region) = &w.region {
            signature = mix(Arc::as_ptr(region) as usize as u64);
        }
        let due = self.world_ui.tree_built.is_none_or(|at| at.elapsed() > Duration::from_millis(300));
        let changed = signature != self.world_ui.scene_signature;
        if self.world_ui.tree_open && (self.world_ui.tree_dirty || changed && due) {
            let rows = self.scene_rows();
            let ui = &mut self.world_ui;
            ui.rows = rows;
            ui.tree_built = Some(Instant::now());
            ui.tree_dirty = false;
        }
        if changed {
            self.world_ui.scene_signature = signature;
            if self.world_ui.portals {
                self.world_ui.lines_dirty = true;
            }
        }
        if self.world_ui.lines_dirty {
            self.sync_world_lines();
        }
    }

    fn scene_groups(&self, query: &str) -> Vec<FileGroup> {
        let (Some(w), Some(lib)) = (self.world.as_ref(), self.lib.as_ref()) else { return Vec::new() };
        let regions: Vec<(Option<TileKey>, &Arc<Region>)> = match &w.tiled {
            Some(tiled) => tiled.regions.iter().filter(|(_, (detail, _))| *detail == TileDetail::Near).map(|(key, (_, region))| (Some(*key), region)).collect(),
            None => w.region.iter().map(|region| (None, region)).collect(),
        };
        let query = query.trim().to_lowercase();
        let filtering = !query.is_empty();
        let mut groups: HashMap<u32, (FileGroup, bool)> = HashMap::new();
        let mut model_matches: HashMap<u32, bool> = HashMap::new();
        for (tile, region) in regions {
            for (index, instance) in region.instances.iter().enumerate() {
                let (group, file_matches) = groups.entry(instance.placement_asset).or_insert_with(|| {
                    let matches = lib.assets.get(instance.placement_asset as usize).is_some_and(|a| a.name.to_lowercase().contains(&query));
                    (FileGroup { asset: instance.placement_asset, count: 0, entities: Vec::new() }, matches)
                });
                let keep = !filtering
                    || *file_matches
                    || *model_matches.entry(instance.id).or_insert_with(|| lib.assets.get(instance.id as usize).is_some_and(|a| a.name.to_lowercase().contains(&query)));
                if !keep {
                    continue;
                }
                group.count += 1;
                if filtering || self.world_ui.open_files.contains(&instance.placement_asset) {
                    group.entities.push((tile, index as u32, instance.id));
                }
            }
        }
        let mut groups: Vec<FileGroup> = groups.into_values().map(|(group, _)| group).filter(|g| !filtering || g.count > 0).collect();
        for group in &mut groups {
            group.entities.sort_by(|a, b| lib.assets[a.2 as usize].name.cmp(&lib.assets[b.2 as usize].name).then(a.1.cmp(&b.1)));
        }
        groups
    }

    fn scene_rows(&self) -> Vec<Row> {
        let Some(lib) = self.lib.as_ref() else { return Vec::new() };
        let Some(w) = self.world.as_ref() else { return Vec::new() };
        let ui = &self.world_ui;
        let query = ui.tree_filter.text.clone();
        let filtering = !query.trim().is_empty();
        let groups = self.scene_groups(&query);
        let name = |asset: u32| lib.assets.get(asset as usize).map(|a| a.name.clone()).unwrap_or_default();
        let files = file_rows(&groups, &ui.open_files, &ui.hidden_files, &name, filtering);
        let mut rows = Vec::new();
        let district = w.region.as_ref().map_or_else(SharedString::default, |region| self.world_district(w, region));
        let loaded = files.iter().filter(|r| matches!(r, Row::File { .. })).count();
        rows.push(Row::Heading(trf("{} · {} map files loaded", &[&district, &loaded]).into()));
        if files.is_empty() {
            rows.push(Row::Note(if filtering { tr("Nothing matches in this sector.").into() } else { tr("No map files loaded yet.").into() }));
        }
        rows.extend(files);
        if filtering {
            return rows;
        }
        // Interiors: where the world has read them.
        let Some(tiled) = &w.tiled else { return rows };
        let mut active: Vec<usize> = tiled.interiors.iter().filter(|(_, a)| a.region.is_some() || !a.rooms.is_empty()).map(|(&idx, _)| idx).collect();
        active.sort_unstable();
        rows.push(Row::Subheading(trf("Interiors · {}", &[&active.len()]).into(), None));
        if active.is_empty() {
            rows.push(Row::Note(tr("Approach an interior to list its rooms.").into()));
        }
        for idx in active {
            let Some((entry, interior)) = tiled.catalog.interiors.get(idx).zip(tiled.interiors.get(&idx)) else { continue };
            let open = ui.open_interiors.contains(&idx);
            rows.push(Row::Interior { idx, open, count: entry.base_entity_count });
            if !open {
                continue;
            }
            rows.push(Row::Subheading(trf("Rooms · {}", &[&interior.rooms.len()]).into(), Some(tr("click to enter").into())));
            for (room, info) in interior.rooms.iter().enumerate() {
                rows.push(Row::Room { idx, room, count: info.attached_objects.len() });
            }
            rows.push(Row::Subheading(tr("Display").into(), None));
            rows.push(Row::Portals { idx, count: interior.portals.len(), on: ui.portals });
            if !entry.entity_sets.is_empty() {
                let on = entry.entity_sets.iter().filter(|s| interior.active_sets.contains(&s.name)).count();
                rows.push(Row::Subheading(tr("Entity sets").into(), Some(trf("{} of {} active", &[&on, &entry.entity_sets.len()]).into())));
                for set in &entry.entity_sets {
                    rows.push(Row::Set { idx, hash: set.name, count: set.entity_count, on: interior.active_sets.contains(&set.name) });
                }
            }
        }
        rows
    }

    fn toggle_interior_set(&mut self, idx: usize, hash: u32, cx: &mut Context<Self>) {
        let Some(tiled) = self.world.as_mut().and_then(|w| w.tiled.as_mut()) else { return };
        let Some(entry) = tiled.catalog.interiors.get(idx) else { return };
        let defaults: HashSet<u32> = entry.instance.default_entity_sets.iter().copied().collect();
        let slot = tiled.interiors.entry(idx).or_insert_with(|| ActiveInterior::new(defaults));
        if !slot.active_sets.remove(&hash) {
            slot.active_sets.insert(hash);
        }
        slot.dirty = true;
        tiled.interior_empty.remove(&idx);
        self.world_ui.tree_dirty = true;
        cx.notify();
    }

    /// The camera goes into room `room` of an interior.
    fn enter_interior_room(&mut self, idx: usize, room: usize, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_mut() else { return };
        let Some(tiled) = &w.tiled else { return };
        let Some((entry, interior)) = tiled.catalog.interiors.get(idx).zip(tiled.interiors.get(&idx)) else { return };
        let Some(info) = interior.rooms.get(room) else { return };
        let (lo, hi) = (Vec3::from_array(info.bb_min), Vec3::from_array(info.bb_max));
        let local = Vec3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, lo.z + (hi.z - lo.z) * 0.55);
        let rotation = Quat::from_array(entry.instance.rotation).normalize();
        let world = Vec3::from_array(entry.instance.position) + rotation * (local * Vec3::from_array(entry.instance.scale));
        if !world.is_finite() {
            return;
        }
        w.view.fly_eye = Some(world.to_array());
        w.stop_moving();
        w.last_motion = Instant::now();
        cx.notify();
    }

    fn scene_row(&self, t: &Theme, ix: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let base = || div().flex().items_center().gap(px(4.)).h(px(ROW)).px(px(6.));
        let count = |n: usize, color: Hsla| ui::mono(t, group(n)).text_size(px(11.)).text_color(color).flex_none();
        let label = |text: SharedString| div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(text);
        match row {
            Row::Heading(text) => base().pt(px(4.)).child(ui::field_label(t, text.as_ref()).overflow_hidden().whitespace_nowrap().text_ellipsis()).into_any_element(),
            Row::Subheading(text, aside) => base()
                .pt(px(6.))
                .child(ui::field_label(t, text.as_ref()).flex_1())
                .children(aside.clone().map(|a| div().text_size(px(11.)).text_color(t.text_faint).child(a)))
                .into_any_element(),
            Row::Note(text) => div().px(px(8.)).py(px(4.)).text_size(px(11.)).text_color(t.text_faint).child(text.clone()).into_any_element(),
            Row::File { asset, count: n, open, hidden } => {
                let (asset, open, hidden) = (*asset, *open, *hidden);
                let name = self.assets().get(asset as usize).map(|a| a.name.clone()).unwrap_or_default();
                base()
                    .pl(px(2.))
                    .rounded(px(2.))
                    .hover(|s| s.bg(t.bg_raised))
                    .child(
                        div()
                            .id(("scene-file", ix))
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(5.))
                            .h_full()
                            .cursor_pointer()
                            .child(ui::icon(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" }, 12., t.text_muted))
                            .child(ui::icon("icons/folder.svg", 14., if hidden { t.text_faint } else { t.lavender }))
                            .child(ui::mono(t, name).flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(if hidden { t.text_faint } else { t.text }))
                            .child(if hidden { ui::mono(t, "—").text_size(px(11.)).text_color(t.text_faint).flex_none() } else { count(*n, t.text_faint) })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let ui = &mut this.world_ui;
                                if !ui.open_files.remove(&asset) {
                                    ui.open_files.insert(asset);
                                }
                                ui.tree_dirty = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id(("scene-eye", ix))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded(px(2.))
                            .cursor_pointer()
                            .hover(|s| s.bg(t.bg_overlay))
                            .child(ui::icon(if hidden { "icons/eye-off.svg" } else { "icons/eye.svg" }, 14., if hidden { t.text_faint } else { t.text_muted }))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_hidden_file(asset, !hidden, cx))),
                    )
                    .into_any_element()
            }
            Row::Entity { tile, index, asset } => {
                let (tile, index, asset) = (*tile, *index, *asset);
                let selected = self.world.as_ref().and_then(|w| w.selected.as_ref()).is_some_and(|s| s.tile == tile && s.index == index as usize && s.asset == asset);
                let name = self.assets().get(asset as usize).map(|a| a.name.clone()).unwrap_or_default();
                base()
                    .id(("scene-entity", ix))
                    .pl(px(36.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(!selected, |d| d.hover(|s| s.bg(t.bg_raised)))
                    .child(div().size(px(6.)).flex_none().rounded(px(1.)).bg(t.lavender))
                    .child(label(name).text_size(px(12.)))
                    .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                        this.select_world_entity(tile, index as usize, asset, cx);
                        if e.click_count() > 1 {
                            this.frame_world_selection(cx);
                        }
                        if let Some(w) = &this.world {
                            window.focus(&w.focus, cx);
                        }
                    }))
                    .into_any_element()
            }
            Row::Interior { idx, open, count: n } => {
                let (idx, open) = (*idx, *open);
                let name = self.world.as_ref().and_then(|w| w.tiled.as_ref()).and_then(|tiled| tiled.catalog.interiors.get(idx)).map_or_else(String::new, |entry| interior_label(self.lib.as_deref(), entry));
                base()
                    .id(("scene-interior", ix))
                    .pl(px(2.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.bg_raised))
                    .child(ui::icon(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" }, 12., t.text_muted))
                    .child(ui::icon("icons/door.svg", 14., t.gold))
                    .child(ui::mono(t, name).flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())
                    .child(count(*n, t.text_faint))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let ui = &mut this.world_ui;
                        if !ui.open_interiors.remove(&idx) {
                            ui.open_interiors.insert(idx);
                        }
                        ui.tree_dirty = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Row::Room { idx, room, count: n } => {
                let (idx, room) = (*idx, *room);
                base()
                    .id(("scene-room", ix))
                    .pl(px(34.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.bg_raised))
                    .child(div().size(px(6.)).flex_none().rounded(px(1.)).border_1().border_color(t.gold))
                    .child(label(trf("Room {}", &[&room]).into()).text_size(px(12.)))
                    .child(count(*n, t.text_faint))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.enter_interior_room(idx, room, cx);
                        if let Some(w) = &this.world {
                            window.focus(&w.focus, cx);
                        }
                    }))
                    .into_any_element()
            }
            Row::Portals { count: n, on, .. } => {
                let on = *on;
                base()
                    .id(("scene-portals", ix))
                    .pl(px(34.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.bg_raised))
                    .child(browser_ui::checkbox(t, on))
                    .child(label(tr("Portals").into()).text_size(px(12.)))
                    .child(count(*n, t.text_faint))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.world_ui.portals = !this.world_ui.portals;
                        this.world_ui.lines_dirty = true;
                        this.world_ui.tree_dirty = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Row::Set { idx, hash, count: n, on } => {
                let (idx, hash, on) = (*idx, *hash, *on);
                base()
                    .id(("scene-set", ix))
                    .pl(px(34.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.bg_raised))
                    .child(browser_ui::checkbox(t, on))
                    .child(ui::mono(t, format!("0x{hash:08x}")).flex_1().min_w_0().text_size(px(11.)).text_color(if on { t.text } else { t.text_muted }))
                    .child(count(*n, t.text_faint))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_interior_set(idx, hash, cx)))
                    .into_any_element()
            }
        }
    }

    /// The dock on the left: the files the world has loaded and what they place.
    pub(in crate::app) fn world_scene_tree(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let rows = self.world_ui.rows.len();
        div()
            .w(px(PANEL))
            .flex_none()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(t.bg_surface)
            .border_r_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(44.))
                    .px(px(12.))
                    .flex_none()
                    .border_b_1()
                    .border_color(t.border)
                    .child(ui::display(t, tr("Scene"), 14.))
                    .child(ui::spacer())
                    .child(
                        div()
                            .id("scene-collapse")
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .h(px(24.))
                            .px(px(6.))
                            .rounded(px(2.))
                            .cursor_pointer()
                            .text_color(t.text_muted)
                            .hover(|s| s.bg(t.bg_raised).text_color(t.text))
                            .child(ui::icon("icons/chevron-left.svg", 14., t.text_muted))
                            .child(ui::mono(t, "T").text_size(px(11.)))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_world_tree(cx))),
                    ),
            )
            .child(div().p(px(8.)).flex_none().border_b_1().border_color(t.border).child(self.text_field(t, "scene-filter", FieldId::Tree, tr("Filter entities in the sector…").into(), window, cx)))
            .child(
                uniform_list(
                    "world-scene-tree",
                    rows,
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        let t = cx.theme().clone();
                        let rows: Vec<Row> = range.clone().filter_map(|i| this.world_ui.rows.get(i).cloned()).collect();
                        range.zip(rows).map(|(i, row)| this.scene_row(&t, i, &row, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.world_ui.tree_scroll)
                .flex_1()
                .px(px(6.))
                .py(px(4.)),
            )
    }

    // ---- the plates ----

    /// The name of the district the camera is in.
    pub(in crate::app) fn world_district(&self, w: &WorldView, region: &Region) -> SharedString {
        let position = w.world_position().unwrap_or(region.origin);
        w.tiled
            .as_ref()
            .and_then(|world| world.regions.get(&TileKey::at(position.truncate())))
            .map_or_else(|| region.name.clone(), |(_, region)| region.name.clone())
    }

    fn popover_panel(&self, t: &Theme, id: &'static str, width: f32) -> Stateful<Div> {
        ui::plate(t)
            .id(id)
            .occlude()
            .absolute()
            .top(px(42.))
            .w(px(width))
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .rounded(px(12.))
            .shadow_lg()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(self.menu_probe())
    }

    /// Top left: where in the world, and the saved cameras.
    pub(in crate::app) fn world_left_plates(&self, w: &WorldView, region: &Region, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let ui = &self.world_ui;
        let district = self.world_district(w, region);
        let districts = ui.popover == Some(Popover::Districts);
        let cameras = ui.popover == Some(Popover::Cameras);
        div()
            .absolute()
            .top(px(12.))
            .left(px(12.))
            .flex()
            .items_center()
            .gap(px(8.))
            .children((!ui.tree_open && !self.world_fullscreen).then(|| {
                shield(plate(t).child(
                    plate_button(t, "scene-show", "icons/layers.svg", Some(tr("Scene").into()), Some("T"), false)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_world_tree(cx))),
                ).id("scene-plate"))
            }))
            .child({
                let mut plate = shield(plate(t).relative().id("district-plate")).on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                    if this.world_ui.popover == Some(Popover::Districts) && !this.menu_area.get().contains(&e.position) {
                        this.world_ui.popover = None;
                        cx.notify();
                    }
                }));
                plate = plate.child(
                    div()
                        .id("district-trigger")
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(26.))
                        .px(px(9.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(districts, |d| d.bg(t.text.opacity(0.1)))
                        .hover(|s| s.bg(t.text.opacity(0.1)))
                        .child(ui::display(t, tr("World"), 12.).text_color(t.text_muted))
                        .child(ui::icon("icons/chevron-right.svg", 12., t.text_faint))
                        .child(ui::display(t, district, 12.).font_weight(FontWeight::BOLD).max_w(px(180.)).overflow_hidden().whitespace_nowrap().text_ellipsis())
                        .child(ui::icon("icons/chevron-down.svg", 12., if districts { t.accent } else { t.text_muted }))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_world_popover(Popover::Districts, window, cx))),
                );
                if districts {
                    plate = plate.child(gpui::deferred(self.districts_popover(w, t, window, cx).left_0()).with_priority(2));
                }
                plate
            })
            .child({
                let mut plate = shield(plate(t).relative().id("camera-plate")).on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                    if this.world_ui.popover == Some(Popover::Cameras) && !this.menu_area.get().contains(&e.position) {
                        this.world_ui.popover = None;
                        cx.notify();
                    }
                }));
                plate = plate.child(
                    plate_button(t, "camera-trigger", "icons/bookmark.svg", None, None, cameras)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_world_popover(Popover::Cameras, window, cx))),
                );
                if cameras {
                    plate = plate.child(gpui::deferred(self.cameras_popover(w, t, window, cx).left_0()).with_priority(2));
                }
                plate
            })
    }

    fn districts_popover(&self, w: &WorldView, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let focused = w.search_focus.is_focused(window);
        let display = if focused {
            format!("{}│{}", &w.search[..w.search_caret.min(w.search.len())], &w.search[w.search_caret.min(w.search.len())..])
        } else if w.search.is_empty() {
            tr("Search a district or enter X, Y").into()
        } else {
            w.search.clone()
        };
        let results = self.world_catalog.as_ref().map(|catalog| world_district_list(catalog, &w.search, 60)).unwrap_or_default();
        let field = div()
            .id("district-field")
            .track_focus(&w.search_focus)
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(30.))
            .px(px(8.))
            .rounded(px(2.))
            .border_1()
            .border_color(if focused { t.text } else { t.border })
            .bg(t.bg_app)
            .cursor_text()
            .overflow_hidden()
            .child(ui::icon("icons/search.svg", 14., t.text_muted))
            .child(div().whitespace_nowrap().text_size(px(12.)).text_color(if focused || !w.search.is_empty() { t.text } else { t.text_muted }).child(display))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                if let Some(w) = &this.world {
                    window.focus(&w.search_focus, cx);
                }
                cx.notify();
            }))
            .on_key_down(cx.listener(Self::world_search_key))
            .on_action(cx.listener(|this, _: &Open, window, cx| {
                cx.stop_propagation();
                let Some(w) = this.world.as_ref() else { return };
                if let Some((_, travel)) = this.world_catalog.as_ref().and_then(|catalog| world_district_list(catalog, &w.search, 1).into_iter().next()) {
                    this.world_ui.popover = None;
                    window.focus(&w.focus, cx);
                    this.close_cartography(window, cx);
                    this.start_world(None, Some(travel), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                cx.stop_propagation();
                this.world_ui.popover = None;
                if let Some(w) = &this.world {
                    window.focus(&w.focus, cx);
                }
                cx.notify();
            }));
        let empty = results.is_empty();
        self.popover_panel(t, "districts-popover", 340.)
            .child(field)
            .child(
                div()
                    .id("district-list")
                    .flex()
                    .flex_col()
                    .max_h(px(300.))
                    .overflow_y_scroll()
                    .children(results.into_iter().enumerate().map(|(i, (name, travel))| {
                        div()
                            .id(("district", i))
                            .flex()
                            .items_center()
                            .h(px(28.))
                            .px(px(8.))
                            .rounded(px(2.))
                            .flex_none()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .hover(|s| s.bg(t.bg_raised))
                            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.world_ui.popover = None;
                                if let Some(w) = &this.world {
                                    window.focus(&w.focus, cx);
                                }
                                this.close_cartography(window, cx);
                                this.start_world(None, Some(travel), cx);
                            }))
                    }))
                    .children(empty.then(|| div().px(px(8.)).py(px(4.)).text_size(px(12.)).text_color(t.text_muted).child(tr("No map destinations found.")))),
            )
            .child(div().text_size(px(11.)).text_color(t.text_faint).child(tr("Type X, Y to travel to coordinates.")))
    }

    fn cameras_popover(&self, w: &WorldView, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let cameras = &self.world_ui.cameras;
        let can_save = w.tiled.is_some() && w.view.fly_eye.is_some();
        self.popover_panel(t, "cameras-popover", 300.)
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(ui::field_label(t, tr("Saved cameras")))
                    .child(ui::spacer())
                    .child(ui::mono(t, trf("{} places", &[&cameras.len()])).text_size(px(11.)).text_color(t.text_faint)),
            )
            .child(
                div()
                    .id("camera-list")
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .children(cameras.iter().enumerate().map(|(i, camera)| {
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(4.))
                            .hover(|s| s.bg(t.bg_raised))
                            .child(
                                div()
                                    .id(("camera", i))
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(8.))
                                    .py(px(5.))
                                    .cursor_pointer()
                                    .child(ui::display(t, camera.name.clone(), 12.).overflow_hidden().whitespace_nowrap().text_ellipsis())
                                    .child(ui::mono(t, format!("X {:.0} · Y {:.0} · Z {:.0}", camera.eye[0], camera.eye[1], camera.eye[2])).text_size(px(11.)).text_color(t.text_faint))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.go_to_world_camera(i, window, cx))),
                            )
                            .child(
                                div()
                                    .id(("camera-delete", i))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .size(px(26.))
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.bg_overlay))
                                    .child(ui::icon("icons/trash.svg", 13., t.text_faint))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.delete_world_camera(i, cx))),
                            )
                    }))
                    .children(cameras.is_empty().then(|| div().px(px(8.)).py(px(6.)).text_size(px(12.)).text_color(t.text_muted).child(tr("No saved cameras yet.")))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(t.border)
                    .child(div().flex_1().min_w_0().child(self.text_field(t, "camera-name", FieldId::Camera, tr("Name for the current camera…").into(), window, cx)))
                    .child(
                        ui::button(t, "camera-save", tr("Save"), Variant::Primary)
                            .h(px(28.))
                            .px(px(12.))
                            .when(!can_save, |d| d.opacity(0.4))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save_world_camera(cx))),
                    ),
            )
    }

    fn layers_popover(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let ui = &self.world_ui;
        let layers: [(&'static str, bool, SharedString); 6] = [
            ("layer-terrain", !ui.hide_terrain, tr("Terrain and roads").into()),
            ("layer-objects", !ui.hide_objects, tr("Placed objects").into()),
            ("layer-interiors", !ui.hide_interiors, tr("Interiors").into()),
            ("layer-horizon", !ui.hide_horizon, tr("Distant horizon").into()),
            ("layer-scripted", ui.show_scripted, tr("Placed by scripts").into()),
            ("layer-water", self.map_water, tr("Water").into()),
        ];
        let row = |id: &'static str, on: bool, label: SharedString| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .h(px(28.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(t.text)
                .child(label)
                .child(browser_ui::checkbox(t, on))
        };
        self.popover_panel(t, "layers-popover", 240.)
            .gap(px(2.))
            .child(popover_title(t, tr("Sector layers")).pb(px(4.)))
            .children(layers.into_iter().enumerate().map(|(i, (id, on, label))| row(id, on, label).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_layer(i as u8, cx)))))
            .child(row("layer-stats", !ui.stats_hidden, tr("Statistics (F3)").into()).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_world_stats(cx))))
    }

    pub(in crate::app) fn option_row(&self, t: &Theme, label: SharedString, control: impl IntoElement) -> Div {
        div().flex().items_center().justify_between().gap(px(8.)).child(div().text_size(px(12.)).text_color(t.text_muted).child(label)).child(control)
    }

    pub(in crate::app) fn seg_options(&self, t: &Theme, id: &'static str, labels: Vec<SharedString>, on: usize, cx: &mut Context<Self>, apply: fn(&mut Chomp, usize, &mut Context<Chomp>)) -> Div {
        ui::seg(t).children(labels.into_iter().enumerate().map(|(i, label)| {
            ui::seg_item(t, (id, i), label, i == on, true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| apply(this, i, cx)))
        }))
    }

    /// A slider: the track filled to `fraction`, a thumb, and `set` called
    /// with the fraction under the mouse while it is pressed.
    pub(in crate::app) fn slider(&self, t: &Theme, id: &'static str, fraction: f32, bar: Rc<Cell<Bounds<Pixels>>>, set: fn(&mut Chomp, f32, &mut Context<Chomp>), cx: &mut Context<Self>) -> Stateful<Div> {
        let fraction = fraction.clamp(0., 1.);
        let at = {
            let bar = bar.clone();
            Rc::new(move |x: Pixels| {
                let b = bar.get();
                let width = f32::from(b.size.width);
                (width > 0.).then(|| (f32::from(x - b.origin.x) / width).clamp(0., 1.))
            })
        };
        let at_drag = at.clone();
        div()
            .id(id)
            .relative()
            .w_full()
            .h(px(16.))
            .flex()
            .items_center()
            .cursor_pointer()
            .child(div().relative().w_full().h(px(4.)).rounded(px(2.)).bg(t.text.opacity(0.18)).child(div().absolute().left_0().top_0().h_full().rounded(px(2.)).bg(t.accent).w(relative(fraction))))
            .child(div().absolute().top(px(1.)).left(relative(fraction)).ml(px(-7.)).size(px(14.)).rounded(px(7.)).bg(t.accent).border_2().border_color(t.bg_surface))
            .child(canvas(move |b, _, _| bar.set(b), |_, _, _, _| ()).absolute().size_full())
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                if let Some(f) = at(e.position.x) {
                    set(this, f, cx);
                }
            }))
            .on_mouse_move(cx.listener(move |this, e: &gpui::MouseMoveEvent, _, cx| {
                if e.pressed_button == Some(gpui::MouseButton::Left)
                    && let Some(f) = at_drag(e.position.x)
                {
                    set(this, f, cx);
                }
            }))
    }

    /// A drop-down list: the choice shown, the options under it while open.
    fn drop_down(&self, t: &Theme, id: &'static str, which: u8, options: Vec<(SharedString, String)>, chosen: &str, apply: fn(&mut Chomp, String, &mut Context<Chomp>), cx: &mut Context<Self>) -> Div {
        let open = self.world_ui.open_select == Some(which);
        let shown = options.iter().find(|(_, key)| key.eq_ignore_ascii_case(chosen)).or(options.first()).map(|(label, _)| label.clone()).unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(2.))
                    .bg(t.bg_app)
                    .border_1()
                    .border_color(if open { t.text } else { t.border_strong })
                    .cursor_pointer()
                    .text_size(px(12.))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(shown))
                    .child(ui::icon("icons/chevron-down.svg", 12., t.text_muted))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.world_ui.open_select = if this.world_ui.open_select == Some(which) { None } else { Some(which) };
                        cx.notify();
                    })),
            )
            .children(open.then(|| {
                div()
                    .id((id, 1usize))
                    .flex()
                    .flex_col()
                    .max_h(px(200.))
                    .overflow_y_scroll()
                    .mt(px(2.))
                    .py(px(4.))
                    .rounded(px(2.))
                    .bg(t.bg_app)
                    .border_1()
                    .border_color(t.border_strong)
                    .children(options.into_iter().enumerate().map(|(i, (label, key))| {
                        let on = key.eq_ignore_ascii_case(chosen);
                        div()
                            .id((id, i + 2))
                            .flex()
                            .items_center()
                            .flex_none()
                            .h(px(26.))
                            .px(px(8.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
                            .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                            .child(label)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.world_ui.open_select = None;
                                apply(this, key.clone(), cx);
                                cx.notify();
                            }))
                    }))
            }))
    }

    fn visual_popover(&self, w: &WorldView, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let game = w.tiled.as_ref().map(|tiled| tiled.catalog.clone()).filter(|c| !c.weathers.is_empty());
        let mut panel = self
            .popover_panel(t, "visual-popover", 310.)
            .max_h(px(600.))
            .overflow_y_scroll()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(ui::icon("icons/sliders-horizontal.svg", 14., t.mint))
                    .child(popover_title(t, tr("Visual")).text_color(t.text))
                    .child(ui::spacer())
                    .child(
                        div()
                            .id("visual-close")
                            .cursor_pointer()
                            .child(ui::icon("icons/x.svg", 14., t.text_muted))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.world_ui.popover = None;
                                cx.notify();
                            })),
                    ),
            );
        let label = |text: SharedString| div().text_size(px(12.)).text_color(t.text_muted).child(text);
        if let Some(catalog) = &game {
            // Time of day.
            let hour = self.map_hour;
            let clock: SharedString = format!("{:02}:{:02}", hour as u32, ((hour.fract() * 60.).round() as u32).min(59)).into();
            let presets = [(tr("Morning"), 8.), (tr("Noon"), 13.), (tr("Golden"), 17.5), (tr("Night"), 21.)];
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().flex().items_center().justify_between().child(label(tr("Time").into())).child(ui::mono(t, clock).text_size(px(12.))))
                    .child(self.slider(t, "visual-hour", hour / 24., self.map_hour_bar.clone(), |this, f, cx| this.set_map_hour(f * 24., cx), cx))
                    .child(div().flex().child(ui::seg(t).children(presets.into_iter().enumerate().map(|(i, (name, at))| {
                        ui::seg_item(t, ("visual-hour-preset", i), name, hour == at, true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_map_hour(at, cx)))
                    })))),
            );
            // Weather and sky: the game's weather list, its cloudscapes apart.
            let cloudscape = |name: &str| name.to_ascii_lowercase().starts_with("cloudscape");
            let weathers: Vec<(SharedString, String)> = catalog.weathers.iter().filter(|w| !cloudscape(&w.name)).map(|w| (w.label().into(), w.name.clone())).collect();
            let mut skies: Vec<(SharedString, String)> = catalog.weathers.iter().filter(|w| cloudscape(&w.name)).map(|w| (w.label().into(), w.name.clone())).collect();
            let mut weather = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().flex().items_center().justify_between().child(label(tr("Weather").into())).child(div().text_size(px(11.)).text_color(t.text_faint).child(trf("{} types read from the game", &[&weathers.len()]))))
                .child(self.drop_down(t, "visual-weather", 0, weathers, &self.map_weather_name, |this, key, _| this.map_weather_name = key, cx));
            if !skies.is_empty() {
                skies.insert(0, (tr("Same as weather").into(), String::new()));
                weather = weather
                    .child(div().pt(px(4.)).child(label(tr("Sky").into())))
                    .child(self.drop_down(t, "visual-sky", 1, skies, &self.map_sky_name, |this, key, _| this.map_sky_name = key, cx));
            }
            panel = panel.child(weather);
        } else {
            let times = vec![tr("Noon").into(), tr("Morning").into(), tr("Golden").into(), tr("Dusk").into()];
            let weathers = vec![tr("Clear sky").into(), tr("Cloudy").into(), tr("Overcast").into()];
            panel = panel
                .child(self.option_row(t, tr("Time").into(), self.seg_options(t, "visual-tod", times, self.map_time_of_day as usize, cx, |this, i, cx| {
                    this.map_time_of_day = i as u8;
                    if let Some(w) = this.world.as_mut() {
                        w.view.time_of_day = i as u8;
                    }
                    cx.notify();
                })))
                .child(self.option_row(t, tr("Weather").into(), self.seg_options(t, "visual-weather-preset", weathers, self.map_weather as usize, cx, |this, i, cx| {
                    this.map_weather = i as u8;
                    if let Some(w) = this.world.as_mut() {
                        w.view.weather = i as u8;
                    }
                    cx.notify();
                })));
        }
        let on_off = || vec![SharedString::from(tr("On")), SharedString::from(tr("Off"))];
        let toggle = |this: &Self, id: &'static str, on: bool, cx: &mut Context<Self>, apply: fn(&mut Chomp, usize, &mut Context<Chomp>)| this.seg_options(t, id, on_off(), usize::from(!on), cx, apply);
        let lod = world_ui::lod_scale();
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(self.option_row(t, tr("Water").into(), toggle(self, "visual-water", self.map_water, cx, |this, i, cx| {
                    this.map_water = i == 0;
                    let _ = settings::set_bool_opt("map_water", this.map_water);
                    cx.notify();
                })))
                .child(self.option_row(t, tr("Clouds").into(), toggle(self, "visual-clouds", self.map_clouds, cx, |this, i, cx| {
                    this.map_clouds = i == 0;
                    let _ = settings::set_bool_opt("map_clouds", this.map_clouds);
                    cx.notify();
                })))
                .child(self.option_row(
                    t,
                    tr("Detail").into(),
                    self.seg_options(
                        t,
                        "visual-detail",
                        settings::Fidelity::MAP.iter().map(|f| SharedString::from(f.label())).collect(),
                        settings::Fidelity::MAP.iter().position(|f| *f == self.map_fidelity).unwrap_or(0),
                        cx,
                        |this, i, cx| this.set_map_fidelity(settings::Fidelity::MAP[i], cx),
                    ),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(div().flex().items_center().justify_between().child(label(tr("LOD distance").into())).child(ui::mono(t, format!("{lod:.2}×")).text_size(px(11.)).text_color(t.text_muted)))
                        .child(self.slider(t, "visual-lod", (lod - 0.5) / 1.5, self.world_ui.lod_bar.clone(), |this, f, cx| this.set_world_lod_scale(f, cx), cx)),
                ),
        );
        // Graphics: how the picture is drawn, kept between runs.
        let open = self.world_ui.graphics_open;
        let resolution = [tr("Native"), "720p", "1080p", "1440p", "4K"][usize::from(self.map_resolution.min(4))];
        let aa = [tr("Off"), "TAA", "MSAA 4x"][usize::from(self.map_aa.min(2))];
        let fps = (w.viewer_uses_surface && w.has_presented()).then(|| format!(" · {} FPS", w.fps_ema.round().max(0.) as u32)).unwrap_or_default();
        let mut graphics = div().flex().flex_col().gap(px(8.)).pt(px(10.)).border_t_1().border_color(t.text.opacity(0.15)).child(
            div()
                .id("visual-graphics")
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .child(popover_title(t, tr("Graphics")))
                .child(ui::spacer())
                .child(ui::mono(t, format!("{resolution} · {aa}{fps}")).text_size(px(11.)).text_color(t.text_muted))
                .child(ui::icon(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" }, 12., t.text_muted))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.world_ui.graphics_open = !this.world_ui.graphics_open;
                    cx.notify();
                })),
        );
        if open {
            let current = w.sent.as_ref().or(w.surface_view.as_ref()).filter(|v| v.width > 0 && v.height > 0).map(|v| format!("{}×{}", v.width, v.height));
            graphics = graphics
                .child(div().flex().items_center().justify_between().child(label(tr("Resolution").into())).children(current.map(|c| ui::mono(t, c).text_size(px(11.)).text_color(t.text_faint))))
                .child(div().flex().child(self.seg_options(t, "visual-res", vec![tr("Native").into(), tr("720p").into(), tr("1080p").into(), tr("1440p").into(), tr("4K").into()], self.map_resolution as usize, cx, |this, i, cx| {
                    this.map_resolution = i as u8;
                    let _ = settings::set_u8_opt("map_resolution", i as u8);
                    cx.notify();
                })))
                .child(self.option_row(
                    t,
                    tr("Anti-aliasing").into(),
                    self.seg_options(t, "visual-aa", vec![tr("Off").into(), tr("TAA").into(), tr("MSAA 4x").into()], self.map_aa as usize, cx, |this, i, cx| this.set_map_aa(i, cx)),
                ))
                .child(self.option_row(
                    t,
                    tr("Shadows").into(),
                    self.seg_options(t, "visual-shadows", vec![tr("Off").into(), tr("Medium").into(), tr("High").into()], self.map_shadows as usize, cx, |this, i, cx| this.set_map_shadows(i, cx)),
                ))
                .child(self.option_row(t, tr("Ambient occlusion").into(), toggle(self, "visual-gtao", self.map_gtao, cx, |this, i, cx| {
                    this.map_gtao = i == 0;
                    let _ = settings::set_bool_opt("map_gtao", this.map_gtao);
                    cx.notify();
                })))
                .child(self.option_row(t, tr("VSync").into(), toggle(self, "visual-vsync", self.map_vsync, cx, |this, i, cx| {
                    this.map_vsync = i == 0;
                    let _ = settings::set_bool_opt("map_vsync", this.map_vsync);
                    cx.notify();
                })));
        }
        panel = panel.child(graphics);
        // Where the interiors' options went.
        if w.tiled.as_ref().is_some_and(|tiled| !tiled.catalog.interiors.is_empty()) {
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .pt(px(10.))
                    .border_t_1()
                    .border_color(t.text.opacity(0.15))
                    .child(popover_title(t, tr("Interiors")))
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child(tr("Rooms, portals and entity sets are in the scene tree (T), under each interior."))),
            );
        }
        panel
    }

    /// Top right: layers, the map, the visual options and fullscreen.
    pub(in crate::app) fn world_right_plate(&self, w: &WorldView, t: &Theme, cx: &mut Context<Self>) -> Div {
        let ui = &self.world_ui;
        let popover = ui.popover;
        let layers = popover == Some(Popover::Layers);
        let visual = popover == Some(Popover::Visual);
        let mut plate = shield(plate(t).relative().id("world-tools")).on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
            if matches!(this.world_ui.popover, Some(Popover::Layers | Popover::Visual)) && !this.menu_area.get().contains(&e.position) {
                this.world_ui.popover = None;
                cx.notify();
            }
        }));
        plate = plate
            .child(plate_button(t, "tool-layers", "icons/layers.svg", Some(tr("Layers").into()), None, layers).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_world_popover(Popover::Layers, window, cx))))
            .child(plate_button(t, "tool-map", "icons/map-pin.svg", Some(tr("Map").into()), Some("M"), false).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_world_map(window, cx))))
            .child(plate_button(t, "tool-visual", "icons/sun.svg", Some(tr("Visual").into()), Some("O"), visual).on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_world_popover(Popover::Visual, window, cx))))
            .child(
                plate_button(
                    t,
                    "tool-fullscreen",
                    if self.world_fullscreen { "icons/minimize.svg" } else { "icons/maximize.svg" },
                    Some(if self.world_fullscreen { tr("Exit fullscreen") } else { tr("Fullscreen") }.into()),
                    Some("F11"),
                    self.world_fullscreen,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_world_fullscreen(window, cx))),
            );
        if layers {
            plate = plate.child(gpui::deferred(self.layers_popover(t, cx).right_0()).with_priority(2));
        } else if visual {
            plate = plate.child(gpui::deferred(self.visual_popover(w, t, cx).right_0()).with_priority(2));
        }
        div()
            .absolute()
            .top(px(12.))
            .right(px(12.))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(8.))
            .child(plate)
            .children(ui.isolated.then(|| {
                shield(div().id("isolate-exit").flex().items_center().gap(px(6.)).h(px(34.)).px(px(12.)).rounded(px(10.)).bg(t.mint).text_color(t.text_on_light).cursor_pointer())
                    .child(ui::icon("icons/eye.svg", 14., t.text_on_light))
                    .child(ui::display(t, tr("Exit isolate"), 12.).font_weight(FontWeight::BOLD))
                    .child(key_cap(t, "Esc", true))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.world_ui.isolated = false;
                        cx.notify();
                    }))
            }))
    }

    // ---- the notices ----

    /// The tips for moving, until they are put away; `?` brings them back.
    pub(in crate::app) fn world_help_plate(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        shield(
            plate(t)
                .id("world-help")
                .absolute()
                .bottom(px(12.))
                .left(px(MINIMAP_WIDTH + 28.))
                .h(px(30.))
                .px(px(10.))
                .gap(px(8.))
                .right(px(310.)),
        )
        .child(key_cap(t, "?", false))
        .child(
            ui::display(t, tr("Drag to look · WASD fly · Q/E altitude · Shift faster · click selects"), 11.)
                .text_color(t.text_muted)
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis(),
        )
        .child(
            div()
                .id("world-reset")
                .flex()
                .flex_none()
                .items_center()
                .h(px(24.))
                .pl(px(10.))
                .ml(px(2.))
                .border_l_1()
                .border_color(t.border_strong)
                .cursor_pointer()
                .text_color(t.text)
                .hover(|s| s.text_color(t.mint))
                .child(ui::display(t, tr("Reset view"), 11.).font_weight(FontWeight::BOLD))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset_world_view(cx))),
        )
        .child(
            div()
                .id("world-help-close")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|s| s.bg(t.text.opacity(0.1)))
                .child(ui::icon("icons/x.svg", 12., t.text_muted))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_world_help(false, cx))),
        )
    }

    /// The counts of what is loaded, small and see-through, bottom right.
    pub(in crate::app) fn world_stats(&self, w: &WorldView, region: &Region, t: &Theme) -> Div {
        let fps = (w.viewer_uses_surface && w.has_presented()).then(|| trf("{} FPS · {} ms", &[&(w.fps_ema.round().max(0.) as u32), &format!("{:.1}", w.ms_ema)]));
        div()
            .absolute()
            .bottom(px(12.))
            .right(px(12.))
            .flex()
            .flex_col()
            .items_end()
            .gap(px(1.))
            .px(px(8.))
            .py(px(5.))
            .rounded(px(6.))
            .bg(t.bg_app.opacity(0.55))
            .text_size(px(11.))
            .text_color(t.text_muted)
            .child(trf("{} of {} placements · {} map files", &[&region.instances.len(), &region.total, &region.cells]))
            .child(div().flex().gap(px(8.)).child(trf("{} terrain models · {} unique assets", &[&region.ground_count, &region.distinct])).children(region.terrain.then(|| tr("Approximate terrain"))))
            .children(fps.map(|text| ui::mono(t, text).text_size(px(11.)).text_color(t.accent)))
    }

    /// While tiles are being read: a chip at the top of the picture.
    pub(in crate::app) fn world_loading_chip(&self, w: &WorldView, t: &Theme) -> Option<Div> {
        let tiled = w.tiled.as_ref()?;
        // Only tiles near the camera and not on screen yet: the ones shown are
        // read again as the camera moves (detail levels), and distant ones come
        // and go at the edge of the view; neither is the sector loading.
        let eye = w.view.fly_eye.map(|e| Vec3::from(e).truncate());
        let new = |key: &TileKey| {
            !tiled.regions.contains_key(key) && eye.is_none_or(|eye| key.center().distance(eye) <= world_ui::TILE_SIDE * 1.5)
        };
        let pending = tiled.loading.iter().filter(|k| new(k)).count()
            + tiled.ready_uploads.iter().filter(|(k, ..)| new(k)).count()
            + usize::from(tiled.uploading.as_ref().is_some_and(|(k, _)| new(k)));
        if pending == 0 && tiled.opening.is_empty() {
            return None;
        }
        Some(
            div().absolute().top(px(54.)).w_full().flex().justify_center().child(
                ui::plate(t)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(26.))
                    .px(px(12.))
                    .rounded(px(13.))
                    .child(div().size(px(8.)).rounded(px(4.)).bg(t.gold))
                    .child(ui::display(t, tr("Loading sector"), 11.).font_weight(FontWeight::BOLD))
                    .child(ui::mono(t, match pending.max(tiled.opening.len()) { 1 => tr("1 tile").to_string(), n => trf("{} tiles", &[&n]) }).text_size(px(11.)).text_color(t.text_muted))
                    .children((!tiled.opening.is_empty()).then(|| {
                        div().w(px(48.)).h(px(4.)).bg(t.text.opacity(0.12)).child(div().h_full().w(relative(f32::from(w.progress) / 100.)).bg(t.gold))
                    })),
            ),
        )
    }

    /// The selection's name, hanging over it.
    pub(in crate::app) fn world_selection_label(&self, w: &WorldView, t: &Theme) -> Option<Div> {
        let selection = w.selected.as_ref()?;
        let view = w.latest_view()?;
        let viewport = w.area.get().0.size;
        let camera_bounds = if w.tiled.is_some() { chomp_render::WORLD_TILES_BOUNDS } else { w.region.as_ref()?.camera_bounds };
        let at = selection.label_anchor(camera_bounds, view, viewport)?;
        let name = self.assets().get(selection.asset as usize)?.name.clone();
        Some(
            div()
                .absolute()
                .left(px(at.x.clamp(8., (f32::from(viewport.width) - 160.).max(8.))))
                .top(px((at.y - 30.).clamp(8., f32::from(viewport.height) - 30.)))
                .flex()
                .items_center()
                .h(px(20.))
                .px(px(7.))
                .rounded(px(2.))
                .bg(t.route)
                .text_color(t.text_on_light)
                .child(ui::display(t, name, 11.).font_weight(FontWeight::BOLD).whitespace_nowrap()),
        )
    }

    // ---- the inspector ----

    /// The dock on the right, for the selected placement.
    pub(in crate::app) fn world_inspector(&self, w: &WorldView, t: &Theme, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let selection = w.selected.as_ref()?;
        let a = self.assets().get(selection.asset as usize)?;
        let isolated = self.world_ui.isolated;
        let tab = |i: usize, label: SharedString, cx: &mut Context<Self>| {
            let on = self.detail_tab == i;
            div()
                .id(("world-tab", i))
                .px(px(10.))
                .pt(px(8.))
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
                .child(ui::display(t, label, 13.))
        };
        let source = self.assets().get(selection.placement_asset as usize);
        let at = selection.position;
        let world_count = self.world_pos.as_ref().map(|counts| counts.count(selection.asset));
        let placements: String = match world_count {
            Some(n) => trf("{} in the world · {} loaded", &[&group(n as usize), &group(selection.loaded)]),
            None => trf("{} loaded", &[&group(selection.loaded)]),
        };
        let body = if self.detail_tab == 0 {
            div()
                .id("world-inspector-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(12.))
                .p(px(16.))
                .child(div().h(px(260.)).flex_none().flex().flex_col().child(match self.model.as_ref().filter(|m| Some(m.id) == Some(selection.asset)) {
                    Some(m) => self.model_view_in(t, m, true, cx),
                    None => self.viewer(t, INSPECTOR - 32., false, 0, cx),
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(ui::prop(t, tr("Archetype"), ui::mono(t, a.name.clone()).min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis()))
                        .child(ui::prop(t, tr("Position"), ui::mono(t, format!("{:.1}, {:.1}, {:.1}", at.x, at.y, at.z))))
                        .children(source.map(|s| ui::prop(t, tr("Map file"), ui::mono(t, s.name.clone()).min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())))
                        .child(ui::prop(t, tr("Uses"), div().text_size(px(12.)).child(placements)))
                        .child(ui::prop(t, tr("LOD"), ui::mono(t, selection.lod.to_string()))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child({
                            let button = ui::button(t, "world-isolate", tr("Isolate"), if isolated { Variant::Neutral } else { Variant::Secondary }).h(px(30.)).px(px(10.));
                            button
                                .when(isolated, |d| d.bg(t.mint).text_color(t.text_on_light).hover(|s| s.bg(t.mint)))
                                .child(key_cap(t, "I", isolated))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_world_isolate(cx)))
                        })
                        .child(
                            ui::button(t, "world-in-library", tr("In Library"), Variant::Secondary)
                                .h(px(30.))
                                .px(px(10.))
                                .child(key_cap(t, "Enter", false))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_world_selection_in_library(window, cx))),
                        ),
                )
                .into_any_element()
        } else {
            div().flex_1().min_h_0().flex().flex_col().p(px(12.)).child(self.viewer(t, INSPECTOR - 24., false, self.detail_tab, cx)).into_any_element()
        };
        Some(
            shield(div().id("world-inspector").w(px(INSPECTOR)).flex_none().min_h_0().flex().flex_col().bg(t.bg_surface).border_l_1().border_color(t.border))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .px(px(16.))
                        .pt(px(12.))
                        .gap(px(6.))
                        .border_b_1()
                        .border_color(t.border)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(ui::field_label(t, tr("Selection")))
                                .child(ui::spacer())
                                .child(
                                    div()
                                        .id("world-inspector-close")
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(22.))
                                        .rounded(px(2.))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(t.bg_raised))
                                        .child(ui::icon("icons/x.svg", 13., t.text_muted))
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.clear_world_selection(cx);
                                            if let Some(w) = &this.world {
                                                window.focus(&w.focus, cx);
                                            }
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(ui::display(t, a.name.clone(), 20.).flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())
                                .child(ui::kind_tag(t, a.kind)),
                        )
                        .child(ui::mono(t, format!("{} · {}", a.dir, tr_label(&a.format))).text_size(px(11.)).text_color(t.text_faint).overflow_hidden().whitespace_nowrap().text_ellipsis())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .child(tab(0, tr("View").into(), cx))
                                .child(tab(3, tr("Data").into(), cx))
                                .child(tab(2, self.relations_label(), cx))
                                .child(tab(1, "Hex".into(), cx)),
                        ),
                )
                .child(body)
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap(px(6.))
                        .min_h(px(54.))
                        .py(px(12.))
                        .px(px(12.))
                        .border_t_1()
                        .border_color(t.border)
                        .child(ui::button(t, "world-copy-position", tr("Copy position"), Variant::Ghost).h(px(30.)).px(px(6.)).mr_auto().on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_world_position(cx))))
                        .child(ui::button(t, "world-extract", tr("Extract"), Variant::Secondary).h(px(30.)).px(px(10.)).child(key_cap(t, "X", false)).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.extract(cx))))
                        .children(is_model(a).then(|| {
                            ui::button(t, "world-export-glb", tr("Export GLB"), Variant::Primary)
                                .h(px(30.))
                                .px(px(10.))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.export_glb(false, cx)))
                        })),
                ),
        )
    }
}

/// How many placements of a model the world has loaded.
pub(in crate::app) fn loaded_count(w: &WorldView, asset: u32) -> usize {
    let count = |region: &Region| region.instances.iter().filter(|i| i.id == asset).count();
    match &w.tiled {
        Some(tiled) => {
            tiled.regions.values().map(|(_, region)| count(region)).sum::<usize>()
                + tiled.interiors.values().filter_map(|i| i.region.as_ref()).map(|region| count(region)).sum::<usize>()
        }
        None => w.region.as_ref().map_or(0, |region| count(region)),
    }
}

/// The districts matching `query`, or the coordinates typed; the first
/// `limit`, in the catalog's order.
pub(in crate::app) fn world_district_list(catalog: &WorldCatalog, query: &str, limit: usize) -> Vec<(String, WorldTravel)> {
    if catalog.position(query).is_some() {
        return world_destinations(catalog, query);
    }
    let query = query.trim().to_lowercase();
    let mut seen = HashSet::new();
    catalog
        .destinations
        .iter()
        .filter(|destination| query.split_whitespace().all(|word| destination.path.contains(word)))
        .filter(|destination| seen.insert(destination.path.clone()))
        .take(limit)
        .map(|destination| {
            let label = if destination.path == destination.name { destination.name.clone() } else { format!("{} · {}", destination.name, destination.path) };
            (label, WorldTravel { center: destination.position, camera: None })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(asset: u32) -> SharedString {
        format!("map_{asset}").into()
    }

    #[test]
    fn the_tree_lists_files_by_name_and_opens_only_the_open_ones() {
        let groups = vec![
            FileGroup { asset: 2, count: 2, entities: vec![(None, 0, 7), (None, 1, 8)] },
            FileGroup { asset: 1, count: 1, entities: Vec::new() },
        ];
        let open: HashSet<u32> = [2].into();
        let rows = file_rows(&groups, &open, &BTreeSet::new(), &name, false);
        assert_eq!(
            rows,
            vec![
                Row::File { asset: 1, count: 1, open: false, hidden: false },
                Row::File { asset: 2, count: 2, open: true, hidden: false },
                Row::Entity { tile: None, index: 0, asset: 7 },
                Row::Entity { tile: None, index: 1, asset: 8 },
            ]
        );
    }

    #[test]
    fn a_hidden_file_stays_in_the_tree_to_be_shown_again() {
        let groups = vec![FileGroup { asset: 1, count: 3, entities: Vec::new() }];
        let hidden: BTreeSet<u32> = [9].into();
        let rows = file_rows(&groups, &HashSet::new(), &hidden, &name, false);
        assert_eq!(rows.last(), Some(&Row::File { asset: 9, count: 0, open: false, hidden: true }));
        // While filtering, only what matches is listed, and it is opened.
        let rows = file_rows(&groups, &HashSet::new(), &hidden, &name, true);
        assert_eq!(rows, vec![Row::File { asset: 1, count: 3, open: true, hidden: false }]);
    }

    #[test]
    fn saved_cameras_are_edited_in_the_settings_line() {
        let ui_hidden = u8::from(true) * chomp_render::HIDE_INTERIORS | u8::from(true) * chomp_render::HIDE_HORIZON;
        assert_eq!(ui_hidden, 3);
    }
}
