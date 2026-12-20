//! Editable user layout persistence (`loupedeck-layout.json`) and bundle catalog loading.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{bail, Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::driver::{GRID_COLS, GRID_ROWS};
use crate::profile::{Action, Page, Profile};

pub const LAYOUT_VERSION: u32 = 1;
pub const HOTKEY_UUID: &str = "sc-loupedeck.hotkey";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserLayout {
    #[serde(default = "default_version")]
    pub version: u32,
    pub pages: Vec<LayoutPage>,
}

fn default_version() -> u32 {
    LAYOUT_VERSION
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayoutPage {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub keys: Vec<LayoutKey>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayoutKey {
    pub col: u8,
    pub row: u8,
    pub uuid: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_settings")]
    pub settings: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<Value>,
}

fn default_settings() -> Value {
    Value::Object(Default::default())
}

impl UserLayout {
    /// Extracts an editable [`UserLayout`] from a loaded [`Profile`].
    #[must_use]
    pub fn from_profile(profile: &Profile) -> Self {
        let mut pages = Vec::with_capacity(profile.pages.len());
        for page_id in &profile.pages {
            let Some(page) = profile.page_map.get(page_id) else {
                continue;
            };
            let mut keys: Vec<LayoutKey> = page
                .actions
                .iter()
                .filter(|a| a.controller == "Keypad")
                .filter_map(|a| {
                    let col = u8::try_from(a.column).ok()?;
                    let row = u8::try_from(a.row).ok()?;
                    (col < GRID_COLS && row < GRID_ROWS).then_some(LayoutKey {
                        col,
                        row,
                        uuid: a.uuid.clone(),
                        name: a.name.clone(),
                        settings: if a.settings.is_object() {
                            a.settings.clone()
                        } else {
                            default_settings()
                        },
                        states: a.states.clone(),
                    })
                })
                .collect();
            keys.sort_by_key(|k| (k.row, k.col));
            pages.push(LayoutPage {
                id: page_id.clone(),
                name: page.name.clone(),
                keys,
            });
        }
        Self {
            version: LAYOUT_VERSION,
            pages,
        }
    }

    /// Validates that pages and coordinates are well-formed for the 5×3 Loupedeck Live S grid.
    pub fn validate(&self) -> Result<()> {
        if self.pages.is_empty() {
            bail!("layout must contain at least one page");
        }
        let mut seen_ids = HashSet::new();
        for (idx, page) in self.pages.iter().enumerate() {
            if page.id.trim().is_empty() {
                bail!("page #{idx} has an empty id");
            }
            if !seen_ids.insert(page.id.to_ascii_lowercase()) {
                bail!("duplicate page id `{}`", page.id);
            }
            if page.name.trim().is_empty() {
                bail!("page `{}` has an empty name", page.id);
            }
            let mut seen_slots = HashSet::new();
            for key in &page.keys {
                if key.col >= GRID_COLS || key.row >= GRID_ROWS {
                    bail!(
                        "page `{}` has key at out-of-bounds coordinate ({}, {})",
                        page.name,
                        key.col,
                        key.row
                    );
                }
                if !seen_slots.insert((key.col, key.row)) {
                    bail!(
                        "page `{}` has duplicate keys at ({}, {})",
                        page.name,
                        key.col,
                        key.row
                    );
                }
                if key.uuid.trim().is_empty() {
                    bail!(
                        "page `{}` key at ({}, {}) has an empty action UUID",
                        page.name,
                        key.col,
                        key.row
                    );
                }
            }
        }
        Ok(())
    }

    /// Applies this layout onto `profile`, preserving any embedded archive image directories for
    /// existing pages so fallback art continues to resolve.
    pub fn apply_to_profile(&self, profile: &mut Profile) -> Result<()> {
        self.validate()?;

        let old_dirs: HashMap<String, String> = profile
            .page_map
            .iter()
            .map(|(id, p)| (id.clone(), p.dir.clone()))
            .collect();

        let mut new_pages = Vec::with_capacity(self.pages.len());
        let mut new_map = HashMap::with_capacity(self.pages.len());

        for page in &self.pages {
            let id = page.id.trim().to_owned();
            let dir = old_dirs.get(&id).cloned().unwrap_or_default();
            let actions = page
                .keys
                .iter()
                .map(|k| Action {
                    controller: "Keypad".to_owned(),
                    column: u32::from(k.col),
                    row: u32::from(k.row),
                    uuid: k.uuid.trim().to_owned(),
                    name: k.name.clone(),
                    settings: if k.settings.is_object() {
                        k.settings.clone()
                    } else {
                        default_settings()
                    },
                    states: k.states.clone(),
                })
                .collect();

            new_pages.push(id.clone());
            new_map.insert(
                id,
                Page {
                    dir,
                    name: page.name.trim().to_owned(),
                    actions,
                },
            );
        }

        profile.pages = new_pages;
        profile.page_map = new_map;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read layout file {}", path.display()))?;
        let layout: Self = serde_json::from_str(&text)
            .with_context(|| format!("cannot parse layout file {}", path.display()))?;
        layout.validate()?;
        Ok(layout)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(path, text)
            .with_context(|| format!("cannot write layout file {}", path.display()))?;
        Ok(())
    }
}

/// Loads the StarDeck action types, schemas, Star Citizen game actions, telemetry fields, icons,
/// and presets from the generated plugin bundle for the built-in web layout editor.
pub fn load_bundle_catalog(bundle_dir: &Path, manifest: &Value) -> Value {
    let mut action_types = Vec::new();
    for action in manifest["Actions"].as_array().into_iter().flatten() {
        let is_keypad = action["Controllers"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|c| c.as_str() == Some("Keypad")));
        if !is_keypad {
            continue;
        }
        let uuid = action["UUID"].as_str().unwrap_or_default();
        let name = action["Name"].as_str().unwrap_or(uuid);
        let tooltip = action["Tooltip"].as_str().unwrap_or_default();
        let schema = action["SettingsSchema"]
            .as_str()
            .and_then(|rel| std::fs::read_to_string(bundle_dir.join(rel)).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));

        action_types.push(json!({
            "uuid": uuid,
            "name": name,
            "tooltip": tooltip,
            "schema": schema,
        }));
    }

    // Native Loupedeck-only Keyboard Shortcut tile (sends real Windows scan-code hotkeys).
    action_types.push(json!({
        "uuid": HOTKEY_UUID,
        "name": "Keyboard Shortcut",
        "tooltip": "Send any Windows keybind (e.g. Alt+4 for Mining Laser High/Low, F4, Ctrl+Shift+F5) with a custom label, icon, and color.",
        "schema": {
            "type": "object",
            "properties": {
                "keys": {
                    "title": "Keyboard Shortcut",
                    "description": "Key combination to send (e.g. Alt+4, Ctrl+Shift+F5, RAlt+K, F4, M, Space).",
                    "type": "string",
                    "x-hotkey": true
                },
                "label": {
                    "title": "Button Label",
                    "description": "Text shown on the button (leave blank to show the shortcut).",
                    "type": "string",
                    "maxLength": 24
                },
                "color": {
                    "title": "Accent / Icon Color",
                    "type": "string",
                    "anyOf": [{ "pattern": "^#[0-9a-fA-F]{6}$" }]
                },
                "bg_color": {
                    "title": "Background Color",
                    "type": "string",
                    "anyOf": [{ "pattern": "^#[0-9a-fA-F]{6}$" }]
                },
                "show_keys": {
                    "title": "Show keybind badge (e.g. ALT+4)",
                    "type": "boolean"
                }
            },
            "required": ["keys"]
        }
    }));

    let pi = bundle_dir.join("propertyinspector");
    let game_actions = parse_window_js_array(&pi.join("actions.js"));
    let fields = parse_window_js_array(&pi.join("fields.js"));
    let icons = parse_window_js_array(&pi.join("icons.js"));
    let presets = parse_window_js_array(&pi.join("presets.js"));
    let keybind_presets = default_keybind_presets();

    json!({
        "action_types": action_types,
        "game_actions": game_actions,
        "fields": fields,
        "icons": icons,
        "presets": presets,
        "keybind_presets": keybind_presets,
    })
}

