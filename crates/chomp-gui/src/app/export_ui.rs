//! The detail panel's export control: a split button that saves the entry as
//! it is stored, with a menu of the formats it converts to.

use super::*;
use super::texture_export_ui::Picture;
use crate::sound::Format;
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
use std::path::PathBuf;

/// What Settings offers for each kind, in the order of its control: the first
/// is the entry as stored. The saved value is the name the exporter's menu uses.
pub(super) const MODEL_FORMATS: [&str; 2] = ["stored", "glb"];
pub(super) const TEXTURE_FORMATS: [&str; 3] = ["stored", "png", "dds"];
pub(super) const AUDIO_FORMATS: [&str; 3] = ["stored", "wav", "ogg"];

#[derive(Clone, Copy)]
enum Choice {
    Mp4,
    Png,
    Dds,
    Textures(Picture),
    Glb,
    ToggleGlbPiece,
    AssembledGlb,
    /// As the preview shows it, or (false) as its files store it.
    CharacterGlb(bool),
    ClearGlbPieces,
    Sound(Format),
    Channels,
    Bank(Format),
}

/// The window a dialog opens over. GPUI panics when asked for the display on
/// Windows, so it is answered here.
struct Parent<'a>(&'a Window);

impl HasWindowHandle for Parent<'_> {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        HasWindowHandle::window_handle(self.0)
    }
}

impl HasDisplayHandle for Parent<'_> {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        #[cfg(windows)]
        return Ok(DisplayHandle::windows());
        #[cfg(not(windows))]
        HasDisplayHandle::display_handle(self.0)
    }
}

/// Asks where to save `file`, offering its own type. None when cancelled.
pub(super) fn ask_save_path(directory: PathBuf, file: String, cx: &mut Context<Chomp>) -> gpui::Task<Option<PathBuf>> {
    let _ = std::fs::create_dir_all(&directory);
    let window = cx.active_window();
    cx.spawn(async move |_, cx| {
        let mut dialog = rfd::AsyncFileDialog::new().set_directory(&directory).set_file_name(&file);
        if let Some(extension) = std::path::Path::new(&file).extension().and_then(|e| e.to_str()) {
            dialog = dialog.add_filter(trf("{} file", &[&extension.to_uppercase()]), &[extension]);
        }
        // The dialog opens over the window, on the thread that draws it.
        let chosen = match window {
            Some(w) => w.update(cx, |_, window, _| dialog.set_parent(&Parent(window)).save_file()).ok()?,
            None => return None,
        };
        chosen.await.map(|f| f.path().to_path_buf())
    })
}

impl Chomp {
    /// Saves to `file` beside where the entry's own export goes, or where the
    /// dialog says when the settings ask for one.
    pub(super) fn save_as(&mut self, a: &Asset, file: String, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static) {
        if self.extract_asks {
            let chosen = ask_save_path(self.extract_dir.clone(), file, cx);
            cx.spawn(async move |this, cx| {
                let Some(dest) = chosen.await else { return };
                this.update(cx, |this, cx| then(this, dest, cx)).ok();
            })
            .detach();
        } else {
            let mut dest = self.extract_dir.clone();
            dest.extend(a.dir.split('/'));
            dest.extend(a.name.split('/').take(a.name.matches('/').count()));
            dest.push(file);
            then(self, dest, cx);
        }
    }

