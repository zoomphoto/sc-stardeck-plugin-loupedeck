//! User configuration (`loupedeck.toml`) for the Loupedeck Live S host.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::driver::{DialId, PhysicalButton, Rgb, MAX_BRIGHTNESS};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Optional explicit Star Citizen telemetry passphrase. Leave unset to read automatically
    /// from Star Citizen's `USER/Client/*/Profiles/default/attributes.xml`.
    pub passphrase: Option<String>,
    /// Telemetry host:port (defaults to Star Citizen's local loopback service).
    pub telemetry_host: Option<String>,
    /// Demo mode: `"off"`, `"data"` (fake telemetry), or `"deaths"` (fake telemetry + death tint).
    pub demo_mode: String,
    /// Enable automatic page switching based on seat/mode telemetry.
    pub auto_switch: bool,
    /// Screen brightness (`0..=10`).
    pub brightness: u8,
    /// Enable tactile haptic clicks on key presses and alerts.
    pub haptics: bool,
    /// Optional explicit serial port path (e.g. `"COM4"` on Windows). Auto-discovers Live S if unset.
    pub serial_port: Option<String>,
    /// Physical RGB button bindings (`bottom_left`, `top_right`, `mid_right`, `bottom_right`).
    pub buttons: ButtonsConfig,
    /// Rotary push-dial bindings (`top`, `bottom`).
    pub dials: DialsConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            passphrase: None,
            telemetry_host: None,
            demo_mode: "off".to_owned(),
            auto_switch: true,
            brightness: 8,
            haptics: true,
            serial_port: None,
            buttons: ButtonsConfig::default(),
            dials: DialsConfig::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ButtonsConfig {
    pub bottom_left: ButtonBinding,
    pub top_right: ButtonBinding,
    pub mid_right: ButtonBinding,
    pub bottom_right: ButtonBinding,
}

impl Default for ButtonsConfig {
    fn default() -> Self {
        Self {
            bottom_left: ButtonBinding {
                label: "PILOT".to_owned(),
                action: ButtonAction::Page {
                    name: "Flight".to_owned(),
                },
                active_color: "#00d8ff".to_owned(),
                idle_color: "#0a2a38".to_owned(),
            },
            top_right: ButtonBinding {
                label: "SHIP".to_owned(),
                action: ButtonAction::Page {
                    name: "Ship".to_owned(),
                },
                active_color: "#3b82f6".to_owned(),
                idle_color: "#0e1d3a".to_owned(),
            },
            mid_right: ButtonBinding {
                label: "SELF".to_owned(),
                action: ButtonAction::Page {
                    name: "On Foot".to_owned(),
                },
                active_color: "#22c55e".to_owned(),
                idle_color: "#0c2d19".to_owned(),
            },
            bottom_right: ButtonBinding {
                label: "MODE".to_owned(),
                action: ButtonAction::CyclePages {
                    pages: vec![
                        "Mining".to_owned(),
                        "Salvage".to_owned(),
                        "Scanning".to_owned(),
                        "Social".to_owned(),
                    ],
                },
                active_color: "#f59e0b".to_owned(),
                idle_color: "#362205".to_owned(),
            },
        }
    }
}

