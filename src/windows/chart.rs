use std::collections::{BTreeSet, HashMap};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style, Modifier};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};

use crate::app::{Window};
use crate::hotkeys::{Action, HotkeyConfig};
use crate::colors::ColorConfig;
use crate::db::{ChartTime, GlobalStats};

pub struct ChartWindow {
    pub visible_platforms: HashMap<String, bool>,
    pub hovered_platform: Option<usize>,
    /// The custom time-window input buffer, `Some` while the operator is
    /// typing a window (`5` enters the mode, `Esc` cancels, `Enter` applies).
    pub input: Option<String>,
    /// True after an `Enter` whose buffer failed to parse, so the prompt can
    /// show an `invalid` hint while the operator edits.
    pub input_error: bool,
}

impl ChartWindow {
    pub fn new() -> Self {
        Self {
            visible_platforms: HashMap::new(),
            hovered_platform: None,
            input: None,
            input_error: false,
        }
    }

    /// Every platform the chart knows about, alphabetically. The toolbar and
    /// the stacking both use this order (bottom→top alphabetical).
    fn platform_names(stats: &GlobalStats) -> Vec<String> {
        let mut names: BTreeSet<String> = stats.platform_counts.keys().cloned().collect();
        for bucket in &stats.chart_data {
            names.extend(bucket.counts.keys().cloned());
        }
        names.into_iter().collect()
    }

