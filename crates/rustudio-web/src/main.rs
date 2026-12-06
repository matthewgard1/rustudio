//! Entry point for `rustudio-web`.
//!
//! On `wasm32`, attaches `eframe::WebRunner` to `<canvas id="rustudio_canvas">`.
//! On native targets, starts a matching desktop `eframe` window so
//! `cargo check --workspace` and local UI iteration work seamlessly.

#[cfg(target_arch = "wasm32")]
mod player;
#[cfg(target_arch = "wasm32")]
mod canvas;

#[cfg(target_arch = "wasm32")]
static WASM_MAIN_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn perf_now_ms() -> f64;
}

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn rustudio_wasi_clock_ns(clock_id: u32) -> u64 {
    if !WASM_MAIN_STARTED.load(std::sync::atomic::Ordering::Relaxed) {
        // Called from C++ static constructors (`__wasm_call_ctors`) before
        // wasm-bindgen's JS runtime is ready; return epoch 0.
        return 0;
    }
    if clock_id == 0 {
        // CLOCK_REALTIME: Unix epoch milliseconds from JS Date.now() -> ns.
        (js_sys::Date::now().max(0.0) * 1_000_000.0) as u64
    } else {
        // CLOCK_MONOTONIC / process clocks: high-res performance.now() -> ns.
        (perf_now_ms().max(0.0) * 1_000_000.0) as u64
    }
}

