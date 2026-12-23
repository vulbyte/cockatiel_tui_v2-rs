use std::collections::HashMap;
use std::path::Path;

use ratatui::style::Color;
use serde::Deserialize;

/// The legacy color file (`color_config.json`): the three per-window /
/// per-status / per-platform colour maps at the TOP level.
#[derive(Debug, Deserialize, Default)]
struct ColorFile {
    #[serde(default)]
    borders: HashMap<String, String>,
    #[serde(default)]
    status: HashMap<String, String>,
    #[serde(default)]
    platforms: HashMap<String, String>,
}

/// The `colorscheme` object inside the TUI's own `config.json`.
///
/// Same three maps as the legacy file, plus the scalar accent keys. Every
/// scalar is held as a `String` (not a `Color`) so the blank-vs-set rule can be
/// applied at merge time: a blank value means "use the built-in default" (see
/// [`default_colors`]), a set value is parsed with [`parse_color`].
#[derive(Debug, Deserialize, Default)]
struct ColorScheme {
    #[serde(default)]
    primary: String,
    #[serde(default)]
    secondary: String,
    #[serde(default)]
    background: String,
    #[serde(default, rename = "active-border", alias = "active_border")]
    active_border: String,
    #[serde(default, rename = "inactive-border", alias = "inactive_border")]
    inactive_border: String,
    #[serde(default)]
    borders: HashMap<String, String>,
    #[serde(default)]
    status: HashMap<String, String>,
    #[serde(default)]
    platforms: HashMap<String, String>,
}

/// The slice of the TUI's `config.json` that carries colours. Unknown keys are
/// ignored, so this never fights the rest of the TUI config.
#[derive(Debug, Deserialize, Default)]
struct TuiConfigColorFile {
    #[serde(default)]
    colorscheme: ColorScheme,
}

#[derive(Debug, Clone)]
pub struct ColorConfig {
    pub borders: HashMap<String, Color>,
    pub status: HashMap<String, Color>,
    /// ONLY the explicit `colorscheme.status` / legacy status overrides, kept
    /// separate so the chart palette can beat a built-in default while an
    /// operator override still beats the chart.
    pub status_overrides: HashMap<String, Color>,
    /// The effective platform palette: built-in defaults merged with any
    /// explicit overrides.
    pub platforms: HashMap<String, Color>,
    /// ONLY the explicit `colorscheme.platforms` / legacy platform overrides.
    /// Kept separate so a module-provided colour can beat a built-in default
    /// while an operator override still beats the module.
    pub platform_overrides: HashMap<String, Color>,
    /// The app's primary accent (active chrome such as the focused pane
    /// header). Set by `colorscheme.primary`; blank leaves the built-in default.
    pub primary: Color,
    /// The app's secondary accent (section headers). Set by
    /// `colorscheme.secondary`; blank leaves the built-in default.
    pub secondary: Color,
    /// The app / terminal background. `Color::Reset` (the default) leaves the
    /// terminal's own background in place; a set value paints the root.
    pub background: Color,
    /// An explicit `colorscheme.active-border`. When set it overrides the
    /// per-window name-derived hue; when `None` (blank) the active border is
    /// derived from the window name (see [`ColorConfig::active_border_color`]).
    pub active_border: Option<Color>,
    /// An explicit `colorscheme.inactive-border`. When set it is THE unfocused
    /// window border; when `None` (blank) the `borders` map decides (falling
    /// back to [`Color::DarkGray`]).
    pub inactive_border: Option<Color>,
}

fn parse_color(s: &str) -> Color {
    let s = s.trim();
    // `#rrggbb` truecolor (terminals without truecolor will approximate it).
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 && hex.is_ascii() {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                return Color::Rgb(r, g, b);
            }
        }
    }
    match s.to_lowercase().as_str() {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" | "purple" => Color::Magenta,
        "cyan" => Color::Cyan,
        "white" => Color::White,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "darkgrey" => Color::DarkGray,
        "lightred" => Color::LightRed,
        "lightgreen" => Color::LightGreen,
        "lightyellow" => Color::LightYellow,
        "lightblue" => Color::LightBlue,
        "lightmagenta" => Color::LightMagenta,
        "lightcyan" => Color::LightCyan,
        "orange" => Color::Indexed(208),
        "pink" => Color::Indexed(205),
        "brown" => Color::Indexed(130),
        _ => {
            if let Ok(n) = s.parse::<u8>() {
                Color::Indexed(n)
            } else {
                Color::White
            }
        }
    }
}

