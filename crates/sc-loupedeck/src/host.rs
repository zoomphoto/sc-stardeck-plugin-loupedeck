//! In-process StarDeck host runtime driving the Loupedeck Live S and optional web simulator.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures_util::{SinkExt, StreamExt};
use sc_streamdeck::deck::{spawn_writer, DeckHandle, Plugin};
use sc_streamdeck::log::Logger;
use sc_streamdeck::outbound;
use sd_protocol::PluginArgs;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::config::{ButtonAction, Config, DialMode};
use crate::driver::{
    DialId, Haptic, HardwareCommand, HardwareEvent, KeyPos, LiveSHandle, PhysicalButton, Rgb,
    GRID_COLS, GRID_ROWS, MAX_BRIGHTNESS,
};
use crate::image::{RenderedTile, TileRenderer};
use crate::layout::{self, UserLayout, HOTKEY_UUID};
use crate::profile::{self, Action, Profile};
use crate::sim::{SimCommand, SimHub};

const DEVICE_ID: &str = "loupedeck-live-s";
const DEVICE_TYPE_MK2: u32 = 0;
const ENCODER_UUID: &str = "com.cloudimperiumgames.stardeck.encoder-instruments";
const TRIGGER_UUID: &str = "com.cloudimperiumgames.stardeck.trigger";
const FLUSH_INTERVAL: Duration = Duration::from_millis(25);
const FLASH_DURATION: Duration = Duration::from_millis(300);

pub struct HostOptions {
    pub bundle_dir: PathBuf,
    pub config: Config,
    pub config_path: PathBuf,
    pub layout_path: PathBuf,
    pub simulate_only: bool,
    pub web_addr: Option<SocketAddr>,
}

struct KeySlot {
    context: String,
    pos: KeyPos,
    action: Action,
    state: u32,
    images: HashMap<u32, String>,
    tile: Option<RenderedTile>,
}

struct VirtualControl {
    context: String,
    uuid: String,
    controller: &'static str,
    column: u32,
    row: u32,
    settings: Value,
}

