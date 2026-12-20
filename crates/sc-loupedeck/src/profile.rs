//! Reads generated `.streamDeckProfile` archives from the StarDeck bundle.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::Path;

use anyhow::{bail, Context as _, Result};
use serde_json::Value;

pub struct Profile {
    pub name: String,
    pub model: String,
    pub pages: Vec<String>,
    pub page_map: HashMap<String, Page>,
    pub files: HashMap<String, Vec<u8>>,
}

pub struct Page {
    pub dir: String,
    pub name: String,
    pub actions: Vec<Action>,
}

#[derive(Clone, Debug)]
pub struct Action {
    pub controller: String,
    pub column: u32,
    pub row: u32,
    pub uuid: String,
    pub name: String,
    pub settings: Value,
    pub states: Vec<Value>,
}

impl Profile {
    /// Finds a page UUID by case-insensitive page name (e.g. `"Flight"`, `"On Foot"`).
    #[must_use]
    pub fn find_page_by_name(&self, name: &str) -> Option<&str> {
        let wanted = name.trim();
        self.pages.iter().find_map(|id| {
            let page = self.page_map.get(id)?;
            page.name
                .trim()
                .eq_ignore_ascii_case(wanted)
                .then_some(id.as_str())
        })
    }

    #[must_use]
    pub fn page_name(&self, page_id: &str) -> &str {
        self.page_map
            .get(page_id)
            .map_or("", |p| p.name.as_str())
    }

    #[must_use]
    pub fn page_index(&self, page_id: &str) -> Option<usize> {
        self.pages.iter().position(|id| id == page_id)
    }

    /// Reads an image stored inside the `.streamDeckProfile` archive for a page state.
    #[must_use]
    pub fn state_image_bytes(&self, page_id: &str, relative: &str) -> Option<&[u8]> {
        let dir = &self.page_map.get(page_id)?.dir;
        let key = format!("{dir}/{relative}");
        self.files.get(&key).map(Vec::as_slice)
    }
}

/// Loads the 5×3 MK.2 profile (`StarDeck MK2.streamDeckProfile`) from `<bundle>/profiles/`.
pub fn load_mk2(bundle: &Path) -> Result<Profile> {
    let dir = bundle.join("profiles");
    let preferred = dir.join("StarDeck MK2.streamDeckProfile");
    if preferred.is_file() {
        return load(&preferred);
    }

    let mut candidates: Vec<_> = std::fs::read_dir(&dir)
        .with_context(|| format!("cannot read profiles directory {}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "streamDeckProfile"))
        .collect();
    candidates.sort();

    for path in candidates {
        if let Ok(profile) = load(&path) {
            if profile.model == "20GBA9901" || profile.name.contains("MK2") {
                return Ok(profile);
            }
        }
    }

    bail!(
        "could not find 5x3 StarDeck MK2 profile under {}; run `cargo xtask generate` first",
        dir.display()
    );
}

pub fn load(path: &Path) -> Result<Profile> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("cannot open zip archive {}", path.display()))?;

    let mut entries = HashMap::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        entries.insert(entry.name().to_owned(), bytes);
    }

    let top_name = entries
        .keys()
        .find(|name| {
            let parts: Vec<&str> = name.split('/').collect();
            parts.last() == Some(&"manifest.json")
                && parts.len() >= 2
                && parts[parts.len() - 2].ends_with(".sdProfile")
        })
        .context("profile archive has no top-level manifest.json")?
        .clone();

    let root = top_name.trim_end_matches("manifest.json");
    let top = parse_json(&entries[&top_name])?;
    let pages_dir = format!("{root}Profiles/");

    let mut files = HashMap::new();
    let mut page_map = HashMap::new();
    for (name, bytes) in &entries {
        let Some(relative) = name.strip_prefix(&pages_dir) else {
            continue;
        };
        files.insert(relative.to_owned(), bytes.clone());
        let Some(dir) = relative.strip_suffix("/manifest.json") else {
            continue;
        };
        if dir.contains('/') {
            continue;
        }
        let Some(id) = page_uuid(dir) else {
            continue;
        };
        let manifest = parse_json(bytes)?;
        page_map.insert(
            id,
            Page {
                dir: dir.to_owned(),
                name: manifest["Name"].as_str().unwrap_or_default().to_owned(),
                actions: parse_actions(&manifest),
            },
        );
    }

    let pages = top["Pages"]["Pages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_lowercase)
        .filter(|id| page_map.contains_key(id))
        .collect();

    let name = top["Name"].as_str().unwrap_or_default();
    Ok(Profile {
        name: name.trim_start_matches("profiles/").to_owned(),
        model: top["Device"]["Model"].as_str().unwrap_or_default().to_owned(),
        pages,
        page_map,
        files,
    })
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    let text = String::from_utf8_lossy(bytes);
    Ok(serde_json::from_str(text.trim_start_matches('\u{feff}'))?)
}

fn parse_actions(page: &Value) -> Vec<Action> {
    let mut out = Vec::new();
    for controller in page["Controllers"].as_array().into_iter().flatten() {
        let kind = controller["Type"].as_str().unwrap_or("Keypad");
        let Some(placed) = controller["Actions"].as_object() else {
            continue;
        };
        for (position, action) in placed {
            let mut parts = position.split(',').map(|n| n.trim().parse::<u32>().ok());
            let (Some(Some(column)), Some(Some(row))) = (parts.next(), parts.next()) else {
                continue;
            };
            out.push(Action {
                controller: kind.to_owned(),
                column,
                row,
                uuid: action["UUID"].as_str().unwrap_or_default().to_owned(),
                name: action["Name"].as_str().unwrap_or_default().to_owned(),
                settings: action
                    .get("Settings")
                    .filter(|s| s.is_object())
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Default::default())),
                states: action["States"].as_array().cloned().unwrap_or_default(),
            });
        }
    }
    out
}

const PAGE_DIGITS: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTVW";

fn page_uuid(dir: &str) -> Option<String> {
    let hex: String = if dir.len() == 36 {
        dir.chars().filter(|c| *c != '-').collect()
    } else if dir.len() == 27 && dir.ends_with('Z') {
        let digit = |b: u8| PAGE_DIGITS.iter().position(|d| *d == b).map(|i| i as u128);
        let bytes = dir.as_bytes();
        let mut value: u128 = 0;
        for b in &bytes[..25] {
            value = (value << 5) | digit(*b)?;
        }
        value = (value << 3) | (digit(bytes[25])? >> 2);
        format!("{value:032x}")
    } else {
        return None;
    };
    if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let hex = hex.to_lowercase();
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_both_stream_deck_page_folder_formats() {
        assert_eq!(
            page_uuid("3MW1D80I109RT5RMRTBELFI6HOZ").as_deref(),
            Some("1dbe16a0-1208-13be-9776-df56eabe468e")
        );
        assert_eq!(
            page_uuid("7C5FE17D-527C-481D-93DF-E784B28EA186").as_deref(),
            Some("7c5fe17d-527c-481d-93df-e784b28ea186")
        );
    }
}
