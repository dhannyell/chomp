//! The Settings screen: a list of categories on the left and, on the right,
//! rows of a label, what it does and the control that changes it.

use super::*;
use std::path::PathBuf;
use crate::app::export_ui::{AUDIO_FORMATS, MODEL_FORMATS, TEXTURE_FORMATS};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    General,
    Folders,
    Extraction,
    Visual,
    Cache,
}

impl Tab {
    const ALL: [Self; 5] = [Self::General, Self::Folders, Self::Extraction, Self::Visual, Self::Cache];

    fn label(self) -> &'static str {
        match self {
            Self::General => tr("General"),
            Self::Folders => tr("Folders"),
            Self::Extraction => tr("Extraction"),
            Self::Visual => tr("Visual 3D"),
            Self::Cache => tr("Cache"),
        }
    }
}

/// Which category is open and what is waiting on an answer.
pub(super) struct State {
    tab: Tab,
    /// "Clear cache" was pressed and waits for its confirmation.
    confirm_clear: bool,
    /// Files and bytes of the caches, read when the category opens.
    cache: Cell<Option<(usize, u64)>>,
    /// The version info was just copied.
    copied: bool,
    lod_bar: Rc<Cell<Bounds<Pixels>>>,
}

impl Default for State {
    fn default() -> Self {
        Self { tab: Tab::General, confirm_clear: false, cache: Cell::new(None), copied: false, lod_bar: Default::default() }
    }
}

/// The big title of a category and a line about it.
fn title(t: &Theme, text: &str, about: Option<&str>) -> Div {
    div()
        .flex()
        .flex_col()
        .child(ui::display(t, text, 26.))
        .children(about.map(|a| div().mt(px(8.)).text_size(px(13.)).text_color(t.text_muted).child(SharedString::from(a.to_string()))))
}

/// A row: the label and what it does on the left, its control on the right.
fn row(t: &Theme, first: bool, label: &str, about: Option<Div>, control: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .py(px(16.))
        .when(!first, |d| d.border_t_1().border_color(t.border))
        .child(div().flex_1().min_w_0().child(ui::display(t, label, 16.)).children(about))
        .child(div().flex_none().child(control))
}

fn about(t: &Theme, text: impl Into<SharedString>) -> Div {
    div().mt(px(4.)).text_size(px(13.)).text_color(t.text_faint).child(text.into())
}

/// A path under a label, on one line.
fn path(t: &Theme, text: impl Into<SharedString>) -> Div {
    ui::mono(t, text).text_color(t.mint).mt(px(4.)).overflow_hidden().whitespace_nowrap().text_ellipsis()
}

fn small_button(t: &Theme, id: &'static str, label: &str, v: Variant) -> Stateful<Div> {
    ui::button(t, id, label, v).h(px(30.)).px(px(12.))
}

