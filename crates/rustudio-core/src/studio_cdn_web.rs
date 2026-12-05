//! Direct browser-side Roblox Studio CDN loader (`setup.rbxcdn.com`) for
//! static `wasm32` hosts (e.g. GitHub Pages) that do not host pre-packed
//! `studio-*.pack.gz` bundles.
//!
//! Both `clientsettingscdn.roblox.com` and `setup.rbxcdn.com` return
//! `Access-Control-Allow-Origin: *` and support HTTP `Range` requests
//! (`206 Partial Content` + `Access-Control-Allow-Headers: range`), allowing
//! the browser to fetch Studio's public zips directly from Roblox's CDN and
//! persist them in the browser Cache API (`rustudio-studio-cdn-v1`) so repeat
//! visits load offline from local disk cache with zero Roblox assets hosted on
//! the static site.

use std::cell::RefCell;
use std::io::Read as _;

use wasm_bindgen::JsCast as _;
use wasm_bindgen_futures::JsFuture;

const STUDIO_VERSION_URL: &str =
    "https://clientsettingscdn.roblox.com/v2/client-version/WindowsStudio64";
const STUDIO_CDN: &str = "https://setup.rbxcdn.com";
const CLASSIC_OOF_PKG: &str = "version-58ed123c874e44c1-content-sounds.zip";
const CACHE_NAME: &str = "rustudio-studio-cdn-v1";

thread_local! {
    static CACHED_VERSION: RefCell<Option<String>> = const { RefCell::new(None) };
}

async fn open_cache() -> Option<web_sys::Cache> {
    let win = web_sys::window()?;
    let caches = win.caches().ok()?;
    let val = JsFuture::from(caches.open(CACHE_NAME)).await.ok()?;
    val.dyn_into::<web_sys::Cache>().ok()
}

async fn cache_get_bytes(key_url: &str) -> Option<Vec<u8>> {
    let cache = open_cache().await?;
    let matched = JsFuture::from(cache.match_with_str(key_url)).await.ok()?;
    if matched.is_undefined() || matched.is_null() {
        return None;
    }
    let resp: web_sys::Response = matched.dyn_into().ok()?;
    if !resp.ok() {
        return None;
    }
    let ab = JsFuture::from(resp.array_buffer().ok()?).await.ok()?;
    Some(js_sys::Uint8Array::new(&ab).to_vec())
}

async fn cache_put_bytes(key_url: &str, bytes: &[u8]) {
    let Some(cache) = open_cache().await else {
        return;
    };
    let arr = js_sys::Uint8Array::from(bytes);
    let Ok(resp) = web_sys::Response::new_with_opt_buffer_source(Some(&arr)) else {
        return;
    };
    let _ = JsFuture::from(cache.put_with_str(key_url, &resp)).await;
}

async fn fetch_cors(url: &str, range: Option<(u64, u64)>) -> Result<(Vec<u8>, Option<u64>), String> {
    let win = web_sys::window().ok_or_else(|| "no browser window".to_string())?;
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    init.set_mode(web_sys::RequestMode::Cors);
    if let Some((start, end)) = range {
        let headers = web_sys::Headers::new().map_err(|e| format!("Headers::new: {e:?}"))?;
        headers
            .set("Range", &format!("bytes={start}-{end}"))
            .map_err(|e| format!("set Range: {e:?}"))?;
        init.set_headers(&headers);
    }
    let req = web_sys::Request::new_with_str_and_init(url, &init)
        .map_err(|e| format!("Request({url}): {e:?}"))?;
    let resp_val = JsFuture::from(win.fetch_with_request(&req))
        .await
        .map_err(|e| format!("fetch {url}: {e:?}"))?;
    let resp: web_sys::Response = resp_val
        .dyn_into()
        .map_err(|_| format!("fetch {url}: response cast failed"))?;
    if !resp.ok() {
        return Err(format!("fetch {url}: HTTP {}", resp.status()));
    }
    let total_len = resp
        .headers()
        .get("content-range")
        .ok()
        .flatten()
        .and_then(|v| v.rsplit('/').next()?.trim().parse::<u64>().ok())
        .or_else(|| {
            resp.headers()
                .get("content-length")
                .ok()
                .flatten()
                .and_then(|v| v.trim().parse::<u64>().ok())
        });
    let ab_promise = resp
        .array_buffer()
        .map_err(|e| format!("fetch {url}: array_buffer: {e:?}"))?;
    let ab = JsFuture::from(ab_promise)
        .await
        .map_err(|e| format!("fetch {url}: body: {e:?}"))?;
    Ok((js_sys::Uint8Array::new(&ab).to_vec(), total_len))
}

