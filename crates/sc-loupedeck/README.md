# sc-loupedeck — Unofficial Loupedeck Live S Host for Star Citizen Telemetry

> **Unofficial & Independent Notice:** This project is unofficial and independent. It is neither
> endorsed nor supported by Roberts Space Industries or Cloud Imperium Games. It is a community
> adaptation of CIG's open-source StarDeck telemetry plugin for **Loupedeck Live S** hardware
> (`VID 0x2EC2`, `PID 0x0006`), intended for free, non-commercial Star Citizen use only in
> accordance with [LICENSE](../../LICENSE) and [TRADEMARKS.md](../../TRADEMARKS.md).

`sc-loupedeck` is a single native Rust executable that embeds the StarDeck telemetry & gauge engine
in-process and drives a **Loupedeck Live S** directly over USB Serial—no Elgato Stream Deck app and
no Logi Options+ required.

## Download & Quick Start (Windows)

1. Download **`sc-loupedeck-v<version>-windows-x64.zip`** from the
   [latest GitHub Release](https://github.com/zoomphoto/sc-stardeck-plugin-loupedeck/releases/latest)
   and extract it anywhere on your PC.
   *(The standalone `sc-loupedeck.exe` release asset is for replacing the binary in an existing
   extracted folder; first-time installs should use the `.zip` so `com.cloudimperiumgames.stardeck.sdPlugin\`
   is alongside the `.exe`.)*
2. Enable Star Citizen telemetry in your game's `user.cfg`:
   ```ini
   server.game.telemetry.enabled = 1
   server.game.telemetry.trigger.actions.enabled = 1
   ```
3. **Quit Logi Options+ / Logi Plugin Service** (and Loupedeck software if installed)—those hold an
   exclusive lock on the USB Serial COM port.
4. Run `sc-loupedeck.exe` (auto-discovers your Loupedeck Live S and reads your Star Citizen
   telemetry passphrase automatically).
   - To test gauges without launching Star Citizen: `.\sc-loupedeck.exe --demo`
   - To customize physical buttons and dials, copy `loupedeck.example.toml` to `loupedeck.toml` and edit it.

## Hardware Mapping

| Control | Physical Location | Default Behavior |
|---|---|---|
| **5×3 LCD Touch Grid** (`480×270`, `80×80` tiles) | Center screen | Full StarDeck MK.2 5×3 pages (`Flight`, `Ship`, `On Foot`, `Social`, `Mining`, `Salvage`, `Scanning`) with live gauges, annunciators, hold-to-confirm triggers, and automatic context switching |
| **Button 0** (RGB, `0x07`) | Bottom-left | Switch to **PILOT** (`Flight`) — cyan LED when active |
| **Button 1** (RGB, `0x08`) | Top-right | Switch to **SHIP** (`Ship`) — blue LED when active |
| **Button 2** (RGB, `0x09`) | Mid-right | Switch to **SELF** (`On Foot`) — green LED when active |
| **Button 3** (RGB, `0x0a`) | Bottom-right | Cycle mode pages (**MINE** → **SALV** → **SCAN** → **SOCIAL**) — amber LED when active |
| **Dial 0** (push-encoder, `0x01`) | Top-left | Context-aware game dial: **Speed Limiter** up/down/toggle by default; **Salvage Beam Spacing** on `Salvage`; **Scan Focus / Ping** on `Scanning` |
| **Dial 1** (push-encoder, `0x02`) | Mid-left | Turn to adjust LCD brightness (`0..=10`); push to advance to next page |

All touchscreen pages, 5×3 buttons/gauges, physical RGB buttons, and rotary dials can be customized
visually in the built-in browser editor (or manually in `loupedeck-layout.json` / `loupedeck.toml`).

## Built-in Visual Layout & Button Editor

Whenever `sc-loupedeck` is running, open **http://127.0.0.1:8643/** in your browser (or launch with
`sc-loupedeck.exe --editor` to open it automatically) and click **Layout Editor**:

- **Pages**: Add new pages, rename, duplicate, reorder (`←` / `→`), or delete pages.
- **5×3 Touchscreen Grid**: Drag-and-drop tiles to rearrange or swap slots, click empty slots to add
  new buttons, copy/move buttons across pages, or delete slots.
- **All StarDeck Key Types**: Configure Trigger Actions (searchable Star Citizen actions), State
  Toggles, Gauges, Annunciators, Boost, Flight Instruments, Ship Status, Master/Operator Modes,
  Quantum Drive, Navigation, Mission, Pilot, Profile Navigation, Game Status, custom Star Citizen
  SVG icons, colors, and Windows keyboard shortcuts.
- **Physical RGB Buttons & Dials**: Click any of the 4 physical buttons or 2 rotary dials to customize
  labels, active/idle LED colors, page bindings, game actions, and per-page dial overrides.
- **Instant Live Save**: Changes save automatically to `loupedeck-layout.json` and `loupedeck.toml`
  next to the executable and hot-reload directly onto your Loupedeck Live S—no rebuild needed.
  Use **Export / Import** to back up or share layouts, or **Reset** in Settings to restore defaults.

## Testing on macOS (No Hardware Needed)

You can run the built-in browser simulator with live synthetic telemetry right on macOS:

```bash
cargo run -p sc-loupedeck -- --simulate --demo
```

Then open **http://127.0.0.1:8643/** in your browser to interact with the 5×3 touchscreen, 4 RGB
buttons, and 2 rotary dials.

## Building & Running on Windows

### 1. Prerequisites on Windows
- **Rust 1.95+** (`rustup`)
- **Visual Studio Build Tools** ("Desktop development with C++")
- **`protoc`** (Protocol Buffers compiler) on `PATH`
- Star Citizen `user.cfg` telemetry enabled:
  ```ini
  server.game.telemetry.enabled = 1
  server.game.telemetry.trigger.actions.enabled = 1
  ```

### 2. One-Command Build (Recommended)

From the repository root (PowerShell):

```powershell
.\build.ps1
```

`build.ps1` checks prerequisites (auto-downloading `protoc` into `target\tools\protoc` if it is not
on `PATH`), runs all `cargo xtask` art/manifest generation steps, compiles the release executable at
`target\release\sc-loupedeck.exe`, and stages a portable folder at `dist\sc-loupedeck\`.

Useful build flags:
- `.\build.ps1 -SkipArt` — fast rebuild of `sc-loupedeck.exe` reusing existing generated art
- `.\build.ps1 -Zip` — also creates `dist\sc-loupedeck-windows-x64.zip`

### 3. One-Command GitHub Release

From the repository root (PowerShell):

```powershell
.\release.ps1
```

`release.ps1` updates the version if needed, runs `.\build.ps1`, bundles the `.exe`, art bundle,
docs, sample `loupedeck.example.toml`, licenses, and `SHA256SUMS.txt`, commits/tags/pushes to Git,
and publishes a GitHub Release with downloadable `.zip` and `.exe` assets.

Useful release flags:
- `.\release.ps1 -LocalOnly` — build and package everything under `dist\release\v<version>\` without pushing or publishing
- `.\release.ps1 -Version 1.0.2` or `.\release.ps1 -Bump minor` — choose an explicit version or bump type
- `.\release.ps1 -InstallGh` — install and authenticate GitHub CLI (`gh`) automatically if not set up yet

### 4. Manual Build Steps (Alternative)

```powershell
cargo xtask generate ; if ($LASTEXITCODE -ne 0) { }
cargo xtask placeholder-art
cargo xtask brand-art
cargo xtask ann-art
cargo xtask asset-art
cargo xtask generate

cargo build --release -p sc-loupedeck
```

This produces a single executable at `target\release\sc-loupedeck.exe`.

### 5. Portable Folder Layout (Optional)

To move it out of the repo on Windows, place `sc-loupedeck.exe` next to the generated
`com.cloudimperiumgames.stardeck.sdPlugin` folder (and optionally your `loupedeck.toml`):

```text
sc-loupedeck/
├── sc-loupedeck.exe
├── loupedeck.toml                                 (optional)
└── com.cloudimperiumgames.stardeck.sdPlugin/      (generated by cargo xtask)
```

### 6. Running with Your Loupedeck Live S

1. **Quit Logi Options+ / Logi Plugin Service** (and Loupedeck software if installed)—those hold an
   exclusive lock on the USB Serial COM port.
2. Verify your device is detected:
   ```powershell
   .\target\release\sc-loupedeck.exe --list-ports
   ```
3. Run it (auto-discovers the Live S and reads your Star Citizen telemetry passphrase automatically):
   ```powershell
   .\target\release\sc-loupedeck.exe
   ```
   Useful flags:
   - `--editor` — launch and automatically open the visual Layout Editor in your browser (`http://127.0.0.1:8643/#edit`)
   - `--demo` — test live gauges and annunciators on your hardware before launching Star Citizen
   - `--web 127.0.0.1:8643` — customize the web preview & editor address (enabled by default; pass `--no-web` to disable)
   - `--layout <path>` — override the path to `loupedeck-layout.json`
   - `--port COM4` — pin a specific COM port if auto-discovery doesn't match
   - `--passphrase <value>` — override automatic `attributes.xml` passphrase discovery
   - `--write-config loupedeck.toml` — export a customizable config file