pub async fn run(opts: HostOptions) -> Result<()> {
    // Ensure `sc-streamdeck` resolves art and schemas from the selected bundle directory.
    std::env::set_var("SC_STREAMDECK_PLUGIN_DIR", &opts.bundle_dir);

    let manifest_path = opts.bundle_dir.join("manifest.json");
    let manifest_text = std::fs::read_to_string(&manifest_path).with_context(|| {
        format!(
            "cannot read {}; run `cargo xtask generate` first",
            manifest_path.display()
        )
    })?;
    let manifest: Value = serde_json::from_str(&manifest_text)?;
    let mut profile = profile::load_mk2(&opts.bundle_dir)?;
    anyhow::ensure!(
        !profile.pages.is_empty(),
        "StarDeck MK2 profile contains no pages"
    );

    if opts.layout_path.is_file() {
        match UserLayout::load(&opts.layout_path) {
            Ok(custom) => {
                if let Err(err) = custom.apply_to_profile(&mut profile) {
                    tracing::warn!(
                        "ignoring invalid custom layout {}: {err}",
                        opts.layout_path.display()
                    );
                } else {
                    tracing::info!(
                        "loaded custom layout from {} ({} pages)",
                        opts.layout_path.display(),
                        profile.pages.len()
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    "could not load custom layout {}: {err}",
                    opts.layout_path.display()
                );
            }
        }
    }

    let initial_page = profile
        .find_page_by_name("Flight")
        .map(str::to_owned)
        .unwrap_or_else(|| profile.pages[0].clone());

    let (sim_input_tx, mut sim_input_rx) = mpsc::unbounded_channel::<SimCommand>();
    let sim_hub = if let Some(addr) = opts.web_addr {
        let catalog = layout::load_bundle_catalog(&opts.bundle_dir, &manifest);
        let current_layout = UserLayout::from_profile(&profile);
        let hub = SimHub::new(
            opts.bundle_dir.clone(),
            opts.config_path.clone(),
            opts.layout_path.clone(),
            catalog,
            current_layout,
            opts.config.clone(),
            initial_page.clone(),
            sim_input_tx,
        );
        hub.clone().spawn_server(addr);
        Some(hub)
    } else {
        None
    };

    let (hw_event_tx, mut hw_event_rx) = mpsc::unbounded_channel::<HardwareEvent>();
    let hw_handle = if opts.simulate_only {
        tracing::info!("running in simulator-only mode (USB serial disabled)");
        None
    } else {
        Some(LiveSHandle::spawn(
            opts.config.serial_port.clone(),
            hw_event_tx,
        ))
    };

    // Start local loopback WebSocket server and connect `sc-streamdeck` in-process.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let ws_port = listener.local_addr()?.port();
    let plugin_uuid = manifest["UUID"]
        .as_str()
        .unwrap_or(sc_streamdeck::PLUGIN_UUID)
        .to_owned();
    let reg_info = json!({
        "application": {
            "platform": if cfg!(windows) { "windows" } else { "mac" },
            "version": "7.1.0",
            "language": "en"
        },
        "plugin": {
            "uuid": plugin_uuid,
            "version": manifest["Version"].as_str().unwrap_or("1.0.1"),
        },
        "devicePixelRatio": 2,
        "colors": {},
        "devices": [{
            "id": DEVICE_ID,
            "name": "Loupedeck Live S",
            "size": { "columns": GRID_COLS, "rows": GRID_ROWS },
            "type": DEVICE_TYPE_MK2,
        }],
    });
    let plugin_args = PluginArgs {
        port: ws_port,
        plugin_uuid: plugin_uuid.clone(),
        register_event: "registerPlugin".to_owned(),
        info: reg_info.to_string(),
    };
    let plugin_bundle_dir = opts.bundle_dir.clone();

    let plugin_task = tokio::spawn(async move {
        let (sink, events) = sd_protocol::connect(&plugin_args).await?;
        let (out, queue) = mpsc::unbounded_channel();
        let (render_tx, render_rx) = mpsc::channel(outbound::RENDER_QUEUE_DEPTH);
        let writer = spawn_writer(sink, queue, render_rx);
        let logger = Arc::new(Logger::new(out.clone()));
        let deck = DeckHandle::new(out, Arc::clone(&logger));

        let plugin = Plugin::new(plugin_args, deck).with_plugin_dir(plugin_bundle_dir);
        let coalescer = outbound::spawn(plugin.outbox(), render_tx, Arc::clone(&logger));
        plugin.request_global_settings();
        let result = plugin.run(events).await;

        coalescer.abort();
        writer.abort();
        result
    });

    let (tcp, _) = listener.accept().await?;
    let ws = tokio_tungstenite::accept_async(tcp).await?;
    let (mut ws_sink, mut ws_stream) = ws.split();
    let (to_plugin_tx, mut to_plugin_rx) = mpsc::unbounded_channel::<String>();

    let ws_writer = tokio::spawn(async move {
        while let Some(text) = to_plugin_rx.recv().await {
            if ws_sink.send(WsMessage::Text(text)).await.is_err() {
                break;
            }
        }
    });

    let mut host = HostState::new(
        opts.bundle_dir,
        opts.config_path,
        opts.layout_path,
        manifest,
        profile,
        initial_page,
        opts.config,
        to_plugin_tx,
        hw_handle,
        sim_hub,
    );

    let mut flush_tick = tokio::time::interval(FLUSH_INTERVAL);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("shutting down (Ctrl-C)");
                break;
            }
            msg = ws_stream.next() => {
                match msg {
                    Some(Ok(WsMessage::Text(text))) => host.on_plugin_message(&text),
                    Some(Ok(WsMessage::Close(_))) | None => {
                        tracing::info!("in-process StarDeck plugin closed its socket");
                        break;
                    }
                    Some(Err(err)) => {
                        tracing::warn!("plugin socket error: {err}");
                        break;
                    }
                    _ => {}
                }
            }
            Some(ev) = hw_event_rx.recv() => {
                host.on_hardware_event(ev);
            }
            Some(cmd) = sim_input_rx.recv() => {
                host.on_sim_command(cmd);
            }
            _ = flush_tick.tick() => {
                host.on_flush_tick();
            }
        }
    }

    host.shutdown();
    ws_writer.abort();
    plugin_task.abort();
    Ok(())
}

struct HostState {
    bundle_dir: PathBuf,
    config_path: PathBuf,
    layout_path: PathBuf,
    manifest: Value,
    profile: Profile,
    config: Config,
    renderer: TileRenderer,
    to_plugin: mpsc::UnboundedSender<String>,
    hw: Option<LiveSHandle>,
    sim: Option<SimHub>,
    hw_port: Option<String>,
    brightness: u8,
    current_page: String,
    next_context: u64,
    slots: HashMap<KeyPos, KeySlot>,
    context_to_pos: HashMap<String, KeyPos>,
    dial_controls: [Option<VirtualControl>; 2],
    button_controls: [Option<VirtualControl>; 4],
    active_touches: HashMap<u8, KeyPos>,
    dirty_tiles: HashSet<KeyPos>,
    flash_until: HashMap<KeyPos, Instant>,
}