async fn fetch_head_length(url: &str) -> Result<u64, String> {
    let win = web_sys::window().ok_or_else(|| "no browser window".to_string())?;
    let init = web_sys::RequestInit::new();
    init.set_method("HEAD");
    init.set_mode(web_sys::RequestMode::Cors);
    let req = web_sys::Request::new_with_str_and_init(url, &init)
        .map_err(|e| format!("HEAD {url}: {e:?}"))?;
    let resp_val = JsFuture::from(win.fetch_with_request(&req))
        .await
        .map_err(|e| format!("HEAD {url}: {e:?}"))?;
    let resp: web_sys::Response = resp_val
        .dyn_into()
        .map_err(|_| format!("HEAD {url}: response cast failed"))?;
    if !resp.ok() {
        return Err(format!("HEAD {url}: HTTP {}", resp.status()));
    }
    resp.headers()
        .get("content-length")
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .ok_or_else(|| format!("HEAD {url}: missing Content-Length"))
}

async fn fetch_cached_zip(url: &str) -> Result<Vec<u8>, String> {
    if let Some(hit) = cache_get_bytes(url).await {
        return Ok(hit);
    }
    let (bytes, _) = fetch_cors(url, None).await?;
    cache_put_bytes(url, &bytes).await;
    Ok(bytes)
}