/// Parse a colour value, treating a blank (`""`, or whitespace) as "not set".
/// This is the blank-vs-set rule: a blank value falls back to the built-in
/// default rather than being parsed into some accidental colour.
fn parse_opt(s: &str) -> Option<Color> {
    if s.trim().is_empty() {
        None
    } else {
        Some(parse_color(s))
    }
}

/// Merge a set of string colour maps over `colors`. Blank values are skipped —
/// absence in the map (or a blank entry) means "keep the built-in default".
fn apply_maps(
    colors: &mut ColorConfig,
    borders: &HashMap<String, String>,
    status: &HashMap<String, String>,
    platforms: &HashMap<String, String>,
) {
    for (k, v) in borders {
        if let Some(c) = parse_opt(v) {
            colors.borders.insert(k.clone(), c);
        }
    }
    for (k, v) in status {
        if let Some(c) = parse_opt(v) {
            colors.status.insert(k.clone(), c);
            colors.status_overrides.insert(k.clone(), c);
        }
    }
    for (k, v) in platforms {
        if let Some(c) = parse_opt(v) {
            // Platform colours are drawn into the chart by whichever terminal
            // is attached, so a truecolor hex override is reduced to the
            // nearest xterm-256 entry rather than assuming truecolor support.
            let c = terminal_safe(c);
            colors.platforms.insert(k.clone(), c);
            // Record explicitness separately: this map is only ever populated
            // from operator config, never from the built-in defaults.
            colors.platform_overrides.insert(k.clone(), c);
        }
    }
}

/// Reduce a truecolor value to the nearest xterm-256 entry. Named/indexed
/// colours already have a terminal-safe meaning and pass through unchanged.
fn terminal_safe(c: Color) -> Color {
    match c {
        Color::Rgb(r, g, b) => nearest_xterm256(r, g, b),
        other => other,
    }
}

/// The six levels of the xterm-256 colour cube.
fn cube_level(i: u8) -> u8 {
    match i {
        0 => 0,
        1 => 95,
        2 => 135,
        3 => 175,
        4 => 215,
        _ => 255,
    }
}

/// The closest xterm-256 palette entry to an RGB triple, by squared Euclidean
/// distance over the 6x6x6 colour cube (16-231) and the 24-step grayscale ramp
/// (232-255). The 16 system colours are deliberately excluded: their values are
/// terminal-defined, so they would make the mapping non-deterministic.
pub fn nearest_xterm256(r: u8, g: u8, b: u8) -> Color {
    let dist = |cr: u8, cg: u8, cb: u8| -> u32 {
        let dr = r as i32 - cr as i32;
        let dg = g as i32 - cg as i32;
        let db = b as i32 - cb as i32;
        (dr * dr + dg * dg + db * db) as u32
    };

    let mut best_index: u8 = 16;
    let mut best_dist = u32::MAX;
    for ri in 0..6u8 {
        for gi in 0..6u8 {
            for bi in 0..6u8 {
                let d = dist(cube_level(ri), cube_level(gi), cube_level(bi));
                if d < best_dist {
                    best_dist = d;
                    best_index = 16 + 36 * ri + 6 * gi + bi;
                }
            }
        }
    }
    for i in 0..24u8 {
        let v = 8 + 10 * i;
        let d = dist(v, v, v);
        if d < best_dist {
            best_dist = d;
            best_index = 232 + i;
        }
    }
    Color::Indexed(best_index)
}

/// Parse a module-provided hex colour (`#rrggbb`, or bare `rrggbb`) into the
/// nearest xterm-256 entry. Empty and malformed values return `None`.
fn parse_module_hex(s: &str) -> Option<Color> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(nearest_xterm256(r, g, b))
}

