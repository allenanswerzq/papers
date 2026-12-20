use crate::deps::*;

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

const TEXT_FLOOR: f64 = 4.5;
const MUTED_FLOOR: f64 = 3.0;
const SURFACE_FLOOR: f64 = 1.4;
const MID_LUMINANCE: f64 = 0.179;
const BISECTION_STEPS: usize = 18;
const SHELL_DEFAULT_PIXELS: f64 = 12.0;
const DEBOUNCE_MS: u64 = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
    };

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn parse_hex(s: &str) -> Option<Self> {
        let hex = s.trim().strip_prefix('#')?;
        if hex.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    pub fn to_rgba_css(self, alpha: f64) -> String {
        format!(
            "rgba({}, {}, {}, {:.3})",
            self.r,
            self.g,
            self.b,
            alpha.clamp(0.0, 1.0)
        )
    }

    pub fn luminance(self) -> f64 {
        fn linear(channel: u8) -> f64 {
            let v = f64::from(channel) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear(self.r) + 0.7152 * linear(self.g) + 0.0722 * linear(self.b)
    }
}

pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let la = a.luminance();
    let lb = b.luminance();
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 {
        ((f64::from(x) * (1.0 - t) + f64::from(y) * t).round()).clamp(0.0, 255.0) as u8
    };
    Rgb::new(lerp(a.r, b.r), lerp(a.g, b.g), lerp(a.b, b.b))
}

/// Returns ink when it already meets the target contrast against ground, otherwise
/// mixes minimally toward black or white so the rounded 8-bit color meets the floor.
pub fn ensure_ratio(ink: Rgb, ground: Rgb, need: f64) -> Rgb {
    if contrast_ratio(ink, ground) >= need {
        return ink;
    }

    let toward = if ground.luminance() > MID_LUMINANCE {
        Rgb::BLACK
    } else {
        Rgb::WHITE
    };

    let mut low = 0.0;
    let mut high = 1.0;
    let mut best = toward;

    for _ in 0..BISECTION_STEPS {
        let mid = (low + high) / 2.0;
        let candidate = mix(ink, toward, mid);
        if contrast_ratio(candidate, ground) >= need {
            best = candidate;
            high = mid;
        } else {
            low = mid;
        }
    }

    let step: i16 = if toward == Rgb::WHITE { 1 } else { -1 };
    for _ in 0..255 {
        if contrast_ratio(best, ground) >= need {
            break;
        }
        let next = Rgb::new(
            (i16::from(best.r) + step).clamp(0, 255) as u8,
            (i16::from(best.g) + step).clamp(0, 255) as u8,
            (i16::from(best.b) + step).clamp(0, 255) as u8,
        );
        if next == best {
            break;
        }
        best = next;
    }

    best
}

type DarkModeCallback = Rc<dyn Fn(bool)>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Palette {
    pub colors: HashMap<String, Rgb>,
    pub explicit_mode: Option<bool>,
    pub light: bool,
    pub from_omarchy: bool,
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_mode_value(val: &str) -> Option<bool> {
    if val.eq_ignore_ascii_case("light") {
        Some(true)
    } else if val.eq_ignore_ascii_case("dark") {
        Some(false)
    } else {
        None
    }
}

fn resolve_light_mode(
    explicit_mode: Option<bool>,
    has_light_marker: bool,
    colors: &HashMap<String, Rgb>,
) -> bool {
    if let Some(light) = explicit_mode {
        return light;
    }
    if has_light_marker {
        return true;
    }
    colors
        .get("background")
        .or_else(|| colors.get("bg"))
        .or_else(|| colors.get("color0"))
        .is_some_and(|bg| bg.luminance() > MID_LUMINANCE)
}

pub fn parse_colors_toml(content: &str) -> Palette {
    let mut palette = Palette::default();
    let mut legacy_mode = None;

    for raw_line in content.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        let unquoted = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(val)
            .trim();

        if key == "mode" {
            palette.explicit_mode = parse_mode_value(unquoted);
            continue;
        }
        if key == "theme_type" {
            legacy_mode = parse_mode_value(unquoted);
            continue;
        }

        if key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit())
            && let Some(rgb) = Rgb::parse_hex(unquoted)
        {
            palette.colors.insert(key.to_string(), rgb);
        }
    }

    if palette.explicit_mode.is_none() {
        palette.explicit_mode = legacy_mode;
    }
    palette.light = resolve_light_mode(palette.explicit_mode, false, &palette.colors);

    palette
}