/// Curated Star Citizen default keyboard shortcuts for actions not exposed in the telemetry API.
fn default_keybind_presets() -> Vec<Value> {
    vec![
        json!({ "label": "LASER HI/LO", "title": "Mining Laser High / Low Mode", "keys": "Alt+4", "category": "Mining", "keywords": "mining laser high low toggle power mode fracture extract", "color": "#f59e0b" }),
        json!({ "label": "MINE MODE", "title": "Mining Mode Toggle", "keys": "M", "category": "Mining", "keywords": "mining laser mode toggle", "color": "#f59e0b" }),
        json!({ "label": "MINE MOD 1", "title": "Mining Gadget / Module 1", "keys": "Alt+1", "category": "Mining", "keywords": "mining consumable module gadget 1", "color": "#f59e0b" }),
        json!({ "label": "MINE MOD 2", "title": "Mining Gadget / Module 2", "keys": "Alt+2", "category": "Mining", "keywords": "mining consumable module gadget 2", "color": "#f59e0b" }),
        json!({ "label": "MINE MOD 3", "title": "Mining Gadget / Module 3", "keys": "Alt+3", "category": "Mining", "keywords": "mining consumable module gadget 3", "color": "#f59e0b" }),
        json!({ "label": "SALV MODE", "title": "Salvage Mode Toggle", "keys": "M", "category": "Salvage", "keywords": "salvage hull scraping mode", "color": "#38bdf8" }),
        json!({ "label": "BEAM MODE", "title": "Salvage Fracture / Disintegrate", "keys": "RAlt+W", "category": "Salvage", "keywords": "salvage beam fracture structural", "color": "#38bdf8" }),
        json!({ "label": "LOCK TGT", "title": "Lock Target Under Reticle", "keys": "T", "category": "Combat", "keywords": "target lock enemy ship", "color": "#ef4444" }),
        json!({ "label": "NEXT HOST", "title": "Cycle Hostile Target", "keys": "5", "category": "Combat", "keywords": "target hostile enemy cycle", "color": "#ef4444" }),
        json!({ "label": "PIN TGT 1", "title": "Pin Target 1", "keys": "1", "category": "Combat", "keywords": "target pin", "color": "#ef4444" }),
        json!({ "label": "DECOY", "title": "Launch Decoy Countermeasure", "keys": "H", "category": "Combat", "keywords": "countermeasure flare decoy missile", "color": "#f59e0b" }),
        json!({ "label": "NOISE", "title": "Launch Noise Countermeasure", "keys": "J", "category": "Combat", "keywords": "countermeasure chaff noise missile", "color": "#f59e0b" }),
        json!({ "label": "GIMBALS", "title": "Cycle Weapon Gimbal Mode", "keys": "G", "category": "Combat", "keywords": "weapons gimbal fixed assist", "color": "#ef4444" }),
        json!({ "label": "FLIGHT RDY", "title": "Flight Ready (Power + Engines)", "keys": "R", "category": "Flight", "keywords": "flight ready startup ship power", "color": "#22c55e" }),
        json!({ "label": "QUANTUM", "title": "Engage Quantum Drive", "keys": "B", "category": "Flight", "keywords": "quantum travel spool jump qt", "color": "#a855f7" }),
        json!({ "label": "CRUISE", "title": "Cruise Control Toggle", "keys": "Alt+C", "category": "Flight", "keywords": "cruise control speed throttle", "color": "#38bdf8" }),
        json!({ "label": "DECOUPLE", "title": "Decoupled Flight Toggle", "keys": "C", "category": "Flight", "keywords": "ifcs coupled decoupled flight", "color": "#38bdf8" }),
        json!({ "label": "LAND GEAR", "title": "Landing Gear Toggle", "keys": "N", "category": "Flight", "keywords": "landing gear deploy retract", "color": "#22c55e" }),
        json!({ "label": "VTOL", "title": "VTOL Thrusters Toggle", "keys": "K", "category": "Flight", "keywords": "vtol thrusters hover", "color": "#38bdf8" }),
        json!({ "label": "LIGHTS", "title": "Ship Headlights Toggle", "keys": "L", "category": "Ship", "keywords": "lights headlights exterior", "color": "#38bdf8" }),
        json!({ "label": "PING", "title": "Radar Ping", "keys": "Tab", "category": "Scanning", "keywords": "radar ping scan pulse", "color": "#38bdf8" }),
        json!({ "label": "SCAN MODE", "title": "Scanning Mode Toggle", "keys": "V", "category": "Scanning", "keywords": "scan mode radar", "color": "#38bdf8" }),
        json!({ "label": "EXIT SEAT", "title": "Exit Pilot Seat", "keys": "Y", "category": "Ship", "keywords": "exit seat stand up", "color": "#f59e0b" }),
        json!({ "label": "3RD CAM", "title": "Third-Person Camera Toggle", "keys": "F4", "category": "Camera", "keywords": "camera external view 3rd person", "color": "#38bdf8" }),
        json!({ "label": "MOBIGLAS", "title": "Open MobiGlas", "keys": "F1", "category": "Player", "keywords": "mobiglas menu wrist", "color": "#38bdf8" }),
        json!({ "label": "STARMAP", "title": "Open StarMap", "keys": "F2", "category": "Player", "keywords": "starmap map navigation route", "color": "#38bdf8" }),
        json!({ "label": "COMMS", "title": "Open Comms / ATC", "keys": "F11", "category": "Player", "keywords": "comms chat friends atc", "color": "#38bdf8" }),
        json!({ "label": "HELMET", "title": "Equip / Unequip Helmet", "keys": "Alt+H", "category": "Player", "keywords": "helmet suit head", "color": "#22c55e" }),
        json!({ "label": "WIPE VISOR", "title": "Wipe Helmet Visor", "keys": "Alt+X", "category": "Player", "keywords": "visor wipe clean rain frost", "color": "#22c55e" }),
        json!({ "label": "MEDPEN", "title": "Equip MedPen", "keys": "C", "category": "Player", "keywords": "heal medpen health medical", "color": "#ef4444" }),
    ]
}

