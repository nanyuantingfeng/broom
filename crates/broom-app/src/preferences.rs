//! Light, dark, or whatever the system uses; the app's language; whether it keeps a Dock icon
//! while it lives only in the menu bar.

use std::sync::atomic::{AtomicU8, Ordering};

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, rgb};
use objc2_app_kit::{NSAppearance, NSApplication};
use objc2_foundation::{NSArray, NSBundle, NSDictionary, NSString, NSUserDefaults};

use disk_core::fmt::l;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    System,
    Light,
    Dark,
}

pub const APPEARANCE_KEY: &str = "appearance";

impl Appearance {
    pub fn title(&self) -> String {
        match self {
            Appearance::System => l("跟随系统", "System"),
            Appearance::Light => l("浅色", "Light"),
            Appearance::Dark => l("深色", "Dark"),
        }
    }

    pub const ALL: [Appearance; 3] = [Appearance::System, Appearance::Light, Appearance::Dark];

    pub fn saved() -> Appearance {
        match defaults_string(APPEARANCE_KEY).as_deref() {
            Some("light") => Appearance::Light,
            Some("dark") => Appearance::Dark,
            _ => Appearance::System,
        }
    }

    pub fn save(&self) {
        match self {
            Appearance::System => NSUserDefaults::standardUserDefaults()
                .removeObjectForKey(&NSString::from_str(APPEARANCE_KEY)),
            _ => unsafe {
                NSUserDefaults::standardUserDefaults().setObject_forKey(
                    Some(&NSString::from_str(self.raw())),
                    &NSString::from_str(APPEARANCE_KEY),
                )
            },
        }
    }

    fn raw(&self) -> &'static str {
        match self {
            Appearance::System => "system",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
        }
    }

    /// Applies to every window at once, keeping AppKit and GPUI theme in sync.
    pub fn apply(a: Appearance, cx: &mut App) {
        let named = match a {
            Appearance::System => None,
            Appearance::Light => {
                NSAppearance::appearanceNamed(&NSString::from_str("NSAppearanceNameAqua"))
            }
            Appearance::Dark => {
                NSAppearance::appearanceNamed(&NSString::from_str("NSAppearanceNameDarkAqua"))
            }
        };
        NSApplication::sharedApplication(mS()).setAppearance(named.as_deref());
        match a {
            Appearance::System => Theme::sync_system_appearance(None, cx),
            Appearance::Light => Theme::change(ThemeMode::Light, None, cx),
            Appearance::Dark => Theme::change(ThemeMode::Dark, None, cx),
        }
        apply_brand_tokens(cx);
    }
}

