# Rustudio Web

Rustudio compiles to `wasm32-unknown-unknown` (WebGPU / WebGL2) and runs in desktop and mobile browsers, including iOS Safari and Android Chrome.

- **Hosted instance:** <https://web.rustudio.org>
- **Self-hosted release:** download `rustudio-web.tar.gz` from [GitHub Releases](https://github.com/rustudio-org/rustudio/releases)

## Quick Start (Self-Hosting from Release)

Requirements: **Node.js 20+**, **Python 3** (optional: `python3-pil` for smaller PBR material textures).

```bash
tar -xzf rustudio-web.tar.gz
cd rustudio-web
./start.sh
```

On first run, `./start.sh` downloads Roblox Studio's built-in content directly from Roblox's CDN (`setup.rbxcdn.com`) into `./studio-packs/` (no Roblox assets are committed to git or shipped in GitHub Releases) and starts `scripts/serve-web.mjs` on `http://127.0.0.1:8088`.

## Play a local place

Open `http://127.0.0.1:8088/?play=1` and drop an `.rbxl` or `.rbxlx` file onto the page, or choose **Open place**. The file is read in the browser and the game starts automatically. To switch places, drop another file or reload to use the picker again. Assets referenced by ID can still require network requests.

Player mode uses Rustudio's standalone gameplay viewport. It loads the boot pack and skips the larger Studio and Roblox CoreGui packs by default. Add `&extra=1` for additional stock assets or `&core=1` for Roblox CoreScripts. To check the player without a local file, use `?play=1&place=demo`.

When checking HUD text, resize the panel on a high-DPI display and open a screen that adds new text. Both the existing labels and the new ones should stay readable as the font atlas grows.

## Embed a player panel

Use an iframe pointing to the hosted player. Put a place next to the player's `index.html` to use a relative `src`, or pass an absolute HTTP(S) URL. The relative path resolves from the player page.

```html
<iframe
  title="Play my Roblox place"
  src="https://player.example.com/?play=1&amp;src=./scene.rbxl"
  style="width: 100%; aspect-ratio: 16 / 9; border: 0"
  allowfullscreen
></iframe>
```

Omit `src` from the player query to show **Open place**, drag and drop, and **Open a URL**. The same controls are available if a preloaded URL fails. For an absolute URL on another origin, the file host must allow the player origin through CORS. URL-encode a file URL that includes its own query string.

## Supply place assets

Pass `assets=./assets.json` in the player query to point at a static file or a JSON endpoint. Map the numeric IDs used by `rbxassetid://` references to files containing the asset bytes.

```json
{
  "123456789": "./textures/banner.png",
  "987654321": "./meshes/gate.mesh"
}
```

Asset URLs resolve relative to the manifest. The player fetches them on demand and falls back to its normal Roblox asset lookup when a file is missing. The manifest and files can live on another origin with CORS enabled. You can combine both inputs with `?play=1&src=./scene.rbxl&assets=./assets.json`.

## Building from Source

Building Luau for `wasm32-unknown-unknown` requires [wasi-sdk](https://github.com/WebAssembly/wasi-sdk/releases) installed at `~/.local/wasi-sdk` (or `WASI_SDK_PATH`).

```bash
rustup target add wasm32-unknown-unknown
cargo install trunk --locked   # or download trunk v0.22.2 binary

# Build Studio packs once (fetches from setup.rbxcdn.com if not installed locally)
python3 scripts/build-web-bundle.py --fetch

# Build release WASM + pre-compressed .br/.gz outputs
scripts/build-web-release.sh

# Serve locally on http://127.0.0.1:8088
node scripts/serve-web.mjs
```

If the system clang cannot compile for WebAssembly on macOS, use the WASI SDK's compiler and archiver.

```bash
export CC_wasm32_unknown_unknown="$WASI_SDK_PATH/bin/clang"
export AR_wasm32_unknown_unknown="$WASI_SDK_PATH/bin/llvm-ar"
```

Use `scripts/build-web-fast.sh` for a quicker local iteration.

### Build the player without the editor

```bash
RUSTUDIO_WEB_PLAYER_ONLY=1 scripts/build-web-release.sh
```

This build omits the editor crate from the WebAssembly binary and serves the player at `/`. For a fast player build, use `trunk build --cargo-profile web-fast --no-default-features`.

Build and stage the player boot pack ahead of time. Pass `--studio-dir "$RUSTUDIO_STUDIO_DIR"` to use an existing Studio installation.

```bash
python3 scripts/build-web-bundle.py --player-only --fetch --out-dir player-packs
STUDIO_PACKS_DIR=player-packs node scripts/serve-web.mjs
```

The boot pack keeps the default sky, basic materials, game fonts, avatars, and PlayerScripts. The player pack omits the editor view cube and editor reflection metadata.

The player bundles just the Tabler glyphs used by the in-game menu and emote wheel. When those icons change, update `assets/tabler/codepoints-player.txt` and regenerate the subset with FontTools.

```bash
python3 -m fontTools.subset assets/tabler/tabler-icons.ttf \
  --unicodes="$(awk '{print "U+" $2}' assets/tabler/codepoints-player.txt | paste -sd, -)" \
  --output-file=assets/tabler/tabler-icons-player.ttf
```

## Sign-in Modes

The Account popover adapts automatically based on where Rustudio Web is hosted:

| Environment | Sign-in behavior |
| :--- | :--- |
| **Local / LAN / Tailscale** (`serve-web.mjs` on same network) | `.ROBLOSECURITY` cookie **and** Quick Sign-in (`Sign in with your browser`). |
| **Public hosted site** (e.g. `web.rustudio.org` with `/__rbx/` proxy) | `.ROBLOSECURITY` cookie sign-in (Roblox's Quick Sign-in enforces same-network IP matching and cannot be proxied remotely). |

## Production Architecture (`web.rustudio.org`)

- **Cloudflare Worker (`proxy/`):** Mounts `web.rustudio.org/__rbx/*`, `/__rbx_health`, and `/__diag` across Cloudflare's global edge with 24h edge caching for unauthenticated `*.rbxcdn.com` assets. Never logs or stores `.ROBLOSECURITY` cookies.
- **Origin VPS + Cloudflare Tunnel (`cloudflared`):** Serves `dist/`, `studio-packs/`, and the hardened Team Create WebSocket-to-UDP relay (`wss://web.rustudio.org/__tc_udp` -> Roblox `128.116.0.0/16` UDMUX only, with `Origin` allowlist + per-IP/global socket caps). Zero open inbound HTTP/HTTPS/UDP ports.
- **Updates:** `tools/web/deploy-vps.sh --release vX.Y.Z` verifies `SHA256SUMS`, atomically swaps `dist/` + `scripts/` while preserving `studio-packs/`, and restarts `rustudio-web.service`.
