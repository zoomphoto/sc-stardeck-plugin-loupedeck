//! Image decoding, 80×80 downscaling, and RGB565 little-endian conversion for Loupedeck Live S.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform};

use crate::driver::{Rgb, TILE_SIZE};

pub const TILE_BYTES: usize = (TILE_SIZE as usize) * (TILE_SIZE as usize) * 2;

/// A rendered tile ready for both hardware (`rgb565`) and browser preview (`png_data_url`).
#[derive(Clone)]
pub struct RenderedTile {
    pub rgb565: Arc<[u8]>,
    pub png_data_url: Arc<str>,
}

/// Decodes `SetImage` payloads (data URLs or bundle-relative paths) into `80×80` RGB565 tiles,
/// caching static file assets so annunciator flashes and page turns are instantaneous.
pub struct TileRenderer {
    bundle_dir: PathBuf,
    file_cache: HashMap<String, Option<RenderedTile>>,
    black_tile: RenderedTile,
}

impl TileRenderer {
    #[must_use]
    pub fn new(bundle_dir: PathBuf) -> Self {
        let mut pixmap = Pixmap::new(u32::from(TILE_SIZE), u32::from(TILE_SIZE))
            .expect("80x80 pixmap allocation");
        pixmap.fill(Color::BLACK);
        let black_tile = pixmap_to_tile(&pixmap);
        Self {
            bundle_dir,
            file_cache: HashMap::new(),
            black_tile,
        }
    }

    #[must_use]
    pub fn black(&self) -> RenderedTile {
        self.black_tile.clone()
    }

