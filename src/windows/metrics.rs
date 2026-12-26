//! Metrics viewer: a dedicated pane listing every `stats_metrics` entry and
//! charting the selected metric's `stats_chart` series. Additive to the chart
//! window's metrics mode — this pane has its own sort/scroll state, but shares
//! the operator's metric/source/window selection on [`GlobalStats`] so both
//! surfaces stay in step.
//!
//! The series is only polled while this view is mounted (see `poll_set_for`),
//! and again when `r` bumps [`GlobalStats::metrics_refresh`].

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};

use crate::app::Window;
use crate::colors::ColorConfig;
use crate::db::{ChartTime, GlobalStats, MetricInfo, MetricsChart};
use crate::hotkeys::{Action, HotkeyConfig};

/// The window ladder offered by the metrics pane (keys `1`–`4`, and
/// `←`/`→`). Kept separate from the chart window's broader preset ladder so the
/// common remote-game metrics spans are one step apart.
const WINDOW_CHOICES: &[ChartTime] = &[
    ChartTime::Secs(5 * 60),
    ChartTime::Secs(60 * 60),
    ChartTime::Secs(6 * 3600),
    ChartTime::Secs(24 * 3600),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Name,
    Latest,
    Samples,
}

impl SortMode {
    fn next(self) -> Self {
        match self {
            SortMode::Name => SortMode::Latest,
            SortMode::Latest => SortMode::Samples,
            SortMode::Samples => SortMode::Name,
        }
    }

    fn label(self) -> &'static str {
        match self {
            SortMode::Name => "name",
            SortMode::Latest => "latest",
            SortMode::Samples => "samples",
        }
    }
}

pub struct MetricsWindow {
    sort: SortMode,
    scroll: usize,
}

impl MetricsWindow {
    pub fn new() -> Self {
        Self {
            sort: SortMode::Name,
            scroll: 0,
        }
    }