/// Load the colour config for the TUI.
///
/// `config_path` is the TUI's OWN `config.json`. Colours come from two places,
/// merged in this order over the built-in [`default_colors`]:
///
/// 1. the **legacy** `color_config.json` sitting beside it (so existing configs
///    keep working), then
/// 2. the `colorscheme` object in `config.json` itself, which WINS.
///
/// Merging (rather than replacing) means a config that omits a key — or
/// predates a newly-added status like `building` — still gets a sensible
/// default instead of falling back to white.
pub fn load_colors(config_path: &Path) -> ColorConfig {
    let mut colors = default_colors();

    // 1. Legacy `color_config.json` in the same directory. A bare/empty path
    //    (used by tests) has no directory, so it reads only defaults.
    if let Some(dir) = config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let legacy_path = dir.join("color_config.json");
        if let Ok(content) = std::fs::read_to_string(&legacy_path) {
            if let Ok(file) = serde_json::from_str::<ColorFile>(&content) {
                apply_maps(&mut colors, &file.borders, &file.status, &file.platforms);
            }
        }
    }

    // 2. The new `colorscheme` object in the TUI's config.json — applied last,
    //    so it wins over the legacy file.
    if let Ok(content) = std::fs::read_to_string(config_path) {
        if let Ok(file) = serde_json::from_str::<TuiConfigColorFile>(&content) {
            let cs = file.colorscheme;
            apply_maps(&mut colors, &cs.borders, &cs.status, &cs.platforms);
            if let Some(c) = parse_opt(&cs.primary) {
                colors.primary = c;
            }
            if let Some(c) = parse_opt(&cs.secondary) {
                colors.secondary = c;
            }
            if let Some(c) = parse_opt(&cs.background) {
                colors.background = c;
            }
            colors.active_border = parse_opt(&cs.active_border);
            colors.inactive_border = parse_opt(&cs.inactive_border);
        }
    }
    colors
}

pub fn default_colors() -> ColorConfig {
    let mut borders = HashMap::new();
    borders.insert("inactive".to_string(), Color::DarkGray);
    borders.insert("logo".to_string(), Color::Indexed(208));
    borders.insert("log".to_string(), Color::Yellow);
    borders.insert("db_platforms".to_string(), Color::Magenta);
    borders.insert("modules".to_string(), Color::Cyan);
    borders.insert("hotkey_bar".to_string(), Color::Green);
    borders.insert("chart".to_string(), Color::Blue);
    borders.insert("prompts".to_string(), Color::Magenta);
    borders.insert("users".to_string(), Color::LightCyan);
    borders.insert("stream_manager".to_string(), Color::LightGreen);
    borders.insert("user_management".to_string(), Color::LightMagenta);

    let mut status = HashMap::new();
    status.insert("online".to_string(), Color::Green);
    status.insert("connected".to_string(), Color::Green);
    status.insert("starting".to_string(), Color::Yellow);
    // A module mid-build: a muted dark pastel blue (#779ecb) so it reads as
    // "working, not ready yet" and is distinct from the yellow lifecycle
    // states around it.
    status.insert("building".to_string(), Color::Rgb(119, 158, 203));
    status.insert("restarting".to_string(), Color::Yellow);
    status.insert("offline".to_string(), Color::Indexed(236));
    status.insert("stopped".to_string(), Color::Yellow);
    status.insert("disconnected".to_string(), Color::Yellow);
    status.insert("error".to_string(), Color::LightRed);
    status.insert("crashed".to_string(), Color::Red);

    let mut platforms = HashMap::new();
    // Fallback palette only: an adapter's manifest `color` wins, then an
    // operator `colorscheme.platforms` override wins over that. These defaults
    // are the real brand colours reduced to the nearest xterm-256 entry (the
    // same terminal-safe rule the module colours use).
    platforms.insert("twitch".to_string(), nearest_xterm256(0x91, 0x46, 0xFF));
    platforms.insert("youtube".to_string(), nearest_xterm256(0xFF, 0x00, 0x00));
    platforms.insert("kick".to_string(), nearest_xterm256(0x53, 0xFC, 0x18));
    platforms.insert("discord".to_string(), nearest_xterm256(0x58, 0x65, 0xF2));
    platforms.insert("picarto".to_string(), nearest_xterm256(0x35, 0xA7, 0x74));

    ColorConfig {
        borders,
        status,
        status_overrides: HashMap::new(),
        platforms,
        // No operator overrides in the built-in palette.
        platform_overrides: HashMap::new(),
        // The app's accent pair: the active chrome is cyan, section headers are
        // magenta. Both are the colours the UI already used before they became
        // configurable, so a blank `colorscheme` changes nothing.
        primary: Color::Cyan,
        secondary: Color::Magenta,
        // `Reset` = leave the terminal's own background alone.
        background: Color::Reset,
        active_border: None,
        inactive_border: None,
    }
}