pub fn parse_shell_text_scale(content: &str) -> Option<f64> {
    let mut in_font = false;

    for raw_line in content.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_font = line == "[font]";
            continue;
        }
        if !in_font {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        if raw_key.trim() != "base-size" {
            continue;
        }
        if let Ok(pixels) = raw_val.trim().parse::<f64>()
            && pixels > 0.0
        {
            return Some((pixels / SHELL_DEFAULT_PIXELS).clamp(0.75, 1.5));
        }
    }

    None
}

fn fallback_color(key: &str, light: bool) -> Rgb {
    if light {
        return match key {
            "accent" => Rgb::new(0x1C, 0x71, 0xD8),
            "background" => Rgb::new(0xFA, 0xFA, 0xFA),
            "dark_background" => Rgb::new(0xEB, 0xEB, 0xED),
            "darker_background" => Rgb::new(0xDF, 0xDF, 0xE3),
            "lighter_background" => Rgb::new(0xFF, 0xFF, 0xFF),
            "selection" => Rgb::new(0xCB, 0xD5, 0xE1),
            "foreground" => Rgb::new(0x1E, 0x29, 0x3B),
            "bright_foreground" => Rgb::new(0x0F, 0x17, 0x2A),
            "muted" => Rgb::new(0x64, 0x74, 0x8B),
            "red" => Rgb::new(0xE0, 0x1B, 0x24),
            "yellow" => Rgb::new(0xC6, 0x7D, 0x00),
            "green" => Rgb::new(0x26, 0xA2, 0x69),
            "blue" => Rgb::new(0x1C, 0x71, 0xD8),
            "magenta" => Rgb::new(0x81, 0x3D, 0x9C),
            "cyan" => Rgb::new(0x02, 0x84, 0xC7),
            "orange" => Rgb::new(0xE6, 0x61, 0x00),
            _ => Rgb::new(0x66, 0x66, 0x66),
        };
    }

    match key {
        "accent" => Rgb::new(0xFF, 0xD6, 0x0A),
        "background" => Rgb::new(0x16, 0x16, 0x1A),
        "dark_background" => Rgb::new(0x11, 0x11, 0x14),
        "darker_background" => Rgb::new(0x0D, 0x0D, 0x10),
        "lighter_background" => Rgb::new(0x23, 0x23, 0x29),
        "selection" => Rgb::new(0x2A, 0x2A, 0x33),
        "foreground" => Rgb::new(0xC8, 0xC8, 0xD0),
        "bright_foreground" => Rgb::new(0xEC, 0xEC, 0xF1),
        "muted" => Rgb::new(0x56, 0x5F, 0x89),
        "red" => Rgb::new(0xF7, 0x76, 0x8E),
        "yellow" => Rgb::new(0xE0, 0xAF, 0x68),
        "green" => Rgb::new(0x9E, 0xCE, 0x6A),
        "blue" => Rgb::new(0x7A, 0xA2, 0xF7),
        "magenta" => Rgb::new(0xBB, 0x9A, 0xF7),
        "cyan" => Rgb::new(0x7D, 0xCF, 0xFF),
        "orange" => Rgb::new(0xFF, 0x9E, 0x64),
        _ => Rgb::new(0x88, 0x88, 0x88),
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedTheme {
    pub light: bool,
    pub bg: Rgb,
    pub dark_bg: Rgb,
    pub sidebar_bg: Rgb,
    pub surface_bg: Rgb,
    pub surface_fg: Rgb,
    pub fg: Rgb,
    pub bright_fg: Rgb,
    pub secondary_fg: Rgb,
    pub muted: Rgb,
    pub accent: Rgb,
    pub accent_fg: Rgb,
    pub blue: Rgb,
    pub badge_fg: Rgb,
    pub red: Rgb,
    pub yellow: Rgb,
    pub green: Rgb,
    pub selection: Rgb,
    pub radius: u32,
    pub text_scale: f64,
}

impl ResolvedTheme {
    pub fn from_palette(palette: &Palette, radius: u32, text_scale: f64) -> Self {
        let lookup = |key: &str| -> Rgb {
            if let Some(&rgb) = palette.colors.get(key) {
                return rgb;
            }
            if key.ends_with("background")
                && let Some(&bg) = palette
                    .colors
                    .get("background")
                    .or_else(|| palette.colors.get("bg"))
                    .or_else(|| palette.colors.get("color0"))
            {
                return bg;
            }
            if key.ends_with("foreground")
                && let Some(&fg) = palette
                    .colors
                    .get("foreground")
                    .or_else(|| palette.colors.get("fg"))
                    .or_else(|| palette.colors.get("color7"))
            {
                return fg;
            }
            fallback_color(key, palette.light)
        };

        let bg = lookup("background");
        let dark_bg = lookup("dark_background");
        let raw_lighter = lookup("lighter_background");
        let fg = lookup("foreground");
        let bright_fg = lookup("bright_foreground");
        let accent = lookup("accent");
        let blue = lookup("blue");
        let red = lookup("red");
        let yellow = lookup("yellow");
        let green = lookup("green");
        let selection = palette
            .colors
            .get("selection")
            .copied()
            .unwrap_or_else(|| mix(bg, accent, 0.22));

        let lighter_bg = if (raw_lighter.luminance() - bg.luminance()).abs() > 0.004 {
            raw_lighter
        } else {
            mix(bg, fg, 0.08)
        };

        let accent_fg = if accent.luminance() > MID_LUMINANCE {
            Rgb::BLACK
        } else {
            Rgb::WHITE
        };

        let badge_fg = if contrast_ratio(bg, blue) >= TEXT_FLOOR {
            bg
        } else if blue.luminance() > MID_LUMINANCE {
            Rgb::BLACK
        } else {
            Rgb::WHITE
        };

        let secondary_fg = ensure_ratio(mix(bg, fg, 0.68), bg, TEXT_FLOOR);

        let raw_muted = palette
            .colors
            .get("muted")
            .copied()
            .unwrap_or_else(|| {
                if palette.colors.is_empty() {
                    fallback_color("muted", palette.light)
                } else {
                    secondary_fg
                }
            });
        let muted = ensure_ratio(raw_muted, bg, MUTED_FLOOR);

        let surface_base = if palette.light { dark_bg } else { lighter_bg };
        let surface_bg = ensure_ratio(surface_base, bg, SURFACE_FLOOR);
        let surface_fg = ensure_ratio(fg, surface_bg, TEXT_FLOOR);

        let sidebar_bg = if (dark_bg.luminance() - bg.luminance()).abs() > 0.004 {
            dark_bg
        } else {
            bg
        };

        Self {
            light: palette.light,
            bg,
            dark_bg,
            sidebar_bg,
            surface_bg,
            surface_fg,
            fg,
            bright_fg,
            secondary_fg,
            muted,
            accent,
            accent_fg,
            blue,
            badge_fg,
            red,
            yellow,
            green,
            selection,
            radius: radius.min(24),
            text_scale: text_scale.clamp(0.75, 1.5),
        }
    }

    pub fn generate_css(&self) -> String {
        let ctrl_radius = self.radius.min(6);
        let font_px = (12.0 * self.text_scale).round() as u32;
        let font_sm_px = (11.0 * self.text_scale).round() as u32;
        let font_xs_px = (10.0 * self.text_scale).round() as u32;
        let bar_height = (26.0 * self.text_scale).round() as u32;
        let tab_height = (20.0 * self.text_scale).round() as u32;

        let hairline = self.fg.to_rgba_css(0.12);
        let hover = self.fg.to_rgba_css(0.08);
        let active_bg = self.fg.to_rgba_css(0.14);
        let tab_hover = self.blue.to_rgba_css(0.12);
        let tab_close_hover = self.blue.to_rgba_css(0.22);
        let accent_tint = self.accent.to_rgba_css(0.16);
        let accent_border = self.accent.to_rgba_css(0.45);
        let shade = if self.light {
            "rgba(0, 0, 0, 0.08)"
        } else {
            "rgba(0, 0, 0, 0.36)"
        };

        format!(
            ":root {{\n\
             \x20 --window-bg-color: {bg};\n\
             \x20 --window-fg-color: {fg};\n\
             \x20 --view-bg-color: {bg};\n\
             \x20 --view-fg-color: {fg};\n\
             \x20 --headerbar-bg-color: {bg};\n\
             \x20 --headerbar-fg-color: {fg};\n\
             \x20 --headerbar-border-color: {hairline};\n\
             \x20 --headerbar-backdrop-color: {bg};\n\
             \x20 --headerbar-shade-color: transparent;\n\
             \x20 --sidebar-bg-color: {sidebar_bg};\n\
             \x20 --sidebar-fg-color: {fg};\n\
             \x20 --sidebar-backdrop-color: {sidebar_bg};\n\
             \x20 --sidebar-border-color: {hairline};\n\
             \x20 --sidebar-shade-color: transparent;\n\
             \x20 --secondary-sidebar-bg-color: {sidebar_bg};\n\
             \x20 --secondary-sidebar-fg-color: {fg};\n\
             \x20 --card-bg-color: {surface_bg};\n\
             \x20 --card-fg-color: {surface_fg};\n\
             \x20 --card-shade-color: {shade};\n\
             \x20 --dialog-bg-color: {surface_bg};\n\
             \x20 --dialog-fg-color: {surface_fg};\n\
             \x20 --popover-bg-color: {surface_bg};\n\
             \x20 --popover-fg-color: {surface_fg};\n\
             \x20 --thumbnail-bg-color: {surface_bg};\n\
             \x20 --thumbnail-fg-color: {surface_fg};\n\
             \x20 --accent-bg-color: {accent};\n\
             \x20 --accent-fg-color: {accent_fg};\n\
             \x20 --accent-color: {accent};\n\
             \x20 --destructive-bg-color: {red};\n\
             \x20 --destructive-color: {red};\n\
             \x20 --warning-bg-color: {yellow};\n\
             \x20 --warning-color: {yellow};\n\
             \x20 --success-bg-color: {green};\n\
             \x20 --success-color: {green};\n\
             \x20 --shade-color: {shade};\n\
             \x20 --border-color: {hairline};\n\
             \x20 --window-radius: {radius}px;\n\
             \x20 --omarchy-bg: {bg};\n\
             \x20 --omarchy-dark-bg: {dark_bg};\n\
             \x20 --omarchy-sidebar-bg: {sidebar_bg};\n\
             \x20 --omarchy-surface: {surface_bg};\n\
             \x20 --omarchy-surface-fg: {surface_fg};\n\
             \x20 --omarchy-fg: {fg};\n\
             \x20 --omarchy-bright-fg: {bright_fg};\n\
             \x20 --omarchy-secondary-fg: {secondary_fg};\n\
             \x20 --omarchy-muted: {muted};\n\
             \x20 --omarchy-accent: {accent};\n\
             \x20 --omarchy-accent-fg: {accent_fg};\n\
             \x20 --omarchy-accent-tint: {accent_tint};\n\
             \x20 --omarchy-accent-border: {accent_border};\n\
             \x20 --omarchy-blue: {blue};\n\
             \x20 --omarchy-badge-fg: {badge_fg};\n\
             \x20 --omarchy-selection: {selection};\n\
             \x20 --omarchy-hairline: {hairline};\n\
             \x20 --omarchy-hover: {hover};\n\
             \x20 --omarchy-active: {active_bg};\n\
             \x20 --omarchy-tab-hover: {tab_hover};\n\
             \x20 --omarchy-tab-close-hover: {tab_close_hover};\n\
             \x20 --omarchy-radius: {radius}px;\n\
             \x20 --omarchy-ctrl-radius: {ctrl_radius}px;\n\
             \x20 --omarchy-font-size: {font_px}px;\n\
             \x20 --omarchy-font-size-sm: {font_sm_px}px;\n\
             \x20 --omarchy-font-size-xs: {font_xs_px}px;\n\
             \x20 --omarchy-bar-height: {bar_height}px;\n\
             \x20 --omarchy-tab-height: {tab_height}px;\n\
             }}\n\
             window.background {{\n\
             \x20 background-color: var(--omarchy-bg);\n\
             \x20 color: var(--omarchy-fg);\n\
             }}\n\
             popover > contents {{\n\
             \x20 background-color: var(--omarchy-surface);\n\
             \x20 color: var(--omarchy-surface-fg);\n\
             \x20 border: 1px solid var(--omarchy-hairline);\n\
             \x20 border-radius: var(--omarchy-ctrl-radius);\n\
             }}\n\
             tooltip {{\n\
             \x20 background-color: var(--omarchy-surface);\n\
             \x20 color: var(--omarchy-surface-fg);\n\
             \x20 border: 1px solid var(--omarchy-hairline);\n\
             \x20 border-radius: var(--omarchy-ctrl-radius);\n\
             }}\n\
             selection {{\n\
             \x20 background-color: var(--omarchy-selection);\n\
             \x20 color: var(--omarchy-bright-fg);\n\
             }}\n",
            bg = self.bg.to_hex(),
            dark_bg = self.dark_bg.to_hex(),
            sidebar_bg = self.sidebar_bg.to_hex(),
            surface_bg = self.surface_bg.to_hex(),
            surface_fg = self.surface_fg.to_hex(),
            fg = self.fg.to_hex(),
            bright_fg = self.bright_fg.to_hex(),
            secondary_fg = self.secondary_fg.to_hex(),
            muted = self.muted.to_hex(),
            accent = self.accent.to_hex(),
            accent_fg = self.accent_fg.to_hex(),
            blue = self.blue.to_hex(),
            badge_fg = self.badge_fg.to_hex(),
            red = self.red.to_hex(),
            yellow = self.yellow.to_hex(),
            green = self.green.to_hex(),
            selection = self.selection.to_hex(),
            hairline = hairline,
            hover = hover,
            active_bg = active_bg,
            tab_hover = tab_hover,
            tab_close_hover = tab_close_hover,
            accent_tint = accent_tint,
            accent_border = accent_border,
            shade = shade,
            radius = self.radius,
            ctrl_radius = ctrl_radius,
            font_px = font_px,
            font_sm_px = font_sm_px,
            font_xs_px = font_xs_px,
            bar_height = bar_height,
            tab_height = tab_height,
        )
    }
}

fn omarchy_current_dir() -> PathBuf {
    let state_dir = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| glib::home_dir().join(".local/state"));
    state_dir.join("omarchy/current")
}

fn user_shell_toml() -> PathBuf {
    glib::user_config_dir().join("omarchy/shell.toml")
}

fn load_palette_from_disk(current_dir: &Path) -> Option<Palette> {
    let theme_dir = current_dir.join("theme");
    let colors_path = theme_dir.join("colors.toml");
    let has_light_marker = theme_dir.join("light.mode").exists();

    match std::fs::read_to_string(&colors_path) {
        Ok(content) => {
            let mut palette = parse_colors_toml(&content);
            palette.light =
                resolve_light_mode(palette.explicit_mode, has_light_marker, &palette.colors);
            palette.from_omarchy = true;
            Some(palette)
        }
        Err(_) if has_light_marker => Some(Palette {
            light: true,
            from_omarchy: true,
            ..Palette::default()
        }),
        Err(_) => None,
    }
}

fn system_prefers_dark() -> bool {
    gdk::Display::default()
        .map(|display| adw::StyleManager::for_display(&display).is_dark())
        .unwrap_or(false)
}

fn fallback_palette(system_dark: bool) -> Palette {
    Palette {
        light: !system_dark,
        ..Palette::default()
    }
}

fn load_text_scale_from_disk(current_dir: &Path) -> f64 {
    if let Ok(content) = std::fs::read_to_string(user_shell_toml())
        && let Some(scale) = parse_shell_text_scale(&content)
    {
        return scale;
    }
    if let Ok(content) = std::fs::read_to_string(current_dir.join("theme/shell.toml"))
        && let Some(scale) = parse_shell_text_scale(&content)
    {
        return scale;
    }
    1.0
}

fn query_hyprland_rounding() -> Option<u32> {
    let output = Command::new("hyprctl")
        .args(["-j", "getoption", "decoration:rounding"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let val = json.get("int")?.as_i64()?;
    if val < 0 {
        return None;
    }
    Some((val as u32).min(24))
}

struct ApplyPlan {
    provider: gtk::CssProvider,
    css: String,
    scheme: adw::ColorScheme,
    notify_dark: Option<bool>,
    listeners: Vec<DarkModeCallback>,
}

struct ThemeRuntime {
    provider: gtk::CssProvider,
    current_dir: PathBuf,
    palette: Palette,
    radius: u32,
    text_scale: f64,
    last_dark: bool,
    monitors: Vec<gio::FileMonitor>,
    debounce_source: Option<glib::SourceId>,
    dark_listeners: Vec<(u64, DarkModeCallback)>,
    next_listener_id: u64,
}

impl ThemeRuntime {
    fn build_apply_plan(&mut self, notify_if_changed: bool) -> ApplyPlan {
        let resolved = ResolvedTheme::from_palette(&self.palette, self.radius, self.text_scale);
        let css = resolved.generate_css();
        let scheme = if !self.palette.from_omarchy {
            adw::ColorScheme::Default
        } else if resolved.light {
            adw::ColorScheme::ForceLight
        } else {
            adw::ColorScheme::ForceDark
        };

        let new_dark = !resolved.light;
        let notify_dark = (notify_if_changed && new_dark != self.last_dark).then_some(new_dark);
        self.last_dark = new_dark;

        let listeners = if notify_dark.is_some() {
            self.dark_listeners
                .iter()
                .map(|(_, cb)| Rc::clone(cb))
                .collect()
        } else {
            Vec::new()
        };

        ApplyPlan {
            provider: self.provider.clone(),
            css,
            scheme,
            notify_dark,
            listeners,
        }
    }

    fn rearm_monitors(&mut self) {
        self.monitors.clear();

        let mut candidates = Vec::new();
        let mut ancestor = self.current_dir.clone();
        while !ancestor.exists() {
            let Some(parent) = ancestor.parent() else {
                break;
            };
            ancestor = parent.to_path_buf();
        }
        candidates.push(ancestor.clone());
        if let Some(parent) = ancestor.parent() {
            candidates.push(parent.to_path_buf());
        }
        candidates.push(self.current_dir.clone());
        candidates.push(self.current_dir.join("theme.generation"));
        candidates.push(self.current_dir.join("theme"));
        candidates.push(self.current_dir.join("theme/colors.toml"));
        candidates.push(self.current_dir.join("theme/light.mode"));
        candidates.push(self.current_dir.join("theme/shell.toml"));

        let user_shell = user_shell_toml();
        if let Some(parent) = user_shell.parent() {
            let mut shell_ancestor = parent.to_path_buf();
            while !shell_ancestor.exists() {
                let Some(p) = shell_ancestor.parent() else {
                    break;
                };
                shell_ancestor = p.to_path_buf();
            }
            candidates.push(shell_ancestor);
            candidates.push(parent.to_path_buf());
        }
        candidates.push(user_shell);

        let mut seen = Vec::new();
        for path in candidates {
            if !path.exists() || seen.contains(&path) {
                continue;
            }
            seen.push(path.clone());
            let file = gio::File::for_path(&path);
            let monitor = if path.is_dir() {
                file.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            } else {
                file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
            };
            if let Ok(monitor) = monitor {
                monitor.connect_changed(|_, _, _, _| {
                    schedule_reload();
                });
                self.monitors.push(monitor);
            }
        }
    }
}

fn execute_apply_plan(plan: ApplyPlan) {
    plan.provider.load_from_string(&plan.css);

    if let Some(display) = gdk::Display::default() {
        adw::StyleManager::for_display(&display).set_color_scheme(plan.scheme);
    }

    if let Some(dark) = plan.notify_dark {
        for cb in plan.listeners {
            cb(dark);
        }
    }
}

thread_local! {
    static THEME_RUNTIME: RefCell<Option<ThemeRuntime>> = const { RefCell::new(None) };
}

fn schedule_reload() {
    THEME_RUNTIME.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(runtime) = borrow.as_mut() else {
            return;
        };
        if let Some(id) = runtime.debounce_source.take() {
            id.remove();
        }
        runtime.debounce_source = Some(glib::timeout_add_local_once(
            Duration::from_millis(DEBOUNCE_MS),
            reload_from_disk,
        ));
    });
}

fn reload_from_disk() {
    let plan = THEME_RUNTIME.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let runtime = borrow.as_mut()?;
        runtime.debounce_source = None;

        match load_palette_from_disk(&runtime.current_dir) {
            Some(palette) => runtime.palette = palette,
            None if runtime.palette.from_omarchy => {
                // omarchy-theme-set deletes theme/ right before moving next-theme/ into place.
                if runtime.current_dir.join("next-theme").exists() {
                    return None;
                }
                runtime.palette = load_palette_from_disk(&runtime.current_dir)
                    .unwrap_or_else(|| fallback_palette(system_prefers_dark()));
            }
            None => runtime.palette = fallback_palette(system_prefers_dark()),
        }

        runtime.text_scale = load_text_scale_from_disk(&runtime.current_dir);
        runtime.rearm_monitors();
        Some(runtime.build_apply_plan(true))
    });

    if let Some(plan) = plan {
        execute_apply_plan(plan);
    }
}

