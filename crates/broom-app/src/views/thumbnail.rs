//! Bounded LRU cached macOS app icons (direct 64x64 BGRA CoreGraphics rasterization)
//! and async off-main-thread file thumbnails, with crisp fallback symbol tiles.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::assets::IconName;
use gpui_kit::*;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo,
};

use crate::views::components::icon_px;

const ICON_PX: usize = 64;
const MAX_ICON_CACHE: usize = 512;
const MAX_THUMB_CACHE: usize = 128;

struct LruImageCache {
    cap: usize,
    tick: u64,
    entries: HashMap<String, (Option<Arc<RenderImage>>, u64)>,
}

impl LruImageCache {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            tick: 0,
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<Option<Arc<RenderImage>>> {
        let entry = self.entries.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        entry.1 = self.tick;
        Some(entry.0.clone())
    }

    fn insert(&mut self, key: String, val: Option<Arc<RenderImage>>) {
        if self.entries.len() >= self.cap && !self.entries.contains_key(&key) {
            // Evict only the oldest 25% so large lists never thrash the entire cache.
            let evict_count = (self.cap / 4).max(1);
            let mut order: Vec<(String, u64)> = self
                .entries
                .iter()
                .map(|(k, (_, t))| (k.clone(), *t))
                .collect();
            order.sort_unstable_by_key(|(_, t)| *t);
            for (old_k, _) in order.into_iter().take(evict_count) {
                self.entries.remove(&old_k);
            }
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(key, (val, self.tick));
    }
}

static ICON_CACHE: OnceLock<Mutex<LruImageCache>> = OnceLock::new();
static THUMB_CACHE: OnceLock<Mutex<LruImageCache>> = OnceLock::new();
static THUMB_IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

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
/// Checks path existence only on cache miss and caches negative hits to avoid per-frame `stat()`.
pub fn cached_app_icon(path: &str) -> Option<Arc<RenderImage>> {
    let cache = ICON_CACHE.get_or_init(|| Mutex::new(LruImageCache::new(MAX_ICON_CACHE)));
    if let Ok(mut guard) = cache.lock()
        && let Some(hit) = guard.get(path)
    {
        return hit;
    }
    let decoded = if exists(path) {
        decode_nsworkspace_icon(path)
    } else {
        None
    };
    if let Ok(mut guard) = cache.lock() {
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
        let cg_img =
            unsafe { icon.CGImageForProposedRect_context_hints(&mut proposed, None, None) }?;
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

/// A file's thumbnail: returns the cached thumbnail immediately if decoded, otherwise triggers
/// background off-main-thread decoding and shows a crisp Lucide symbol tile until ready.
pub fn file_thumbnail<V: 'static>(
    path: &Option<String>,
    side: Pixels,
    icon: IconName,
    tint: Rgba,
    cx: &mut Context<V>,
) -> AnyElement {
    if let Some(p) = path
        && let Some(render_img) = cached_thumb_async(p, cx)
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

fn is_thumb_ext(path: &str) -> bool {
    let Some(ext) = std::path::Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("gif")
        || ext.eq_ignore_ascii_case("webp")
        || ext.eq_ignore_ascii_case("bmp")
        || ext.eq_ignore_ascii_case("tif")
        || ext.eq_ignore_ascii_case("tiff")
}

fn cached_thumb_async<V: 'static>(path: &str, cx: &mut Context<V>) -> Option<Arc<RenderImage>> {
    if !is_thumb_ext(path) {
        return None;
    }
    let cache = THUMB_CACHE.get_or_init(|| Mutex::new(LruImageCache::new(MAX_THUMB_CACHE)));
    if let Ok(mut guard) = cache.lock()
        && let Some(hit) = guard.get(path)
    {
        return hit;
    }
    // Kick off off-main-thread decode once per path and redraw the owning view when ready.
    let in_flight = THUMB_IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
    let should_spawn = in_flight
        .lock()
        .map(|mut set| set.insert(path.to_string()))
        .unwrap_or(false);
    if should_spawn {
        let path_owned = path.to_string();
        cx.spawn(async move |this, cx| {
            let p_bg = path_owned.clone();
            let decoded = cx
                .background_spawn(async move {
                    std::fs::metadata(&p_bg)
                        .ok()
                        .filter(|m| m.len() <= 32 * 1024 * 1024)
                        .and_then(|_| image::ImageReader::open(&p_bg).ok())
                        .and_then(|r| r.decode().ok())
                        .and_then(|img| rgba_to_render_image(img.thumbnail(64, 64).to_rgba8()))
                })
                .await;
            if let Ok(mut guard) = THUMB_CACHE
                .get_or_init(|| Mutex::new(LruImageCache::new(MAX_THUMB_CACHE)))
                .lock()
            {
                guard.insert(path_owned.clone(), decoded.clone());
            }
            if let Ok(mut set) = THUMB_IN_FLIGHT
                .get_or_init(|| Mutex::new(HashSet::new()))
                .lock()
            {
                set.remove(&path_owned);
            }
            if decoded.is_some() {
                this.update(cx, |_, cx| cx.notify()).ok();
            }
        })
        .detach();
    }
    None
}