impl Chomp {
    pub(super) fn settings(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let ui_state = &self.settings_ui;
        let nav = div()
            .id("settings-nav")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(220.))
            .gap(px(4.))
            .p(px(10.))
            .bg(t.bg_surface)
            .border_r_1()
            .border_color(t.border)
            .children(Tab::ALL.into_iter().enumerate().map(|(i, tab)| {
                let on = ui_state.tab == tab;
                div()
                    .id(("settings-tab", i))
                    .flex()
                    .items_center()
                    .h(px(34.))
                    .px(px(12.))
                    .rounded(px(2.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(t.text).text_color(t.text_on_light))
                    .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                    .child(ui::display(t, tab.label(), 14.))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.settings_ui.tab = tab;
                        this.settings_ui.confirm_clear = false;
                        this.settings_ui.cache.set(None);
                        cx.notify();
                    }))
            }))
            .child(ui::spacer())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .mt(px(8.))
                    .px(px(12.))
                    .pt(px(12.))
                    .border_t_1()
                    .border_color(t.border)
                    .child(ui::mono(t, format!("Chomp v{}", env!("CARGO_PKG_VERSION"))).text_size(px(12.)).text_color(t.text_muted))
                    .child(ui::mono(t, build_meta()).text_size(px(11.)).text_color(t.text_faint)),
            );
        let body = match ui_state.tab {
            Tab::General => self.settings_general(t, cx),
            Tab::Folders => self.settings_folders(t, cx),
            Tab::Extraction => self.settings_extraction(t, cx),
            Tab::Visual => self.settings_visual(t, cx),
            Tab::Cache => self.settings_cache(t, cx),
        };
        div()
            .id("settings")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .bg(t.bg_app)
            .child(nav)
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .min_w_0()
                    .overflow_y_scroll()
                    .px(px(40.))
                    .py(px(28.))
                    .child(body.max_w(px(820.))),
            )
    }

    fn settings_general(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let language = ui::seg(t).h(px(30.)).children(i18n::Lang::ALL.into_iter().map(|l| {
            ui::seg_item(t, l.code(), l.name(), i18n::lang() == l, true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_lang(l, cx)))
        }));
        let version = div().flex().items_center().gap(px(8.)).child(ui::display(t, tr("Chomp version"), 16.)).child(ui::mono(t, env!("CARGO_PKG_VERSION")).text_color(t.mint));
        let mut meta = build_meta();
        if let Some(lib) = &self.lib {
            meta = format!("{meta} · {}", lib.install.build.label());
        }
        let copied = self.settings_ui.copied;
        div()
            .flex()
            .flex_col()
            .child(title(t, tr("General"), Some(tr("The interface's language and about this version."))))
            .child(
                div()
                    .mt(px(12.))
                    .child(row(
                        t,
                        true,
                        tr("Interface language"),
                        Some(about(t, tr("The interface's language. Names and file contents stay as the game has them."))),
                        language,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(16.))
                            .py(px(16.))
                            .border_t_1()
                            .border_color(t.border)
                            .child(div().flex_1().min_w_0().child(version).child(ui::mono(t, meta.clone()).text_size(px(11.)).text_color(t.text_faint).mt(px(4.))))
                            .child(
                                small_button(t, "settings-copy-info", if copied { tr("Copied") } else { tr("Copy info") }, Variant::Secondary).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(format!("Chomp {} · {meta}", env!("CARGO_PKG_VERSION"))));
                                    this.settings_ui.copied = true;
                                    cx.notify();
                                    cx.spawn(async move |this, cx| {
                                        cx.background_executor().timer(Duration::from_secs(2)).await;
                                        this.update(cx, |this, cx| {
                                            this.settings_ui.copied = false;
                                            cx.notify();
                                        })
                                        .ok();
                                    })
                                    .detach();
                                })),
                            ),
                    ),
            )
    }

    fn settings_folders(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let install: SharedString = match (&self.indexing, &self.lib, &self.folder_error) {
            (Some(job), _, _) => job.dir.display().to_string().into(),
            (None, Some(lib), _) => lib.install.root.display().to_string().into(),
            (None, None, Some(e)) => e.clone(),
            (None, None, None) => tr("None").into(),
        };
        let installed = if self.indexing.is_none() { self.lib.as_ref().map(|lib| lib.install.root.clone()) } else { None };
        let build = self.lib.as_ref().map(|lib| lib.install.build.label());
        let indexing = self.indexing.is_some();
        let output = self.extract_dir.clone();
        let data = world_catalog::data_dir();
        let open_button = |id: &'static str, dir: Option<PathBuf>, make: bool, cx: &mut Context<Self>| {
            let enabled = dir.is_some();
            small_button(t, id, tr("Open folder"), Variant::Secondary).when(!enabled, |d| d.opacity(0.4)).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                if let Some(dir) = &dir {
                    if make {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    cx.open_with_system(dir);
                }
            }))
        };
        div()
            .flex()
            .flex_col()
            .child(title(t, tr("Folders"), None))
            .child(
                div()
                    .mt(px(12.))
                    .child(row(
                        t,
                        true,
                        if indexing { tr("Indexing game files…") } else { tr("Game folder") },
                        Some(
                            div()
                                .flex()
                                .flex_col()
                                .child(path(t, install))
                                .children(build.filter(|_| !indexing).map(|b| about(t, b)))
                                .children(indexing.then(|| loading_track(t, "settings-indexing", None).mt(px(8.)))),
                        ),
                        div()
                            .flex()
                            .gap(px(8.))
                            .children(indexing.then(|| cancel_index_button(t, "settings-cancel-indexing", cx).h(px(30.)).px(px(12.))))
                            .child(small_button(t, "settings-choose", tr("Choose folder…"), Variant::Secondary).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.choose_folder(cx))))
                            .child(open_button("settings-open-game", installed, false, cx)),
                    ))
                    .child(row(
                        t,
                        false,
                        tr("Output folder"),
                        Some(path(t, output.display().to_string())),
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(small_button(t, "extract-choose", tr("Choose folder…"), Variant::Secondary).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.choose_extract_dir(cx))))
                            .child(open_button("settings-open-output", Some(output), true, cx)),
                    ))
                    .child(row(
                        t,
                        false,
                        tr("Settings and cache"),
                        Some(path(t, data.as_ref().map(|d| d.display().to_string()).unwrap_or_default())),
                        open_button("settings-open-data", data, false, cx),
                    )),
            )
            .child(div().mt(px(14.)).text_size(px(12.)).text_color(t.text_faint).child(tr(
                "Chomp only reads the chosen folder. Plain indexes of signed archives can go in %LOCALAPPDATA%\\chomp\\toc.",
            )))
    }

    fn settings_extraction(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let mode = self.seg_options(t, "settings-extract-mode", vec![tr("Ask where to save").into(), tr("Use the output folder").into()], usize::from(!self.extract_asks), cx, |this, i, cx| {
            this.extract_asks = i == 0;
            let _ = settings::set_extract_asks(this.extract_asks);
            cx.notify();
        });
        let stored = || SharedString::from(tr("As stored"));
        let format = |id: &'static str, key: &'static str, options: &'static [&'static str], labels: Vec<SharedString>, cx: &mut Context<Self>| {
            let on = settings::export_choice(key, options);
            ui::seg(t).h(px(30.)).children(labels.into_iter().enumerate().map(|(i, label)| {
                ui::seg_item(t, (id, i), label, i == on, true).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let _ = settings::set_export_choice(key, options[i]);
                    cx.notify();
                }))
            }))
        };
        div()
            .flex()
            .flex_col()
            .child(title(
                t,
                tr("Extraction"),
                Some(tr("What Export (X) writes. The Export menu always offers every format an entry can be written in.")),
            ))
            .child(
                div()
                    .mt(px(12.))
                    .child(row(
                        t,
                        true,
                        tr("When extracting"),
                        Some(about(
                            t,
                            if self.extract_asks {
                                tr("Each file asks where to save, starting in the output folder.")
                            } else {
                                tr("Files go to the output folder, in folders named after the archive's path.")
                            },
                        )),
                        mode.h(px(30.)),
                    ))
                    .child(row(
                        t,
                        false,
                        tr("3D models"),
                        None,
                        format("settings-fmt-model", "export_model", &MODEL_FORMATS, vec![stored(), "GLB".into()], cx),
                    ))
                    .child(row(
                        t,
                        false,
                        tr("Textures"),
                        None,
                        format("settings-fmt-texture", "export_texture", &TEXTURE_FORMATS, vec![stored(), "PNG".into(), "DDS".into()], cx),
                    ))
                    .child(row(
                        t,
                        false,
                        tr("Audio"),
                        None,
                        format("settings-fmt-audio", "export_audio", &AUDIO_FORMATS, vec![stored(), "WAV".into(), "Ogg Opus".into()], cx),
                    )),
            )
    }

    fn settings_visual(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let on_off = || vec![SharedString::from(tr("On")), SharedString::from(tr("Off"))];
        let toggle = |this: &Self, id: &'static str, on: bool, cx: &mut Context<Self>, apply: fn(&mut Chomp, usize, &mut Context<Chomp>)| {
            this.seg_options(t, id, on_off(), usize::from(!on), cx, apply).h(px(30.))
        };
        let lod = world_ui::lod_scale();
        let detail = |fidelity: &[settings::Fidelity]| fidelity.iter().map(|f| SharedString::from(f.label())).collect::<Vec<_>>();
        let model_at = settings::Fidelity::MODEL.iter().position(|f| *f == self.model_fidelity).unwrap_or(0);
        let map_at = settings::Fidelity::MAP.iter().position(|f| *f == self.map_fidelity).unwrap_or(0);
        let rows = div()
            .mt(px(12.))
            .child(row(
                t,
                true,
                tr("Model quality"),
                Some(about(t, tr("Higher reads textures in more detail and uses more memory."))),
                self.seg_options(t, "settings-model-fidelity", detail(&settings::Fidelity::MODEL), model_at, cx, |this, i, cx| this.set_model_fidelity(settings::Fidelity::MODEL[i], cx)).h(px(30.)),
            ))
            .child(row(
                t,
                false,
                tr("World detail"),
                Some(about(t, tr("Higher loads more detailed LODs and uses more memory."))),
                self.seg_options(t, "settings-map-fidelity", detail(&settings::Fidelity::MAP), map_at, cx, |this, i, cx| this.set_map_fidelity(settings::Fidelity::MAP[i], cx)).h(px(30.)),
            ))
            .child(row(
                t,
                false,
                tr("LOD distance"),
                Some(about(t, tr("How far the game's detail levels reach."))),
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(div().w(px(200.)).child(self.slider(t, "settings-lod", (lod - 0.5) / 1.5, self.settings_ui.lod_bar.clone(), |this, f, cx| this.set_world_lod_scale(f, cx), cx)))
                    .child(ui::mono(t, format!("{lod:.2}×")).w(px(48.)).text_color(t.text_muted)),
            ))
            .child(row(
                t,
                false,
                tr("Resolution"),
                Some(about(t, tr("Native follows the window."))),
                self.seg_options(t, "settings-res", vec![tr("Native").into(), "720p".into(), "1080p".into(), "1440p".into(), "4K".into()], self.map_resolution as usize, cx, |this, i, cx| {
                    this.map_resolution = i as u8;
                    let _ = settings::set_u8_opt("map_resolution", i as u8);
                    cx.notify();
                })
                .h(px(30.)),
            ))
            .child(row(
                t,
                false,
                tr("Anti-aliasing"),
                None,
                self.seg_options(t, "settings-aa", vec![tr("Off").into(), "TAA".into(), "MSAA 4x".into()], self.map_aa as usize, cx, |this, i, cx| this.set_map_aa(i, cx)).h(px(30.)),
            ))
            .child(row(
                t,
                false,
                tr("Shadows"),
                None,
                self.seg_options(t, "settings-shadows", vec![tr("Off").into(), tr("Medium").into(), tr("High").into()], self.map_shadows as usize, cx, |this, i, cx| this.set_map_shadows(i, cx)).h(px(30.)),
            ))
            .child(row(
                t,
                false,
                tr("Ambient occlusion"),
                None,
                toggle(self, "settings-gtao", self.map_gtao, cx, |this, i, cx| {
                    this.map_gtao = i == 0;
                    let _ = settings::set_bool_opt("map_gtao", this.map_gtao);
                    cx.notify();
                }),
            ))
            .child(row(
                t,
                false,
                tr("VSync"),
                None,
                toggle(self, "settings-vsync", self.map_vsync, cx, |this, i, cx| {
                    this.map_vsync = i == 0;
                    let _ = settings::set_bool_opt("map_vsync", this.map_vsync);
                    cx.notify();
                }),
            ))
            .child(row(
                t,
                false,
                tr("Water"),
                None,
                toggle(self, "settings-water", self.map_water, cx, |this, i, cx| {
                    this.map_water = i == 0;
                    let _ = settings::set_bool_opt("map_water", this.map_water);
                    cx.notify();
                }),
            ))
            .child(row(
                t,
                false,
                tr("Clouds"),
                None,
                toggle(self, "settings-clouds", self.map_clouds, cx, |this, i, cx| {
                    this.map_clouds = i == 0;
                    let _ = settings::set_bool_opt("map_clouds", this.map_clouds);
                    cx.notify();
                }),
            ));
        div()
            .flex()
            .flex_col()
            .child(title(t, tr("Visual 3D"), Some(tr("How the World and the model viewer draw. The World's Visual menu edits the same values."))))
            .child(rows)
    }

    fn settings_cache(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let state = &self.settings_ui;
        let (files, bytes) = match state.cache.get() {
            Some(usage) => usage,
            None => {
                let usage = world_catalog::cache_usage();
                state.cache.set(Some(usage));
                usage
            }
        };
        let used: SharedString = if files == 0 { tr("Empty").into() } else { trf("{} · {} files", &[&human_size(bytes), &group(files)]).into() };
        let data = world_catalog::data_dir();
        let clear = if state.confirm_clear {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(small_button(t, "settings-clear-confirm", tr("Clear now"), Variant::Primary).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.clear_cache(cx))))
                .child(small_button(t, "settings-clear-cancel", tr("Cancel"), Variant::Secondary).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.settings_ui.confirm_clear = false;
                    cx.notify();
                })))
        } else {
            div().child(
                small_button(t, "settings-clear-cache", tr("Clear cache"), Variant::Secondary).when(files == 0, |d| d.opacity(0.4)).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if files > 0 {
                        this.settings_ui.confirm_clear = true;
                        this.cache_status = None;
                        cx.notify();
                    }
                })),
            )
        };
        let detail = if state.confirm_clear {
            div().mt(px(4.)).text_size(px(13.)).text_color(t.danger).child(trf("Delete {} files ({})? They are rebuilt as needed.", &[&group(files), &human_size(bytes)]))
        } else {
            about(t, tr("Map indexes, file format caches, text search, references and the file names found. Settings, mods and your own name lists are kept."))
        };
        div()
            .flex()
            .flex_col()
            .child(title(t, tr("Cache"), None))
            .child(
                div()
                    .mt(px(12.))
                    .child(row(
                        t,
                        true,
                        tr("Space used"),
                        Some(div().child(about(t, used)).child(path(t, data.as_ref().map(|d| d.display().to_string()).unwrap_or_default()))),
                        small_button(t, "settings-cache-open", tr("Open folder"), Variant::Secondary).when(data.is_none(), |d| d.opacity(0.4)).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            if let Some(dir) = &data {
                                cx.open_with_system(dir);
                            }
                        })),
                    ))
                    .child(row(t, false, tr("Clear cache"), Some(div().child(detail).children(self.cache_status.as_ref().map(|s| ui::mono(t, s.clone()).text_color(t.text_muted).mt(px(6.))))), clear)),
            )
    }

    fn clear_cache(&mut self, cx: &mut Context<Self>) {
        let (files, bytes) = world_catalog::clear_all_caches();
        self.world = None;
        self.refs = None;
        // The names found go too: they are looked for again next time the game opens.
        self.stop_names();
        self.names_found = 0;
        self.text = None;
        self.text_hits.clear();
        self.settings_ui.confirm_clear = false;
        self.settings_ui.cache.set(None);
        self.cache_status = Some(if files == 0 {
            tr("Cache is already empty.").into()
        } else {
            trf("Cleared {} files ({}). Caches will rebuild automatically as needed.", &[&files.to_string(), &human_size(bytes)]).into()
        });
        cx.notify();
    }

    fn set_model_fidelity(&mut self, value: settings::Fidelity, cx: &mut Context<Self>) {
        if settings::set_fidelity("model_fidelity", value).is_ok() {
            self.model_fidelity = value;
            self.preview_for = None;
        }
        cx.notify();
    }
}

/// The platform line under the version.
fn build_meta() -> String {
    let os = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    format!("{os} · {}", std::env::consts::ARCH)
}