/// Refines GPUI's default theme with crisp macOS-native blue accents and clean neutral surfaces.
pub fn apply_brand_tokens(cx: &mut App) {
    Theme::update(cx, |theme| {
        let (primary, hover, active, fg) = if theme.mode.is_dark() {
            (
                Hsla::from(rgb(0x0a84ff)),
                Hsla::from(rgb(0x3399ff)),
                Hsla::from(rgb(0x0071e3)),
                Hsla::from(rgb(0xffffff)),
            )
        } else {
            (
                Hsla::from(rgb(0x007aff)),
                Hsla::from(rgb(0x0066d6)),
                Hsla::from(rgb(0x0055b3)),
                Hsla::from(rgb(0xffffff)),
            )
        };
        theme.colors.primary = primary;
        theme.colors.primary_hover = hover;
        theme.colors.primary_active = active;
        theme.colors.primary_foreground = fg;
        theme.colors.button_primary = primary;
        theme.colors.button_primary_hover = hover;
        theme.colors.button_primary_active = active;
        theme.colors.button_primary_foreground = fg;
        theme.tokens.primary = primary.into();
        theme.tokens.button_primary = primary.into();
        theme.tokens.button_primary_hover = hover.into();
        theme.tokens.button_primary_active = active.into();
        theme.colors.slider_bar = primary;
        theme.colors.slider_thumb = fg;
        theme.tokens.slider_bar = primary.into();
        theme.tokens.slider_thumb = fg.into();
        if theme.mode.is_dark() {
            theme.colors.background = Hsla::from(rgb(0x16181e));
            theme.colors.sidebar = Hsla::from(rgb(0x1c1e26));
            theme.colors.sidebar_border = Hsla::from(rgb(0x2e323d));
            theme.colors.border = Hsla::from(rgb(0x2e323d));
            theme.colors.muted = Hsla::from(rgb(0x252832));
            theme.colors.secondary = Hsla::from(rgb(0x242833));
            theme.colors.accent = Hsla::from(rgb(0x2c313e));
        } else {
            theme.colors.background = Hsla::from(rgb(0xfafbfd));
            theme.colors.sidebar = Hsla::from(rgb(0xf2f4f9));
            theme.colors.sidebar_border = Hsla::from(rgb(0xe2e6ee));
            theme.colors.border = Hsla::from(rgb(0xe3e7ef));
            theme.colors.muted = Hsla::from(rgb(0xedf0f6));
            theme.colors.secondary = Hsla::from(rgb(0xf4f6fa));
            theme.colors.accent = Hsla::from(rgb(0xe9edf5));
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    System,
    Zh,
    En,
}

pub const LANGUAGES_KEY: &str = "AppleLanguages";

impl Language {
    pub const ALL: [Language; 3] = [Language::System, Language::Zh, Language::En];

    pub fn title(&self) -> String {
        match self {
            Language::System => l("跟随系统", "System"),
            Language::Zh => "简体中文".to_string(),
            Language::En => "English".to_string(),
        }
    }

    /// macOS reads a per-app choice from `AppleLanguages` in the app's own preferences at
    /// launch, so a change shows after the app reopens. The `broom` command keeps following the system.
    pub fn saved() -> Language {
        first_language(bundle_persistent_domain()).map_or(Language::System, |l| {
            if l.starts_with("zh") {
                Language::Zh
            } else {
                Language::En
            }
        })
    }

    pub fn save(&self) {
        let d = NSUserDefaults::standardUserDefaults();
        let key = NSString::from_str(LANGUAGES_KEY);
        // SAFETY: plain Foundation calls.
        unsafe {
            match self {
                Language::System => d.removeObjectForKey(&key),
                Language::Zh => d.setObject_forKey(
                    Some(&*NSArray::from_retained_slice(&[NSString::from_str(
                        "zh-Hans",
                    )])),
                    &key,
                ),
                Language::En => d.setObject_forKey(
                    Some(&*NSArray::from_retained_slice(&[NSString::from_str("en")])),
                    &key,
                ),
            }
        }
    }

    /// Applies the selected language immediately across the engine, menus, tray, and all open windows.
    pub fn apply(lang: Language, cx: &mut App) {
        let effective = match lang {
            Language::Zh => Some(true),
            Language::En => Some(false),
            Language::System => global_domain_is_chinese(),
        };
        disk_core::fmt::set_language_override(effective);
        cx.set_menus(crate::app_menus());
        crate::menubar::refresh_now();
        cx.refresh_windows();
    }
}

fn global_domain_is_chinese() -> Option<bool> {
    let domain = NSUserDefaults::standardUserDefaults()
        .persistentDomainForName(&NSString::from_str("NSGlobalDomain"));
    first_language(domain).map(|l| l.starts_with("zh"))
}

fn defaults_string(key: &str) -> Option<String> {
    NSUserDefaults::standardUserDefaults()
        .stringForKey(&NSString::from_str(key))
        .map(|s| s.to_string())
}

/// The app's own persistent domain: the dictionary System Settings writes `AppleLanguages` into.
fn bundle_persistent_domain() -> Option<Domain> {
    let id = bundle_id()?;
    NSUserDefaults::standardUserDefaults().persistentDomainForName(&NSString::from_str(&id))
}

type Domain = objc2::rc::Retained<NSDictionary<NSString>>;

fn first_language(domain: Option<Domain>) -> Option<String> {
    let arr = domain?
        .objectForKey(&NSString::from_str(LANGUAGES_KEY))
        .and_then(|o| o.downcast::<NSArray>().ok())?;
    let first = arr.firstObject()?;
    first
        .downcast::<NSString>()
        .ok()
        .map(|s| s.to_string())
}

pub fn bundle_id() -> Option<String> {
    // SAFETY: plain Foundation calls.
    NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|s| s.to_string())
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.file_stem().map(|n| n.to_string_lossy().into_owned()))
        })
}