fn update_radius_on_main_thread(new_radius: u32) {
    let plan = THEME_RUNTIME.with(|cell| {
        if let Some(runtime) = cell.borrow_mut().as_mut()
            && runtime.radius != new_radius
        {
            runtime.radius = new_radius;
            return Some(runtime.build_apply_plan(false));
        }
        None
    });

    if let Some(plan) = plan {
        execute_apply_plan(plan);
    }
}

fn on_system_dark_changed(system_dark: bool) {
    let plan = THEME_RUNTIME.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let runtime = borrow.as_mut()?;
        if runtime.palette.from_omarchy || runtime.last_dark == system_dark {
            return None;
        }
        runtime.palette.light = !system_dark;
        Some(runtime.build_apply_plan(true))
    });

    if let Some(plan) = plan {
        execute_apply_plan(plan);
    }
}

fn spawn_hyprland_rounding_watcher() {
    let Ok(sig) = std::env::var("HYPRLAND_INSTANCE_SIGNATURE") else {
        return;
    };
    if sig.is_empty() {
        return;
    }
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let socket_path = PathBuf::from(runtime_dir)
        .join("hypr")
        .join(&sig)
        .join(".socket2.sock");

    std::thread::Builder::new()
        .name("omarchy-hypr-rounding".into())
        .spawn(move || {
            if let Some(radius) = query_hyprland_rounding() {
                glib::MainContext::default().invoke(move || update_radius_on_main_thread(radius));
            }

            let Ok(stream) = UnixStream::connect(&socket_path) else {
                return;
            };
            let reader = BufReader::new(stream);
            for line in reader.lines() {
                let Ok(line) = line else {
                    break;
                };
                if line.starts_with("configreloaded>>")
                    && let Some(radius) = query_hyprland_rounding()
                {
                    glib::MainContext::default()
                        .invoke(move || update_radius_on_main_thread(radius));
                }
            }
        })
        .ok();
}

