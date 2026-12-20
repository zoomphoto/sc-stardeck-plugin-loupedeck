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
        let opts = resvg::usvg::Options::default();
        let tree = resvg::usvg::Tree::from_str(svg, &opts).ok()?;
        let size = tree.size();
        let mut pixmap = Pixmap::new(u32::from(TILE_SIZE), u32::from(TILE_SIZE))?;
        pixmap.fill(Color::BLACK);
        let sx = f32::from(TILE_SIZE) / size.width().max(1.0);
        let sy = f32::from(TILE_SIZE) / size.height().max(1.0);
        resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
        Some(pixmap_to_tile(&pixmap))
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
}