impl ButtonsConfig {
    #[must_use]
    pub fn get(&self, button: PhysicalButton) -> &ButtonBinding {
        match button {
            PhysicalButton::BottomLeft => &self.bottom_left,
            PhysicalButton::TopRight => &self.top_right,
            PhysicalButton::MidRight => &self.mid_right,
            PhysicalButton::BottomRight => &self.bottom_right,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ButtonBinding {
    pub label: String,
    #[serde(flatten)]
    pub action: ButtonAction,
    pub active_color: String,
    pub idle_color: String,
}

impl ButtonBinding {
    #[must_use]
    pub fn active_rgb(&self) -> Rgb {
        Rgb::from_hex(&self.active_color).unwrap_or(Rgb::new(0, 180, 255))
    }

    #[must_use]
    pub fn idle_rgb(&self) -> Rgb {
        Rgb::from_hex(&self.idle_color).unwrap_or(Rgb::new(16, 24, 32))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ButtonAction {
    /// Jump directly to a named profile page (e.g. `"Flight"`, `"Ship"`, `"On Foot"`).
    Page { name: String },
    /// Cycle through a list of profile pages.
    CyclePages { pages: Vec<String> },
    /// Trigger a Star Citizen game action directly.
    GameAction { game_action: String },
    /// Send a Windows keyboard shortcut (e.g. `"Alt+4"`, `"Ctrl+Shift+F5"`).
    Hotkey { keys: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DialsConfig {
    pub top: DialBinding,
    pub bottom: DialBinding,
}

impl Default for DialsConfig {
    fn default() -> Self {
        let mut top_overrides = BTreeMap::new();
        top_overrides.insert(
            "Salvage".to_owned(),
            DialMode::GameActions {
                cw: "v_salvage_increase_beam_spacing".to_owned(),
                ccw: "v_salvage_decrease_beam_spacing".to_owned(),
                press: Some("v_salvage_toggle_beam_spacing_axis".to_owned()),
            },
        );
        top_overrides.insert(
            "Scanning".to_owned(),
            DialMode::GameActions {
                cw: "v_inc_scan_focus_level".to_owned(),
                ccw: "v_dec_scan_focus_level".to_owned(),
                press: Some("v_invoke_ping".to_owned()),
            },
        );

        Self {
            top: DialBinding {
                label: "SPEED / TOOL".to_owned(),
                default: DialMode::GameActions {
                    cw: "v_ifcs_speed_limiter_up".to_owned(),
                    ccw: "v_ifcs_speed_limiter_down".to_owned(),
                    press: Some("v_ifcs_speed_limiter_toggle".to_owned()),
                },
                per_page: top_overrides,
            },
            bottom: DialBinding {
                label: "BRIGHT / PAGE".to_owned(),
                default: DialMode::Brightness,
                per_page: BTreeMap::new(),
            },
        }
    }
}

impl DialsConfig {
    #[must_use]
    pub fn get(&self, dial: DialId) -> &DialBinding {
        match dial {
            DialId::Top => &self.top,
            DialId::Bottom => &self.bottom,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DialBinding {
    pub label: String,
    pub default: DialMode,
    #[serde(default)]
    pub per_page: BTreeMap<String, DialMode>,
}

impl DialBinding {
    #[must_use]
    pub fn for_page(&self, page_name: &str) -> &DialMode {
        self.per_page
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(page_name.trim()))
            .map_or(&self.default, |(_, mode)| mode)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DialMode {
    /// Sends Star Citizen actions through StarDeck's live telemetry session.
    GameActions {
        cw: String,
        ccw: String,
        #[serde(default)]
        press: Option<String>,
    },
    /// Adjusts Loupedeck Live S screen brightness on turn; pushes cycle pages.
    Brightness,
    /// Turns cycle profile pages; pushes jump to Flight.
    PageCycle,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read config file {}", path.display()))?;
        let mut cfg: Self = toml::from_str(&text)
            .with_context(|| format!("cannot parse config file {}", path.display()))?;
        cfg.brightness = cfg.brightness.min(MAX_BRIGHTNESS);
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, text)
            .with_context(|| format!("cannot write config file {}", path.display()))?;
        Ok(())
    }

    pub fn save_default(path: &Path) -> Result<()> {
        Self::default().save(path)
    }

    /// Translates host config into the `didReceiveGlobalSettings` JSON object `sc-streamdeck` reads.
    #[must_use]
    pub fn to_plugin_global_settings(&self, device_id: &str) -> Value {
        let mut obj = serde_json::Map::new();
        if let Some(pass) = self.passphrase.as_deref().filter(|s| !s.is_empty()) {
            obj.insert("passphrase".to_owned(), json!(pass));
            obj.insert("passphrase_from_game".to_owned(), json!(false));
        } else {
            obj.insert("passphrase_from_game".to_owned(), json!(true));
        }
        if let Some(host) = self.telemetry_host.as_deref().filter(|s| !s.is_empty()) {
            if let Some((h, p)) = host.rsplit_once(':') {
                obj.insert("host".to_owned(), json!(h));
                if let Ok(port) = p.parse::<u16>() {
                    obj.insert("port".to_owned(), json!(port));
                }
            } else {
                obj.insert("host".to_owned(), json!(host));
            }
        }
        let demo = match self.demo_mode.trim().to_ascii_lowercase().as_str() {
            "data" | "fake" | "fake_data" | "true" => "data",
            "deaths" | "data_and_deaths" => "deaths",
            _ => "off",
        };
        obj.insert("demo_mode".to_owned(), json!(demo));
        obj.insert("auto_profile_switch".to_owned(), json!(self.auto_switch));
        obj.insert("installed_decks".to_owned(), json!([device_id]));
        Value::Object(obj)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrips_toml() {
        let cfg = Config::default();
        let rendered = toml::to_string_pretty(&cfg).unwrap();
        let parsed: Config = toml::from_str(&rendered).unwrap();
        assert_eq!(parsed.brightness, 8);
        assert!(parsed.auto_switch);
        assert!(matches!(
            parsed.dials.top.for_page("Salvage"),
            DialMode::GameActions { cw, .. } if cw == "v_salvage_increase_beam_spacing"
        ));
    }
}
