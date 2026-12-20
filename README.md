# sc-loupedeck (Unofficial Loupedeck Live S Host for Star Citizen Telemetry)

> **Unofficial & Independent Notice:** This project is unofficial and independent. It is neither
> endorsed nor supported by Roberts Space Industries or Cloud Imperium Games.

This repository adds **`sc-loupedeck`**, a standalone native Windows executable that embeds the
open-source Star Citizen telemetry & gauge engine and drives a **Loupedeck Live S** directly over
USB Serial—no Elgato Stream Deck app and no Logi Options+ required.

- **Download Windows Release:** [Latest GitHub Release](https://github.com/zoomphoto/sc-stardeck-plugin-loupedeck/releases/latest)
- **Full Loupedeck Live S Guide & Hardware Mapping:** [crates/sc-loupedeck/README.md](crates/sc-loupedeck/README.md)
- **Build `.exe` on Windows:** `.\build.ps1` (stages `dist\sc-loupedeck\sc-loupedeck.exe`)
- **Build & Publish a GitHub Release:** `.\release.ps1`

---

## Upstream StarDeck Documentation

StarDeck is an Elgato Stream Deck plugin for Star Citizen. Its keys show live values from the
running game, such as speed, altitude, fuel, shields and your CrimeStat. A key press sends an action
back to the game. On a Stream Deck + or + XL, the dials and the touch strip show flight
instruments, your ship, navigation and missions.

StarDeck connects only to the game on your own PC. It uses no server and no account, and it sends
no data off your PC.

StarDeck is a native program written in Rust, and it is light on your PC. One small process drives
every Stream Deck attached to your PC at the same time, each deck with its own profile and pages. It
uses little memory and processor time, and it needs no Node.js or other runtime.

This is the source repository for the plugin. To use StarDeck, download and install it from the
Elgato Marketplace.

## Requirements

- Windows 10 or later.
- Stream Deck app 7.1 or later. The AI features need Stream Deck 8.
- A Star Citizen build that includes the telemetry service.

The telemetry service is off by default. To turn it on, add these lines to the `user.cfg` file in
your game installation folder:

```
server.game.telemetry.enabled = 1
server.game.telemetry.trigger.actions.enabled = 1
```

The second line lets key presses send actions to the game. StarDeck also needs the telemetry
passphrase. By default, StarDeck reads it from your game profile. To enter it yourself, copy it in
the game from **Options > Comms**, and paste it under **Global Plugin Settings** on any StarDeck
key.

## What the keys do

| Action | What it shows or does |
|---|---|
| Trigger Action | Sends one game action, such as landing gear or lights. |
| State Toggle | Shows whether a ship system is on or off, and switches it. |
| Gauge | Shows one telemetry value as a number, bar, ring, graph or tape. |
| Annunciator | Shows one of the ship's warning lamps. |
| Boost | Shows boost output while it spools and the reserve while it runs. |
| Flight Instrument | Shows heading, speed, altitude, radar altitude, vertical speed or atmosphere. |
| Master Mode, Operator Mode, Quantum Drive | Show the ship's modes and the quantum drive, and change them. |
| Ship Status | Shows shields, hull, fuel or quantum fuel, with low and critical warnings. |
| Pilot | Shows your CrimeStat and your name. |
| Mission | Shows the tracked contract: objectives done and time left. |
| Navigation | Shows where you are, from the planet down to the place. |
| Profile Navigation | Changes pages in a StarDeck profile. |
| Game | Shows the connection and the game state, or the frame rate. |

Stream Deck + dials: Flight Instruments, Ship, Navigation, Mission, Pilot, Master Mode and Game.
Each dial has tabs. Turn the dial to change the tab, or tap a tab on the touch strip. Push the dial
to change the tab's style.

Each key has its own settings in the Stream Deck app: label, colours, background, fonts and what
a press does. A Gauge, Annunciator or Game key can also send a game action or a keyboard shortcut.

Keys show the state of the game:

- **OFFLINE**: the game isn't running or StarDeck can't reach it. The keys are greyed.
- **STALE**: the game sent no fresh data for 5 seconds. The keys hold their last value,
  greyed.
- **Red tint**: your character is dead. The tint clears when you respawn.

The Game key's frame rate views need the game's debug statistics
(`server.game.telemetry.debug.displayinfo=1`). Without them, the views show DEBUG OFF.

## Profiles and automatic page switching

StarDeck has one profile for each Stream Deck model, named "StarDeck <model>". The models are
Stream Deck +, + XL, XL, MK.2, Mini, Neo, Mobile, Galleon and Virtual Stream Deck. Only the Stream
Deck + profile is tested on hardware.

The pages are PILOT, SHIP, WEP (ship weapons), IFCS (ship flight control), SELF, SOCIAL, MINE,
SALV and SCAN. Only the + XL and XL have WEP and IFCS. The Stream Deck + has PILOT, SELF, MINE,
SALV and SCAN.

StarDeck changes the page to match what your character is doing:

- In the pilot seat, the deck shows PILOT.
- In a crew seat, it shows SHIP. In a gunner seat, it shows WEP, or SHIP on a deck without WEP.
- On foot or in EVA, it shows SELF.
- In mining, salvage or scanning mode, it shows MINE, SALV or SCAN.

To change these pages, the switch delays or which decks switch, open **Global Plugin Settings
> Profiles**. A page that you open yourself stays open until your situation changes. You can make it
return after a time, or stay until you turn automatic switching off and on again.

When the game starts, StarDeck connects to it and can open the StarDeck profile on each deck.

## About this repository

StarDeck is written in Rust. The plugin is one native executable that serves every key and dial
on every attached deck. It draws a changed key only, so its memory and processor use stay low as
you add decks.

This repository holds everything needed to build, test and package StarDeck:

- **The plugin** (`crates/sc-streamdeck/`): the program that the Stream Deck app starts. It draws
  every key and dial, and it sends key presses to the game.
- **Game connection** (`crates/sc-telemetry-client/`, `crates/sc-telemetry-proto/`): connects to
  the game's telemetry service, checks that the listener answers the game's telemetry API (this
  does not prove the listener is the game), and streams the data.
- **Field catalog** (`crates/sc-field-catalog/`): typed access to each telemetry value, generated
  from its `fields.toml`.
- **Stream Deck protocol** (`crates/sd-protocol/`): the messages that the Stream Deck app and the
  plugin exchange.
- **Code generation** (`xtask/`): writes the manifest, the inspector tables, the deck profiles, the
  AI schemas and the key art, and builds the installable package.
- **Plugin bundle** (`com.cloudimperiumgames.stardeck.sdPlugin/`): the folder that the Stream Deck
  app loads. It holds the settings pages (`propertyinspector/`), the touch strip layouts and the
  art. Code generation writes the rest of the bundle.
- **Source tables** (repository root and `profiles/`): the actions, fields, art, presets, AI
  settings and deck profiles that code generation reads.
- **Test tools**:
  - `deckview/` (`./deckview.sh`): shows a live deck in your browser, driven by the real plugin
    with demo data. No Stream Deck is needed.
  - `crates/sc-telemetry-mock/`: a fake game server for the automated tests.
- **Art** (`tools/`): the game's UI icons that the keys draw and the StarDeck emblem. `cargo xtask`
  draws the key art from them.

## Build from source

You can build StarDeck on Windows, or on Linux (WSL included). The plugin itself is a Windows
program: on Linux, `cargo-xwin` cross-compiles it. The tests and `deckview` also run natively on
Linux.

### Install the tools

| Tool | Used for | Install |
|---|---|---|
| Rust 1.95 or later | Everything | [rustup](https://rustup.rs), then `rustup target add x86_64-pc-windows-msvc` |
| `protoc` | Compiling the telemetry protocol | Linux: `sudo apt install protobuf-compiler`. Windows: download it from the [Protocol Buffers releases](https://github.com/protocolbuffers/protobuf/releases) and add it to your `PATH`. |
| Visual Studio Build Tools (Windows only) | Linking the plugin, and compiling FreeType for the key art | The "Desktop development with C++" workload |
| A C compiler, `cargo-xwin`, Clang and LLD (Linux only) | Compiling FreeType for the key art, and cross-compiling the plugin | `sudo apt install build-essential clang lld`, then `cargo install cargo-xwin` |
| Stream Deck app | Running the plugin | [Elgato downloads](https://www.elgato.com/downloads). Not needed for the tests or `deckview`. |

### The telemetry crates

`sc-telemetry-proto`, `sc-telemetry-client`, `sc-telemetry-mock` and `sc-field-catalog` are copies
of the [Star Citizen SDK](https://github.com/cig-oss/starcitizen-sdk) crates. They include the
protocol files (`crates/sc-telemetry-proto/proto/`) and the field registry
(`crates/sc-field-catalog/fields.toml`), so the build needs no other download. To update them, copy
the four crates from the SDK release that matches your game version.

### Build the first time

A fresh clone has no `manifest.json`, no profiles and no key art. Run these commands once:

```bash
cargo xtask generate || true            # writes manifest.json, then stops on the missing art
cargo xtask placeholder-art             # draws the placeholder key art
cargo xtask brand-art                   # draws the plugin icon and the Game key
cargo xtask ann-art                     # draws the annunciator frames
cargo xtask asset-art                   # draws the action icons
cargo xtask generate                    # must pass now
cargo xtask package                     # builds the plugin and writes dist/StarDeck.streamDeckPlugin
```

To install your build, open `dist/StarDeck.streamDeckPlugin`. The Stream Deck app updates an
installed StarDeck in place.

### Build again

```bash
cargo xtask generate    # after you change a source table
cargo xtask package
```

`cargo xtask package` gives each package a higher version number, because the Stream Deck app
refuses a version that is already installed.

To build only the plugin binary:

```bash
cargo xwin build --release --target x86_64-pc-windows-msvc -p sc-streamdeck   # Linux
cargo build --release --target x86_64-pc-windows-msvc -p sc-streamdeck        # Windows
```

`cargo xtask` is an alias for `cargo run -p xtask --`, set in `.cargo/config.toml`.

### Test

```bash
cargo test --workspace
cargo fmt --check
cargo clippy --workspace --all-targets
```

The tests need no game and no Stream Deck: they run against a fake game server. Some tests
compare key pictures with golden images byte for byte. To accept changed pictures on purpose, run
the tests with `UPDATE_GOLDENS=1`.

To try the plugin without hardware, run `./deckview.sh`. It shows a live deck at
`http://127.0.0.1:8642/`, with demo data.

### Generated files

Five tables at the repository root are the source of truth: `actions.toml`, `assets.toml`,
`assistant.toml`, `presets.toml` and `profiles.toml`, with the field registry
`crates/sc-field-catalog/fields.toml`. Each deck's profile is `profiles/<deck>.toml`.

`cargo xtask generate` writes `manifest.json`, the inspector tables, the profiles, the AI schemas
and the key art into the plugin bundle. Don't edit the generated files. Change a table and run
`cargo xtask generate` again. A snapshot test checks the output.

`actions.toml` lists the game actions that the inspector offers. At run time, the plugin asks the
game for the actions it accepts (`ListTriggerableActions`) and uses that list.

### Debugging

- **Log:** the Stream Deck app ignores the plugin's console output, so StarDeck writes its log into
  the app's log: `%APPDATA%\Elgato\StreamDeck\logs\StreamDeck.log`.
- **Log level:** to log more, start the Stream Deck app with the environment variable
  `SC_STREAMDECK_LOG=debug`. From WSL, also set `WSLENV=SC_STREAMDECK_LOG`.
- **Demo mode:** to see every key move without the game, set **Global Plugin Settings > Demo
  mode** to **Fake data**.
- **No hardware:** `./deckview.sh` runs the real plugin against a deck in your browser.
- **Record telemetry:** `cargo run -p sc-streamdeck --bin capture -- --out frames.bin --seconds 30`
  records live frames from the game. The fake game server can replay the file in tests. Pass the
  passphrase with `--passphrase` or `SC_TELEMETRY_PASSPHRASE`.
- **Install refused:** if the app refuses a package with `AlreadyInstalled`, that version is
  already installed. Run `cargo xtask package` again to get a higher version number.

## Privacy, limits and support

- **Data:** StarDeck reads telemetry from the game's local service on your PC (loopback only).
  It sends a game action only when you press a key or turn a dial. A key that changes on its own
  changes only its picture, and never sends an action. Telemetry stays on your PC and your
  Stream Deck. StarDeck sends nothing to any server, keeps no history on disk, and never writes
  the passphrase to the log.
- **Settings:** the Stream Deck app stores your key and plugin settings, the passphrase
  included. Remove the plugin in the Stream Deck app to delete them.
- **Limits:** StarDeck shows only what the game sends, and only while the telemetry service is
  on. Keyboard shortcut keys work on Windows only. Profiles for decks other than the Stream
  Deck + aren't tested on hardware.
- **Support:** report problems in the [issue tracker](https://github.com/cig-oss/sc-stardeck-plugin/issues).
  Don't post your passphrase or other private details in an issue. For privacy questions, see
  the [RSI Privacy Policy](https://robertsspaceindustries.com/privacy) or contact RSI Support.
- **Security:** report vulnerabilities privately, as [SECURITY.md](SECURITY.md) describes.

## License

StarDeck is source-available under the Star Citizen Developer Terms and Licence. See
[LICENSE](LICENSE). In short:

- You can use, adapt and share StarDeck for free, non-commercial Star Citizen projects only.
- Sections 4 and 5 of the license apply if your tool connects to the game: player control of
  each action, and player data and security.
- Mark your fork or community release as unofficial and independent.

This summary isn't the license. Read [LICENSE](LICENSE) before you use StarDeck.

- The Star Citizen icons, the StarDeck brand art and the CIG font are under a separate Cloud
  Imperium Games asset license. See [tools/sc-icons/LICENSE.md](tools/sc-icons/LICENSE.md).
- Third-party fonts and Rust crates keep their own licenses. See [NOTICE](NOTICE) and
  [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
- Star Citizen and StarDeck are trademarks of Cloud Imperium Games. Forks must use a different
  name. See [TRADEMARKS.md](TRADEMARKS.md).
- To contribute, read [CONTRIBUTING.md](CONTRIBUTING.md).

## Set up keys with an AI app

On Stream Deck 8, an AI app can add and configure StarDeck keys for you. Ask in plain words, for
example "Add a gauge that shows my shield level as a ring" or "Add a red landing gear switch".

Connect the AI app to the Stream Deck MCP server,
`C:\Program Files\Elgato\StreamDeck\streamdeck-mcp.exe`. For example, in Claude Code:

```bash
claude mcp add streamdeck -- "C:\Program Files\Elgato\StreamDeck\streamdeck-mcp.exe"
```

The **Ideas** list in Elgato's Assistant shows only Elgato's own recipes, so StarDeck isn't in that
list.

The AI app can set what each key shows and its common looks: label, colour, background,
see-through and death tint. It can't change plugin-wide settings, such as the passphrase.