#[cfg(target_arch = "wasm32")]
unsafe extern "C" {
    /// Linker-synthesized C++ static constructor runner (for vendored Luau).
    /// Referencing and invoking this once from `main()` also tells `wasm-ld`
    /// that constructors are managed explicitly, preventing it from wrapping
    /// every wasm export in a `.command_export` thunk that re-runs all C++
    /// constructors & destructors on every JS↔WASM boundary call.
    fn __wasm_call_ctors();
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn bake_lighting(bytes: &[u8]) -> Vec<u8> {
    rustudio_player::lighting_bake::bake_request(bytes).unwrap_or_default()
}

#[cfg(target_arch = "wasm32")]
fn main() {
    use wasm_bindgen::JsCast as _;

    if web_sys::window().is_none() {
        // Workers and the offline baker use the pure Rust lighting export.
        return;
    }

    // Run C++ static constructors (Luau FFlags, libc++, etc.) exactly once,
    // before marking main started so any ctor clock query returns 0 without
    // touching JS imports prematurely.
    unsafe {
        __wasm_call_ctors();
    }
    WASM_MAIN_STARTED.store(true, std::sync::atomic::Ordering::Relaxed);

    console_error_panic_hook::set_once();
    eframe::WebLogger::init(log::LevelFilter::Info).ok();
    if web_sys::window()
        .and_then(|window| js_sys::Reflect::get(&window, &"__rswCanvasHost".into()).ok())
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        return;
    }
    // Also surface panics in #loading_overlay (creating one if startup already
    // finished and removed the boot overlay) so panics never leave a silent black canvas.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        prev_hook(info);
        let msg = info.to_string();
        if let Some(win) = web_sys::window() {
            if let Some(doc) = win.document() {
                let overlay = doc.get_element_by_id("loading_overlay").or_else(|| {
                    let div = doc.create_element("div").ok()?;
                    div.set_id("loading_overlay");
                    doc.body()?.append_child(&div).ok()?;
                    Some(div)
                });
                if let Some(overlay) = overlay {
                    let is_gpu_loss = msg.contains("GPU device lost") || msg.contains("WebGPU");
                    let actions_html = if is_gpu_loss {
                        "<div class=\"error-actions\">\
                           <a class=\"error-btn\" id=\"rsw_reload_webgl\">Reload with WebGL2</a>\
                           <a class=\"error-btn secondary\" id=\"rsw_reload_page\">Reload</a>\
                         </div>"
                    } else {
                        ""
                    };
                    overlay.set_inner_html(&format!(
                        "<div class=\"error-box\"><h2>Rustudio Web encountered an error</h2><pre></pre>{actions_html}</div>"
                    ));
                    if let Some(pre) = overlay.query_selector("pre").ok().flatten() {
                        pre.set_text_content(Some(&msg));
                    }
                    if is_gpu_loss {
                        let loc = win.location();
                        let path = loc.pathname().unwrap_or_default();
                        let raw_search = loc.search().unwrap_or_default();
                        let hash = loc.hash().unwrap_or_default();
                        let mut params: Vec<&str> = raw_search
                            .trim_start_matches('?')
                            .split('&')
                            .filter(|p| {
                                !p.is_empty()
                                    && *p != "webgpu=1"
                                    && *p != "backend=webgpu"
                                    && *p != "webgl=1"
                                    && *p != "backend=webgl"
                            })
                            .collect();
                        params.push("webgl=1");
                        let webgl_url = format!("{path}?{}{hash}", params.join("&"));
                        if let Some(btn) = overlay.query_selector("#rsw_reload_webgl").ok().flatten() {
                            let _ = btn.set_attribute("href", &webgl_url);
                        }
                        if let Some(btn) = overlay.query_selector("#rsw_reload_page").ok().flatten() {
                            let href = loc.href().unwrap_or_else(|_| format!("{path}{raw_search}{hash}"));
                            let _ = btn.set_attribute("href", &href);
                        }
                    }
                }
            }
        }
    }));
    rustudio_core::log::record_boot(
        env!("CARGO_PKG_VERSION"),
        option_env!("RUSTUDIO_GIT_SHA").or(option_env!("RUSTUDIO_GIT")),
        "web",
        std::env::consts::ARCH,
    );

    let mut web_options = eframe::WebOptions::default();
    let search_str = web_sys::window()
        .and_then(|w| w.location().search().ok())
        .unwrap_or_default();
    let has_param = |param| search_str.trim_start_matches('?').split('&').any(|value| value == param);
    let show_player_core_gui = !has_param("coreui=0");
    let play_only = !cfg!(feature = "editor") || has_param("play=1");
    let demo = has_param("place=demo");
    let castle = has_param("place=castle");
    if search_str.trim_start_matches('?').split('&').any(|p| p == "perf=1" || p == "perf=true") {
        rustudio_core::load_trace::set_web_perf(true);
    }
    let detect_mobile = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w, &"__rswIsMobile".into()).ok())
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call0(&wasm_bindgen::JsValue::NULL).ok())
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let is_mobile_boot = has_param("mobile=1") || has_param("mobile=true")
        || (detect_mobile && !has_param("mobile=0") && !has_param("mobile=false"));
    let is_xbox_boot = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w, &"__rswIsXbox".into()).ok())
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call0(&wasm_bindgen::JsValue::NULL).ok())
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let ua = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w.navigator(), &"userAgent".into()).ok())
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let webgl_renderer = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w, &"__rswWebGlRenderer".into()).ok())
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call0(&wasm_bindgen::JsValue::NULL).ok())
        .and_then(|v| v.as_string());
    let is_mobile_gpu_boot = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w, &"__rswIsMobileGpu".into()).ok())
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call0(&wasm_bindgen::JsValue::NULL).ok())
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| {
            webgl_renderer
                .as_deref()
                .is_some_and(|r| rustudio_render::gpu_caps::is_mobile_gpu_renderer(r, &ua))
        });
    rustudio_render::gpu_caps::set_web_constrained_gpu(is_mobile_gpu_boot || is_xbox_boot);
    let constrained_boot = is_mobile_boot || is_xbox_boot || is_mobile_gpu_boot;
    let full_editor_boot = !play_only && !constrained_boot;
    let will_load_extra = (full_editor_boot || has_param("extra=1"))
        && !has_param("extra=0") && !has_param("noextra=1");
    let will_load_core = (full_editor_boot || has_param("core=1")) && !has_param("nocore=1");
    if let Some(window) = web_sys::window() {
        let call = |name: &str| {
            if let Ok(function) = js_sys::Reflect::get(&window, &name.into())
                .and_then(|value| value.dyn_into::<js_sys::Function>())
            {
                let _ = function.call0(&wasm_bindgen::JsValue::NULL);
            }
        };
        if play_only {
            call("__rswStartPlacePlayer");
        }
        if will_load_core {
            call("__rswPrefetchCorePatch");
        }
    }
    let max_tex_override: Option<u32> = search_str
        .trim_start_matches('?')
        .split('&')
        .find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == "max_tex").then(|| v.parse::<u32>().ok()).flatten()
        })
        .or_else(|| Some(if is_mobile_boot || is_xbox_boot || is_mobile_gpu_boot { 2048 } else { 4096 }));
    if let egui_wgpu::WgpuSetup::CreateNew(ref mut create_new) = web_options.wgpu_options.wgpu_setup {
        let query_params: Vec<&str> = search_str.trim_start_matches('?').split('&').collect();
        let force_webgl = query_params.iter().any(|p| *p == "webgl=1" || *p == "backend=webgl");
        let force_webgpu = query_params.iter().any(|p| *p == "webgpu=1" || *p == "backend=webgpu");
        // Default to WebGL2 (when available, unless `?webgpu=1` is passed) on:
        // - Firefox/LibreWolf Linux: Gecko's experimental Wayland/dmabuf WebGPU
        //   swapchain currently renders a blank transparent canvas on RADV/Mesa.
        // - Android Chrome (including Android tablets sending a Desktop
        //   `X11; Linux` UA with an Adreno/Mali/PowerVR OpenGL ES GPU):
        //   uncached Dawn->Vulkan shader compilation of the 30+ viewport
        //   pipelines stalls Adreno/Mali GPUs for 30-40s and triggers Chrome's
        //   GPU watchdog (`GPU device lost`), whereas WebGL2 loads in ~5s.
        // - ChromeOS (CrOS): low-power Chromebook Intel/ARM GPUs stutter on Dawn
        //   WebGPU after playtests, while ANGLE WebGL2 stays smooth.
        // - Xbox Edge (`SraKmd_*`): Dawn's D3D12 backend fails `CreateHeap` with
        //   `DXGI_ERROR_DEVICE_REMOVED` / `DXGI_ERROR_DRIVER_INTERNAL_ERROR` in
        //   the Xbox System OS (SRA) UWP sandbox, while ANGLE D3D11 WebGL2 runs.
        let firefox_linux = ua.contains("Firefox") && ua.contains("Linux");
        let android = ua.contains("Android");
        let chromeos = ua.contains("CrOS");
        let webgl2_available = webgl_renderer
            .as_deref()
            .map(|s| !s.is_empty() && s != "none")
            .unwrap_or_else(|| {
                web_sys::window()
                    .and_then(|w| w.document())
                    .and_then(|d| d.create_element("canvas").ok())
                    .and_then(|el| el.dyn_into::<web_sys::HtmlCanvasElement>().ok())
                    .and_then(|c| c.get_context("webgl2").ok().flatten())
                    .is_some()
            });
        if force_webgl
            || ((firefox_linux || android || is_mobile_gpu_boot || chromeos || is_xbox_boot)
                && !force_webgpu
                && webgl2_available)
        {
            log::info!(
                "Selecting WebGL2 backend (firefox_linux={firefox_linux}, android={android}, mobile_gpu={is_mobile_gpu_boot}, chromeos={chromeos}, xbox={is_xbox_boot}, force_webgl={force_webgl})"
            );
            create_new.instance_descriptor.backends = egui_wgpu::wgpu::Backends::GL;
        }
        create_new.device_descriptor = std::sync::Arc::new(move |adapter| {
            let mut required_limits = rustudio_render::gpu_caps::required_limits(&adapter.limits());
            if let Some(cap) = max_tex_override {
                required_limits.max_texture_dimension_2d =
                    required_limits.max_texture_dimension_2d.min(cap.max(256));
            }
            // Inform index.html's ResizeObserver/DPR cap of the adapter's exact
            // max_texture_dimension_2d (e.g. 2048 under Firefox/LibreWolf RFP)
            // before eframe observes the canvas and configures the wgpu Surface.
            let surface_cap = required_limits.max_texture_dimension_2d;
            if let Some(win) = web_sys::window() {
                if let Ok(func) = js_sys::Reflect::get(&win, &"__rswSetMaxSurfaceDim".into())
                    .and_then(|v| v.dyn_into::<js_sys::Function>())
                {
                    let _ = func.call1(
                        &wasm_bindgen::JsValue::NULL,
                        &wasm_bindgen::JsValue::from(surface_cap),
                    );
                }
            }
            egui_wgpu::wgpu::DeviceDescriptor {
                label: Some("rustudio-web wgpu device"),
                required_limits,
                ..Default::default()
            }
        });
    }

    wasm_bindgen_futures::spawn_local(async move {
        let document = web_sys::window()
            .expect("no browser window")
            .document()
            .expect("no browser document");

        if let Some(sub) = document.query_selector("#loading_overlay .subtitle").ok().flatten() {
            sub.set_text_content(Some("Loading Roblox Studio assets…"));
        }
        let mut use_cdn_packs = false;
        match rustudio_core::studio_vfs::fetch_url_bytes("./studio-boot.pack.gz").await {
            Ok(bytes) => match rustudio_core::studio_vfs::install_bundle(&bytes) {
                Ok(n) => log::info!("Loaded Studio asset bundle ({n} files)"),
                Err(e) => log::warn!("Studio asset bundle unpack failed: {e}"),
            },
            Err(e) => {
                log::info!("Local studio-boot.pack.gz unavailable ({e}); fetching Studio content from Roblox CDN…");
                use_cdn_packs = true;
                if let Some(sub) = document.query_selector("#loading_overlay .subtitle").ok().flatten() {
                    sub.set_text_content(Some("Downloading Roblox Studio assets from CDN…"));
                }
                match rustudio_core::studio_vfs::cdn::load_boot_from_cdn().await {
                    Ok(n) => log::info!("Loaded Studio boot assets from Roblox CDN ({n} files)"),
                    Err(cdn_err) => log::warn!("Roblox CDN Studio boot fetch failed: {cdn_err}"),
                }
            }
        }
        if play_only {
            match rustudio_core::studio_vfs::cdn::load_player_scripts_from_cdn().await {
                Ok(n) if n > 0 => log::info!("Loaded default player scripts ({n} files)"),
                Ok(_) => {}
                Err(error) => log::warn!("Default player scripts unavailable: {error}"),
            }
        }
        if let Some(sub) = document.query_selector("#loading_overlay .subtitle").ok().flatten() {
            sub.set_text_content(Some("Initializing WebGPU / WebGL2…"));
        }

        let canvas = document
            .get_element_by_id("rustudio_canvas")
            .expect("failed to find #rustudio_canvas")
            .dyn_into::<web_sys::HtmlCanvasElement>()
            .expect("#rustudio_canvas is not an HtmlCanvasElement");

        #[cfg(feature = "editor")]
        if !play_only {
            rustudio::studio_settings::init(true);
        }
        rustudio_core::rustudio_settings::init(true);
        if play_only {
            rustudio_core::rustudio_settings::set_mobile_ui(is_mobile_boot);
        }
        // Mark background packs as in-flight BEFORE starting eframe so frame 1
        // treats not-yet-loaded `rbxasset://` textures/sounds as Pending instead
        // of permanently caching them as failed.
        if will_load_extra {
            rustudio_core::studio_vfs::begin_bg_load();
        }
        if will_load_core {
            rustudio_core::studio_vfs::begin_bg_load();
        }

        let start_result = eframe::WebRunner::new()
            .start(
                canvas.clone(),
                web_options,
                Box::new(move |cc| {
                    #[cfg(feature = "editor")]
                    if !play_only {
                        return Ok(Box::new(rustudio::app::RustudioApp::new_web(cc, demo || castle)));
                    }
                    Ok(Box::new(player::WebPlayer::new(
                        cc, canvas, demo, castle, show_player_core_gui,
                    )))
                }),
            )
            .await;

        match start_result {
            Ok(()) => {
                if let Some(loading) = document.get_element_by_id("loading_overlay") {
                    loading.remove();
                }
                if will_load_extra {
                    // Stream the remaining Studio assets (extra fonts, water normals,
                    // volumetric clouds, R15/R6 avatar rigs & animations, PlayerScripts,
                    // sounds, UI textures) silently in the background once interactive.
                    wasm_bindgen_futures::spawn_local(async move {
                        let loaded_local = if !use_cdn_packs {
                            match rustudio_core::studio_vfs::fetch_url_bytes("./studio-extra.pack.gz").await {
                                Ok(bytes) => match rustudio_core::studio_vfs::install_bundle(&bytes) {
                                    Ok(n) => {
                                        log::info!("Loaded extra Studio assets in background ({n} files)");
                                        true
                                    }
                                    Err(e) => {
                                        log::warn!("Extra Studio asset unpack failed: {e}");
                                        false
                                    }
                                },
                                Err(e) => {
                                    log::info!("Local studio-extra.pack.gz unavailable ({e}); falling back to Roblox CDN");
                                    false
                                }
                            }
                        } else {
                            false
                        };
                        if !loaded_local {
                            match rustudio_core::studio_vfs::cdn::load_extra_from_cdn().await {
                                Ok(n) => log::info!("Loaded extra Studio assets from Roblox CDN ({n} files)"),
                                Err(e) => log::warn!("Extra Studio CDN fetch failed: {e}"),
                            }
                        }
                        rustudio_core::studio_vfs::end_bg_load();
                    });
                } else if is_xbox_boot {
                    log::info!("xbox_ctx: skipped 41MB studio-extra preload to stay responsive in Xbox Edge SRA sandbox (pass ?extra=1 to opt in)");
                } else if is_mobile_gpu_boot && !is_mobile_boot {
                    log::info!("mobile_gpu: skipped 41MB studio-extra preload on constrained mobile GPU (pass ?extra=1 to opt in)");
                } else {
                    log::info!("Skipping optional Studio content (add extra=1 to preload it)");
                }
                // Load Roblox's real CoreGui UI sprites + DataModelPatch.rbxm sequentially
                // in the background on desktop so Play Mode runs the real latest Roblox Chrome
                // Unibar, ExperienceChat, SettingsHub Pause Menu, PlayerList Leaderboard, and
                // Backpack without overlapping their peak WASM allocations at boot.
                // In player mode and on mobile browsers, skip by default (decoding the 17 MB DataModelPatch.rbxm
                // on Play stalls single-threaded mobile WASM for 30+ seconds and trips Android
                // WebGPU device-lost / iOS Jetsam OOM kills; Rustudio's built-in CoreGui runs
                // instantaneously instead). Pass `core=1` to opt back in.
                if will_load_core {
                    wasm_bindgen_futures::spawn_local(async move {
                        let loaded_local_ui = if !use_cdn_packs {
                            match rustudio_core::studio_vfs::fetch_url_bytes("./studio-coreui.pack.gz").await {
                                Ok(bytes) => {
                                    let res = rustudio_core::studio_vfs::install_bundle(&bytes);
                                    drop(bytes);
                                    match res {
                                        Ok(n) => {
                                            log::info!("Loaded CoreGui UI sprites ({n} files)");
                                            true
                                        }
                                        Err(e) => {
                                            log::warn!("CoreGui UI sprites unpack failed: {e}");
                                            false
                                        }
                                    }
                                }
                                Err(_) => false,
                            }
                        } else {
                            false
                        };
                        if !loaded_local_ui {
                            match rustudio_core::studio_vfs::cdn::load_coreui_from_cdn().await {
                                Ok(n) => log::info!("Loaded CoreGui UI sprites from Roblox CDN ({n} files)"),
                                Err(e) => log::warn!("CoreGui UI sprites CDN fetch failed: {e}"),
                            }
                        }
                        rustudio_core::studio_vfs::end_bg_load();
                        let pre = web_sys::window().and_then(|w| {
                            let p = js_sys::Reflect::get(&w, &"__rswCorePatch".into())
                                .ok()
                                .and_then(|v| v.dyn_into::<js_sys::Promise>().ok());
                            if p.is_some() {
                                let _ = js_sys::Reflect::delete_property(&w, &"__rswCorePatch".into());
                            }
                            p
                        });
                        let bytes_res = if !use_cdn_packs {
                            if let Some(promise) = pre {
                                match wasm_bindgen_futures::JsFuture::from(promise).await {
                                    Ok(val) if !val.is_null() && !val.is_undefined() => {
                                        let arr = js_sys::Uint8Array::new(&val);
                                        let mut buf = vec![0u8; arr.length() as usize];
                                        arr.copy_to(&mut buf);
                                        Ok(buf)
                                    }
                                    _ => rustudio_core::studio_vfs::fetch_url_bytes("./DataModelPatch.rbxm").await,
                                }
                            } else {
                                rustudio_core::studio_vfs::fetch_url_bytes("./DataModelPatch.rbxm").await
                            }
                        } else {
                            Err("static CDN mode".to_string())
                        };
                        let bytes_res = match bytes_res {
                            Ok(bytes) => Ok(bytes),
                            Err(_) => rustudio_core::studio_vfs::cdn::load_core_patch_from_cdn().await,
                        };
                        match bytes_res {
                            Ok(bytes) => {
                                let mb = bytes.len() / (1024 * 1024);
                                rustudio_core::studio_vfs::set_core_patch(bytes);
                                log::info!("Loaded DataModelPatch.rbxm ({mb} MB) — real Roblox CoreScripts ready for Play");
                            }
                            Err(e) => log::warn!("DataModelPatch.rbxm fetch failed: {e}"),
                        }
                    });
                } else if is_xbox_boot {
                    log::info!("xbox_ctx: skipped CoreGui DataModelPatch.rbxm on Xbox Edge (using lightweight built-in CoreGui; pass ?core=1 to opt in)");
                } else if is_mobile_gpu_boot && !is_mobile_boot {
                    log::info!("mobile_gpu: skipped CoreGui DataModelPatch.rbxm on constrained mobile GPU (using lightweight built-in CoreGui; pass ?core=1 to opt in)");
                } else if is_mobile_boot {
                    log::info!("mobile_ctx: skipped CoreGui DataModelPatch.rbxm on mobile (using lightweight built-in CoreGui; pass ?core=1 to opt in)");
                }
            }
            Err(err) => {
                if will_load_extra {
                    rustudio_core::studio_vfs::end_bg_load();
                }
                if will_load_core {
                    rustudio_core::studio_vfs::end_bg_load();
                }
                let probe = document
                    .create_element("canvas")
                    .ok()
                    .and_then(|el| el.dyn_into::<web_sys::HtmlCanvasElement>().ok());
                let webgl2_ok = probe
                    .as_ref()
                    .and_then(|c| c.get_context("webgl2").ok().flatten())
                    .is_some();
                let webgpu_present = web_sys::window()
                    .and_then(|w| js_sys::Reflect::get(&w.navigator(), &"gpu".into()).ok())
                    .is_some_and(|v| !v.is_undefined() && !v.is_null());
                let secure = web_sys::window()
                    .map(|w| w.is_secure_context())
                    .unwrap_or(false);
                log::error!(
                    "Failed to start Rustudio Web (secureContext={secure}, navigator.gpu={webgpu_present}, webgl2={webgl2_ok}): {err:?}"
                );
                if let Some(loading) = document.get_element_by_id("loading_overlay") {
                    let hint = if !webgl2_ok && !webgpu_present {
                        "<p><strong>WebGPU and WebGL2 are both unavailable in this browser.</strong></p>\
                         <ul>\
                           <li>In <strong>LibreWolf</strong>: Settings → LibreWolf → enable <em>WebGL</em> (or set <code>webgl.disabled = false</code> in <code>about:config</code>).</li>\
                           <li>In <strong>Firefox</strong>: check <code>about:support</code> → Graphics, ensure <code>webgl.disabled</code> is <code>false</code>.</li>\
                           <li>In <strong>Chromium / Chrome / Edge / Brave</strong>: enable Hardware / Graphics Acceleration in Settings, or enable <code>chrome://flags/#enable-unsafe-webgpu</code>.</li>\
                         </ul>"
                    } else if !webgl2_ok {
                        "<p><strong>WebGL2 context creation failed</strong> (WebGPU adapter was unavailable and WebGL2 returned null). Check browser GPU / hardware acceleration settings.</p>"
                    } else {
                        ""
                    };
                    loading.set_inner_html(&format!(
                        "<div class=\"error-box\">\
                           <h2>Failed to start Rustudio Web</h2>\
                           {hint}\
                           <p style=\"font-size:12px;opacity:.85\">Diagnostics: secureContext={secure}, navigator.gpu={webgpu_present}, webgl2={webgl2_ok}</p>\
                           <pre>{err:?}</pre>\
                         </div>"
                    ));
                }
            }
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Rustudio Web (Native Preview)")
            .with_inner_size([1280.0, 800.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Rustudio Web",
        options,
        Box::new(|cc| Ok(Box::new(rustudio_web::WebShellApp::new(cc)))),
    )
}