    /// The module-provided colour for a platform, if any. Adapters are named
    /// `{platform}-adapter`; the suffix is stripped to get the platform name.
    fn module_color<'a>(stats: &'a GlobalStats, platform: &str) -> &'a str {
        let adapter = format!("{platform}-adapter");
        stats
            .module_entries
            .iter()
            .find(|m| {
                m.name == adapter
                    || m.name
                        .strip_suffix("-adapter")
                        .is_some_and(|base| base == platform)
            })
            .map(|m| m.color.as_str())
            .unwrap_or("")
    }

    fn platform_color(
        stats: &GlobalStats,
        colors: &ColorConfig,
        platform: &str,
    ) -> Color {
        colors.resolve_platform_color(platform, Self::module_color(stats, platform))
    }

    fn toolbar_line(&self, stats: &GlobalStats, colors: &ColorConfig) -> Line<'static> {
        let mut spans = vec![Span::styled("  ", Style::default())];

        let platforms = Self::platform_names(stats);
        for (i, platform) in platforms.iter().enumerate() {
            let visible = self.visible_platforms.get(platform).copied().unwrap_or(true);
            let is_hovered = self.hovered_platform == Some(i);
            let platform_color = Self::platform_color(stats, colors, platform);

            let checkbox = if visible { "✓" } else { " " };
            let style = if is_hovered {
                Style::default().fg(platform_color).add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else if visible {
                Style::default().fg(platform_color)
            } else {
                Style::default().fg(Color::DarkGray)
            };

            spans.push(Span::styled(format!("[{}] ", checkbox), style));
            spans.push(Span::styled(format!("{} ", platform), style));
        }

        // Compact window control: current span + the cycle hints.
        spans.push(Span::styled("  ", Style::default()));
        spans.push(Span::styled(
            format!("win [{}] ", stats.chart_time.label()),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled("[[ ]]", Style::default().fg(Color::DarkGray)));

        Line::from(spans)
    }

    /// The custom time-window prompt line, drawn below the toolbar while the
    /// operator is typing. Low-contrast; a failed parse adds a warning hint.
    fn input_prompt_line(&self) -> Line<'static> {
        let buffer = self.input.as_deref().unwrap_or("");
        let mut spans = vec![
            Span::styled("  window: ", Style::default().fg(Color::DarkGray)),
            Span::styled(format!("{}_", buffer), Style::default().fg(Color::White)),
        ];
        if self.input_error {
            spans.push(Span::styled(
                "  invalid",
                Style::default().fg(Color::Yellow),
            ));
        }
        spans.push(Span::styled(
            "  (e.g. 2, 15m, 3h, 2w, all)  Enter=set  Esc=cancel",
            Style::default().fg(Color::DarkGray),
        ));
        Line::from(spans)
    }

    /// Map every chart bucket into a display column. Each cell holds the
    /// visible per-platform counts for that column (alphabetically ordered).
    ///
    /// The engine's domain (`chart_start_ms`/`chart_end_ms`/`chart_bucket_ms`)
    /// decides the mapping. When it is missing/zero (an older engine) the
    /// already-sorted buckets fall back to one column each, scaled to fit.
    fn build_columns(
        stats: &GlobalStats,
        visible: &HashMap<String, bool>,
        width: usize,
    ) -> Vec<Vec<(String, u32)>> {
        if width == 0 {
            return Vec::new();
        }
        let mut bins: Vec<HashMap<String, u32>> = vec![HashMap::new(); width];

        let add = |bins: &mut [HashMap<String, u32>], col: usize, bucket: &crate::db::TimeBucket| {
            if col >= bins.len() {
                return;
            }
            for (platform, count) in &bucket.counts {
                if *count == 0 {
                    continue;
                }
                if !visible.get(platform).copied().unwrap_or(true) {
                    continue;
                }
                let entry = bins[col].entry(platform.clone()).or_insert(0);
                *entry = entry.saturating_add(*count);
            }
        };

        let domain_valid = stats.chart_bucket_ms > 0 && stats.chart_end_ms > stats.chart_start_ms;
        if domain_valid {
            let bucket_ms = stats.chart_bucket_ms as u64;
            let start = stats.chart_start_ms;
            let span = (stats.chart_end_ms - stats.chart_start_ms) as u64;
            let total_buckets = span.div_ceil(bucket_ms);
            for bucket in &stats.chart_data {
                let ts = bucket.timestamp as i64;
                if ts < start {
                    continue;
                }
                let index = (ts - start) as u64 / bucket_ms;
                if index >= total_buckets {
                    continue;
                }
                // The engine normally returns one bucket per requested column.
                // If it returns more than fit, bin them proportionally rather
                // than clipping everything past the right edge.
                let col = if total_buckets > width as u64 {
                    (index.saturating_mul(width as u64) / total_buckets) as usize
                } else {
                    index as usize
                };
                add(&mut bins, col, bucket);
            }
        } else {
            let n = stats.chart_data.len();
            for (i, bucket) in stats.chart_data.iter().enumerate() {
                let col = if n > width { i.saturating_mul(width) / n } else { i };
                add(&mut bins, col, bucket);
            }
        }

        bins.into_iter()
            .map(|bin| {
                let mut entries: Vec<(String, u32)> = bin.into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                entries
            })
            .collect()
    }

    fn column_total(column: &[(String, u32)]) -> u32 {
        column
            .iter()
            .fold(0u32, |acc, (_, count)| acc.saturating_add(*count))
    }

    /// The platform owning the vertical position `position`, accumulating
    /// bottom→top through the alphabetically ordered column. `position` is in
    /// units of messages above the baseline (0..total).
    fn platform_at_position(
        column: &[(String, u32)],
        position: f32,
    ) -> Option<&str> {
        let mut cumulative = 0f32;
        for (platform, count) in column {
            if *count == 0 {
                continue;
            }
            cumulative += *count as f32;
            if position <= cumulative {
                return Some(platform.as_str());
            }
        }
        None
    }

    fn chart_lines(&self, area: Rect, stats: &GlobalStats, colors: &ColorConfig) -> Vec<Line<'static>> {
        let mut lines = Vec::new();

        if stats.chart_data.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("  No data yet", Style::default().fg(Color::DarkGray))));
            return lines;
        }

        let chart_width = area.width.saturating_sub(4) as usize;
        // Leave one row for the axis.
        let chart_height = area.height.saturating_sub(1) as usize;
        if chart_width == 0 || chart_height == 0 {
            return lines;
        }

        let columns = Self::build_columns(stats, &self.visible_platforms, chart_width);
        let max_total = columns
            .iter()
            .map(|c| Self::column_total(c))
            .max()
            .unwrap_or(0)
            .max(1);

        // Rows from top to bottom.
        for row in 0..chart_height {
            let position = (chart_height - row) as f32 - 0.5;
            let position = position / chart_height as f32 * max_total as f32;
            let mut spans = vec![Span::styled("  ", Style::default())];

            for column in &columns {
                let total = Self::column_total(column);
                if total == 0 || (total as f32) < position {
                    spans.push(Span::styled(" ", Style::default()));
                    continue;
                }
                match Self::platform_at_position(column, position) {
                    Some(platform) => {
                        let color = Self::platform_color(stats, colors, platform);
                        spans.push(Span::styled("█", Style::default().fg(color)));
                    }
                    None => spans.push(Span::styled(" ", Style::default())),
                }
            }

            lines.push(Line::from(spans));
        }

        // X-axis
        let mut axis_spans = vec![Span::styled("  └", Style::default().fg(Color::DarkGray))];
        axis_spans.push(Span::styled(
            "─".repeat(chart_width.saturating_sub(1)),
            Style::default().fg(Color::DarkGray),
        ));
        lines.push(Line::from(axis_spans));

        lines
    }
}

