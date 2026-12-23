//! The rank chart — the repo-root, streamer-editable mapping of 0-1 rank to a
//! display tier name, shared with the engine and term-chat.
//!
//! Numbers are for logic (the 0-1 rank on the wire); names are for display.
//! Tier order in the file is arbitrary; consumers sort by `min` ascending and
//! a rank maps to the highest tier whose `min <= rank`.

use ratatui::style::Color;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// One tier entry: a display name + the 0-1 rank it starts at.
#[derive(Debug, Clone, Deserialize)]
pub struct RankTier {
    pub name: String,
    pub min: f32,
    /// Optional display colour (`#rrggbb` / `rrggbb`). A missing or malformed
    /// value simply means the consumer keeps its own default styling.
    #[serde(default)]
    pub color: Option<String>,
}

/// Parse a `#rrggbb` / `rrggbb` colour. Anything else (wrong length, non-hex)
/// is tolerated and yields `None`.
fn parse_hex_color(value: &str) -> Option<Color> {
    let hex = value.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}

/// The parsed + sorted chart.
#[derive(Debug, Clone, Default)]
pub struct RankChart {
    tiers: Vec<RankTier>,
    /// Role-tag → `#rrggbb`; the same palette web-control/web-chat use.
    roles: HashMap<String, String>,
    /// Semver part (`major`/`minor`/`patch`) → `#rrggbb`.
    semver: HashMap<String, String>,
    /// Latency band (`fast`/`good`/`warn`/`slow`) → `#rrggbb`.
    time: HashMap<String, String>,
    /// Lifecycle status → `#rrggbb`.
    status: HashMap<String, String>,
    /// Platform → `#rrggbb`.
    platforms: HashMap<String, String>,
}

impl RankChart {
    /// Parse + sort ascending by `min`.
    pub fn from_json(data: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Chart {
            #[serde(default)]
            tiers: Vec<RankTier>,
            #[serde(default)]
            roles: HashMap<String, String>,
            #[serde(default)]
            semver: HashMap<String, String>,
            #[serde(default)]
            time: HashMap<String, String>,
            #[serde(default)]
            status: HashMap<String, String>,
            #[serde(default)]
            platforms: HashMap<String, String>,
        }
        let chart: Chart =
            serde_json::from_str(data).map_err(|e| format!("rank_chart.json parse error: {e}"))?;
        let mut tiers = chart.tiers;
        tiers.sort_by(|a, b| a.min.total_cmp(&b.min));
        Ok(Self {
            tiers,
            roles: chart.roles,
            semver: chart.semver,
            time: chart.time,
            status: chart.status,
            platforms: chart.platforms,
        })
    }

    /// A colour from one of the section maps; missing or malformed → `None`.
    fn mapped_color(map: &HashMap<String, String>, key: &str) -> Option<Color> {
        map.get(key).and_then(|v| parse_hex_color(v))
    }

    /// Colour for a role tag (`user`/`sponsor`/`mod`/`admin`/`owner`).
    pub fn role_color(&self, role: &str) -> Option<Color> {
        Self::mapped_color(&self.roles, role)
    }

    /// Colour for a semver part: 0 = major, 1 = minor, 2 = patch.
    pub fn semver_color(&self, part: usize) -> Option<Color> {
        let key = match part {
            0 => "major",
            1 => "minor",
            2 => "patch",
            _ => return None,
        };
        Self::mapped_color(&self.semver, key)
    }

    /// Colour for a latency band (`fast`/`good`/`warn`/`slow`).
    pub fn time_color(&self, band: &str) -> Option<Color> {
        Self::mapped_color(&self.time, band)
    }

    /// Colour for a lifecycle status.
    pub fn status_color(&self, status: &str) -> Option<Color> {
        Self::mapped_color(&self.status, status)
    }

    /// Colour for a platform.
    pub fn platform_color(&self, platform: &str) -> Option<Color> {
        Self::mapped_color(&self.platforms, platform)
    }

    /// The tier for a 0-1 rank (highest tier with `min <= rank`).
    fn tier_for_rank(&self, rank: f32) -> Option<&RankTier> {
        let mut found = None;
        for t in &self.tiers {
            if rank >= t.min {
                found = Some(t);
            } else {
                break;
            }
        }
        found
    }