/// Parses generated `window.SC_* = [ { ... }, ... ];` catalog files into JSON arrays.
fn parse_window_js_array(path: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim().trim_end_matches(',');
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                items.push(val);
            }
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_applies_layout_roundtrip() {
        let layout = UserLayout {
            version: LAYOUT_VERSION,
            pages: vec![LayoutPage {
                id: "page-1".to_owned(),
                name: "Flight".to_owned(),
                keys: vec![LayoutKey {
                    col: 0,
                    row: 0,
                    uuid: "com.cloudimperiumgames.stardeck.trigger".to_owned(),
                    name: "Trigger Action".to_owned(),
                    settings: json!({ "action_name": "v_lights" }),
                    states: Vec::new(),
                }],
            }],
        };

        let mut profile = Profile {
            name: "StarDeck MK2".to_owned(),
            model: "20GBA9901".to_owned(),
            pages: vec!["page-1".to_owned()],
            page_map: HashMap::from([(
                "page-1".to_owned(),
                Page {
                    dir: "ORIGDIR".to_owned(),
                    name: "Old".to_owned(),
                    actions: Vec::new(),
                },
            )]),
            files: HashMap::new(),
        };

        layout.apply_to_profile(&mut profile).unwrap();
        assert_eq!(profile.pages, vec!["page-1"]);
        assert_eq!(profile.page_map["page-1"].dir, "ORIGDIR");
        assert_eq!(profile.page_map["page-1"].name, "Flight");
        assert_eq!(profile.page_map["page-1"].actions.len(), 1);

        let extracted = UserLayout::from_profile(&profile);
        assert_eq!(extracted.pages.len(), 1);
        assert_eq!(extracted.pages[0].keys[0].settings["action_name"], "v_lights");
    }

    #[test]
    fn rejects_out_of_bounds_or_duplicate_slots() {
        let bad = UserLayout {
            version: LAYOUT_VERSION,
            pages: vec![LayoutPage {
                id: "p1".to_owned(),
                name: "Bad".to_owned(),
                keys: vec![LayoutKey {
                    col: 5,
                    row: 0,
                    uuid: "com.cloudimperiumgames.stardeck.trigger".to_owned(),
                    name: String::new(),
                    settings: json!({}),
                    states: Vec::new(),
                }],
            }],
        };
        assert!(bad.validate().is_err());
    }
}