impl HostState {
    #[allow(clippy::too_many_arguments)]
    fn new(
        bundle_dir: PathBuf,
        config_path: PathBuf,
        layout_path: PathBuf,
        manifest: Value,
        profile: Profile,
        initial_page: String,
        config: Config,
        to_plugin: mpsc::UnboundedSender<String>,
        hw: Option<LiveSHandle>,
        sim: Option<SimHub>,
    ) -> Self {
        let brightness = config.brightness.min(MAX_BRIGHTNESS);
        Self {
            renderer: TileRenderer::new(bundle_dir.clone()),
            bundle_dir,
            config_path,
            layout_path,
            manifest,
            profile,
            config,
            to_plugin,
            hw,
            sim,
            hw_port: None,
            brightness,
            current_page: initial_page,
            next_context: 0,
            slots: HashMap::new(),
            context_to_pos: HashMap::new(),
            dial_controls: [None, None],
            button_controls: [None, None, None, None],
            active_touches: HashMap::new(),
            dirty_tiles: HashSet::new(),
            flash_until: HashMap::new(),
        }
    }

    fn on_sim_command(&mut self, cmd: SimCommand) {
        match cmd {
            SimCommand::Hardware(ev) => self.on_hardware_event(ev),
            SimCommand::SelectPage(name) => self.switch_to_page_by_name(&name),
            SimCommand::SelectPageById(id) => {
                if self.profile.page_map.contains_key(&id) && id != self.current_page {
                    let name = self.profile.page_name(&id).to_owned();
                    self.push_log(format!("page -> `{name}`"));
                    self.activate_page(&id);
                }
            }
            SimCommand::ApplyLayout {
                layout,
                select_page_id,
                reply,
            } => {
                let res = self.apply_user_layout(layout, select_page_id);
                let _ = reply.send(res);
            }
            SimCommand::ResetLayout { reply } => {
                let res = self.reset_user_layout();
                let _ = reply.send(res);
            }
            SimCommand::UpdateConfig { config, reply } => {
                let res = self.apply_user_config(config);
                let _ = reply.send(res);
            }
            SimCommand::ResetConfig { reply } => {
                let default_cfg = Config::default();
                let res = self
                    .apply_user_config(default_cfg.clone())
                    .map(|()| default_cfg);
                let _ = reply.send(res);
            }
        }
    }

    fn apply_user_layout(
        &mut self,
        layout: UserLayout,
        select_page_id: Option<String>,
    ) -> Result<String, String> {
        layout
            .apply_to_profile(&mut self.profile)
            .map_err(|e| e.to_string())?;
        layout
            .save(&self.layout_path)
            .map_err(|e| format!("failed to save {}: {e}", self.layout_path.display()))?;

        let target_page = select_page_id
            .filter(|id| self.profile.page_map.contains_key(id))
            .or_else(|| {
                self.profile
                    .page_map
                    .contains_key(&self.current_page)
                    .then(|| self.current_page.clone())
            })
            .unwrap_or_else(|| self.profile.pages[0].clone());

        self.activate_page(&target_page);
        if let Some(sim) = &self.sim {
            sim.set_layout(layout, &target_page);
        }
        self.push_log(format!(
            "saved layout ({} pages) to {}",
            self.profile.pages.len(),
            self.layout_path.display()
        ));
        Ok(target_page)
    }

    fn reset_user_layout(&mut self) -> Result<(UserLayout, String), String> {
        let fresh = profile::load_mk2(&self.bundle_dir).map_err(|e| e.to_string())?;
        if self.layout_path.is_file() {
            let _ = std::fs::remove_file(&self.layout_path);
        }
        self.profile = fresh;
        let target_page = self
            .profile
            .find_page_by_name("Flight")
            .map(str::to_owned)
            .unwrap_or_else(|| self.profile.pages[0].clone());
        let layout = UserLayout::from_profile(&self.profile);
        self.activate_page(&target_page);
        if let Some(sim) = &self.sim {
            sim.set_layout(layout.clone(), &target_page);
        }
        self.push_log("reset layout to StarDeck MK2 defaults".to_owned());
        Ok((layout, target_page))
    }

    fn apply_user_config(&mut self, mut config: Config) -> Result<(), String> {
        config.brightness = config.brightness.min(MAX_BRIGHTNESS);
        config
            .save(&self.config_path)
            .map_err(|e| format!("failed to save {}: {e}", self.config_path.display()))?;

        self.brightness = config.brightness;
        self.config = config.clone();

        if let Some(hw) = &self.hw {
            hw.send(HardwareCommand::SetBrightness(self.brightness));
        }

        // Push updated global settings (demo mode, auto-switch, passphrase) to the embedded plugin.
        let settings = self.config.to_plugin_global_settings(DEVICE_ID);
        self.send_plugin(&json!({
            "event": "didReceiveGlobalSettings",
            "payload": { "settings": settings },
        }));

        // Re-activate current page so updated dial & button bindings and LEDs take effect live.
        let page = self.current_page.clone();
        self.activate_page(&page);

        if let Some(sim) = &self.sim {
            sim.set_config(config);
        }
        self.push_log(format!("saved config to {}", self.config_path.display()));
        Ok(())
    }