    /// The formats the selected entry converts to, as the menu lists them.
    /// A conversion already running is not offered again.
    fn export_choices(&self) -> Vec<(Choice, SharedString)> {
        let mut out: Vec<(Choice, SharedString)> = Vec::new();
        let Some(a) = self.current() else { return out };
        let id = self.current_id();
        if a.format.as_ref() == "Bink 2" && self.mp4.is_none() {
            out.push((Choice::Mp4, tr("MP4 video").into()));
        }
        let texture = self.shown_preview().is_some_and(|p| p.textures.is_some());
        if texture && self.tex.as_ref().is_some_and(|t| Some(t.id) == id && matches!(t.image, Some(Ok(_)))) {
            out.push((Choice::Png, tr("PNG image").into()));
        }
        if let Some(texs) = self.shown_preview().and_then(|p| p.textures.as_ref()) {
            let shown = self.tex.as_ref().filter(|t| Some(t.id) == id).and_then(|t| texs.get(t.index));
            if shown.is_some_and(|t| chomp_vfs::texture::Codec::of(t.format).is_some() && t.shape != chomp_vfs::texture::Shape::Volume) {
                out.push((Choice::Dds, tr("DDS texture").into()));
            }
            if texs.len() > 1 && self.batch_job.is_none() {
                out.push((Choice::Textures(Picture::Png), tr("All textures as PNG").into()));
                out.push((Choice::Textures(Picture::Dds), tr("All textures as DDS").into()));
            }
        }
        if is_model(a) || a.format.contains("resource 0x4 ") {
            out.push((Choice::Glb, tr("GLB model").into()));
            let included = id.is_some_and(|id| self.glb_pieces.contains(&id));
            let label = if included { tr("Remove from GLB assembly") } else { tr("Add to GLB assembly") };
            out.push((Choice::ToggleGlbPiece, label.into()));
            let count = self.glb_pieces.len() + usize::from(!included);
            if count > 1 {
                out.push((Choice::AssembledGlb, trf("GLB assembly ({} pieces)", &[&count]).into()));
            }
            if !self.glb_pieces.is_empty() {
                out.push((Choice::ClearGlbPieces, tr("Clear GLB assembly").into()));
            }
        }
        // From any of a character's parts, or its composition.
        if id.zip(self.lib.as_ref()).and_then(|(id, lib)| lib.character_of(id)).is_some_and(|c| !c.pool) {
            out.push((Choice::CharacterGlb(true), tr("Character as GLB, with deformation").into()));
            out.push((Choice::CharacterGlb(false), tr("Character as GLB, as in the game").into()));
        }
        if let Some(bank) = self.sounds.as_ref().filter(|s| Some(s.id) == id).and_then(|s| s.bank.as_ref()) {
            let shown = self.sounds.as_ref().and_then(|s| bank.sounds.get(s.index));
            for &format in shown.map_or(&[][..], |s| Format::of(s.codec)) {
                let label = match format {
                    Format::Wav => "WAV",
                    Format::Ogg => "Ogg Opus",
                };
                out.push((Choice::Sound(format), label.into()));
            }
            if bank.channels && bank.sounds.iter().all(|s| !Format::of(s.codec).is_empty()) {
                out.push((Choice::Channels, tr("All tracks in one WAV").into()));
            }
            if bank.sounds.len() > 1 && self.batch_job.is_none() {
                // A format is offered for the bank when every sound can take it.
                for (format, label) in [(Format::Wav, "All sounds as WAV"), (Format::Ogg, "All sounds as Ogg Opus")] {
                    if bank.sounds.iter().all(|s| Format::of(s.codec).contains(&format)) {
                        out.push((Choice::Bank(format), crate::i18n::tr(label).into()));
                    }
                }
            }
        }
        out
    }

    fn export_as(&mut self, choice: Choice, cx: &mut Context<Self>) {
        match choice {
            Choice::Mp4 => self.export_mp4(cx),
            Choice::Png => self.save_texture_png(cx),
            Choice::Dds => self.save_texture_dds(cx),
            Choice::Textures(to) => self.export_textures(to, cx),
            Choice::Glb => self.export_glb(false, cx),
            Choice::AssembledGlb => self.export_glb(true, cx),
            Choice::CharacterGlb(as_shown) => self.export_character_glb(as_shown, cx),
            Choice::ClearGlbPieces => self.glb_pieces.clear(),
            Choice::ToggleGlbPiece => {
                if let Some(id) = self.current_id() {
                    if let Some(at) = self.glb_pieces.iter().position(|&piece| piece == id) {
                        self.glb_pieces.remove(at);
                    } else {
                        self.glb_pieces.push(id);
                    }
                }
            }
            Choice::Sound(format) => self.export_sound(format, cx),
            Choice::Channels => self.export_channels(cx),
            Choice::Bank(format) => self.export_bank(format, cx),
        }
    }

    /// What Export does: the format chosen in Settings for this kind of entry
    /// when it can be written, else the entry as stored. True when it did.
    pub(super) fn export_default(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(a) = self.current() else { return false };
        let id = self.current_id();
        let wanted = if self.sounds.as_ref().is_some_and(|s| Some(s.id) == id && s.bank.is_some()) {
            match settings::export_choice("export_audio", &AUDIO_FORMATS) {
                1 => Some(Choice::Sound(Format::Wav)),
                2 => Some(Choice::Sound(Format::Ogg)),
                _ => None,
            }
        } else if self.shown_preview().is_some_and(|p| p.textures.is_some()) {
            match settings::export_choice("export_texture", &TEXTURE_FORMATS) {
                1 => Some(Choice::Png),
                2 => Some(Choice::Dds),
                _ => None,
            }
        } else if (is_model(a) || a.format.contains("resource 0x4 ")) && settings::export_choice("export_model", &MODEL_FORMATS) == 1 {
            Some(Choice::Glb)
        } else {
            None
        };
        let Some(wanted) = wanted else { return false };
        // Only a format the entry can be written in (a sound's codec, a texture still loading).
        let offered = self.export_choices().into_iter().any(|(c, _)| match (c, wanted) {
            (Choice::Png, Choice::Png) | (Choice::Dds, Choice::Dds) | (Choice::Glb, Choice::Glb) => true,
            (Choice::Sound(x), Choice::Sound(y)) => x == y,
            _ => false,
        });
        if offered {
            self.export_as(wanted, cx);
        }
        offered
    }

