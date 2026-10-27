//! The rank chart — the repo-root, streamer-editable mapping of 0-1 rank to a
//! display tier name, shared with the engine and term-chat.
//!
//! Numbers are for logic (the 0-1 rank on the wire); names are for display.
//! Tier order in the file is arbitrary; consumers sort by `min` ascending and
//! a rank maps to the highest tier whose `min <= rank`.

use ratatui::style::Color;
use serde::Deserialize;
use std::sync::OnceLock;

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
}

impl RankChart {
    /// Parse + sort ascending by `min`.
    pub fn from_json(data: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Chart {
            #[serde(default)]
            tiers: Vec<RankTier>,
        }
        let chart: Chart =
            serde_json::from_str(data).map_err(|e| format!("rank_chart.json parse error: {e}"))?;
        let mut tiers = chart.tiers;
        tiers.sort_by(|a, b| a.min.total_cmp(&b.min));
        Ok(Self { tiers })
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
    // wins; otherwise the runtime-resolved chart (installed `<root>/rank_chart.json`,
    // legacy repo root) applies.
    if let Ok(p) = std::env::var("COCKATIEL_RANK_CHART") {
        if !p.is_empty() {
            return std::path::PathBuf::from(p);
        }
    }
    crate::paths::user_data_dir().join("rank_chart.json")
}

static CHART: OnceLock<RankChart> = OnceLock::new();

/// The loaded chart (cached). Missing/unparseable → the default mineral
/// template so display never breaks.
pub fn chart() -> &'static RankChart {
    CHART.get_or_init(|| {
        std::fs::read_to_string(default_chart_path())
            .ok()
            .and_then(|s| RankChart::from_json(&s).ok())
            .unwrap_or_else(default_chart)
    })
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
  ]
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