    fn shutdown(&mut self) {
        if let Some(hw) = &self.hw {
            for button in PhysicalButton::ALL {
                hw.send(HardwareCommand::SetButtonColor {
                    button,
                    color: Rgb::BLACK,
                });
            }
            hw.send(HardwareCommand::ClearScreen);
            hw.shutdown();
        }
    }

    fn alloc_context(&mut self) -> String {
        self.next_context += 1;
        format!("{:032X}", self.next_context)
    }

    fn send_plugin(&self, msg: &Value) {
        let _ = self.to_plugin.send(msg.to_string());
    }

    fn manifest_action(&self, uuid: &str) -> Option<&Value> {
        self.manifest["Actions"]
            .as_array()?
            .iter()
            .find(|a| a["UUID"].as_str() == Some(uuid))
    }

    fn is_plugin_action(&self, uuid: &str) -> bool {
        self.manifest_action(uuid).is_some()
    }

    fn on_plugin_message(&mut self, raw: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let event = msg["event"].as_str().unwrap_or_default();
        let context = msg["context"].as_str().unwrap_or_default();
        let payload = &msg["payload"];

        match event {
            "registerPlugin" => {
                self.push_log("StarDeck core registered (5×3 MK.2 profile)".to_owned());
                self.send_plugin(&json!({
                    "event": "deviceDidConnect",
                    "device": DEVICE_ID,
                    "deviceInfo": {
                        "name": "Loupedeck Live S",
                        "size": { "columns": GRID_COLS, "rows": GRID_ROWS },
                        "type": DEVICE_TYPE_MK2,
                    }
                }));
                let page = self.current_page.clone();
                self.activate_page(&page);
            }
            "getGlobalSettings" => {
                let settings = self.config.to_plugin_global_settings(DEVICE_ID);
                self.send_plugin(&json!({
                    "event": "didReceiveGlobalSettings",
                    "payload": { "settings": settings },
                }));
            }
            "setImage" => {
                let Some(&pos) = self.context_to_pos.get(context) else {
                    return;
                };
                let image_str = payload["image"].as_str().unwrap_or("");
                let state = payload["state"].as_u64();
                let current_state = if let Some(slot) = self.slots.get_mut(&pos) {
                    let target_state = state.map_or(slot.state, |s| s as u32);
                    if image_str.is_empty() {
                        slot.images.remove(&target_state);
                    } else {
                        slot.images.insert(target_state, image_str.to_owned());
                    }
                    slot.state
                } else {
                    return;
                };
                if state.is_none() || state == Some(u64::from(current_state)) {
                    self.refresh_slot_tile(pos);
                }
            }
            "setState" => {
                let Some(&pos) = self.context_to_pos.get(context) else {
                    return;
                };
                if let Some(slot) = self.slots.get_mut(&pos) {
                    slot.state = payload["state"].as_u64().unwrap_or(0) as u32;
                }
                self.refresh_slot_tile(pos);
            }
            "showOk" => {
                if let Some(&pos) = self.context_to_pos.get(context) {
                    self.flash_tile(pos, Rgb::new(40, 220, 120));
                }
                self.vibrate(Haptic::SharpClick);
            }
            "showAlert" => {
                if let Some(&pos) = self.context_to_pos.get(context) {
                    self.flash_tile(pos, Rgb::new(240, 80, 40));
                }
                self.vibrate(Haptic::Buzz);
            }
            "switchToProfile" => {
                let page_idx = payload["page"].as_u64().unwrap_or(0) as usize;
                if let Some(target_id) = self.profile.pages.get(page_idx).cloned() {
                    if target_id != self.current_page {
                        let name = self.profile.page_name(&target_id).to_owned();
                        self.push_log(format!("auto-switch -> page `{name}`"));
                        self.activate_page(&target_id);
                    }
                }
            }
            "logMessage" => {
                let line = payload["message"].as_str().unwrap_or_default();
                tracing::info!(target: "stardeck", "{line}");
                self.push_log(line.to_owned());
            }
            _ => {}
        }
    }

