//! Browser host for the standalone game's viewport and input.

use std::sync::mpsc::{self, Receiver};

use rustudio_core::{doc::Document, time::Instant};
use rustudio_engine::{runtime::RunMode, theme};
use rustudio_player::{
    game::{Game, build_demo_parts},
    keys::PhysicalKeys,
};
use wasm_bindgen::JsCast as _;

pub struct WebPlayer {
    game: Game,
    context: egui::Context,
    canvas: web_sys::HtmlCanvasElement,
    pending_file: Option<Receiver<Result<Document, String>>>,
    start_demo: bool,
    first_frame_ready: bool,
    last_frame: Instant,
    started: Instant,
}

impl WebPlayer {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        canvas: web_sys::HtmlCanvasElement,
        demo: bool,
        castle: bool,
        show_core_gui: bool,
    ) -> Self {
        rustudio_engine::ti::install(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx);
        let mut game = Game::new(cc.wgpu_render_state.clone());
        game.show_core_gui = show_core_gui;
        if demo || castle {
            let castle = castle
                .then(|| rustudio_core::assets::read_studio_file("templates/castle.rbxl"))
                .flatten()
                .and_then(|bytes| Document::from_place_bytes(&bytes, "Castle".into()).ok());
            if let Some(doc) = castle {
                game.doc = doc;
            } else {
                build_demo_parts(&mut game.doc);
            }
        }
        let started = Instant::now();
        Self {
            game,
            context: cc.egui_ctx.clone(),
            canvas,
            pending_file: None,
            start_demo: demo || castle,
            first_frame_ready: false,
            last_frame: started,
            started,
        }
    }

    fn poll_place(&mut self, ctx: &egui::Context) -> Option<Document> {
        if let Some(file) = ctx.input(|i| i.raw.dropped_files.first().cloned()) {
            let (tx, rx) = mpsc::channel();
            self.pending_file = Some(rx);
            let ctx = ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let name = file
                    .path()
                    .file_name()
                    .map(|part| part.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "place.rbxl".into());
                let lower = name.to_ascii_lowercase();
                let result = if lower.ends_with(".rbxl") || lower.ends_with(".rbxlx") {
                    match file.bytes_async().await {
                        Ok(bytes) => {
                            Document::from_place_bytes(&bytes, name.clone()).map_err(|e| {
                                log::warn!("Could not open {name}: {e}");
                                format!("Could not read {name} as a Roblox place.")
                            })
                        }
                        Err(_) => Err(format!("Could not read {name}.")),
                    }
                } else {
                    Err("Choose a Roblox place file (.rbxl or .rbxlx).".into())
                };
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        }
        let result = self.pending_file.as_ref()?.try_recv().ok()?;
        self.pending_file = None;
        match result {
            Ok(doc) => Some(doc),
            Err(message) => {
                player_message(&message);
                None
            }
        }
    }

    fn start_play(&mut self) -> bool {
        if !rustudio_core::studio_vfs::canvas_host() {
            rustudio_core::assets::set_place_asset_paths(bundle_paths());
        }
        self.game.start_play(RunMode::Play, &mut (), false, None);
        let playing = self.game.is_playing();
        self.first_frame_ready = false;
        if !rustudio_core::studio_vfs::canvas_host() && !playing {
            if let Some(picker) = player_element("rsw_player_picker") {
                let _ = picker.remove_attribute("hidden");
            }
            player_message("Could not start the game.");
        }
        playing
    }

    fn signal_first_frame(&self) {
        let _ = self.canvas.set_attribute("data-place-player-ready", "");
        if !rustudio_core::studio_vfs::canvas_host() {
            if let Some(picker) = player_element("rsw_player_picker") {
                let _ = picker.set_attribute("hidden", "");
            }
            let _ = self.canvas.focus();
            player_message("");
        }
    }

    pub fn stop(&mut self) {
        self.first_frame_ready = false;
        let _ = self.canvas.remove_attribute("data-place-player-ready");
        if self.game.is_playing() {
            self.game.stop_play(&mut ());
        }
    }

    pub fn load_document(&mut self, doc: Document) -> bool {
        self.stop();
        if rustudio_core::studio_vfs::canvas_host() {
            // A reused canvas can open unrelated places using the same asset IDs.
            let mut game = Game::new(self.game.render_state.clone());
            game.show_core_gui = self.game.show_core_gui;
            game.viewport_rect = self.game.viewport_rect;
            game.view_panel = self.game.view_panel;
            self.game = game;
        }
        log::info!(
            "Opened {} ({} instances)",
            doc.title,
            doc.dom.descendants().count()
        );
        self.game.doc = doc;
        self.game.scene = Default::default();
        if !self.game.use_saved_camera() {
            self.game.frame_all();
        }
        let playing = self.start_play();
        self.context.request_repaint();
        playing
    }
}