    /// The display name for a 0-1 rank (highest tier with `min <= rank`).
    pub fn name_for_rank(&self, rank: f32) -> &str {
        self.tier_for_rank(rank)
            .map(|t| t.name.as_str())
            .unwrap_or("—")
    }

    /// The parsed colour of the highest matching tier, if it has one.
    pub fn color_for_rank(&self, rank: f32) -> Option<Color> {
        self.tier_for_rank(rank)
            .and_then(|t| t.color.as_deref())
            .and_then(parse_hex_color)
    }
}

fn default_chart_path() -> std::path::PathBuf {
    // The environment variable the supervisor injects into children always
    // wins; otherwise the canonical runtime chart — `<root>/rank_chart.json`
    // (installed) or the repo root (legacy) — applies.
    if let Ok(p) = std::env::var("COCKATIEL_RANK_CHART") {
        if !p.is_empty() {
            return std::path::PathBuf::from(p);
        }
    }
    crate::paths::current().rank_chart.clone()
}

/// The loaded chart plus the file mtime it was parsed from, so an edit to
/// `rank_chart.json` is picked up without a restart.
struct ChartState {
    chart: Arc<RankChart>,
    mtime: Option<SystemTime>,
}

static CHART: OnceLock<Mutex<ChartState>> = OnceLock::new();

fn file_mtime() -> Option<SystemTime> {
    std::fs::metadata(default_chart_path())
        .and_then(|m| m.modified())
        .ok()
}

/// The loaded chart. Re-reads `rank_chart.json` whenever its mtime changes, so
/// the module manager and the other rank-styled windows always show the current
/// tier names/colours. A missing/unparseable chart keeps the previous chart (or
/// the default mineral template on first load) so display never breaks mid-edit.
pub fn chart() -> Arc<RankChart> {
    let state = CHART.get_or_init(|| {
        let chart = std::fs::read_to_string(default_chart_path())
            .ok()
            .and_then(|s| RankChart::from_json(&s).ok())
            .unwrap_or_else(default_chart);
        Mutex::new(ChartState {
            chart: Arc::new(chart),
            mtime: file_mtime(),
        })
    });
    let mut guard = state.lock().unwrap();
    let mtime = file_mtime();
    if mtime != guard.mtime {
        if let Some(fresh) = std::fs::read_to_string(default_chart_path())
            .ok()
            .and_then(|s| RankChart::from_json(&s).ok())
        {
            guard.chart = Arc::new(fresh);
        }
        guard.mtime = mtime;
    }
    Arc::clone(&guard.chart)
}

/// The built-in mineral template.
pub fn default_chart() -> RankChart {
    RankChart::from_json(
        r##"{
  "tiers": [
    { "name": "coal",     "min": 0.0, "color": "#696969" },
    { "name": "copper",   "min": 0.1, "color": "#B87333" },
    { "name": "bronze",   "min": 0.2, "color": "#CD7F32" },
    { "name": "silver",   "min": 0.3, "color": "#C0C0C0" },
    { "name": "gold",     "min": 0.4, "color": "#FFD700" },
    { "name": "sapphire", "min": 0.5, "color": "#3B82F6" },
    { "name": "emerald",  "min": 0.6, "color": "#10B981" },
    { "name": "ruby",     "min": 0.7, "color": "#EF4444" },
    { "name": "diamond",  "min": 0.8, "color": "#B9F2FF" },
    { "name": "opal",     "min": 0.9, "color": "#A8E6CF" }
  ],
  "roles": {
    "user": "#808080",
    "sponsor": "#22C55E",
    "mod": "#3B82F6",
    "admin": "#F59E0B",
    "owner": "#FF0000"
  },
  "semver": {
    "major": "#FFA8A8",
    "minor": "#A8E6A8",
    "patch": "#A8C0FF"
  },
  "time": {
    "fast": "#3B82F6",
    "good": "#22C55E",
    "warn": "#EAB308",
    "slow": "#EF4444"
  },
  "status": {
    "online": "#22C55E",
    "connected": "#22C55E",
    "starting": "#EAB308",
    "building": "#779ECB",
    "restarting": "#EAB308",
    "offline": "#3A3A3A",
    "stopped": "#EAB308",
    "disconnected": "#EAB308",
    "error": "#F87171",
    "crashed": "#EF4444"
  },
  "platforms": {
    "twitch": "#9146FF",
    "youtube": "#FF0000",
    "kick": "#53FC18",
    "discord": "#5865F2",
    "picarto": "#35A774"
  }
}"##,
    )
    .expect("built-in mineral template must parse")
}