    fn activate_page(&mut self, page_id: &str) {
        // Disappear old grid keys
        let old_slots: Vec<KeySlot> = self.slots.drain().map(|(_, s)| s).collect();
        self.context_to_pos.clear();
        self.active_touches.clear();
        self.flash_until.clear();
        for slot in &old_slots {
            if self.is_plugin_action(&slot.action.uuid) {
                self.send_plugin(&action_event("willDisappear", slot, json!({})));
            }
        }

        // Disappear old virtual dials and physical game-action buttons
        let mut old_virtuals = Vec::new();
        for ctrl in self
            .dial_controls
            .iter_mut()
            .chain(self.button_controls.iter_mut())
        {
            if let Some(old) = ctrl.take() {
                old_virtuals.push(old);
            }
        }
        for old in &old_virtuals {
            self.send_plugin(&virtual_event("willDisappear", old, json!({})));
        }

        self.current_page = page_id.to_owned();
        let page_name = self.profile.page_name(&self.current_page).to_owned();

        // Populate 5×3 grid actions
        let actions = self
            .profile
            .page_map
            .get(&self.current_page)
            .map(|p| p.actions.clone())
            .unwrap_or_default();

        for action in actions {
            if action.controller != "Keypad" {
                continue;
            }
            let (Ok(col), Ok(row)) = (u8::try_from(action.column), u8::try_from(action.row)) else {
                continue;
            };
            let Some(pos) = KeyPos::new(col, row) else {
                continue;
            };
            let context = self.alloc_context();
            self.context_to_pos.insert(context.clone(), pos);
            let slot = KeySlot {
                context,
                pos,
                action,
                state: 0,
                images: HashMap::new(),
                tile: None,
            };
            self.slots.insert(pos, slot);
        }

        // Paint static fallback (or black for empty slots) immediately & notify plugin
        for row in 0..GRID_ROWS {
            for col in 0..GRID_COLS {
                let pos = KeyPos::new(col, row).unwrap();
                if self.slots.contains_key(&pos) {
                    self.refresh_slot_tile(pos);
                    if let Some(slot) = self.slots.get(&pos) {
                        if self.is_plugin_action(&slot.action.uuid) {
                            self.send_plugin(&action_event("willAppear", slot, json!({})));
                        }
                    }
                } else {
                    self.push_blank_tile(pos);
                }
            }
        }

        // Register virtual encoder contexts for dials configured with Star Citizen actions
        for dial in [DialId::Top, DialId::Bottom] {
            let mode = self.config.dials.get(dial).for_page(&page_name).clone();
            if let DialMode::GameActions { cw, ccw, press } = mode {
                let mut settings = serde_json::Map::new();
                settings.insert("turn_kind".to_owned(), json!("game"));
                settings.insert("turn_right_action".to_owned(), json!(cw));
                settings.insert("turn_left_action".to_owned(), json!(ccw));
                if let Some(p) = press.filter(|s| !s.is_empty()) {
                    settings.insert("press_kind".to_owned(), json!("game"));
                    settings.insert("press_action".to_owned(), json!(p));
                }
                let ctrl = VirtualControl {
                    context: self.alloc_context(),
                    uuid: ENCODER_UUID.to_owned(),
                    controller: "Encoder",
                    column: dial.index() as u32,
                    row: 0,
                    settings: Value::Object(settings),
                };
                self.send_plugin(&virtual_event("willAppear", &ctrl, json!({})));
                self.dial_controls[dial.index()] = Some(ctrl);
            }
        }

        // Register virtual trigger contexts for physical buttons bound to direct game actions
        for button in PhysicalButton::ALL {
            let game_action = match &self.config.buttons.get(button).action {
                ButtonAction::GameAction { game_action } => Some(game_action.clone()),
                _ => None,
            };
            if let Some(game_action) = game_action {
                let ctrl = VirtualControl {
                    context: self.alloc_context(),
                    uuid: TRIGGER_UUID.to_owned(),
                    controller: "Keypad",
                    column: 10 + button.index() as u32,
                    row: 0,
                    settings: json!({ "action_name": game_action }),
                };
                self.send_plugin(&virtual_event("willAppear", &ctrl, json!({})));
                self.button_controls[button.index()] = Some(ctrl);
            }
        }

        self.sync_button_leds();
        self.sync_status();
    }

    fn refresh_slot_tile(&mut self, pos: KeyPos) {
        let tile = self.resolve_slot_tile(pos);
        if let Some(slot) = self.slots.get_mut(&pos) {
            slot.tile = Some(tile.clone());
        }
        if let Some(sim) = &self.sim {
            sim.set_tile(pos, &tile.png_data_url);
        }
        self.dirty_tiles.insert(pos);
    }

    fn push_blank_tile(&mut self, pos: KeyPos) {
        let black = self.renderer.black();
        if let Some(sim) = &self.sim {
            sim.set_tile(pos, &black.png_data_url);
        }
        self.dirty_tiles.insert(pos);
    }