    /// The split button. `fill` stretches it over its row.
    pub(super) fn export_button(&self, t: &Theme, fill: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let choices = self.export_choices();
        let id = self.current_id();
        let hover = t.accent_hover;
        let assembly = self.current().is_some_and(|a| a.kind.is_assembly());
        // A character can be written in two ways; a vehicle in one.
        let both = assembly && choices.iter().any(|(c, _)| matches!(c, Choice::CharacterGlb(_)));
        let choices = match (assembly, both) {
            (true, true) => choices.into_iter().filter(|(c, _)| matches!(c, Choice::CharacterGlb(_))).collect(),
            (true, false) => Vec::new(),
            _ => choices,
        };
        let open = !choices.is_empty() && id.is_some() && self.export_menu == id;
        let mut button = div()
            .id("export")
            .relative()
            .flex()
            .flex_none()
            .h(px(34.))
            .rounded(px(2.))
            .bg(t.accent)
            .text_color(t.text_on_light)
            .when(fill, |d| d.flex_1())
            .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                if this.export_menu.is_some() && !this.menu_area.get().contains(&e.position) {
                    this.export_menu = None;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("export-raw")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h_full()
                    .px(px(16.))
                    .rounded(px(2.))
                    .when(fill, |d| d.flex_1())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(ui::display(t, match (assembly, self.extract_asks) {
                        (true, true) => tr("Export GLB…"),
                        (true, false) => tr("Export GLB"),
                        (false, true) => tr("Export…"),
                        (false, false) => tr("Export"),
                    }, 15.))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if both {
                            this.export_menu = if this.export_menu == id { None } else { id };
                            cx.notify();
                            return;
                        }
                        this.export_menu = None;
                        // An assembly has no bytes of its own: it is exported put together.
                        if assembly {
                            this.export_character_glb(true, cx);
                        } else {
                            this.extract(cx);
                        }
                    })),
            );
        if choices.is_empty() {
            return button;
        }
        button = button.child(
            div()
                .id("export-formats")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h_full()
                .w(px(34.))
                .rounded(px(2.))
                .border_l_1()
                .border_color(t.text_on_light.opacity(0.35))
                .cursor_pointer()
                .when(open, |d| d.bg(hover))
                .hover(move |s| s.bg(hover))
                .child(ui::icon("icons/chevron-down.svg", 12., t.text_on_light))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.export_menu = if this.export_menu == id { None } else { id };
                    cx.notify();
                })),
        );
        if open {
            // The button sits at the bottom right of the window: the menu
            // opens upwards, and what is wider than the button to its left.
            let menu = div()
                .id("export-menu")
                .occlude()
                .absolute()
                .bottom(px(38.))
                .right_0()
                .min_w(px(220.))
                .when(fill, |d| d.min_w_full())
                .p(px(4.))
                .rounded(px(3.))
                .border_1()
                .border_color(t.border)
                .bg(t.bg_surface)
                .shadow_lg()
                .child(self.menu_probe())
                .child(div().px(px(8.)).py(px(4.)).text_size(px(11.)).text_color(t.text_faint).child(tr("Export as")))
                .children(choices.into_iter().enumerate().map(|(i, (choice, label))| {
                    div()
                        .id(("export-format", i))
                        .flex()
                        .items_center()
                        .h(px(27.))
                        .px(px(8.))
                        .rounded(px(2.))
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .text_size(px(12.))
                        .text_color(t.text)
                        .hover(|d| d.bg(t.bg_overlay))
                        .child(label)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.export_menu = None;
                            this.export_as(choice, cx);
                            cx.notify();
                        }))
                }));
            button = button.child(gpui::deferred(menu).with_priority(1));
        }
        button
    }

    /// Stops the conversions running, each with how far it is.
    pub(super) fn export_cancel_buttons(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let video = self.mp4.as_ref().map(|p| {
            ui::button(t, "cancel-mp4", &trf("Cancel MP4 · {}%", &[&p.percent()]), Variant::Ghost)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.export_mp4(cx)))
        });
        let batch = self.batch_job.as_ref().map(|job| {
            ui::button(t, "cancel-batch", &trf("Cancel export · {}%", &[&job.percent()]), Variant::Ghost)
                .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.cancel_batch()))
        });
        video.into_iter().chain(batch).collect()
    }
}
