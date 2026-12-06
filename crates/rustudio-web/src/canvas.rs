//! Explicit player lifecycle for hosts that provide a canvas and all content.

use std::collections::HashMap;
use std::sync::Arc;

use js_sys::{Object, Uint8Array};
use rustudio_core::{assets, doc::Document, studio_vfs};
use wasm_bindgen::prelude::*;

use crate::player::WebPlayer;

#[wasm_bindgen]
pub struct CanvasPlayer {
    runner: eframe::WebRunner,
}

#[wasm_bindgen]
impl CanvasPlayer {
    pub fn open_place(
        &self,
        name: String,
        bytes: &[u8],
        files: Object,
        ids: Object,
        paths: Object,
    ) -> Result<(), JsValue> {
        let doc = Document::from_place_bytes(bytes, name.clone())
            .map_err(|error| JsValue::from_str(&format!("Could not read {name}: {error}")))?;
        let files: HashMap<_, _> = Object::entries(&files)
            .iter()
            .filter_map(|entry| {
                let pair = js_sys::Array::from(&entry);
                let path = pair.get(0).as_string()?;
                let bytes = pair.get(1).dyn_into::<Uint8Array>().ok()?;
                Some((path, Arc::new(bytes.to_vec())))
            })
            .collect();
        let asset_bytes = string_entries(&ids)
            .filter_map(|(id, path)| Some((id.parse().ok()?, files.get(&path)?.clone())))
            .collect();
        let asset_paths = string_entries(&paths)
            .filter_map(|(path, id)| Some((path, id.parse().ok()?)))
            .collect();
        let mut app = self.runner.app_mut::<WebPlayer>().ok_or_else(closed)?;
        app.stop();
        studio_vfs::set_canvas_assets(asset_bytes);
        assets::set_place_asset_paths(asset_paths);
        if app.load_document(doc) {
            Ok(())
        } else {
            Err(JsValue::from_str("Could not start the game"))
        }
    }

    pub fn dispose(self) {
        if let Some(mut app) = self.runner.app_mut::<WebPlayer>() {
            app.stop();
        }
        self.runner.destroy();
        studio_vfs::set_canvas_assets(HashMap::new());
        assets::set_place_asset_paths(HashMap::new());
    }
}

fn closed() -> JsValue {
    JsValue::from_str("The canvas player is closed")
}

fn string_entries(object: &Object) -> impl Iterator<Item = (String, String)> {
    Object::entries(object)
        .to_vec()
        .into_iter()
        .filter_map(|entry| {
            let pair = js_sys::Array::from(&entry);
            Some((pair.get(0).as_string()?, pair.get(1).as_string()?))
        })
}

#[wasm_bindgen]
pub async fn mount_canvas(
    canvas: web_sys::HtmlCanvasElement,
    studio_content: Vec<u8>,
    webgl: bool,
) -> Result<CanvasPlayer, JsValue> {
    rustudio_core::rustudio_settings::init(true);
    studio_vfs::set_canvas_assets(HashMap::new());
    studio_vfs::install_bundle(&studio_content).map_err(|error| JsValue::from_str(&error))?;
    let mut options = eframe::WebOptions::default();
    if let egui_wgpu::WgpuSetup::CreateNew(ref mut setup) = options.wgpu_options.wgpu_setup {
        if webgl {
            setup.instance_descriptor.backends = egui_wgpu::wgpu::Backends::GL;
        }
        setup.device_descriptor = Arc::new(|adapter| egui_wgpu::wgpu::DeviceDescriptor {
            required_limits: rustudio_render::gpu_caps::required_limits(&adapter.limits()),
            ..Default::default()
        });
    }
    let runner = eframe::WebRunner::new();
    if let Err(error) = runner
        .start(
            canvas.clone(),
            options,
            Box::new(move |cc| Ok(Box::new(WebPlayer::new(cc, canvas, false, false, false)))),
        )
        .await
    {
        runner.destroy();
        return Err(error);
    }
    Ok(CanvasPlayer { runner })
}