pub fn init() {
    let Some(display) = gdk::Display::default() else {
        return;
    };

    let already_init = THEME_RUNTIME.with(|cell| cell.borrow().is_some());
    if already_init {
        return;
    }

    let provider = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 10,
    );

    let current_dir = omarchy_current_dir();
    let style_manager = adw::StyleManager::for_display(&display);
    let palette = load_palette_from_disk(&current_dir)
        .unwrap_or_else(|| fallback_palette(style_manager.is_dark()));
    let text_scale = load_text_scale_from_disk(&current_dir);
    let last_dark = !palette.light;

    let mut runtime = ThemeRuntime {
        provider,
        current_dir,
        palette,
        radius: 0,
        text_scale,
        last_dark,
        monitors: Vec::new(),
        debounce_source: None,
        dark_listeners: Vec::new(),
        next_listener_id: 0,
    };

    runtime.rearm_monitors();
    let plan = runtime.build_apply_plan(false);

    THEME_RUNTIME.with(|cell| {
        *cell.borrow_mut() = Some(runtime);
    });

    execute_apply_plan(plan);

    style_manager.connect_dark_notify(|manager| {
        on_system_dark_changed(manager.is_dark());
    });

    spawn_hyprland_rounding_watcher();
}

pub fn is_dark() -> bool {
    THEME_RUNTIME.with(|cell| {
        if let Some(runtime) = cell.borrow().as_ref() {
            runtime.last_dark
        } else {
            system_prefers_dark()
        }
    })
}