/// The HSV hue (degrees, 0-360) for a window name's first ASCII letter:
/// `a`→0° (red) … `z`→300° (magenta), evenly spaced across a–z. `None` when the
/// first character is not an ASCII letter.
fn hue_from_name(name: &str) -> Option<f32> {
    let c = name.chars().next()?;
    if !c.is_ascii_alphabetic() {
        return None;
    }
    let idx = (c.to_ascii_lowercase() as u8 - b'a') as f32;
    Some(idx / 25.0 * 300.0)
}

/// HSV(h, 1.0, 1.0) → RGB, with `h` in degrees. The full-saturation / full-value
/// case only needs the hue sector and the second-largest channel.
fn hsv_to_rgb(h: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0);
    let c = 1.0_f32;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    (to_u8(r), to_u8(g), to_u8(b))
}

impl ColorConfig {
    /// The UNFOCUSED border colour for a window.
    ///
    /// An explicit `colorscheme.inactive-border` is the operator's chosen
    /// unfocused border and wins; otherwise the window's `borders` entry is
    /// used, falling back to dark gray when the window has no entry.
    pub fn border_color(&self, window_name: &str) -> Color {
        match self.borders.get(window_name) {
            // The `inactive` pseudo-window IS "the default unfocused border",
            // so an explicit `inactive-border` replaces it rather than being
            // ignored.
            Some(c) if window_name == "inactive" => self.inactive_border.unwrap_or(*c),
            Some(c) => *c,
            None => self.inactive_border.unwrap_or(Color::DarkGray),
        }
    }

    /// The FOCUSED border colour for a window.
    ///
    /// An explicit `colorscheme.active-border` wins outright. Otherwise the
    /// colour is a hue derived from the window's NAME: the first ASCII letter
    /// maps `a`→red (0°) … `z`→magenta (300°), so each window has its own
    /// stable, recognisable focus colour. A name whose first char is not an
    /// ASCII letter falls back to gray.
    /// The focused window's border colour. Callers pass the window's DISPLAYED
    /// TITLE (e.g. "message chart", not the internal "chart"), so the hue
    /// matches the name the operator actually reads. An explicit `active-border`
    /// overrides the name-derived hue.
    pub fn active_border_color(&self, window_name: &str) -> Color {
        if let Some(c) = self.active_border {
            return c;
        }
        match hue_from_name(window_name) {
            Some(h) => {
                let (r, g, b) = hsv_to_rgb(h);
                Color::Rgb(r, g, b)
            }
            None => Color::Gray,
        }
    }

    pub fn status_color(&self, status: &str) -> Color {
        // Precedence: operator override > chart palette > built-in default.
        if let Some(c) = self.status_overrides.get(status) {
            return *c;
        }
        if let Some(c) = crate::rank_chart::chart().status_color(status) {
            return c;
        }
        if let Some(c) = self.status.get(status) {
            *c
        } else {
            Color::White
        }
    }

    pub fn platform_color(&self, platform: &str) -> Color {
        // Precedence: operator override > chart palette > built-in default.
        if let Some(c) = self.platform_overrides.get(platform) {
            return *c;
        }
        if let Some(c) = crate::rank_chart::chart().platform_color(platform) {
            // Platforms are drawn into the chart area, so keep the same
            // terminal-safe (nearest xterm-256) rule as the defaults.
            return terminal_safe(c);
        }
        if let Some(c) = self.platforms.get(platform) {
            *c
        } else {
            Color::White
        }
    }