/// Extracts a single file from a remote ZIP archive using HTTP Range requests,
/// caching the extracted payload in CacheStorage for instant repeat loads.
async fn fetch_one_from_remote_zip(url: &str, target_file: &str, cache_key: &str) -> Result<Vec<u8>, String> {
    if let Some(hit) = cache_get_bytes(cache_key).await {
        return Ok(hit);
    }
    let total = fetch_head_length(url).await?;
    let tail_size = total.min(65557);
    let (tail, _) = fetch_cors(url, Some((total - tail_size, total - 1))).await?;
    let eocd = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or_else(|| format!("{url}: ZIP EOCD not found"))?;
    if eocd + 22 > tail.len() {
        return Err(format!("{url}: truncated ZIP EOCD"));
    }
    let cd_size = u32::from_le_bytes(tail[eocd + 12..eocd + 16].try_into().unwrap()) as u64;
    let cd_off = u32::from_le_bytes(tail[eocd + 16..eocd + 20].try_into().unwrap()) as u64;
    let (cd, _) = fetch_cors(url, Some((cd_off, cd_off + cd_size - 1))).await?;

    let wanted = target_file.to_ascii_lowercase();
    let wanted_suffix = format!("/{wanted}");
    let mut pos = 0usize;
    while pos + 46 <= cd.len() {
        if &cd[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let method = u16::from_le_bytes(cd[pos + 10..pos + 12].try_into().unwrap());
        let comp_size = u32::from_le_bytes(cd[pos + 20..pos + 24].try_into().unwrap()) as u64;
        let uncomp_size = u32::from_le_bytes(cd[pos + 24..pos + 28].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(cd[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(cd[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(cd[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let local_off = u32::from_le_bytes(cd[pos + 42..pos + 46].try_into().unwrap()) as u64;

        let name_end = pos + 46 + name_len;
        if name_end > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[pos + 46..name_end])
            .replace('\\', "/")
            .to_ascii_lowercase();
        pos = name_end + extra_len + comment_len;

        if name == wanted || name.ends_with(&wanted_suffix) {
            let (lfh, _) = fetch_cors(url, Some((local_off, local_off + 29))).await?;
            if lfh.len() < 30 {
                return Err(format!("{url}: short local file header"));
            }
            let l_name = u16::from_le_bytes(lfh[26..28].try_into().unwrap()) as u64;
            let l_extra = u16::from_le_bytes(lfh[28..30].try_into().unwrap()) as u64;
            let data_start = local_off + 30 + l_name + l_extra;
            let (raw, _) = fetch_cors(url, Some((data_start, data_start + comp_size - 1))).await?;
            let out = match method {
                0 => raw,
                8 => {
                    let mut buf = Vec::with_capacity(uncomp_size.min(64 * 1024 * 1024));
                    let mut dec = flate2::read::DeflateDecoder::new(&raw[..]);
                    dec.read_to_end(&mut buf)
                        .map_err(|e| format!("{url}: inflate {target_file}: {e}"))?;
                    buf
                }
                other => return Err(format!("{url}: unsupported ZIP method {other}")),
            };
            cache_put_bytes(cache_key, &out).await;
            return Ok(out);
        }
    }
    Err(format!("{url}: {target_file} not found"))
}

/// Resolves and memoizes the current public WindowsStudio64 upload version.
pub async fn studio_version() -> Result<String, String> {
    if let Some(v) = CACHED_VERSION.with(|c| c.borrow().clone()) {
        return Ok(v);
    }
    let (bytes, _) = fetch_cors(STUDIO_VERSION_URL, None).await?;
    let val: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Studio version JSON: {e}"))?;
    let ver = val
        .get("clientVersionUpload")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing clientVersionUpload".to_string())?;
    if !ver.starts_with("version-")
        || !ver["version-".len()..].bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(format!("unexpected Studio version: {ver}"));
    }
    let ver = ver.to_string();
    CACHED_VERSION.with(|c| *c.borrow_mut() = Some(ver.clone()));
    Ok(ver)
}

async fn install_cdn_zip(
    ver: &str,
    pkg: &str,
    mount_prefix: &str,
    filter: impl Fn(&str) -> bool,
) -> Result<usize, String> {
    let url = format!("{STUDIO_CDN}/{ver}-{pkg}");
    let zip_bytes = fetch_cached_zip(&url).await?;
    super::install_zip_entries(&zip_bytes, mount_prefix, filter)
}

/// Stage 1 (boot essentials): fonts, skyboxes, studs/BRDF LUT, terrain,
/// ViewSelector cube, avatar rigs, sounds, and `ReflectionMetadata.xml`.
pub async fn load_boot_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    let mut total = 0usize;

    let refl_url = format!("{STUDIO_CDN}/{ver}-RobloxStudio.zip");
    let refl_key = format!("{STUDIO_CDN}/__extracted/{ver}/ReflectionMetadata.xml");
    match fetch_one_from_remote_zip(&refl_url, "ReflectionMetadata.xml", &refl_key).await {
        Ok(bytes) => {
            super::insert_studio_file("ReflectionMetadata.xml", bytes)?;
            total += 1;
        }
        Err(e) => log::warn!("CDN ReflectionMetadata.xml fetch failed: {e}"),
    }

    const BOOT_PKGS: &[(&str, &str)] = &[
        ("content-fonts.zip", "content/fonts"),
        ("content-textures3.zip", "PlatformContent/pc/textures"),
        ("content-terrain.zip", "PlatformContent/pc/terrain"),
        ("studiocontent-models.zip", "StudioContent/models"),
        ("content-avatar.zip", "content/avatar"),
        ("content-sounds.zip", "content/sounds"),
        ("content-sky.zip", "content/sky"),
    ];
    for &(pkg, mount) in BOOT_PKGS {
        match install_cdn_zip(&ver, pkg, mount, |_| true).await {
            Ok(n) => total += n,
            Err(e) => log::warn!("CDN boot package {pkg} failed: {e}"),
        }
    }
    Ok(total)
}

/// The built-in camera and controls must be installed before Play starts.
pub async fn load_player_scripts_from_cdn() -> Result<usize, String> {
    if super::read_studio("ExtraContent/scripts/PlayerScripts/PlayerScripts.rbxp").is_some()
        && super::read_studio("ExtraContent/scripts/PlayerScripts/StarterPlayerScripts/PlayerModule.module.lua").is_some()
    {
        return Ok(0);
    }
    let ver = studio_version().await?;
    install_cdn_zip(&ver, "extracontent-scripts.zip", "ExtraContent/scripts", |name| {
        name.trim_start_matches('/').split('/').next().is_some_and(|dir| dir.eq_ignore_ascii_case("PlayerScripts"))
    }).await
}

/// Stage 2 (background): remaining Studio textures, SVG icons, PlayerScripts,
/// models/configs, and classic death sound (`uuhhh.mp3`).
pub async fn load_extra_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    let mut total = 0usize;

    const EXTRA_PKGS: &[(&str, &str)] = &[
        ("content-textures2.zip", "content/textures"),
        ("studiocontent-textures.zip", "StudioContent/textures"),
        ("content-studio_svg_textures.zip", "content/studio_svg_textures"),
        ("extracontent-scripts.zip", "ExtraContent/scripts"),
        ("extracontent-textures.zip", "ExtraContent/textures"),
        ("content-models.zip", "content/models"),
        ("content-configs.zip", "content/configs"),
        ("content-platform-fonts.zip", "PlatformContent/pc/fonts"),
    ];
    for &(pkg, mount) in EXTRA_PKGS {
        match install_cdn_zip(&ver, pkg, mount, |_| true).await {
            Ok(n) => total += n,
            Err(e) => log::warn!("CDN extra package {pkg} failed: {e}"),
        }
    }

    let oof_url = format!("{STUDIO_CDN}/{CLASSIC_OOF_PKG}");
    let oof_key = format!("{STUDIO_CDN}/__extracted/classic-oof/uuhhh.mp3");
    if let Ok(bytes) = fetch_one_from_remote_zip(&oof_url, "uuhhh.mp3", &oof_key).await {
        let _ = super::insert_studio_file("classic-sounds/uuhhh.mp3", bytes);
        total += 1;
    }
    Ok(total)
}

/// Stage 3a (CoreGui UI sprites & BuilderIcons fonts).
pub async fn load_coreui_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    install_cdn_zip(
        &ver,
        "extracontent-luapackages.zip",
        "ExtraContent/LuaPackages",
        |name| {
            let low = name.to_ascii_lowercase();
            low.ends_with(".png")
                || low.ends_with(".ttf")
                || low.ends_with(".otf")
                || low.ends_with(".dds")
                || low.ends_with(".webp")
                || low.ends_with("buildericons.json")
        },
    )
    .await
}

/// On-demand sounds pack (for mobile browsers that skipped `studio-extra.pack.gz`,
/// or local bundles built without `content/sounds`).
pub async fn load_sounds_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    let mut total = 0usize;
    match install_cdn_zip(&ver, "content-sounds.zip", "content/sounds", |_| true).await {
        Ok(n) => total += n,
        Err(e) => log::warn!("CDN sounds package content-sounds.zip failed: {e}"),
    }
    let oof_url = format!("{STUDIO_CDN}/{CLASSIC_OOF_PKG}");
    let oof_key = format!("{STUDIO_CDN}/__extracted/classic-oof/uuhhh.mp3");
    if let Ok(bytes) = fetch_one_from_remote_zip(&oof_url, "uuhhh.mp3", &oof_key).await {
        let _ = super::insert_studio_file("classic-sounds/uuhhh.mp3", bytes);
        total += 1;
    }
    Ok(total)
}

/// On-demand Studio SVG textures pack (for local bundles built without
/// `content/studio_svg_textures`, or mobile browsers that skipped `studio-extra.pack.gz`).
pub async fn load_svg_textures_from_cdn() -> Result<usize, String> {
    let ver = studio_version().await?;
    install_cdn_zip(
        &ver,
        "content-studio_svg_textures.zip",
        "content/studio_svg_textures",
        |_| true,
    )
    .await
}

/// Stage 3b (`DataModelPatch.rbxm` + sibling CoreScript models extracted via
/// HTTP Range from `extracontent-models.zip`).
pub async fn load_core_patch_from_cdn() -> Result<Vec<u8>, String> {
    let ver = studio_version().await?;
    let url = format!("{STUDIO_CDN}/{ver}-extracontent-models.zip");
    for (target, vfs_path) in [
        (
            "AvatarContextMenu/AvatarContextArrow.rbxm",
            "ExtraContent/models/AvatarContextMenu/AvatarContextArrow.rbxm",
        ),
        (
            "AccessoryAdjustment/Ring.rbxm",
            "ExtraContent/models/AccessoryAdjustment/Ring.rbxm",
        ),
        (
            "ServerCoreScripts.rbxm",
            "ExtraContent/models/ServerCoreScripts.rbxm",
        ),
    ] {
        let key = format!("{STUDIO_CDN}/__extracted/{ver}/{target}");
        if let Ok(bytes) = fetch_one_from_remote_zip(&url, target, &key).await {
            let _ = super::insert_studio_file(vfs_path, bytes);
        }
    }
    let key = format!("{STUDIO_CDN}/__extracted/{ver}/DataModelPatch.rbxm");
    fetch_one_from_remote_zip(&url, "DataModelPatch.rbxm", &key).await
}