pub fn connect_dark_mode_changed<F: Fn(bool) + 'static>(cb: F) -> Option<u64> {
    THEME_RUNTIME.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let runtime = borrow.as_mut()?;
        runtime.next_listener_id += 1;
        let id = runtime.next_listener_id;
        runtime.dark_listeners.push((id, Rc::new(cb)));
        Some(id)
    })
}

pub fn disconnect_dark_mode_changed(id: u64) {
    THEME_RUNTIME.with(|cell| {
        if let Some(runtime) = cell.borrow_mut().as_mut() {
            runtime.dark_listeners.retain(|(entry_id, _)| *entry_id != id);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_colors_toml_dark_and_light() {
        let dark = r##"
            mode = "dark"
            accent = "#e68e0d"
            background = "#121212"
            foreground = "#bebebe"
            muted = "#333333"
            blue = "#e68e0d" # comment after value
        "##;
        let palette = parse_colors_toml(dark);
        assert!(!palette.light);
        assert_eq!(palette.colors.get("accent"), Some(&Rgb::new(0xe6, 0x8e, 0x0d)));
        assert_eq!(palette.colors.get("background"), Some(&Rgb::new(0x12, 0x12, 0x12)));
        assert_eq!(palette.colors.get("blue"), Some(&Rgb::new(0xe6, 0x8e, 0x0d)));

        let light = r##"
            mode = 'light'
            background = '#fafafa'
            foreground = '#202020'
        "##;
        let light_palette = parse_colors_toml(light);
        assert!(light_palette.light);
        assert_eq!(
            light_palette.colors.get("background"),
            Some(&Rgb::new(0xfa, 0xfa, 0xfa))
        );
    }

    #[test]
    fn parses_shell_text_scale() {
        let toml = r#"
            [bar]
            position = "top"

            [font]
            base-size = 15 # scaled up
        "#;
        let scale = parse_shell_text_scale(toml).unwrap();
        assert!((scale - 1.25).abs() < 1e-6);

        let clamped_low = "[font]\nbase-size = 4\n";
        assert!((parse_shell_text_scale(clamped_low).unwrap() - 0.75).abs() < 1e-6);

        let clamped_high = "[font]\nbase-size = 30\n";
        assert!((parse_shell_text_scale(clamped_high).unwrap() - 1.5).abs() < 1e-6);
    }

    #[test]
    fn contrast_floors_hold_for_dim_themes() {
        let toml = r##"
            mode = "dark"
            accent = "#e68e0d"
            background = "#121212"
            lighter_background = "#141414"
            foreground = "#bebebe"
            muted = "#333333"
            blue = "#e68e0d"
        "##;
        let palette = parse_colors_toml(toml);
        let theme = ResolvedTheme::from_palette(&palette, 8, 1.0);

        assert!(contrast_ratio(theme.muted, theme.bg) >= MUTED_FLOOR);
        assert!(contrast_ratio(theme.surface_bg, theme.bg) >= SURFACE_FLOOR);
        assert!(contrast_ratio(theme.surface_fg, theme.surface_bg) >= TEXT_FLOOR);
        assert!(contrast_ratio(theme.secondary_fg, theme.bg) >= TEXT_FLOOR);
        assert!(contrast_ratio(theme.badge_fg, theme.blue) >= TEXT_FLOOR);

        let css = theme.generate_css();
        assert!(css.contains("--window-bg-color: #121212;"));
        assert!(css.contains("--omarchy-blue: #e68e0d;"));
        assert!(css.contains("--omarchy-radius: 8px;"));
        assert!(css.contains("--omarchy-ctrl-radius: 6px;"));
    }

    #[test]
    fn resolves_mode_precedence_and_luminance_fallback() {
        let mode_beats_theme_type = r##"
            mode = "dark"
            theme_type = "light"
            background = "#ffffff"
        "##;
        assert!(!parse_colors_toml(mode_beats_theme_type).light);

        let legacy_theme_type = r##"
            theme_type = "light"
            background = "#121212"
        "##;
        assert!(parse_colors_toml(legacy_theme_type).light);

        let luminance_light = r##"
            background = "#f5f5f5"
            foreground = "#1e293b"
        "##;
        assert!(parse_colors_toml(luminance_light).light);

        let luminance_dark = r##"
            background = "#1a1b26"
            foreground = "#c0caf5"
        "##;
        assert!(!parse_colors_toml(luminance_dark).light);

        let legacy_bg_alias = r##"
            bg = "#fafafa"
            fg = "#1e293b"
        "##;
        assert!(parse_colors_toml(legacy_bg_alias).light);
    }

    #[test]
    fn loads_palette_from_disk_with_light_mode_marker() {
        let unique = format!(
            "papers-omarchy-theme-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        let theme_dir = dir.join("theme");
        std::fs::create_dir_all(&theme_dir).unwrap();

        // Neither colors.toml nor light.mode -> None (non-Omarchy fallback).
        assert!(load_palette_from_disk(&dir).is_none());

        // light.mode marker alone -> light Omarchy palette.
        std::fs::write(theme_dir.join("light.mode"), "").unwrap();
        let marker_only = load_palette_from_disk(&dir).unwrap();
        assert!(marker_only.from_omarchy);
        assert!(marker_only.light);

        // colors.toml without mode + light.mode -> light wins over dark bg.
        std::fs::write(theme_dir.join("colors.toml"), "background = \"#121212\"\n").unwrap();
        let with_marker = load_palette_from_disk(&dir).unwrap();
        assert!(with_marker.from_omarchy);
        assert!(with_marker.light);

        // Explicit mode = "dark" overrides legacy light.mode marker.
        std::fs::write(
            theme_dir.join("colors.toml"),
            "mode = \"dark\"\nbackground = \"#ffffff\"\n",
        )
        .unwrap();
        let explicit_dark = load_palette_from_disk(&dir).unwrap();
        assert!(explicit_dark.from_omarchy);
        assert!(!explicit_dark.light);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn contrast_floors_hold_for_light_fallback_palette() {
        let theme = ResolvedTheme::from_palette(&fallback_palette(false), 8, 1.0);
        assert!(theme.light);
        assert!(contrast_ratio(theme.muted, theme.bg) >= MUTED_FLOOR);
        assert!(contrast_ratio(theme.surface_bg, theme.bg) >= SURFACE_FLOOR);
        assert!(contrast_ratio(theme.surface_fg, theme.surface_bg) >= TEXT_FLOOR);
        assert!(contrast_ratio(theme.secondary_fg, theme.bg) >= TEXT_FLOOR);
        assert!(contrast_ratio(theme.badge_fg, theme.blue) >= TEXT_FLOOR);
    }
}