    /// Resolve a platform's chart colour with the precedence
    /// **operator override > module-provided colour > chart palette > built-in
    /// default**.
    ///
    /// `module_color` is the module's own hex string; empty or malformed values
    /// are ignored so they cannot accidentally override a sane default.
    pub fn resolve_platform_color(&self, platform: &str, module_color: &str) -> Color {
        if let Some(c) = self.platform_overrides.get(platform) {
            return *c;
        }
        if let Some(c) = parse_module_hex(module_color) {
            return c;
        }
        self.platform_color(platform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_config_path(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ckt-colors-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        (dir.clone(), dir.join(name))
    }

    #[test]
    fn parse_color_supports_hex_and_named() {
        assert_eq!(parse_color("#779ecb"), Color::Rgb(119, 158, 203));
        assert_eq!(parse_color("#FFFFFF"), Color::Rgb(255, 255, 255));
        assert_eq!(parse_color(" cyan "), Color::Cyan);
        // A malformed value falls back to white rather than panicking.
        assert_eq!(parse_color("not-a-color"), Color::White);
        assert_eq!(parse_color("#zzzzzz"), Color::White);
    }

    #[test]
    fn active_border_hue_follows_the_first_letter() {
        let colors = default_colors();
        assert_eq!(
            colors.active_border_color("a"),
            Color::Rgb(255, 0, 0),
            "a must map to red (hue 0)"
        );
        assert_eq!(
            colors.active_border_color("z"),
            Color::Rgb(255, 0, 255),
            "z must map to magenta (hue 300)"
        );
        let mid = colors.active_border_color("modules");
        match mid {
            Color::Rgb(r, g, b) => {
                assert!(
                    r < 255 && g > 0 && b > 0 && b < 255,
                    "a middle letter must land strictly between red and magenta: {mid:?}"
                );
            }
            other => panic!("a letter must produce an Rgb hue, got {other:?}"),
        }
        assert_eq!(
            colors.active_border_color("_engine"),
            Color::Gray,
            "a non-letter first char falls back to gray"
        );
        // b is one step in (1/25 of the way): ~12 degrees, a red-orange.
        assert_eq!(colors.active_border_color("b"), Color::Rgb(255, 51, 0));
    }

    #[test]
    fn explicit_active_border_overrides_the_name_hue() {
        let mut colors = default_colors();
        colors.active_border = Some(Color::Blue);
        assert_eq!(colors.active_border_color("a"), Color::Blue);
    }

    #[test]
    fn explicit_inactive_border_overrides_the_borders_map() {
        let mut colors = default_colors();
        colors.inactive_border = Some(Color::Yellow);
        assert_eq!(colors.border_color("inactive"), Color::Yellow);
        assert_eq!(colors.border_color("not-a-window"), Color::Yellow);
    }

    #[test]
    fn colorscheme_blank_means_default_and_set_means_custom() {
        let (dir, path) = temp_config_path("config.json");
        // Blank scalars and empty maps: pure defaults.
        std::fs::write(
            &path,
            r#"{"colorscheme":{"primary":"","secondary":"","background":"","active-border":"","inactive-border":"","borders":{},"status":{},"platforms":{}}}"#,
        )
        .unwrap();
        let colors = load_colors(&path);
        let defaults = default_colors();
        assert_eq!(colors.primary, defaults.primary, "blank primary -> default");
        assert_eq!(colors.secondary, defaults.secondary, "blank secondary -> default");
        assert_eq!(colors.background, Color::Reset, "blank background -> reset");
        assert_eq!(colors.active_border, None, "blank active-border -> name hue");
        assert_eq!(colors.inactive_border, None, "blank inactive-border -> map");
        assert_eq!(
            colors.borders.get("modules"),
            Some(&Color::Cyan),
            "an empty borders map keeps the default entry"
        );

        // Set scalars and map entries: the custom colours.
        std::fs::write(
            &path,
            r##"{"colorscheme":{"primary":"#112233","secondary":"yellow","background":"#000000","active-border":"red","inactive-border":"blue","borders":{"modules":"green"}}}"##,
        )
        .unwrap();
        let colors = load_colors(&path);
        assert_eq!(colors.primary, Color::Rgb(0x11, 0x22, 0x33));
        assert_eq!(colors.secondary, Color::Yellow);
        assert_eq!(colors.background, Color::Rgb(0, 0, 0));
        assert_eq!(colors.active_border, Some(Color::Red));
        assert_eq!(colors.inactive_border, Some(Color::Blue));
        assert_eq!(colors.borders.get("modules"), Some(&Color::Green));
        assert_eq!(
            colors.status_color("building"),
            Color::Rgb(119, 158, 203),
            "a status missing from the colorscheme still gets its default"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nearest_xterm256_maps_rgb_into_the_palette() {
        assert_eq!(nearest_xterm256(0, 0, 0), Color::Indexed(16));
        assert_eq!(nearest_xterm256(255, 255, 255), Color::Indexed(231));
        assert_eq!(nearest_xterm256(255, 0, 0), Color::Indexed(196));
        assert_eq!(nearest_xterm256(0, 255, 0), Color::Indexed(46));
        assert_eq!(nearest_xterm256(0, 0, 255), Color::Indexed(21));
        // A near-gray lands on the grayscale ramp rather than a cube cell.
        match nearest_xterm256(128, 128, 128) {
            Color::Indexed(i) => assert!((232..=255).contains(&i), "got {i}"),
            other => panic!("expected an indexed colour, got {other:?}"),
        }
        // Every result is in the usable palette range.
        for r in [0u8, 1, 64, 127, 200, 255] {
            for g in [0u8, 30, 128, 255] {
                for b in [0u8, 99, 180, 255] {
                    match nearest_xterm256(r, g, b) {
                        Color::Indexed(i) => assert!((16..=255).contains(&i), "{i}"),
                        other => panic!("expected Indexed, got {other:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn platform_defaults_are_the_brand_colours_in_xterm256() {
        let colors = default_colors();
        for (platform, rgb) in [
            ("twitch", (0x91, 0x46, 0xFF)),
            ("youtube", (0xFF, 0x00, 0x00)),
            ("kick", (0x53, 0xFC, 0x18)),
            ("discord", (0x58, 0x65, 0xF2)),
            ("picarto", (0x35, 0xA7, 0x74)),
        ] {
            assert_eq!(
                colors.platform_color(platform),
                nearest_xterm256(rgb.0, rgb.1, rgb.2),
                "{platform} fallback must use its brand colour"
            );
        }
    }

    #[test]
    fn platform_colour_precedence_is_config_then_module_then_default() {
        let mut colors = default_colors();
        // Module colour beats the built-in default.
        assert_eq!(
            colors.resolve_platform_color("twitch", "#ff0000"),
            Color::Indexed(196)
        );
        // Invalid/empty module colours fall back to the default.
        assert_eq!(
            colors.resolve_platform_color("twitch", ""),
            nearest_xterm256(0x91, 0x46, 0xFF)
        );
        assert_eq!(
            colors.resolve_platform_color("twitch", "not-a-hex"),
            nearest_xterm256(0x91, 0x46, 0xFF)
        );
        // An explicit operator override beats the module colour.
        colors.platform_overrides.insert("twitch".to_string(), Color::Cyan);
        colors.platforms.insert("twitch".to_string(), Color::Cyan);
        assert_eq!(
            colors.resolve_platform_color("twitch", "#ff0000"),
            Color::Cyan
        );
        // The defaults themselves are NOT recorded as overrides.
        let defaults = default_colors();
        assert!(defaults.platform_overrides.is_empty());
        assert_eq!(
            defaults.platform_color("twitch"),
            nearest_xterm256(0x91, 0x46, 0xFF)
        );
    }

    #[test]
    fn apply_maps_records_only_explicit_platform_overrides() {
        let (dir, path) = temp_config_path("config.json");
        std::fs::write(
            &path,
            r##"{"colorscheme":{"platforms":{"twitch":"#00ff00"}}}"##,
        )
        .unwrap();
        let colors = load_colors(&path);
        assert_eq!(
            colors.platform_overrides.get("twitch"),
            Some(&Color::Indexed(46)),
            "a config hex override is reduced to the nearest xterm-256 entry"
        );
        assert!(
            !colors.platform_overrides.contains_key("youtube"),
            "a built-in default must not count as an explicit override"
        );
        assert_eq!(
            colors.resolve_platform_color("youtube", "#ff0000"),
            Color::Indexed(196),
            "a module colour beats the built-in youtube default"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_color_config_is_honored_and_colorscheme_wins() {
        let (dir, path) = temp_config_path("config.json");
        // The legacy file beside the TUI config.json.
        std::fs::write(
            dir.join("color_config.json"),
            r#"{"status":{"connected":"red"},"borders":{"modules":"yellow"}}"#,
        )
        .unwrap();
        // The new colorscheme overrides `modules` but says nothing about
        // `connected`, so the legacy value for `connected` must survive.
        std::fs::write(
            &path,
            r#"{"colorscheme":{"borders":{"modules":"green"}}}"#,
        )
        .unwrap();
        let colors = load_colors(&path);
        assert_eq!(
            colors.status_color("connected"),
            Color::Red,
            "the legacy color_config.json is still read"
        );
        assert_eq!(
            colors.borders.get("modules"),
            Some(&Color::Green),
            "the colorscheme wins over the legacy file"
        );

        // A missing file is pure defaults.
        let colors = load_colors(&dir.join("nope.json"));
        assert_eq!(colors.status_color("building"), Color::Rgb(119, 158, 203));
        // ...but a sibling legacy file is still picked up.
        std::fs::write(dir.join("color_config.json"), r#"{"status":{"building":"blue"}}"#).unwrap();
        let colors = load_colors(&dir.join("nope.json"));
        assert_eq!(colors.status_color("building"), Color::Blue);
        let _ = std::fs::remove_dir_all(&dir);
    }

}