    /// The display order of `stats.metrics` under the current sort. Indices
    /// point back into the unsorted catalog, so the selection stored on
    /// `GlobalStats` stays valid when the sort changes.
    fn order(stats: &GlobalStats, sort: SortMode) -> Vec<usize> {
        let mut order: Vec<usize> = (0..stats.metrics.len()).collect();
        order.sort_by(|&a, &b| {
            let ma = &stats.metrics[a];
            let mb = &stats.metrics[b];
            match sort {
                SortMode::Name => ma.metric.cmp(&mb.metric),
                SortMode::Latest => mb
                    .latest
                    .partial_cmp(&ma.latest)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| ma.metric.cmp(&mb.metric)),
                SortMode::Samples => mb.samples.cmp(&ma.samples).then_with(|| ma.metric.cmp(&mb.metric)),
            }
        });
        order
    }

    fn selected_position(order: &[usize], selected: usize) -> usize {
        order.iter().position(|&i| i == selected).unwrap_or(0)
    }

    /// The metric family's implied unit, mirroring the chart window. The engine
    /// does not tag samples, so this is a best-effort axis/label suffix.
    fn metric_unit(metric: &str) -> &'static str {
        let m = metric.to_ascii_lowercase();
        if m.contains("cpu") || m.contains("gpu") || m.contains("usage") || m.contains("load") {
            "%"
        } else if m.contains("ram") || m.contains("mem") || m.contains("disk") || m.contains("bytes")
        {
            "MB"
        } else {
            ""
        }
    }

    fn format_latest(metric: &MetricInfo) -> String {
        match Self::metric_unit(&metric.metric) {
            "%" => format!("{:.1}%", metric.latest),
            "MB" => format!("{:.1}MB", metric.latest),
            _ => format!("{:.2}", metric.latest),
        }
    }

    fn format_age(now_ms: i64, latest_ms: i64) -> String {
        if latest_ms <= 0 {
            return "—".to_string();
        }
        let secs = now_ms.saturating_sub(latest_ms).max(0) / 1000;
        if secs < 60 {
            format!("{secs}s")
        } else if secs < 3600 {
            format!("{}m", secs / 60)
        } else if secs < 86_400 {
            format!("{}h", secs / 3600)
        } else {
            format!("{}d", secs / 86_400)
        }
    }

    /// Keep `metrics_source` valid for the newly selected metric.
    fn sync_source(stats: &mut GlobalStats) {
        if let Some(metric) = stats.selected_metric() {
            if !metric.sources.iter().any(|s| s == &stats.metrics_source) {
                stats.metrics_source = metric.sources.first().cloned().unwrap_or_default();
            }
        }
    }

    fn step_source(stats: &mut GlobalStats, forward: bool) {
        let (sources, current) = match stats.selected_metric() {
            Some(metric) => (metric.sources.clone(), stats.metric_source_for(metric)),
            None => return,
        };
        if sources.is_empty() {
            return;
        }
        let idx = sources.iter().position(|s| *s == current).unwrap_or(0);
        let next = if forward {
            (idx + 1) % sources.len()
        } else if idx == 0 {
            sources.len() - 1
        } else {
            idx - 1
        };
        stats.metrics_source = sources[next].clone();
    }

    fn cycle_window(current: ChartTime, forward: bool) -> ChartTime {
        let idx = WINDOW_CHOICES.iter().position(|c| *c == current).unwrap_or(0);
        let len = WINDOW_CHOICES.len();
        let next = if forward {
            (idx + 1) % len
        } else if idx == 0 {
            len - 1
        } else {
            idx - 1
        };
        WINDOW_CHOICES[next]
    }

    #[cfg(test)]
    fn is_valid_window(current: ChartTime) -> bool {
        WINDOW_CHOICES.contains(&current)
    }

    fn list_rows(&self, stats: &GlobalStats, available: u16) -> u16 {
        if stats.metrics.is_empty() {
            1
        } else {
            (stats.metrics.len() as u16)
                .min(available.saturating_sub(1))
                .min((available / 2).max(1))
        }
    }

    fn render_list(&mut self, area: Rect, buf: &mut Buffer, stats: &GlobalStats) {
        if stats.metrics.is_empty() {
            Line::from(Span::styled(
                "  (no metrics reported yet)",
                Style::default().fg(Color::DarkGray),
            ))
            .render(Rect { height: 1, ..area }, buf);
            return;
        }
        let order = Self::order(stats, self.sort);
        let len = order.len();
        let visible = area.height as usize;
        if visible == 0 {
            return;
        }
        let max_scroll = len.saturating_sub(visible);
        let selected_pos = Self::selected_position(&order, stats.metrics_selected);
        let mut scroll = self.scroll.min(max_scroll);
        if selected_pos < scroll {
            scroll = selected_pos;
        } else if selected_pos >= scroll + visible {
            scroll = selected_pos + 1 - visible;
        }
        self.scroll = scroll;

        let now_ms = now_ms();
        for (i, &idx) in order.iter().skip(scroll).take(visible).enumerate() {
            let y = area.y + i as u16;
            if y >= area.y + area.height {
                break;
            }
            let metric = &stats.metrics[idx];
            let selected = idx == stats.metrics_selected;
            let marker = if selected { "▸ " } else { "  " };
            let style = if selected {
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            let text = format!(
                "{marker}{:<22} {:>12}  src:{:<3}  n:{:<7}  {}",
                metric.metric,
                Self::format_latest(metric),
                metric.sources.len(),
                metric.samples,
                Self::format_age(now_ms, metric.latest_ms),
            );
            Line::from(Span::styled(text, style)).render(
                Rect { x: area.x, y, width: area.width, height: 1 },
                buf,
            );
        }
    }

    fn header_lines(&self, stats: &GlobalStats) -> Vec<Line<'static>> {
        let mut first = vec![Span::styled(
            "  selected: ",
            Style::default().fg(Color::DarkGray),
        )];
        match stats.selected_metric() {
            Some(metric) => {
                let source = stats.metric_source_for(metric);
                first.push(Span::styled(
                    metric.metric.clone(),
                    Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
                ));
                first.push(Span::styled(
                    format!(
                        "  latest:{}  source:{}  samples:{}",
                        Self::format_latest(metric),
                        if source.is_empty() { "*" } else { source.as_str() },
                        metric.samples
                    ),
                    Style::default().fg(Color::White),
                ));
            }
            None => first.push(Span::styled(
                "(none)",
                Style::default().fg(Color::DarkGray),
            )),
        }

        let second = Line::from(vec![
            Span::styled("  window: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                stats.metrics_window.label(),
                Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  sort:{}", self.sort.label()),
                Style::default().fg(Color::DarkGray),
            ),
        ]);

        vec![Line::from(first), second]
    }

    /// The cached series, when it matches the current metric/source/window.
    fn matching_chart(stats: &GlobalStats) -> Option<&MetricsChart> {
        let metric = stats.selected_metric()?;
        let source = stats.metric_source_for(metric);
        let want = stats.metrics_window.window_secs();
        stats.metrics_chart.as_ref().filter(|c| {
            c.metric == metric.metric
                && (source.is_empty() || c.source.is_empty() || c.source == source)
                && (want == 0 || c.window_secs as u64 == want)
        })
    }

    /// A filled average line with a lighter min..max band above it.
    fn chart_lines(&self, area: Rect, stats: &GlobalStats) -> Vec<Line<'static>> {
        let Some(metric) = stats.selected_metric() else {
            return vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  No metrics reported yet",
                    Style::default().fg(Color::DarkGray),
                )),
            ];
        };
        let Some(chart) = Self::matching_chart(stats) else {
            return vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!("  Waiting for {} ...", metric.metric),
                    Style::default().fg(Color::DarkGray),
                )),
            ];
        };
        if chart.series.is_empty() {
            return vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!("  No samples for {} ({})", chart.metric, chart.source),
                    Style::default().fg(Color::DarkGray),
                )),
            ];
        }

        let width = area.width.saturating_sub(4) as usize;
        let height = area.height.saturating_sub(1) as usize;
        if width == 0 || height == 0 {
            return Vec::new();
        }

        let n = chart.series.len();
        let mut bins: Vec<Option<(f32, u32, f32, f32)>> = vec![None; width];
        for (i, point) in chart.series.iter().enumerate() {
            let col = if n > width { i * width / n } else { i };
            let col = col.min(width.saturating_sub(1));
            match &mut bins[col] {
                Some((sum, count, mn, mx)) => {
                    *sum += point.avg;
                    *count += 1;
                    *mn = mn.min(point.min);
                    *mx = mx.max(point.max);
                }
                slot @ None => *slot = Some((point.avg, 1, point.min, point.max)),
            }
        }

        let mut ymin = f32::MAX;
        let mut ymax = f32::MIN;
        for bin in bins.iter().flatten() {
            ymin = ymin.min(bin.2);
            ymax = ymax.max(bin.3);
        }
        if !ymin.is_finite() || !ymax.is_finite() {
            return Vec::new();
        }
        if (ymax - ymin).abs() < f32::EPSILON {
            ymax = ymin + 1.0;
        }

        let mut lines = Vec::with_capacity(height + 1);
        for row in 0..height {
            let value = ymax - (row as f32 + 0.5) / height as f32 * (ymax - ymin);
            let mut spans = vec![Span::styled("  ", Style::default())];
            for bin in &bins {
                let (ch, style) = match bin {
                    Some((sum, count, mn, mx)) => {
                        let avg = *sum / *count as f32;
                        if value <= avg {
                            ("█", Style::default().fg(Color::Cyan))
                        } else if value >= *mn && value <= *mx {
                            ("░", Style::default().fg(Color::DarkGray))
                        } else {
                            (" ", Style::default())
                        }
                    }
                    None => (" ", Style::default()),
                };
                spans.push(Span::styled(ch, style));
            }
            lines.push(Line::from(spans));
        }

        let mut axis = vec![Span::styled("  └", Style::default().fg(Color::DarkGray))];
        axis.push(Span::styled(
            "─".repeat(width.saturating_sub(1)),
            Style::default().fg(Color::DarkGray),
        ));
        lines.push(Line::from(axis));
        lines
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Window for MetricsWindow {
    fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        is_active: bool,
        stats: &GlobalStats,
        colors: &ColorConfig,
        _hotkeys: &HotkeyConfig,
        _prompts: &[crate::app::PendingPrompt],
    ) {
        let border_color = if is_active {
            colors.active_border_color("metrics")
        } else {
            colors.border_color("inactive")
        };
        let block = Block::default()
            .title(format!(
                " metrics [{}] ({}) ",
                stats.metrics_window.short_label(),
                stats.metrics.len()
            ))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color));
        let inner = area.inner(Margin { horizontal: 1, vertical: 1 });

        let hints = "nav:[j|k|w|←|→]  window:[←|→|1-4]  source:[h|l|a|d]  sort:[s]  refresh:[r]".to_string();
        let bar = crate::windows::hotkey_wrap::layout(
            &[(hints, Style::default().fg(Color::DarkGray))],
            area,
            inner,
        );
        let content = bar.content;

        let header_area = Rect { height: content.height.min(2), ..content };
        Paragraph::new(self.header_lines(stats)).render(header_area, buf);

        let body = Rect {
            y: content.y + header_area.height,
            height: content.height.saturating_sub(header_area.height),
            ..content
        };

        let list_height = self.list_rows(stats, body.height);
        let list_area = Rect { height: list_height, ..body };
        self.render_list(list_area, buf, stats);

        // Give the chart every remaining row, but drop the separator row when
        // the pane is too short to spare it.
        let chart_top = list_area.y + list_area.height;
        let chart_area = Rect {
            y: chart_top,
            height: body.y + body.height - chart_top.min(body.y + body.height),
            ..body
        };
        Paragraph::new(self.chart_lines(chart_area, stats)).render(chart_area, buf);

        block.render(area, buf);
        Paragraph::new(bar.lines).render(bar.area, buf);
    }

    fn handle_key(&mut self, key: KeyEvent, stats: &mut GlobalStats) -> Option<Action> {
        let order = Self::order(stats, self.sort);
        let pos = Self::selected_position(&order, stats.metrics_selected);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('w') => {
                if !order.is_empty() {
                    let next = pos.saturating_sub(1);
                    stats.metrics_selected = order[next];
                    Self::sync_source(stats);
                }
                Some(Action::Noop)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !order.is_empty() {
                    let next = (pos + 1).min(order.len() - 1);
                    stats.metrics_selected = order[next];
                    Self::sync_source(stats);
                }
                Some(Action::Noop)
            }
            KeyCode::Char('g') => {
                if let Some(&first) = order.first() {
                    stats.metrics_selected = first;
                    Self::sync_source(stats);
                }
                Some(Action::Noop)
            }
            KeyCode::Char('G') => {
                if let Some(&last) = order.last() {
                    stats.metrics_selected = last;
                    Self::sync_source(stats);
                }
                Some(Action::Noop)
            }
            KeyCode::Left => {
                stats.metrics_window = Self::cycle_window(stats.metrics_window, false);
                Some(Action::Noop)
            }
            KeyCode::Right => {
                stats.metrics_window = Self::cycle_window(stats.metrics_window, true);
                Some(Action::Noop)
            }
            KeyCode::Char('1') => {
                stats.metrics_window = WINDOW_CHOICES[0];
                Some(Action::Noop)
            }
            KeyCode::Char('2') => {
                stats.metrics_window = WINDOW_CHOICES[1];
                Some(Action::Noop)
            }
            KeyCode::Char('3') => {
                stats.metrics_window = WINDOW_CHOICES[2];
                Some(Action::Noop)
            }
            KeyCode::Char('4') => {
                stats.metrics_window = WINDOW_CHOICES[3];
                Some(Action::Noop)
            }
            KeyCode::Char('h') | KeyCode::Char('a') => {
                Self::step_source(stats, false);
                Some(Action::Noop)
            }
            KeyCode::Char('l') | KeyCode::Char('d') => {
                Self::step_source(stats, true);
                Some(Action::Noop)
            }
            KeyCode::Char('s') => {
                self.sort = self.sort.next();
                self.scroll = 0;
                Some(Action::Noop)
            }
            KeyCode::Char('r') => {
                stats.metrics_refresh = stats.metrics_refresh.wrapping_add(1);
                Some(Action::Noop)
            }
            KeyCode::Char('N') => Some(Action::PopOut("metrics".to_string())),
            _ => None,
        }
    }

    fn selection_is_module(&self, _stats: &GlobalStats) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::WindowId;
    use crate::bsp::ViewType;
    use crossterm::event::KeyModifiers;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty())
    }

    fn metric(name: &str, latest: f64, samples: u32) -> MetricInfo {
        MetricInfo {
            metric: name.into(),
            sources: vec!["engine".into()],
            samples,
            latest,
            latest_ms: 0,
        }
    }

    fn stats_with() -> GlobalStats {
        GlobalStats {
            metrics: vec![
                metric("ram", 5.0, 10),
                metric("cpu", 42.0, 90),
                metric("gpu", 12.0, 30),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn the_metrics_view_is_registered() {
        assert_eq!(ViewType::Metrics.name(), "metrics");
        assert_eq!(ViewType::Metrics.window_id(), WindowId::Metrics);
        assert!(ViewType::all().contains(&ViewType::Metrics));
        let _ = crate::bsp::make_window(ViewType::Metrics);
    }

    #[test]
    fn sorting_orders_the_catalog_without_losing_the_selection() {
        let stats = stats_with();
        assert_eq!(MetricsWindow::order(&stats, SortMode::Name), vec![1, 2, 0]);
        assert_eq!(MetricsWindow::order(&stats, SortMode::Latest), vec![1, 2, 0]);
        assert_eq!(MetricsWindow::order(&stats, SortMode::Samples), vec![1, 2, 0]);
        let stats = {
            let mut s = stats;
            s.metrics[0].latest = 99.0;
            s
        };
        assert_eq!(MetricsWindow::order(&stats, SortMode::Latest), vec![0, 1, 2]);
    }

    #[test]
    fn j_k_move_the_selection_through_the_display_order() {
        let mut w = MetricsWindow::new();
        let mut stats = stats_with();
        stats.metrics_selected = 1;
        w.handle_key(key('j'), &mut stats);
        assert_eq!(stats.metrics_selected, 2, "j moves to gpu after cpu");
        w.handle_key(key('k'), &mut stats);
        assert_eq!(stats.metrics_selected, 1, "k moves back to cpu");
    }

    #[test]
    fn arrows_cycle_the_metrics_window_ladder() {
        let mut w = MetricsWindow::new();
        let mut stats = stats_with();
        stats.metrics_window = WINDOW_CHOICES[0];
        w.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::empty()), &mut stats);
        assert_eq!(stats.metrics_window, WINDOW_CHOICES[1]);
        w.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::empty()), &mut stats);
        assert_eq!(stats.metrics_window, WINDOW_CHOICES[0]);
        w.handle_key(key('4'), &mut stats);
        assert_eq!(stats.metrics_window, WINDOW_CHOICES[3]);
        assert!(MetricsWindow::is_valid_window(stats.metrics_window));
    }

    #[test]
    fn r_bumps_the_refresh_token() {
        let mut w = MetricsWindow::new();
        let mut stats = stats_with();
        assert_eq!(stats.metrics_refresh, 0);
        w.handle_key(key('r'), &mut stats);
        assert_eq!(stats.metrics_refresh, 1);
    }

    #[test]
    fn rendering_is_safe_with_and_without_data() {
        let w = MetricsWindow::new();
        let stats = stats_with();
        let lines = w.chart_lines(Rect::new(0, 0, 30, 8), &stats);
        assert!(!lines.is_empty(), "waiting state always renders a line");
        let empty = GlobalStats::default();
        let _ = w.chart_lines(Rect::new(0, 0, 10, 4), &empty);
    }

    #[test]
    fn format_age_is_humanized() {
        assert_eq!(MetricsWindow::format_age(10_000, 0), "—");
        assert_eq!(MetricsWindow::format_age(10_000, 9_000), "1s");
        assert_eq!(MetricsWindow::format_age(120_000, 0), "—");
        assert_eq!(MetricsWindow::format_age(120_000, 60_000), "1m");
        assert_eq!(MetricsWindow::format_age(7_200_000, 3_600_000), "1h");
    }
}