    /// Renders a Stream Deck `setImage` string (base64 PNG/SVG data URI or bundle-relative path).
    pub fn render_source(&mut self, source: &str) -> Option<RenderedTile> {
        let source = source.trim();
        if source.is_empty() {
            return None;
        }
        if let Some(b64) = source.strip_prefix("data:image/png;base64,") {
            let bytes = STANDARD.decode(b64).ok()?;
            return self.render_png_bytes(&bytes, Some(source));
        }
        if let Some(b64) = source.strip_prefix("data:image/svg+xml;base64,") {
            let bytes = STANDARD.decode(b64).ok()?;
            let svg_text = std::str::from_utf8(&bytes).ok()?;
            return self.render_svg_str(svg_text);
        }
        if let Some(cached) = self.file_cache.get(source) {
            return cached.clone();
        }
        let resolved = self.resolve_bundle_file(source);
        let tile = resolved.and_then(|path| {
            let bytes = std::fs::read(&path).ok()?;
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
                let text = std::str::from_utf8(&bytes).ok()?;
                self.render_svg_str(text)
            } else {
                self.render_png_bytes(&bytes, None)
            }
        });
        self.file_cache.insert(source.to_owned(), tile.clone());
        tile
    }

    /// Renders raw PNG bytes (e.g. extracted from a `.streamDeckProfile` archive).
    pub fn render_png_bytes(&self, bytes: &[u8], existing_data_url: Option<&str>) -> Option<RenderedTile> {
        let src = Pixmap::decode_png(bytes).ok()?;
        let scaled = scale_to_tile(&src);
        let rgb565 = pixmap_to_rgb565(&scaled);
        let png_data_url: Arc<str> = match existing_data_url {
            Some(url) => Arc::from(url),
            None => Arc::from(format!("data:image/png;base64,{}", STANDARD.encode(bytes))),
        };
        Some(RenderedTile {
            rgb565,
            png_data_url,
        })
    }

    /// Renders a tile with a colored confirmation/alert border (for `showOk` / `showAlert`).
    #[must_use]
    pub fn with_border(&self, base_png_data_url: &str, color: Rgb) -> Option<RenderedTile> {
        let b64 = base_png_data_url.strip_prefix("data:image/png;base64,")?;
        let bytes = STANDARD.decode(b64).ok()?;
        let src = Pixmap::decode_png(&bytes).ok()?;
        let mut scaled = scale_to_tile(&src);
        draw_border(&mut scaled, color);
        Some(pixmap_to_tile(&scaled))
    }

    fn render_svg_str(&self, svg: &str) -> Option<RenderedTile> {
        let mut opts = resvg::usvg::Options::default();
        opts.fontdb = sc_streamdeck::render::font::database();
        let tree = resvg::usvg::Tree::from_str(svg, &opts).ok()?;
        let size = tree.size();
        let mut pixmap = Pixmap::new(u32::from(TILE_SIZE), u32::from(TILE_SIZE))?;
        pixmap.fill(Color::BLACK);
        let sx = f32::from(TILE_SIZE) / size.width().max(1.0);
        let sy = f32::from(TILE_SIZE) / size.height().max(1.0);
        resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
        Some(pixmap_to_tile(&pixmap))
    }

    /// Renders a native Star Citizen-styled Keyboard Shortcut (`sc-loupedeck.hotkey`) tile.
    #[must_use]
    pub fn render_hotkey_tile(
        &self,
        label: &str,
        keys: &str,
        icon_id: Option<&str>,
        color_hex: &str,
        bg_hex: &str,
        show_keys: bool,
    ) -> RenderedTile {
        let accent = sanitize_hex(color_hex, "#38bdf8");
        let bg = sanitize_hex(bg_hex, "#0b1220");
        let face_font = sc_streamdeck::render::font::Face::Condensed.family();
        let mono_font = sc_streamdeck::render::font::Face::Mono.family();

        let keys_display = keys.trim().to_uppercase();
        let label_raw = label.trim();
        let label_text = if label_raw.is_empty() {
            if keys_display.is_empty() {
                "HOTKEY".to_owned()
            } else {
                keys_display.clone()
            }
        } else {
            label_raw.to_uppercase()
        };

        // Load optional Star Citizen SVG icon from imgs/icons/<id>.svg
        let icon_group = icon_id
            .map(|id| id.trim().trim_start_matches("sc:"))
            .filter(|id| !id.is_empty() && !id.contains("..") && !id.contains('\\'))
            .and_then(|id| {
                let path = self
                    .bundle_dir
                    .join("imgs")
                    .join("icons")
                    .join(format!("{id}.svg"));
                std::fs::read_to_string(path).ok()
            })
            .and_then(|raw| embed_tinted_svg_icon(&raw, accent, 42.0, 14.0, 60.0));

        let has_icon = icon_group.is_some();
        let lines = split_label_lines(&label_text, if has_icon { 11 } else { 9 });
        let show_badge = show_keys && !keys_display.is_empty() && keys_display != label_text;

        let mut svg = String::with_capacity(2048);
        svg.push_str(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">"#,
        );
        svg.push_str(&format!(
            r#"<rect x="0" y="0" width="144" height="144" fill="{bg}"/>"#
        ));
        // Subtle cockpit frame + top accent bar
        svg.push_str(&format!(
            r#"<rect x="4" y="4" width="136" height="136" rx="12" fill="none" stroke="{accent}" stroke-opacity="0.45" stroke-width="2.5"/>"#
        ));
        svg.push_str(&format!(
            r#"<rect x="34" y="4" width="76" height="4" rx="2" fill="{accent}"/>"#
        ));

        if let Some(icon_markup) = icon_group {
            svg.push_str(&icon_markup);
        }

        // Label positioning
        let (base_y, font_size, line_step) = match (has_icon, lines.len(), show_badge) {
            (true, 1, true) => (96.0, 22.0, 22.0),
            (true, 1, false) => (108.0, 25.0, 24.0),
            (true, _, true) => (86.0, 18.0, 19.0),
            (true, _, false) => (94.0, 20.0, 21.0),
            (false, 1, true) => (68.0, 28.0, 28.0),
            (false, 1, false) => (82.0, 30.0, 30.0),
            (false, _, true) => (54.0, 25.0, 26.0),
            (false, _, false) => (66.0, 27.0, 28.0),
        };

        for (idx, line) in lines.iter().enumerate() {
            let y = base_y + (idx as f32) * line_step;
            let fitted = fit_font_size(line, font_size, 122.0);
            svg.push_str(&format!(
                r##"<text x="72" y="{y:.1}" text-anchor="middle" font-family="{face_font}" font-weight="600" font-size="{fitted:.1}" fill="#eef5ff">{}</text>"##,
                xml_escape(line)
            ));
        }

        if show_badge {
            let badge_text = if keys_display.len() > 14 {
                format!("{}…", &keys_display[..13])
            } else {
                keys_display
            };
            let badge_size = fit_font_size(&badge_text, 14.0, 114.0);
            svg.push_str(&format!(
                r##"<rect x="14" y="109" width="116" height="23" rx="6" fill="{accent}" fill-opacity="0.18" stroke="{accent}" stroke-opacity="0.65" stroke-width="1.5"/>"##
            ));
            svg.push_str(&format!(
                r##"<text x="72" y="125.5" text-anchor="middle" font-family="{mono_font}" font-weight="700" font-size="{badge_size:.1}" fill="{accent}">{}</text>"##,
                xml_escape(&badge_text)
            ));
        }

        svg.push_str("</svg>");
        self.render_svg_str(&svg).unwrap_or_else(|| self.black())
    }

    fn resolve_bundle_file(&self, relative: &str) -> Option<PathBuf> {
        let rel = relative.trim_start_matches('/');
        let direct = self.bundle_dir.join(rel);
        if direct.is_file() {
            return Some(direct);
        }
        for suffix in ["@2x.png", ".png", ".svg"] {
            let candidate = self.bundle_dir.join(format!("{rel}{suffix}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    #[must_use]
    pub fn bundle_dir(&self) -> &Path {
        &self.bundle_dir
    }
}

/// Scales any `Pixmap` to an opaque `80×80` tile composited over black.
#[must_use]
pub fn scale_to_tile(src: &Pixmap) -> Pixmap {
    let size = u32::from(TILE_SIZE);
    let mut dst = Pixmap::new(size, size).expect("80x80 pixmap allocation");
    dst.fill(Color::BLACK);
    let sx = size as f32 / src.width().max(1) as f32;
    let sy = size as f32 / src.height().max(1) as f32;
    let paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: tiny_skia::BlendMode::SourceOver,
        quality: tiny_skia::FilterQuality::Bilinear,
    };
    dst.draw_pixmap(0, 0, src.as_ref(), &paint, Transform::from_scale(sx, sy), None);
    dst
}

/// Converts an opaque `80×80` `Pixmap` into `12,800` bytes of RGB565 little-endian pixels.
#[must_use]
pub fn pixmap_to_rgb565(pixmap: &Pixmap) -> Arc<[u8]> {
    let mut out = Vec::with_capacity(pixmap.pixels().len() * 2);
    for px in pixmap.pixels() {
        // Surface was filled with opaque black first, so premultiplied channels == straight RGB.
        let r = u16::from(px.red() >> 3);
        let g = u16::from(px.green() >> 2);
        let b = u16::from(px.blue() >> 3);
        let rgb565 = (r << 11) | (g << 5) | b;
        out.extend_from_slice(&rgb565.to_le_bytes());
    }
    Arc::from(out)
}

fn pixmap_to_tile(pixmap: &Pixmap) -> RenderedTile {
    let rgb565 = pixmap_to_rgb565(pixmap);
    let png_bytes = pixmap.encode_png().unwrap_or_default();
    let png_data_url = Arc::from(format!(
        "data:image/png;base64,{}",
        STANDARD.encode(&png_bytes)
    ));
    RenderedTile {
        rgb565,
        png_data_url,
    }
}

fn draw_border(pixmap: &mut Pixmap, color: Rgb) {
    let mut pb = PathBuilder::new();
    let inset = 2.5;
    let extent = f32::from(TILE_SIZE) - inset * 2.0;
    if let Some(rect) = Rect::from_xywh(inset, inset, extent, extent) {
        pb.push_rect(rect);
    }
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(color.r, color.g, color.b, 255);
        let stroke = Stroke {
            width: 5.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
    let _ = FillRule::Winding;
}

fn sanitize_hex<'a>(hex: &'a str, fallback: &'a str) -> &'a str {
    let s = hex.trim();
    if s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
        s
    } else {
        fallback
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn fit_font_size(text: &str, max_size: f32, max_width: f32) -> f32 {
    let w = sc_streamdeck::render::font::width(text, max_size);
    if w <= max_width || w <= 0.1 {
        max_size
    } else {
        (max_size * (max_width / w)).max(10.0)
    }
}

fn split_label_lines(text: &str, max_chars_single: usize) -> Vec<String> {
    if text.len() <= max_chars_single || !text.contains(' ') {
        return vec![text.to_owned()];
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 2 {
        return vec![text.to_owned()];
    }
    let mid = text.len() / 2;
    let mut best_split = 1;
    let mut best_diff = usize::MAX;
    for i in 1..words.len() {
        let left_len = words[..i].join(" ").len();
        let diff = left_len.abs_diff(mid);
        if diff < best_diff {
            best_diff = diff;
            best_split = i;
        }
    }
    vec![words[..best_split].join(" "), words[best_split..].join(" ")]
}

/// Extracts inner SVG markup from a Star Citizen icon file and places it centered inside an
/// `<svg x=".." y=".." width=".." height="..">` tinted in `accent`.
fn embed_tinted_svg_icon(raw: &str, accent: &str, x: f32, y: f32, size: f32) -> Option<String> {
    let start = raw.find("<svg")?;
    let open_end = raw[start..].find('>')? + start;
    let close = raw.rfind("</svg>")?;
    if close <= open_end {
        return None;
    }
    let header = &raw[start..=open_end];
    let inner = &raw[open_end + 1..close];
    let view_box = extract_attr(header, "viewBox").unwrap_or_else(|| {
        let w = extract_attr(header, "width").unwrap_or_else(|| "100".to_owned());
        let h = extract_attr(header, "height").unwrap_or_else(|| "100".to_owned());
        format!(
            "0 0 {} {}",
            w.trim_end_matches("px"),
            h.trim_end_matches("px")
        )
    });

    // Tint white/black/currentColor fills and strokes to our accent color
    let tinted = inner
        .replace("currentColor", accent)
        .replace("#ffffff", accent)
        .replace("#FFFFFF", accent)
        .replace("#fff", accent)
        .replace("#FFF", accent)
        .replace("fill=\"white\"", &format!("fill=\"{accent}\""))
        .replace("stroke=\"white\"", &format!("stroke=\"{accent}\""));

    Some(format!(
        r#"<svg x="{x:.1}" y="{y:.1}" width="{size:.1}" height="{size:.1}" viewBox="{view_box}" fill="{accent}">{tinted}</svg>"#
    ))
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let idx = tag.find(&needle)?;
    let rest = &tag[idx + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb565_encoding_matches_expected_primaries() {
        let mut pix = Pixmap::new(3, 1).unwrap();
        let pixels = pix.pixels_mut();
        pixels[0] = tiny_skia::PremultipliedColorU8::from_rgba(255, 0, 0, 255).unwrap();
        pixels[1] = tiny_skia::PremultipliedColorU8::from_rgba(0, 255, 0, 255).unwrap();
        pixels[2] = tiny_skia::PremultipliedColorU8::from_rgba(0, 0, 255, 255).unwrap();

        let encoded = pixmap_to_rgb565(&pix);
        assert_eq!(encoded.len(), 6);
        // Red: 0xF800 LE -> [0x00, 0xF8]
        assert_eq!(&encoded[0..2], &[0x00, 0xF8]);
        // Green: 0x07E0 LE -> [0xE0, 0x07]
        assert_eq!(&encoded[2..4], &[0xE0, 0x07]);
        // Blue: 0x001F LE -> [0x1F, 0x00]
        assert_eq!(&encoded[4..6], &[0x1F, 0x00]);
    }

    #[test]
    fn scales_144x144_png_to_80x80_rgb565_tile() {
        let mut big = Pixmap::new(144, 144).unwrap();
        big.fill(Color::from_rgba8(0, 255, 0, 255));
        let png = big.encode_png().unwrap();

        let renderer = TileRenderer::new(PathBuf::from("."));
        let tile = renderer.render_png_bytes(&png, None).unwrap();
        assert_eq!(tile.rgb565.len(), TILE_BYTES);
        assert_eq!(&tile.rgb565[0..2], &[0xE0, 0x07]);
    }

    #[test]
    fn renders_hotkey_tile_to_valid_80x80_rgb565() {
        let renderer = TileRenderer::new(PathBuf::from("."));
        let tile = renderer.render_hotkey_tile("LASER HI/LO", "Alt+4", None, "#f59e0b", "#0b1220", true);
        assert_eq!(tile.rgb565.len(), TILE_BYTES);
        assert!(tile.png_data_url.starts_with("data:image/png;base64,"));
        // Verify it actually drew non-black pixels (frame, text, badge)
        assert!(tile.rgb565.iter().any(|&b| b != 0));
    }
}
