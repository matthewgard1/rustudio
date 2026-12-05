//! Cross-platform background work seam.
//!
//! Native builds spawn a named OS thread (`std::thread::Builder`). On
//! `wasm32`, OS threads are unavailable on the main browser thread without
//! `SharedArrayBuffer` workers, so callers can either schedule a local async
//! task (`spawn_local`) or run a lightweight fallback (`spawn_named`).

/// Spawns a named background closure on native targets.
///
/// On `wasm32`, executes the closure via a microtask on the browser event loop
/// (`wasm_bindgen_futures::spawn_local`) so callers do not panic on
/// `std::thread::spawn`. Heavy CPU tasks on the web should be migrated to Web
/// Workers in M5.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_named<F>(name: &str, f: F) -> Result<(), String>
where
    F: FnOnce() + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(f)
        .map(|_| ())
        .map_err(|e| format!("failed to spawn thread '{name}': {e}"))
}

/// Spawns a named background closure on `wasm32` onto the JS microtask queue.
#[cfg(target_arch = "wasm32")]
pub fn spawn_named<F>(_name: &str, f: F) -> Result<(), String>
where
    F: FnOnce() + 'static,
{
    wasm_bindgen_futures::spawn_local(async move {
        f();
    });
    Ok(())
}

/// Spawns a `!Send` async future on `wasm32` via `wasm_bindgen_futures`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_local<F>(fut: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    wasm_bindgen_futures::spawn_local(fut);
}

/// Dispatches a binary job to the browser host. The completion runs on the
/// main thread; only the host worker owns the asynchronous job's input.
#[cfg(target_arch = "wasm32")]
pub fn dispatch_browser_lighting(input: &[u8], done: impl FnOnce(Option<Vec<u8>>) + 'static) -> bool {
    use wasm_bindgen::JsCast as _;

    let global = js_sys::global();
    let Ok(bake) = js_sys::Reflect::get(&global, &"__rswBakeLighting".into())
        .and_then(|v| v.dyn_into::<js_sys::Function>()) else { return false; };
    let input = js_sys::Uint8Array::from(input);
    let Ok(promise) = bake.call1(&global, &input).and_then(|v| v.dyn_into::<js_sys::Promise>()) else {
        return false;
    };
    spawn_local(async move {
        let result = wasm_bindgen_futures::JsFuture::from(promise).await.ok()
            .and_then(|v| v.dyn_into::<js_sys::Uint8Array>().ok())
            .map(|bytes| bytes.to_vec());
        done(result);
    });
    true
}