impl Window for ChartWindow {

    fn render(&mut self, area: Rect, buf: &mut Buffer, is_active: bool, stats: &GlobalStats, colors: &ColorConfig, hotkeys: &HotkeyConfig, _prompts: &[crate::app::PendingPrompt]) {
        let border_color = if is_active {
            colors.active_border_color("message chart")
        } else {
            colors.border_color("inactive")
        };

        let block = Block::default()
            .title(format!(" message chart [{}] ", stats.chart_time.short_label()))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color));

        let inner = area.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 });

        // Hotkey bar: wrapped to this window's width, so hints are no longer
        // clipped off the right edge on a narrow terminal. `inner` is shadowed
        // with the bar's content rect so the toolbar and chart stop short of any
        // rows the wrapped bar claims.
        let mut hotkey_text = "nav:[h|l|a|d|arrows] win:[[ ]]".to_string();
        hotkey_text.push(' ');
        hotkey_text.push_str(&hotkeys.format_window(
            "chart",
            &["5m", "1h", "6h", "24h", "custom", "toggle", "zoom-in", "zoom-out", "popout"],
        ));
        let hotkey = crate::windows::hotkey_wrap::layout(
            &[(hotkey_text, Style::default().fg(Color::DarkGray))],
            area,
            inner,
        );
        let inner = hotkey.content;

        // Toolbar (top 1 line)
        let toolbar_area = Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        };

        let toolbar = self.toolbar_line(stats, colors);
        let toolbar_para = Paragraph::new(toolbar);
        toolbar_para.render(toolbar_area, buf);

        // Custom-window input prompt (one line below the toolbar) while the
        // operator is typing. The chart shifts down to make room for it.
        let chart_top = if self.input.is_some() && inner.height > 1 {
            let prompt_area = Rect {
                x: inner.x,
                y: inner.y + 1,
                width: inner.width,
                height: 1,
            };
            Paragraph::new(self.input_prompt_line()).render(prompt_area, buf);
            inner.y + 2
        } else {
            inner.y + 1
        };

        // Chart area (below toolbar / prompt)
        let chart_area = Rect {
            x: inner.x,
            y: chart_top,
            width: inner.width,
            height: inner.height.saturating_sub(chart_top - inner.y),
        };

        let chart_lines = self.chart_lines(chart_area, stats, colors);
        let chart_para = Paragraph::new(chart_lines);
        chart_para.render(chart_area, buf);

        // Render border
        block.render(area, buf);

        // Hotkey bar (already wrapped above).
        Paragraph::new(hotkey.lines).render(hotkey.area, buf);
    }

    fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent, area: Rect) -> Option<Action> {
        match mouse.kind {
            crossterm::event::MouseEventKind::Moved => {
                if mouse.row == area.y + 1 && mouse.column >= area.x + 2 {
                    self.hovered_platform = Some(((mouse.column - area.x - 2) / 12) as usize);
                } else {
                    self.hovered_platform = None;
                }
                Some(Action::Noop)
            }
            _ => None,
        }
    }

    fn handle_key(&mut self, key: crossterm::event::KeyEvent, stats: &mut GlobalStats) -> Option<Action> {
        // Custom time-window input mode: capture the typed window until Enter
        // (parse + apply) or Esc (cancel). Every key is consumed here so none
        // of the chart's other bindings fire while typing.
        if self.input.is_some() {
            match key.code {
                crossterm::event::KeyCode::Char(c) => {
                    if let Some(buf) = self.input.as_mut() {
                        buf.push(c);
                    }
                    self.input_error = false;
                }
                crossterm::event::KeyCode::Backspace => {
                    if let Some(buf) = self.input.as_mut() {
                        buf.pop();
                    }
                    self.input_error = false;
                }
                crossterm::event::KeyCode::Esc => {
                    self.input = None;
                    self.input_error = false;
                }
                crossterm::event::KeyCode::Enter => {
                    let parsed = self
                        .input
                        .as_deref()
                        .and_then(crate::db::parse_chart_time);
                    match parsed {
                        Some(t) => {
                            stats.chart_time = t;
                            self.input = None;
                            self.input_error = false;
                        }
                        None => self.input_error = true,
                    }
                }
                _ => {}
            }
            return Some(Action::Noop);
        }

        match key.code {
            crossterm::event::KeyCode::Char('[') => {
                stats.chart_time = stats.chart_time.prev();
                Some(Action::Noop)
            }
            crossterm::event::KeyCode::Char(']') => {
                stats.chart_time = stats.chart_time.next();
                Some(Action::Noop)
            }
            // Compatibility shortcuts for the old fixed windows.
            crossterm::event::KeyCode::Char('1') => {
                stats.chart_time = ChartTime::Secs(5 * 60);
                Some(Action::Noop)
            }
            crossterm::event::KeyCode::Char('2') => {
                stats.chart_time = ChartTime::Secs(3600);
                Some(Action::Noop)
            }
            crossterm::event::KeyCode::Char('3') => {
                stats.chart_time = ChartTime::Secs(6 * 3600);
                Some(Action::Noop)
            }
            crossterm::event::KeyCode::Char('4') => {
                stats.chart_time = ChartTime::Secs(24 * 3600);
                Some(Action::Noop)
            }
            crossterm::event::KeyCode::Char('5') => {
                self.input = Some(String::new());
                self.input_error = false;
                Some(Action::Noop)
            }
            crossterm::event::KeyCode::Char('h')
            | crossterm::event::KeyCode::Char('a')
            | crossterm::event::KeyCode::Left => {
                if let Some(idx) = self.hovered_platform {
                    self.hovered_platform = Some(idx.saturating_sub(1));
                } else if !stats.platform_counts.is_empty() {
                    self.hovered_platform = Some(0);
                }
                Some(Action::Noop)
            }
            crossterm::event::KeyCode::Char('l')
            | crossterm::event::KeyCode::Char('d')
            | crossterm::event::KeyCode::Right => {
                let count = Self::platform_names(stats).len();
                if count == 0 {
                    return Some(Action::Noop);
                }
                let next = match self.hovered_platform {
                    Some(idx) => (idx + 1).min(count.saturating_sub(1)),
                    None => 0,
                };
                self.hovered_platform = Some(next);
                Some(Action::Noop)
            }
            crossterm::event::KeyCode::Enter | crossterm::event::KeyCode::Char(' ') => {
                if let Some(idx) = self.hovered_platform {
                    if let Some(platform) = Self::platform_names(stats).get(idx).cloned() {
                        let visible = self.visible_platforms.get(&platform).copied().unwrap_or(true);
                        self.visible_platforms.insert(platform, !visible);
                    }
                }
                Some(Action::Noop)
            }
            crossterm::event::KeyCode::Char('W') => Some(Action::PopOut("chart".to_string())),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::TimeBucket;

    fn stats_with(domain: (i64, i64, i64), buckets: Vec<(u64, &[(&str, u32)])>) -> GlobalStats {
        let chart_data = buckets
            .into_iter()
            .map(|(ts, counts)| TimeBucket {
                timestamp: ts,
                counts: counts.iter().map(|(p, n)| (p.to_string(), *n)).collect(),
            })
            .collect();
        GlobalStats {
            chart_data,
            chart_start_ms: domain.0,
            chart_end_ms: domain.1,
            chart_bucket_ms: domain.2,
            ..Default::default()
        }
    }

    fn visible_all() -> HashMap<String, bool> {
        HashMap::new()
    }

    #[test]
    fn buckets_map_to_their_display_columns() {
        // 4 columns of 1000ms starting at 10_000.
        let stats = stats_with(
            (10_000, 14_000, 1_000),
            vec![
                (10_000, &[("twitch", 1)]),
                (11_000, &[("twitch", 2)]),
                (12_000, &[("youtube", 3)]),
                (13_000, &[("twitch", 4)]),
            ],
        );
        let cols = ChartWindow::build_columns(&stats, &visible_all(), 4);
        assert_eq!(cols.len(), 4);
        assert_eq!(ChartWindow::column_total(&cols[0]), 1);
        assert_eq!(ChartWindow::column_total(&cols[1]), 2);
        assert_eq!(ChartWindow::column_total(&cols[2]), 3);
        assert_eq!(ChartWindow::column_total(&cols[3]), 4);

        // Out-of-domain buckets are skipped rather than wrapping.
        let stats = stats_with(
            (10_000, 12_000, 1_000),
            vec![
                (9_000, &[("twitch", 9)]),
                (10_000, &[("twitch", 1)]),
                (99_000, &[("twitch", 8)]),
            ],
        );
        let cols = ChartWindow::build_columns(&stats, &visible_all(), 4);
        assert_eq!(ChartWindow::column_total(&cols[0]), 1);
        assert_eq!(ChartWindow::column_total(&cols[1]), 0);
        assert_eq!(ChartWindow::column_total(&cols[2]), 0);
        assert_eq!(ChartWindow::column_total(&cols[3]), 0);
    }

    #[test]
    fn more_buckets_than_columns_are_binned_proportionally() {
        let stats = stats_with(
            (0, 4_000, 1_000),
            vec![
                (0, &[("twitch", 1)]),
                (1_000, &[("twitch", 2)]),
                (2_000, &[("twitch", 3)]),
                (3_000, &[("twitch", 4)]),
            ],
        );
        let cols = ChartWindow::build_columns(&stats, &visible_all(), 2);
        assert_eq!(cols.len(), 2);
        assert_eq!(ChartWindow::column_total(&cols[0]), 3);
        assert_eq!(ChartWindow::column_total(&cols[1]), 7);
    }

    #[test]
    fn hidden_platforms_are_excluded_from_the_columns() {
        let stats = stats_with(
            (0, 2_000, 1_000),
            vec![(0, &[("twitch", 5), ("youtube", 7)])],
        );
        let mut visible = visible_all();
        visible.insert("youtube".to_string(), false);
        let cols = ChartWindow::build_columns(&stats, &visible, 1);
        assert_eq!(cols[0], vec![("twitch".to_string(), 5)]);
    }

    #[test]
    fn columns_stack_alphabetically_from_the_bottom() {
        let column = vec![
            ("kick".to_string(), 2u32),
            ("twitch".to_string(), 3u32),
            ("youtube".to_string(), 5u32),
        ];
        // Near the baseline -> the first alphabetical platform.
        assert_eq!(ChartWindow::platform_at_position(&column, 0.1), Some("kick"));
        assert_eq!(ChartWindow::platform_at_position(&column, 2.0), Some("kick"));
        // Above kick's 2 -> twitch's band (2..5).
        assert_eq!(ChartWindow::platform_at_position(&column, 3.0), Some("twitch"));
        // Above twitch's 5 -> youtube's band (5..10).
        assert_eq!(ChartWindow::platform_at_position(&column, 7.0), Some("youtube"));
    }

    #[test]
    fn the_highest_column_fills_the_chart_height() {
        let stats = stats_with(
            (0, 2_000, 1_000),
            vec![
                (0, &[("twitch", 2)]),
                (1_000, &[("twitch", 10)]),
            ],
        );
        let cols = ChartWindow::build_columns(&stats, &visible_all(), 2);
        let max = cols.iter().map(|c| ChartWindow::column_total(c)).max().unwrap();
        assert_eq!(max, 10);

        let window = ChartWindow::new();
        let colors = crate::colors::default_colors();
        let lines = window.chart_lines(Rect::new(0, 0, 12, 6), &stats, &colors);
        // 5 data rows + 1 axis.
        assert_eq!(lines.len(), 6);
        let rendered: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        // The tallest column reaches the top row.
        assert!(rendered[0].contains('█'), "top row must be filled: {:?}", rendered[0]);
    }

    #[test]
    fn empty_and_all_zero_columns_render_blank_without_panicking() {
        let window = ChartWindow::new();
        let colors = crate::colors::default_colors();

        // No data at all -> the explicit empty state.
        let stats = GlobalStats::default();
        let lines = window.chart_lines(Rect::new(0, 0, 20, 6), &stats, &colors);
        let text: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref().to_string()))
            .collect();
        assert!(text.contains("No data yet"));

        // Buckets present but zero counts: blank cells, still an axis.
        let stats = stats_with((0, 2_000, 1_000), vec![(0, &[("twitch", 0)])]);
        let lines = window.chart_lines(Rect::new(0, 0, 20, 6), &stats, &colors);
        let body: String = lines
            .iter()
            .take(lines.len() - 1)
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref().to_string()))
            .collect();
        assert!(!body.contains('█'));

        // Tiny sizes must not panic or overflow.
        for (w, h) in [(0, 0), (1, 1), (2, 2), (3, 3), (4, 1), (5, 2)] {
            let _ = window.chart_lines(Rect::new(0, 0, w, h), &stats, &colors);
        }
        let _ = ChartWindow::build_columns(&stats, &visible_all(), 0);
    }

    #[test]
    fn a_and_d_move_the_platform_selection_like_arrows() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut w = ChartWindow::new();
        let mut stats = stats_with(
            (0, 2_000, 1_000),
            vec![(0, &[("alpha", 1), ("beta", 1)])],
        );
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty());
        w.handle_key(key('d'), &mut stats);
        assert_eq!(w.hovered_platform, Some(0), "d starts at the first platform");
        w.handle_key(key('d'), &mut stats);
        assert_eq!(w.hovered_platform, Some(1), "d moves right");
        w.handle_key(key('a'), &mut stats);
        assert_eq!(w.hovered_platform, Some(0), "a moves left");
        w.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::empty()), &mut stats);
        assert_eq!(w.hovered_platform, Some(1), "Right still moves right");
        w.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()), &mut stats);
        assert_eq!(w.hovered_platform, Some(0), "Left still moves left");
    }

    #[test]
    fn colour_precedence_reaches_the_chart() {
        let mut stats = stats_with((0, 1_000, 1_000), vec![(0, &[("twitch", 1)])]);
        let mut colors = crate::colors::default_colors();

        // Module colour beats the built-in default.
        stats.module_entries.push(crate::db::ModuleStatus {
            name: "twitch-adapter".into(),
            description: String::new(),
            status: "connected".into(),
            position: "preprocess".into(),
            credentials: Vec::new(),
            credential_values: Default::default(),
            config_complete: true,
            alive: true,
            avg_ms: None,
            ram_bytes: None,
            autostart: false,
            live_only: false,
            building: false,
            version: String::new(),
            git_commit: String::new(),
            setup_url: String::new(),
            authority: 0,
            price: 0,
            min_rank: 0.0,
            color: "#ff0000".into(),
        });
        assert_eq!(
            ChartWindow::platform_color(&stats, &colors, "twitch"),
            crate::colors::nearest_xterm256(255, 0, 0)
        );

        // Config override beats the module colour.
        colors.platform_overrides.insert("twitch".into(), Color::Cyan);
        colors.platforms.insert("twitch".into(), Color::Cyan);
        assert_eq!(
            ChartWindow::platform_color(&stats, &colors, "twitch"),
            Color::Cyan
        );

        // An invalid module colour falls back to the built-in default.
        stats.module_entries[0].color = "bogus".into();
        let colors = crate::colors::default_colors();
        assert_eq!(
            ChartWindow::platform_color(&stats, &colors, "twitch"),
            crate::colors::nearest_xterm256(0x91, 0x46, 0xFF)
        );
    }

    #[test]
    fn five_enters_custom_time_input_mode() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut w = ChartWindow::new();
        let mut stats = GlobalStats::default();
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty());

        assert!(w.input.is_none());
        assert_eq!(w.handle_key(key('5'), &mut stats), Some(Action::Noop));
        assert_eq!(w.input.as_deref(), Some(""));
        assert!(!w.input_error);
    }

    #[test]
    fn typing_and_enter_applies_a_custom_window() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut w = ChartWindow::new();
        let mut stats = GlobalStats::default();
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty());

        w.handle_key(key('5'), &mut stats);
        for c in "15m".chars() {
            w.handle_key(key(c), &mut stats);
        }
        assert_eq!(w.input.as_deref(), Some("15m"));
        w.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &mut stats);
        assert_eq!(stats.chart_time, crate::db::ChartTime::Secs(15 * 60));
        assert!(w.input.is_none(), "a parsed window clears the buffer");
        assert!(!w.input_error);
    }

    #[test]
    fn backspace_edits_the_custom_window_buffer() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut w = ChartWindow::new();
        let mut stats = GlobalStats::default();
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty());

        w.handle_key(key('5'), &mut stats);
        w.handle_key(key('1'), &mut stats);
        w.handle_key(key('2'), &mut stats);
        assert_eq!(w.input.as_deref(), Some("12"));
        w.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()), &mut stats);
        assert_eq!(w.input.as_deref(), Some("1"));
    }

    #[test]
    fn invalid_input_stays_in_input_mode() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut w = ChartWindow::new();
        let mut stats = GlobalStats::default();
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty());

        w.handle_key(key('5'), &mut stats);
        for c in "xyz".chars() {
            w.handle_key(key(c), &mut stats);
        }
        let before = stats.chart_time;
        w.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &mut stats);
        assert_eq!(stats.chart_time, before, "an unparseable window must not apply");
        assert_eq!(w.input.as_deref(), Some("xyz"), "the buffer is kept for editing");
        assert!(w.input_error, "the error hint is set");
    }

    #[test]
    fn esc_cancels_custom_time_input() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut w = ChartWindow::new();
        let mut stats = GlobalStats::default();
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty());

        w.handle_key(key('5'), &mut stats);
        w.handle_key(key('2'), &mut stats);
        let before = stats.chart_time;
        w.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()), &mut stats);
        assert_eq!(stats.chart_time, before, "Esc keeps the current window");
        assert!(w.input.is_none());
        assert!(!w.input_error);
    }
}