/// Whether Broom keeps a Dock icon while it lives only in the menu bar.
///
/// macOS keeps a regular app's Dock icon even when every window is minimized or closed, and
/// this app already has a menu bar item. Switching the activation policy to `.accessory`
/// while no ordinary window is on screen removes the Dock icon; switching back to `.regular`
/// when one returns puts it back. The choice is stored, so it survives a relaunch.
pub struct DockIcon;

pub const DOCK_ICON_KEY: &str = "hideDockIconWhenMinimized";

impl DockIcon {
    pub fn enabled() -> bool {
        NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(DOCK_ICON_KEY))
    }

    pub fn set_enabled(on: bool) {
        NSUserDefaults::standardUserDefaults()
            .setBool_forKey(on, &NSString::from_str(DOCK_ICON_KEY));
    }
}

/// Persisted window glass opacity percentage (`5..=100`, default `88`).
/// Lower values let more blurred desktop wallpaper shine through; `100` renders fully opaque.
pub struct WindowOpacity;

pub const WINDOW_OPACITY_KEY: &str = "windowOpacity";

/// Sentinel meaning the in-memory atomic cache has not yet been seeded from `NSUserDefaults`.
const OPACITY_UNINITIALIZED: u8 = 0;
static CACHED_OPACITY_PCT: AtomicU8 = AtomicU8::new(OPACITY_UNINITIALIZED);

impl WindowOpacity {
    pub const MIN_PCT: u8 = 5;
    pub const MAX_PCT: u8 = 100;
    pub const DEFAULT_PCT: u8 = 88;

    pub fn clamp_pct(pct: u8) -> u8 {
        pct.clamp(Self::MIN_PCT, Self::MAX_PCT)
    }

    pub fn saved_pct() -> u8 {
        let defaults = NSUserDefaults::standardUserDefaults();
        let key = NSString::from_str(WINDOW_OPACITY_KEY);
        if defaults.objectForKey(&key).is_none() {
            return Self::DEFAULT_PCT;
        }
        let raw = defaults.integerForKey(&key);
        Self::clamp_pct(raw.clamp(Self::MIN_PCT as isize, Self::MAX_PCT as isize) as u8)
    }

    /// Lock-free current opacity percentage for render paths.
    pub fn current_pct() -> u8 {
        let cached = CACHED_OPACITY_PCT.load(Ordering::Relaxed);
        if cached != OPACITY_UNINITIALIZED {
            return cached;
        }
        let loaded = Self::saved_pct();
        CACHED_OPACITY_PCT.store(loaded, Ordering::Relaxed);
        loaded
    }

    /// Perceptually balanced glass density factor (`~0.02..=1.0`) mapped from `current_pct()`.
    /// Uses a mild power curve (`t^1.35`) so dragging across `5%..=100%` feels visually uniform
    /// from crystal-clear glass to deep smoked glass to solid opaque.
    pub fn optical() -> f32 {
        let pct = Self::current_pct();
        if pct >= Self::MAX_PCT {
            return 1.0;
        }
        (f32::from(pct) / 100.0).powf(1.35)
    }

    /// Updates the in-memory value and refreshes all open windows immediately for smooth dragging.
    pub fn set_live(pct: u8, cx: &mut App) {
        let clamped = Self::clamp_pct(pct);
        if CACHED_OPACITY_PCT.swap(clamped, Ordering::Relaxed) != clamped {
            cx.refresh_windows();
        }
    }

    /// Persists the chosen opacity percentage to `NSUserDefaults`.
    pub fn save(pct: u8) {
        let clamped = Self::clamp_pct(pct);
        CACHED_OPACITY_PCT.store(clamped, Ordering::Relaxed);
        NSUserDefaults::standardUserDefaults().setInteger_forKey(
            isize::from(clamped),
            &NSString::from_str(WINDOW_OPACITY_KEY),
        );
    }
}

/// The main-thread marker GPUI runs on.
#[allow(non_snake_case)]
fn mS() -> objc2::MainThreadMarker {
    // SAFETY: every caller runs on the main thread, as GPUI requires of all UI code.
    unsafe { objc2::MainThreadMarker::new_unchecked() }
}