    fn resolve_slot_tile(&mut self, pos: KeyPos) -> RenderedTile {
        let Some(slot) = self.slots.get(&pos) else {
            return self.renderer.black();
        };

        // 0. Native Loupedeck Keyboard Shortcut tile (rendered locally; works offline too)
        if slot.action.uuid == HOTKEY_UUID {
            let s = &slot.action.settings;
            let keys = s["keys"].as_str().unwrap_or("");
            let label = s["label"]
                .as_str()
                .or_else(|| s["label_text"].as_str())
                .unwrap_or("");
            let icon = s["icon"].as_str();
            let color = s["color"].as_str().unwrap_or("#38bdf8");
            let bg = s["bg_color"].as_str().unwrap_or("#0b1220");
            let show_keys = s["show_keys"].as_bool().unwrap_or(true);
            return self
                .renderer
                .render_hotkey_tile(label, keys, icon, color, bg, show_keys);
        }

        let state = slot.state;

        // 1. Dynamic image sent via `setImage`
        if let Some(src) = slot.images.get(&state).cloned() {
            if let Some(tile) = self.renderer.render_source(&src) {
                return tile;
            }
        }

        // 2. Profile state image embedded in `.streamDeckProfile`
        if let Some(rel) = slot
            .action
            .states
            .get(state as usize)
            .and_then(|s| s["Image"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        {
            if let Some(bytes) = self.profile.state_image_bytes(&self.current_page, &rel) {
                if let Some(tile) = self.renderer.render_png_bytes(bytes, None) {
                    return tile;
                }
            }
        }

        // 3. Manifest action default state image
        if let Some(rel) = self
            .manifest_action(&slot.action.uuid)
            .and_then(|m| m["States"].get(state as usize))
            .and_then(|s| s["Image"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        {
            if let Some(tile) = self.renderer.render_source(&rel) {
                return tile;
            }
        }

        self.renderer.black()
    }

    fn flash_tile(&mut self, pos: KeyPos, color: Rgb) {
        let base_png = self
            .slots
            .get(&pos)
            .and_then(|s| s.tile.as_ref())
            .map(|t| t.png_data_url.clone());
        let Some(base_png) = base_png else {
            return;
        };
        if let Some(flashed) = self.renderer.with_border(&base_png, color) {
            if let Some(sim) = &self.sim {
                sim.set_tile(pos, &flashed.png_data_url);
            }
            if let Some(hw) = &self.hw {
                hw.send(HardwareCommand::DrawTile {
                    key: pos,
                    rgb565: flashed.rgb565,
                    refresh: true,
                });
            }
            self.flash_until.insert(pos, Instant::now() + FLASH_DURATION);
        }
    }

    fn on_hardware_event(&mut self, event: HardwareEvent) {
        match event {
            HardwareEvent::Connected { port } => {
                self.push_log(format!("Loupedeck Live S connected on {port}"));
                self.hw_port = Some(port);
                if let Some(hw) = &self.hw {
                    hw.send(HardwareCommand::ClearScreen);
                    hw.send(HardwareCommand::SetBrightness(self.brightness));
                }
                self.sync_button_leds();
                self.sync_status();
                for row in 0..GRID_ROWS {
                    for col in 0..GRID_COLS {
                        self.dirty_tiles.insert(KeyPos::new(col, row).unwrap());
                    }
                }
            }
            HardwareEvent::Disconnected { reason } => {
                self.push_log(format!("Loupedeck Live S disconnected: {reason}"));
                self.hw_port = None;
                self.sync_status();
            }
            HardwareEvent::TouchDown { touch_id, key, .. } => {
                let Some(pos) = key else { return };
                self.active_touches.insert(touch_id, pos);
                self.vibrate(Haptic::Short);
                if let Some(slot) = self.slots.get(&pos) {
                    if slot.action.uuid == HOTKEY_UUID {
                        let keys = slot.action.settings["keys"]
                            .as_str()
                            .unwrap_or("")
                            .to_owned();
                        self.trigger_hotkey(&keys, Some(pos));
                    } else if self.is_plugin_action(&slot.action.uuid) {
                        self.send_plugin(&action_event("keyDown", slot, json!({})));
                    }
                }
            }
            HardwareEvent::TouchMove { .. } => {}
            HardwareEvent::TouchUp { touch_id, key, .. } => {
                let pos = self.active_touches.remove(&touch_id).or(key);
                let Some(pos) = pos else { return };
                if let Some(slot) = self.slots.get(&pos) {
                    if self.is_plugin_action(&slot.action.uuid) {
                        self.send_plugin(&action_event("keyUp", slot, json!({})));
                    }
                }
            }
            HardwareEvent::Button { button, pressed } => {
                if pressed {
                    self.vibrate(Haptic::SharpClick);
                }
                let action = self.config.buttons.get(button).action.clone();
                match action {
                    ButtonAction::Page { name } => {
                        if pressed {
                            self.switch_to_page_by_name(&name);
                        }
                    }
                    ButtonAction::CyclePages { pages } => {
                        if pressed && !pages.is_empty() {
                            let cur = self.profile.page_name(&self.current_page);
                            let next_idx = pages
                                .iter()
                                .position(|p| p.eq_ignore_ascii_case(cur))
                                .map_or(0, |i| (i + 1) % pages.len());
                            self.switch_to_page_by_name(&pages[next_idx]);
                        }
                    }
                    ButtonAction::GameAction { .. } => {
                        if let Some(ctrl) = &self.button_controls[button.index()] {
                            let ev = if pressed { "keyDown" } else { "keyUp" };
                            self.send_plugin(&virtual_event(ev, ctrl, json!({})));
                        }
                    }
                    ButtonAction::Hotkey { keys } => {
                        if pressed {
                            self.trigger_hotkey(&keys, None);
                        }
                    }
                }
            }
            HardwareEvent::DialRotate { dial, delta } => {
                if delta == 0 {
                    return;
                }
                let page_name = self.profile.page_name(&self.current_page).to_owned();
                let mode = self.config.dials.get(dial).for_page(&page_name).clone();
                match mode {
                    DialMode::GameActions { .. } => {
                        if let Some(ctrl) = &self.dial_controls[dial.index()] {
                            self.send_plugin(&virtual_event(
                                "dialRotate",
                                ctrl,
                                json!({ "ticks": i64::from(delta), "pressed": false }),
                            ));
                        }
                    }
                    DialMode::Brightness => {
                        let next = i16::from(self.brightness) + i16::from(delta.signum());
                        self.brightness = next.clamp(0, i16::from(MAX_BRIGHTNESS)) as u8;
                        if let Some(hw) = &self.hw {
                            hw.send(HardwareCommand::SetBrightness(self.brightness));
                        }
                        self.sync_status();
                    }
                    DialMode::PageCycle => {
                        self.step_page(delta.signum() as isize);
                    }
                }
            }
            HardwareEvent::DialPress { dial, pressed } => {
                if pressed {
                    self.vibrate(Haptic::Short);
                }
                let page_name = self.profile.page_name(&self.current_page).to_owned();
                let mode = self.config.dials.get(dial).for_page(&page_name).clone();
                match mode {
                    DialMode::GameActions { .. } => {
                        if let Some(ctrl) = &self.dial_controls[dial.index()] {
                            let ev = if pressed { "dialDown" } else { "dialUp" };
                            self.send_plugin(&virtual_event(ev, ctrl, json!({})));
                        }
                    }
                    DialMode::Brightness => {
                        if pressed {
                            self.step_page(1);
                        }
                    }
                    DialMode::PageCycle => {
                        if pressed {
                            self.switch_to_page_by_name("Flight");
                        }
                    }
                }
            }
        }
    }

    fn switch_to_page_by_name(&mut self, name: &str) {
        if let Some(id) = self.profile.find_page_by_name(name).map(str::to_owned) {
            if id != self.current_page {
                self.push_log(format!("page -> `{name}`"));
                self.activate_page(&id);
            }
        }
    }

    fn step_page(&mut self, delta: isize) {
        let len = self.profile.pages.len() as isize;
        if len == 0 {
            return;
        }
        let cur = self.profile.page_index(&self.current_page).unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        let id = self.profile.pages[next].clone();
        let name = self.profile.page_name(&id).to_owned();
        self.push_log(format!("page -> `{name}`"));
        self.activate_page(&id);
    }

    fn sync_button_leds(&self) {
        let page_name = self.profile.page_name(&self.current_page);
        for button in PhysicalButton::ALL {
            let binding = self.config.buttons.get(button);
            let is_active = match &binding.action {
                ButtonAction::Page { name } => name.eq_ignore_ascii_case(page_name),
                ButtonAction::CyclePages { pages } => {
                    pages.iter().any(|p| p.eq_ignore_ascii_case(page_name))
                }
                ButtonAction::GameAction { .. } | ButtonAction::Hotkey { .. } => false,
            };
            let color = if is_active {
                binding.active_rgb()
            } else {
                binding.idle_rgb()
            };
            if let Some(hw) = &self.hw {
                hw.send(HardwareCommand::SetButtonColor { button, color });
            }
            if let Some(sim) = &self.sim {
                sim.set_button_color(button, color);
            }
        }
    }

    fn sync_status(&self) {
        if let Some(sim) = &self.sim {
            let page_name = self.profile.page_name(&self.current_page);
            sim.set_status(
                page_name,
                &self.current_page,
                self.hw_port.as_deref(),
                self.brightness,
            );
        }
    }

    fn vibrate(&self, haptic: Haptic) {
        if self.config.haptics {
            if let Some(hw) = &self.hw {
                hw.send(HardwareCommand::Vibrate(haptic));
            }
        }
    }

    fn on_flush_tick(&mut self) {
        let now = Instant::now();
        let expired: Vec<KeyPos> = self
            .flash_until
            .iter()
            .filter_map(|(&pos, &until)| (now >= until).then_some(pos))
            .collect();
        for pos in expired {
            self.flash_until.remove(&pos);
            if let Some(tile) = self.slots.get(&pos).and_then(|s| s.tile.clone()) {
                if let Some(sim) = &self.sim {
                    sim.set_tile(pos, &tile.png_data_url);
                }
            }
            self.dirty_tiles.insert(pos);
        }

        if self.dirty_tiles.is_empty() {
            return;
        }
        let dirty: Vec<KeyPos> = self.dirty_tiles.drain().collect();
        let Some(hw) = &self.hw else {
            return;
        };

        let mut drew_any = false;
        for pos in dirty {
            let rgb565 = self
                .slots
                .get(&pos)
                .and_then(|s| s.tile.as_ref())
                .map_or_else(|| self.renderer.black().rgb565, |t| Arc::clone(&t.rgb565));
            hw.send(HardwareCommand::DrawTile {
                key: pos,
                rgb565,
                refresh: false,
            });
            drew_any = true;
        }
        if drew_any {
            hw.send(HardwareCommand::Refresh);
        }
    }

    fn trigger_hotkey(&mut self, keys: &str, pos: Option<KeyPos>) {
        let normalized = normalize_hotkey(keys);
        if normalized.is_empty() {
            if let Some(p) = pos {
                self.flash_tile(p, Rgb::new(240, 80, 40));
            }
            self.push_log("hotkey error: no shortcut configured".to_owned());
            return;
        }
        match sc_streamdeck::press::Shortcut::parse(&normalized) {
            Ok(shortcut) => {
                if let Some(p) = pos {
                    self.flash_tile(p, Rgb::new(40, 220, 120));
                }
                self.vibrate(Haptic::SharpClick);
                self.push_log(format!("hotkey -> `{normalized}`"));
                let label = normalized;
                let sim = self.sim.clone();
                tokio::task::spawn_blocking(move || {
                    if let Err(err) = sc_streamdeck::press::send(&shortcut) {
                        tracing::warn!("hotkey `{label}` failed: {err}");
                        if let Some(sim) = sim {
                            sim.push_log(format!("hotkey `{label}` failed: {err}"));
                        }
                    }
                });
            }
            Err(err) => {
                if let Some(p) = pos {
                    self.flash_tile(p, Rgb::new(240, 80, 40));
                }
                self.vibrate(Haptic::Buzz);
                self.push_log(format!("invalid hotkey `{normalized}`: {err}"));
            }
        }
    }

    fn push_log(&self, line: String) {
        if let Some(sim) = &self.sim {
            sim.push_log(line);
        }
    }
}

fn action_event(event: &str, slot: &KeySlot, extra: Value) -> Value {
    let mut payload = json!({
        "settings": slot.action.settings,
        "coordinates": { "column": slot.pos.col, "row": slot.pos.row },
        "controller": slot.action.controller,
        "state": slot.state,
        "isInMultiAction": false,
    });
    if let (Some(map), Some(extra)) = (payload.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            map.insert(k.clone(), v.clone());
        }
    }
    json!({
        "event": event,
        "action": slot.action.uuid,
        "context": slot.context,
        "device": DEVICE_ID,
        "payload": payload,
    })
}

fn normalize_hotkey(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('+') {
        return trimmed.to_owned();
    }
    // Allow friendly modifier-dash notation like "Alt-4" or "Ctrl-Shift-F5" while keeping "-" intact.
    let parts: Vec<&str> = trimmed.split('-').map(str::trim).filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2
        && parts[..parts.len() - 1].iter().all(|m| {
            matches!(
                m.to_ascii_lowercase().as_str(),
                "ctrl" | "control" | "rctrl" | "shift" | "alt" | "ralt"
            )
        })
    {
        return parts.join("+");
    }
    trimmed.to_owned()
}

fn virtual_event(event: &str, ctrl: &VirtualControl, extra: Value) -> Value {
    let mut payload = json!({
        "settings": ctrl.settings,
        "coordinates": { "column": ctrl.column, "row": ctrl.row },
        "controller": ctrl.controller,
        "state": 0,
        "isInMultiAction": false,
    });
    if let (Some(map), Some(extra)) = (payload.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            map.insert(k.clone(), v.clone());
        }
    }
    json!({
        "event": event,
        "action": ctrl.uuid,
        "context": ctrl.context,
        "device": DEVICE_ID,
        "payload": payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_dash_notation_hotkeys() {
        assert_eq!(normalize_hotkey("Alt-4"), "Alt+4");
        assert_eq!(normalize_hotkey("ctrl-shift-f5"), "ctrl+shift+f5");
        assert_eq!(normalize_hotkey("Alt+4"), "Alt+4");
        assert_eq!(normalize_hotkey("-"), "-");
        assert!(sc_streamdeck::press::Shortcut::parse(&normalize_hotkey("Alt-4")).is_ok());
    }
}
