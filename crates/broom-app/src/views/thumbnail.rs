//! Bounded, zero-leak cached macOS app icons (direct 64x64 BGRA CoreGraphics rasterization)
//! and small file thumbnails, with crisp fallback symbol tiles.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::assets::IconName;
use gpui_kit::*;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo,
};

use crate::views::components::icon_px;

const ICON_PX: usize = 64;
const MAX_ICON_CACHE: usize = 128;
const MAX_THUMB_CACHE: usize = 64;

static ICON_CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<RenderImage>>>>> = OnceLock::new();
static THUMB_CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<RenderImage>>>>> = OnceLock::new();

/// Whether the path exists (an app that is gone shows a fallback tile instead).
pub fn exists(path: &str) -> bool {
    disk_core::paths::exists(path)
}

/// Converts a decoded `image::RgbaImage` into GPUI's BGRA `RenderImage`.
fn rgba_to_render_image(mut img: image::RgbaImage) -> Option<Arc<RenderImage>> {
    for px in img.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
}

/// Loads and caches Finder's real icon for an app or file path on macOS.
pub fn cached_app_icon(path: &str) -> Option<Arc<RenderImage>> {
    let cache = ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(path)
    {
        return hit.clone();
    }
    let decoded = decode_nsworkspace_icon(path);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= MAX_ICON_CACHE {
            guard.clear();
        }
        guard.insert(path.to_string(), decoded.clone());
    }
    decoded
}

/// Rasterizes Finder's icon directly into a 64x64 BGRA8 bitmap (16 KB) inside an autorelease pool,
/// avoiding multi-megabyte 1024x1024 TIFF encoding/decoding and AppKit autorelease leaks.
fn decode_nsworkspace_icon(path: &str) -> Option<Arc<RenderImage>> {
    objc2::rc::autoreleasepool(|_| {
        let icon = objc2_app_kit::NSWorkspace::sharedWorkspace()
            .iconForFile(&objc2_foundation::NSString::from_str(path));
        let mut proposed = CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(ICON_PX as f64, ICON_PX as f64),
        );
        // SAFETY: `proposed` is a valid mutable rect; nil context/hints are documented by AppKit.
        let cg_img = unsafe {
            icon.CGImageForProposedRect_context_hints(&mut proposed, None, None)
        }?;
        let space = CGColorSpace::new_device_rgb()?;
        let mut buf = vec![0u8; ICON_PX * ICON_PX * 4];
        let bitmap_info =
            CGImageByteOrderInfo::Order32Little.0 | CGImageAlphaInfo::PremultipliedFirst.0;
        // SAFETY: `buf` lives longer than `ctx` and has exact length `ICON_PX * ICON_PX * 4`.
        let ctx = unsafe {
            CGBitmapContextCreate(
                buf.as_mut_ptr().cast(),
                ICON_PX,
                ICON_PX,
                8,
                ICON_PX * 4,
                Some(&space),
                bitmap_info,
            )
        }?;
        let draw_rect = CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(ICON_PX as f64, ICON_PX as f64),
        );
        CGContext::draw_image(Some(&ctx), draw_rect, Some(&cg_img));
        drop(ctx);
        let rgba = image::RgbaImage::from_raw(ICON_PX as u32, ICON_PX as u32, buf)?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
    })
}

/// An app's icon: real Finder icon when present, or a polished initial-letter tile in demo mode.
pub fn app_icon_tile(
    path: &Option<String>,
    fallback_name: &str,
    side: Pixels,
    demo: bool,
) -> AnyElement {
    if !demo
        && let Some(p) = path
        && exists(p)
        && let Some(render_img) = cached_app_icon(p)
    {
        return div()
            .size(side)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(gpui_kit::img(render_img).size(side).rounded(px(6.)))
            .into_any_element();
    }
    let name = path
        .as_deref()
        .map(disk_core::paths::last_component)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name);
    let clean = name.strip_suffix(".app").unwrap_or(name);
    let hue = (clean
        .bytes()
        .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32))
        % 360) as f32
        / 360.0;
    let color = hsla(hue, 0.58, 0.52, 1.0);
    let initial = clean
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string());
    div()
        .size(side)
        .flex_shrink_0()
        .rounded(px(6.))
        .bg(color)
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(white())
                .child(initial),
        )
        .into_any_element()
}

/// Lucide icon for a large-file category id (e.g. `"large:video"` -> `IconName::Clapperboard`).
pub fn large_file_icon(id: &str) -> IconName {
    match id.strip_prefix("large:").unwrap_or(id) {
        "installer" => IconName::Disc,
        "vm" => IconName::Monitor,
        "video" => IconName::Clapperboard,
        "audio" => IconName::Activity,
        "archive" => IconName::FileArchive,
        "model" => IconName::Cpu,
        "app" => IconName::AppWindowMac,
        _ => IconName::FileBox,
    }
}

/// A file's thumbnail: cached small decoded image if readable, otherwise a tinted Lucide symbol tile.
pub fn file_thumbnail(
    path: &Option<String>,
    side: Pixels,
    icon: IconName,
    tint: Rgba,
) -> AnyElement {
    if let Some(p) = path
        && let Some(render_img) = cached_thumb(p)
    {
        return div()
            .size(side)
            .flex_shrink_0()
            .rounded(px(6.))
            .overflow_hidden()
            .child(gpui_kit::img(render_img).size(side))
            .into_any_element();
    }
    div()
        .size(side)
        .flex_shrink_0()
        .rounded(px(7.))
        .bg(tint.opacity(0.14))
        .flex()
        .items_center()
        .justify_center()
        .child(icon_px(icon, side * 0.55, tint.into()))
        .into_any_element()
}

fn cached_thumb(path: &str) -> Option<Arc<RenderImage>> {
    // Only decode modest-sized image files (<= 32 MB) to avoid memory spikes on giant RAW/PSD/PNGs.
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())?;
    if !matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff"
    ) {
        return None;
    }
    let cache = THUMB_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(path)
    {
        return hit.clone();
    }
    let decoded = std::fs::metadata(path)
        .ok()
        .filter(|m| m.len() <= 32 * 1024 * 1024)
        .and_then(|_| image::ImageReader::open(path).ok())
        .and_then(|r| r.decode().ok())
        .and_then(|img| rgba_to_render_image(img.thumbnail(64, 64).to_rgba8()));
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= MAX_THUMB_CACHE {
            guard.clear();
        }
        guard.insert(path.to_string(), decoded.clone());
    }
    decoded
}