/// The tier name for a rank.
pub fn tier_name(rank: f32) -> String {
    chart().name_for_rank(rank).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_sorts_and_looks_up_highest_min() {
        let c = RankChart::from_json(
            r#"{"tiers":[
                {"name":"opal","min":0.9},
                {"name":"coal","min":0.0},
                {"name":"silver","min":0.3},
                {"name":"gold","min":0.4}
            ]}"#,
        )
        .unwrap();
        assert_eq!(c.name_for_rank(0.0), "coal");
        assert_eq!(c.name_for_rank(0.29), "coal");
        assert_eq!(c.name_for_rank(0.3), "silver");
        assert_eq!(c.name_for_rank(0.39), "silver");
        assert_eq!(c.name_for_rank(0.4), "gold");
        assert_eq!(c.name_for_rank(0.9), "opal");
        assert_eq!(c.name_for_rank(1.0), "opal");
    }

    #[test]
    fn default_template_is_full_mineral_ladder() {
        let c = default_chart();
        let names: Vec<String> = c.tiers.iter().map(|t| t.name.clone()).collect();
        assert_eq!(
            names,
            vec![
                "coal", "copper", "bronze", "silver", "gold", "sapphire",
                "emerald", "ruby", "diamond", "opal"
            ]
        );
    }

    #[test]
    fn hex_colors_parse_with_or_without_a_hash() {
        assert_eq!(parse_hex_color("#A8E6CF"), Some(Color::Rgb(168, 230, 207)));
        assert_eq!(parse_hex_color("a8e6cf"), Some(Color::Rgb(168, 230, 207)));
        assert_eq!(parse_hex_color("  #B9F2FF  "), Some(Color::Rgb(185, 242, 255)));
        assert_eq!(parse_hex_color("#000000"), Some(Color::Rgb(0, 0, 0)));
    }

    #[test]
    fn malformed_or_absent_colors_are_tolerated() {
        assert_eq!(parse_hex_color(""), None);
        assert_eq!(parse_hex_color("#fff"), None);
        assert_eq!(parse_hex_color("#gggggg"), None);
        assert_eq!(parse_hex_color("not-a-color"), None);
        assert_eq!(parse_hex_color("éééééé"), None);

        let c = RankChart::from_json(
            r##"{"tiers":[
                {"name":"coal","min":0.0},
                {"name":"silver","min":0.3,"color":"#C0C0C0"},
                {"name":"gold","min":0.4,"color":"nope"}
            ]}"##,
        )
        .unwrap();
        // Absent colour -> None.
        assert_eq!(c.color_for_rank(0.0), None);
        // Parsed colour -> Some.
        assert_eq!(c.color_for_rank(0.3), Some(Color::Rgb(192, 192, 192)));
        // Malformed colour on the highest matching tier -> None, never a panic.
        assert_eq!(c.color_for_rank(0.4), None);
    }

    #[test]
    fn color_lookup_uses_the_highest_matching_tier() {
        let c = RankChart::from_json(
            r##"{"tiers":[
                {"name":"opal","min":0.9,"color":"#A8E6CF"},
                {"name":"coal","min":0.0,"color":"#696969"},
                {"name":"silver","min":0.3,"color":"#C0C0C0"},
                {"name":"gold","min":0.4,"color":"#FFD700"}
            ]}"##,
        )
        .unwrap();
        assert_eq!(c.color_for_rank(0.0), Some(Color::Rgb(105, 105, 105)));
        assert_eq!(c.color_for_rank(0.29), Some(Color::Rgb(105, 105, 105)));
        assert_eq!(c.color_for_rank(0.3), Some(Color::Rgb(192, 192, 192)));
        assert_eq!(c.color_for_rank(0.39), Some(Color::Rgb(192, 192, 192)));
        assert_eq!(c.color_for_rank(0.4), Some(Color::Rgb(255, 215, 0)));
        assert_eq!(c.color_for_rank(0.9), Some(Color::Rgb(168, 230, 207)));
        assert_eq!(c.color_for_rank(1.0), Some(Color::Rgb(168, 230, 207)));
    }

    #[test]
    fn section_maps_lookup_colors_and_tolerate_missing_sections() {
        // A chart with only tiers: every section accessor returns None.
        let bare = RankChart::from_json(r#"{"tiers":[]}"#).unwrap();
        assert_eq!(bare.role_color("owner"), None);
        assert_eq!(bare.semver_color(0), None);
        assert_eq!(bare.time_color("fast"), None);
        assert_eq!(bare.status_color("online"), None);
        assert_eq!(bare.platform_color("twitch"), None);

        let c = RankChart::from_json(
            r##"{
                "roles":{"owner":"#FF0000"},
                "semver":{"major":"#FFA8A8","patch":"#A8C0FF"},
                "time":{"fast":"#3B82F6"},
                "status":{"online":"#22C55E"},
                "platforms":{"twitch":"#9146FF"}
            }"##,
        )
        .unwrap();
        assert_eq!(c.role_color("owner"), Some(Color::Rgb(255, 0, 0)));
        assert_eq!(c.role_color("mod"), None);
        assert_eq!(c.semver_color(0), Some(Color::Rgb(255, 168, 168)));
        assert_eq!(c.semver_color(2), Some(Color::Rgb(168, 192, 255)));
        assert_eq!(c.semver_color(1), None);
        assert_eq!(c.semver_color(3), None, "only 0..=2 are meaningful");
        assert_eq!(c.time_color("fast"), Some(Color::Rgb(59, 130, 246)));
        assert_eq!(c.status_color("online"), Some(Color::Rgb(34, 197, 94)));
        assert_eq!(c.platform_color("twitch"), Some(Color::Rgb(145, 70, 255)));
    }

    #[test]
    fn malformed_section_colors_are_ignored() {
        let c = RankChart::from_json(
            r##"{
                "roles":{"owner":"not-a-color"},
                "time":{"fast":"#fff"},
                "platforms":{"twitch":"#gggggg"}
            }"##,
        )
        .unwrap();
        assert_eq!(c.role_color("owner"), None);
        assert_eq!(c.time_color("fast"), None);
        assert_eq!(c.platform_color("twitch"), None);
    }

    #[test]
    fn default_template_includes_section_colors() {
        let c = default_chart();
        assert_eq!(c.role_color("owner"), Some(Color::Rgb(255, 0, 0)));
        assert_eq!(c.role_color("user"), Some(Color::Rgb(128, 128, 128)));
        assert_eq!(c.semver_color(0), Some(Color::Rgb(255, 168, 168)));
        assert_eq!(c.time_color("slow"), Some(Color::Rgb(239, 68, 68)));
        assert_eq!(c.status_color("building"), Some(Color::Rgb(119, 158, 203)));
        assert_eq!(c.platform_color("discord"), Some(Color::Rgb(88, 101, 242)));
    }

    #[test]
    fn default_template_has_a_distinct_readable_color_per_tier() {
        let c = default_chart();
        let mut colors = Vec::new();
        for tier in &c.tiers {
            let color = tier
                .color
                .as_deref()
                .and_then(parse_hex_color)
                .unwrap_or_else(|| panic!("default tier {} must have a valid color", tier.name));
            assert_ne!(color, Color::Reset);
            colors.push(color);
        }
        let unique: std::collections::HashSet<_> = colors.iter().collect();
        assert_eq!(
            unique.len(),
            colors.len(),
            "every default tier needs a distinct colour"
        );
        for rank in [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9] {
            assert!(
                c.color_for_rank(rank).is_some(),
                "rank {rank} must resolve to a default tier colour"
            );
        }
    }
}