impl eframe::App for WebPlayer {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.game.play_game_input() {
            if ctx.memory(|m| m.focused().is_none()) {
                PhysicalKeys::keep_tab_for_game(raw);
            }
            // A locked cursor's absolute position does not change. Forward
            // the relative movement captured by the browser to the camera.
            let (dx, dy) = rustudio_core::studio_vfs::take_pointer_lock_delta();
            if dx != 0.0 || dy != 0.0 {
                let zoom = ctx.zoom_factor().max(0.1);
                raw.events.push(egui::Event::MouseMoved(egui::vec2(dx / zoom, dy / zoom)));
            }
        }
        self.game.phys.ingest(raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = now;
        rustudio_core::sim_clock::advance();
        self.game.frame_no += 1;
        self.game.poll_assets();

        let new_place = if rustudio_core::studio_vfs::canvas_host() {
            None
        } else {
            self.poll_place(&ctx)
        };
        let was_ready = self.first_frame_ready;
        if self.game.is_playing() && new_place.is_none() {
            // The spawn can run after the client camera scripts in this tick.
            // Give those scripts a tick with the joined player's camera subject.
            let client_camera_tick = !self.game.waiting_for_initial_player();
            self.game
                .play_tick(&ctx, self.game.play_step(dt), &mut (), true, false);
            self.game.game_keys(&ctx, true);
            self.first_frame_ready |= client_camera_tick;
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::bg()))
            .show(ui, |ui| {
                let rect = ui.available_rect_before_wrap();
                self.game.viewport_rect = rect;
                self.game.view_panel = rect;
                if let Some(doc) = new_place {
                    self.load_document(doc);
                } else if std::mem::take(&mut self.start_demo) {
                    self.game.frame_all();
                    self.start_play();
                }
                if self.game.is_playing() && self.first_frame_ready {
                    self.game.player_viewport(ui, self.started);
                    rustudio_engine::runtime::domains::assets_cloud::capture::frame_tick(
                        &ctx, rect,
                    );
                    if !was_ready {
                        self.signal_first_frame();
                    }
                }
            });

        if self.game.is_playing() {
            ctx.request_repaint();
        }
    }
}

/// The host installs a JSON map before dropping the place into this player.
fn bundle_paths() -> std::collections::HashMap<String, u64> {
    let Some(window) = web_sys::window() else {
        return Default::default();
    };
    let json = js_sys::Reflect::get(&window, &"__rswPlaceAssetPaths".into())
        .ok()
        .and_then(|value| value.as_string());
    let Some(index) = json
        .and_then(|text| js_sys::JSON::parse(&text).ok())
        .and_then(|value| value.dyn_into::<js_sys::Object>().ok())
    else {
        return Default::default();
    };
    js_sys::Object::entries(&index)
        .iter()
        .filter_map(|row| {
            let entry = row.dyn_into::<js_sys::Array>().ok()?;
            Some((entry.get(0).as_string()?, entry.get(1).as_string()?.parse().ok()?))
        })
        .collect()
}

fn player_element(id: &str) -> Option<web_sys::Element> {
    web_sys::window()?.document()?.get_element_by_id(id)
}

fn player_message(message: &str) {
    if let Some(status) = player_element("rsw_player_message") {
        status.set_text_content(Some(message));
    }
}
