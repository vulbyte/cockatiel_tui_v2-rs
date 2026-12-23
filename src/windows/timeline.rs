//! Timeline viewer: a detached view listing timeline events with per-kind
//! counts, plus a cleanup form that deletes deletable (logs + errors) events
//! older than a chosen date. Every cleanup writes an immutable `delete_audit`
//! event on the engine; the `d` key lists that trail.
//!
//! Data is fetched ON DEMAND (`timeline_list` / `timeline_delete_audit` /
//! `timeline_cleanup`), never on the 2s poll — see `db::update_stats_from_query`.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};

use crate::app::Window;
use crate::colors::ColorConfig;
use crate::db::{GlobalStats, TimelineEvent};
use crate::hotkeys::{Action, HotkeyConfig};

/// The timeline pane. Holds only its own cursor/scroll and the cleanup form;
/// the rows live in `GlobalStats` (fetched on demand).
pub struct TimelineWindow {
    /// Index into the current list (`timeline_events` or `delete_audit`).
    selected: usize,
    scroll: usize,
    /// True while showing the immutable delete_audit trail instead of events.
    showing_audit: bool,
    /// True once the initial `timeline_list` fetch has been requested, so the
    /// first key press in a freshly-opened window loads instead of scrolling.
    requested: bool,
    /// The open cleanup form, if any (consumes all keys).
    cleanup: Option<CleanupForm>,
}

/// The cleanup form: an integer "older than N days" cutoff plus two checkboxes.
#[derive(Debug, Clone)]
struct CleanupForm {
    days: String,
    logs: bool,
    errors: bool,
    /// Which control has focus: 0 = days, 1 = logs, 2 = errors.
    focus: usize,
}

impl TimelineWindow {
    pub fn new() -> Self {
        Self {
            selected: 0,
            scroll: 0,
            showing_audit: false,
            requested: false,
            cleanup: None,
        }
    }

    fn clamp_selection(&mut self, len: usize) {
        if len == 0 {
            self.selected = 0;
            self.scroll = 0;
        } else {
            self.selected = self.selected.min(len - 1);
            self.scroll = self.scroll.min(len.saturating_sub(1));
        }
    }

    /// The list currently on screen.
    fn current_list<'a>(&self, stats: &'a GlobalStats) -> &'a [TimelineEvent] {
        if self.showing_audit {
            &stats.delete_audit
        } else {
            &stats.timeline_events
        }
    }

    fn cleanup_key(&mut self, mut form: CleanupForm, key: KeyEvent) -> Option<Action> {
        match key.code {
            KeyCode::Esc => {
                self.cleanup = None;
                Some(Action::Noop)
            }
            KeyCode::Enter => {
                self.cleanup = None;
                let days: i64 = form.days.trim().parse().unwrap_or(0);
                Some(cleanup_query(days, form.logs, form.errors))
            }
            KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => {
                form.focus = (form.focus + 1) % 3;
                self.cleanup = Some(form);
                Some(Action::Noop)
            }
            KeyCode::BackTab | KeyCode::Up | KeyCode::Char('k') => {
                form.focus = (form.focus + 2) % 3;
                self.cleanup = Some(form);
                Some(Action::Noop)
            }
            KeyCode::Char(' ') => {
                match form.focus {
                    1 => form.logs = !form.logs,
                    2 => form.errors = !form.errors,
                    _ => {}
                }
                self.cleanup = Some(form);
                Some(Action::Noop)
            }
            KeyCode::Char(c)
                if form.focus == 0
                    && c.is_ascii_digit()
                    && form.days.chars().count() < 6 =>
            {
                form.days.push(c);
                self.cleanup = Some(form);
                Some(Action::Noop)
            }
            KeyCode::Backspace if form.focus == 0 => {
                form.days.pop();
                self.cleanup = Some(form);
                Some(Action::Noop)
            }
            _ => {
                self.cleanup = Some(form);
                Some(Action::Noop)
            }
        }
    }

    fn render_rows(&mut self, area: Rect, buf: &mut Buffer, stats: &GlobalStats) {
        let list = self.current_list(stats);
        if list.is_empty() {
            let text = if (self.showing_audit && stats.delete_audit_epoch == 0)
                || (!self.showing_audit && stats.timeline_epoch == 0)
            {
                "  (loading timeline…)"
            } else if self.showing_audit {
                "  (no delete_audit events)"
            } else {
                "  (no events)"
            };
            Line::from(Span::styled(text, Style::default().fg(Color::DarkGray)))
                .render(Rect { x: area.x, y: area.y, width: area.width, height: 1 }, buf);
            return;
        }
        if area.height == 0 {
            return;
        }

        let visible = area.height as usize;
        let max_scroll = list.len().saturating_sub(visible);
        let scroll = self.scroll.min(max_scroll);
        let scroll = if self.selected < scroll {
            self.selected
        } else if self.selected >= scroll + visible {
            self.selected.saturating_add(1).saturating_sub(visible)
        } else {
            scroll
        };
        self.scroll = scroll;

        for (i, entry) in list.iter().skip(scroll).take(visible).enumerate() {
            let idx = scroll + i;
            let y = area.y + i as u16;
            if y >= area.y + area.height {
                break;
            }
            let is_selected = idx == self.selected;
            if self.showing_audit {
                render_audit_row(entry, idx, is_selected, Rect { x: area.x, y, width: area.width, height: 1 }, buf);
            } else {
                render_event_row(entry, idx, is_selected, Rect { x: area.x, y, width: area.width, height: 1 }, buf);
            }
        }
    }
}

/// Classify an event for display, mirroring the engine's bucketing
/// (chat/log/error/score/send/audit). The explicit fields win; the numeric
/// `event_type` is the fallback for a plain chat/log row.
fn event_kind(entry: &TimelineEvent) -> &'static str {
    if entry.pipeline_status == "audit" {
        return "audit";
    }
    if !entry.error_message.is_empty() {
        return "error";
    }
    if !entry.command.is_empty() {
        return "send";
    }
    match entry.event_type {
        1 => "log",
        2 => "error",
        3 => "score",
        4 => "send",
        5 => "audit",
        _ => "chat",
    }
}

fn kind_color(kind: &str) -> Color {
    match kind {
        "chat" => Color::White,
        "log" => Color::DarkGray,
        "error" => Color::Red,
        "score" => Color::Yellow,
        "send" => Color::Cyan,
        "audit" => Color::Magenta,
        _ => Color::Cyan,
    }
}

fn platform_color(platform: &str) -> Color {
    match platform {
        "twitch" => Color::Magenta,
        "youtube" => Color::Red,
        "kick" => Color::Green,
        "discord" => Color::Blue,
        _ => Color::Cyan,
    }
}

fn row_style(is_selected: bool) -> Style {
    if is_selected {
        Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Epoch milliseconds as a short local date/time (`2024-01-02 15:04`), or empty
/// when the timestamp is missing/zero.
fn format_date(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    match chrono::DateTime::from_timestamp_millis(ms) {
        Some(dt) => dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

fn render_event_row(entry: &TimelineEvent, idx: usize, is_selected: bool, area: Rect, buf: &mut Buffer) {
    let style = row_style(is_selected);
    let fg = |c: Color| if is_selected { Color::Black } else { c };
    let summary = if entry.raw_message.is_empty() {
        &entry.command
    } else {
        &entry.raw_message
    };
    let line = Line::from(vec![
        Span::styled(format!(" {:>3} ", idx + 1), style.fg(fg(Color::DarkGray))),
        Span::styled(format!("{:<17}", truncate(&format_date(entry.persisted_at), 16)), style.fg(fg(Color::DarkGray))),
        Span::styled(format!("{:<7}", truncate(event_kind(entry), 7)), style.fg(fg(kind_color(event_kind(entry))))),
        Span::styled(format!("{:<9}", truncate(&entry.platform, 9)), style.fg(fg(platform_color(&entry.platform)))),
        Span::styled(truncate(summary, 60), style.fg(fg(Color::White))),
    ]);
    line.render(area, buf);
}

/// Pull `actor` / `cutoff_ms` / `deleted` out of a delete_audit event's flags
/// JSON. Missing/unparseable values collapse to empty/zero.
fn delete_audit_summary(flags: &str) -> (String, i64, u32) {
    let v: serde_json::Value = serde_json::from_str(flags).unwrap_or(serde_json::Value::Null);
    let actor = v.get("actor").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let cutoff_ms = v.get("cutoff_ms").and_then(|x| x.as_i64()).unwrap_or(0);
    let deleted = v.get("deleted").and_then(|x| x.as_u64()).map(|x| x as u32).unwrap_or(0);
    (actor, cutoff_ms, deleted)
}

fn render_audit_row(entry: &TimelineEvent, idx: usize, is_selected: bool, area: Rect, buf: &mut Buffer) {
    let style = row_style(is_selected);
    let fg = |c: Color| if is_selected { Color::Black } else { c };
    let (actor, cutoff_ms, deleted) = delete_audit_summary(&entry.flags);
    let line = Line::from(vec![
        Span::styled(format!(" {:>3} ", idx + 1), style.fg(fg(Color::DarkGray))),
        Span::styled(format!("{:<17}", truncate(&format_date(entry.persisted_at), 16)), style.fg(fg(Color::DarkGray))),
        Span::styled(format!("{:<14}", truncate(&actor, 14)), style.fg(fg(Color::Yellow))),
        Span::styled(format!("deleted {:>4} ", deleted), style.fg(fg(Color::LightGreen))),
        Span::styled(format!("cutoff {}", truncate(&format_date(cutoff_ms), 16)), style.fg(fg(Color::DarkGray))),
    ]);
    line.render(area, buf);
}

/// Build the `timeline_list` fetch (on open / `r`).
fn timeline_list_query() -> Action {
    let payload = serde_json::json!({
        "event_type": 0,
        "platform": "",
        "status": "",
        "since_ms": 0,
        "limit": 100,
        "offset": 0,
    });
    Action::UserQuery("timeline_list".to_string(), payload.to_string())
}

/// Build the `timeline_delete_audit` fetch (`d`).
fn timeline_delete_audit_query() -> Action {
    let payload = serde_json::json!({ "limit": 100, "offset": 0 });
    Action::UserQuery("timeline_delete_audit".to_string(), payload.to_string())
}

/// Build the `timeline_cleanup` write. `days` converts to a cutoff of
/// `now - N*86400_000`; `logs`/`errors` select which deletable kinds go.
fn cleanup_query(days: i64, logs: bool, errors: bool) -> Action {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let cutoff_ms = now.saturating_sub(days.saturating_mul(86_400_000));
    let payload = serde_json::json!({
        "cutoff_ms": cutoff_ms,
        "logs": logs,
        "errors": errors,
        "actor": "cockatiel-tui",
    });
    Action::UserQuery("timeline_cleanup".to_string(), payload.to_string())
}

/// Draw the cleanup form over `area` (clears the region first).
fn render_cleanup(form: &CleanupForm, area: Rect, buf: &mut Buffer, colors: &ColorConfig) {
    let mark = |f: usize| if form.focus == f { "▸" } else { " " };
    let focus_style = Style::default().fg(Color::Black).bg(Color::LightGreen);
    let normal = Style::default().fg(Color::White);
    let dim = Style::default().fg(Color::DarkGray);
    let checkbox = |on: bool| if on { "[x]" } else { "[ ]" };
    let opt_style = |f: usize| if form.focus == f { focus_style } else { normal };

    let lines: Vec<(String, Style)> = vec![
        (" Delete timeline events older than:".to_string(), Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
        (String::new(), Style::default()),
        (format!("{} days: {} days ago", mark(0), form.days), opt_style(0)),
        (String::new(), Style::default()),
        (format!("{} {} logs", mark(1), checkbox(form.logs)), opt_style(1)),
        (format!("{} {} errors", mark(2), checkbox(form.errors)), opt_style(2)),
        (String::new(), Style::default()),
        (" enter confirm   space toggle   tab focus   esc cancel".to_string(), dim),
    ];

    let w = 48u16.min(area.width.saturating_sub(2)).max(24);
    let h = (lines.len() as u16 + 2).min(area.height.saturating_sub(2)).max(3);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let rect = Rect { x, y, width: w, height: h };

    Clear.render(rect, buf);
    let block = Block::default()
        .title(" cleanup ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(colors.active_border_color("timeline")));
    let inner = rect.inner(Margin { horizontal: 1, vertical: 1 });
    for (i, (text, style)) in lines.iter().enumerate() {
        if (i as u16) >= inner.height {
            break;
        }
        Line::from(Span::styled(text.clone(), *style)).render(
            Rect { x: inner.x, y: inner.y + i as u16, width: inner.width, height: 1 },
            buf,
        );
    }
    block.render(rect, buf);
}

impl Window for TimelineWindow {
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
        let list = self.current_list(stats);
        self.clamp_selection(list.len());

        let border_color = if is_active {
            colors.active_border_color("timeline")
        } else {
            colors.border_color("inactive")
        };
        let title = if self.showing_audit {
            format!(" timeline audit ({}) ", list.len())
        } else {
            format!(" timeline ({}) ", list.len())
        };
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color));
        let inner = area.inner(Margin { horizontal: 1, vertical: 1 });

        let hints = if self.cleanup.is_some() {
            "edit:[0-9]  focus:[tab]  toggle:[space]  confirm:[enter]  cancel:[esc]".to_string()
        } else if self.showing_audit {
            "nav:[j|k]  refresh:[r]  events:[l]  quit:[q|esc]".to_string()
        } else {
            "nav:[j|k]  refresh:[r]  cleanup:[c]  audit:[d]  quit:[q|esc]".to_string()
        };
        let bar = crate::windows::hotkey_wrap::layout(
            &[(hints, Style::default().fg(Color::DarkGray))],
            area,
            inner,
        );

        // Per-kind counts header (events view only), then the rows.
        let mut header_rows = 0u16;
        if !self.showing_audit && inner.height > 0 {
            let counts = &stats.timeline_counts;
            let header = Line::from(vec![
                Span::styled(" counts ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::styled(format!("chat:{} ", counts.chat), Style::default().fg(Color::White)),
                Span::styled(format!("log:{} ", counts.logs), Style::default().fg(Color::DarkGray)),
                Span::styled(format!("error:{} ", counts.errors), Style::default().fg(Color::Red)),
                Span::styled(format!("score:{} ", counts.score), Style::default().fg(Color::Yellow)),
                Span::styled(format!("audit:{} ", counts.audit), Style::default().fg(Color::Magenta)),
                Span::styled(format!("total:{}", counts.total), Style::default().fg(Color::Cyan)),
            ]);
            header.render(Rect { x: bar.content.x, y: inner.y, width: inner.width, height: 1 }, buf);
            header_rows = 1;
        }

        let rows_area = Rect {
            x: bar.content.x,
            y: inner.y + header_rows,
            width: bar.content.width,
            height: bar.content.height.saturating_sub(header_rows),
        };
        self.render_rows(rows_area, buf, stats);

        block.render(area, buf);
        Paragraph::new(bar.lines).render(bar.area, buf);

        // The cleanup form draws last, on top of the list.
        if let Some(form) = &self.cleanup {
            render_cleanup(form, area, buf, colors);
        }
    }

    fn handle_key(&mut self, key: KeyEvent, stats: &mut GlobalStats) -> Option<Action> {
        if let Some(form) = self.cleanup.take() {
            return self.cleanup_key(form, key);
        }
        // The first key press in a freshly-opened window fetches instead of
        // scrolling, so the list loads on demand without a poll.
        if !self.requested {
            self.requested = true;
            return Some(timeline_list_query());
        }

        let len = self.current_list(stats).len();
        self.clamp_selection(len);

        match key.code {
            KeyCode::Esc => Some(Action::Quit),
            KeyCode::Char('r') => Some(if self.showing_audit {
                timeline_delete_audit_query()
            } else {
                timeline_list_query()
            }),
            KeyCode::Char('c') => {
                self.cleanup = Some(CleanupForm {
                    days: "30".to_string(),
                    logs: true,
                    errors: true,
                    focus: 0,
                });
                Some(Action::Noop)
            }
            KeyCode::Char('d') | KeyCode::Right => {
                self.showing_audit = true;
                self.selected = 0;
                self.scroll = 0;
                Some(timeline_delete_audit_query())
            }
            KeyCode::Char('l') | KeyCode::Char('h') | KeyCode::Char('a') | KeyCode::Left => {
                self.showing_audit = false;
                self.selected = 0;
                self.scroll = 0;
                Some(timeline_list_query())
            }
            KeyCode::Char('j') | KeyCode::Char('s') | KeyCode::Down => {
                if len > 0 {
                    self.selected = (self.selected + 1).min(len - 1);
                }
                Some(Action::Noop)
            }
            KeyCode::Char('k') | KeyCode::Char('w') | KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                Some(Action::Noop)
            }
            KeyCode::Char('g') => {
                self.selected = 0;
                Some(Action::Noop)
            }
            KeyCode::Char('G') => {
                self.selected = len.saturating_sub(1);
                Some(Action::Noop)
            }
            KeyCode::PageDown => {
                self.selected = (self.selected + 10).min(len.saturating_sub(1));
                Some(Action::Noop)
            }
            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(10);
                Some(Action::Noop)
            }
            _ => None,
        }
    }

    fn selected_module_name(&self, _stats: &GlobalStats) -> Option<String> {
        None
    }

    fn selection_is_module(&self, _stats: &GlobalStats) -> bool {
        // The selected row is a timeline EVENT, never a module.
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colors::default_colors;
    use crate::hotkeys::default_hotkeys;
    use crossterm::event::KeyModifiers;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty())
    }

    fn event(tpe: i32, platform: &str, msg: &str) -> TimelineEvent {
        TimelineEvent {
            timeline_id_uuid7: "t1".into(),
            event_type: tpe,
            platform: platform.to_string(),
            raw_message: msg.to_string(),
            command: String::new(),
            flags: String::new(),
            user_uuid7: String::new(),
            processed_message: String::new(),
            error_message: String::new(),
            persisted_at: 0,
            pipeline_status: String::new(),
        }
    }

    fn stats_with(events: Vec<TimelineEvent>) -> GlobalStats {
        GlobalStats {
            timeline_events: events,
            timeline_epoch: 1,
            ..Default::default()
        }
    }

    #[test]
    fn event_kind_classifies_from_fields_then_type() {
        let mut e = event(0, "twitch", "hello");
        assert_eq!(event_kind(&e), "chat");
        e.pipeline_status = "audit".into();
        assert_eq!(event_kind(&e), "audit");
        e.pipeline_status = String::new();
        e.error_message = "boom".into();
        assert_eq!(event_kind(&e), "error");
        e.error_message = String::new();
        e.command = "!cmd".into();
        assert_eq!(event_kind(&e), "send");
    }

    #[test]
    fn the_first_key_loads_the_list_then_navigation_moves() {
        let mut w = TimelineWindow::new();
        let mut stats = stats_with(vec![
            event(0, "twitch", "a"),
            event(0, "youtube", "b"),
            event(0, "kick", "c"),
        ]);

        // First key press fetches, not navigates.
        let action = w.handle_key(key('j'), &mut stats).unwrap();
        assert!(matches!(action, Action::UserQuery(id, _) if id == "timeline_list"));

        // Subsequent presses navigate.
        assert_eq!(w.handle_key(key('j'), &mut stats), Some(Action::Noop));
        assert_eq!(w.selected, 1);
        assert_eq!(w.handle_key(key('k'), &mut stats), Some(Action::Noop));
        assert_eq!(w.selected, 0);
    }

    #[test]
    fn r_refreshes_and_d_fetches_the_audit_trail() {
        let mut w = TimelineWindow::new();
        w.requested = true;
        let mut stats = stats_with(Vec::new());

        assert!(matches!(
            w.handle_key(key('r'), &mut stats),
            Some(Action::UserQuery(id, _)) if id == "timeline_list"
        ));
        assert!(matches!(
            w.handle_key(key('d'), &mut stats),
            Some(Action::UserQuery(id, _)) if id == "timeline_delete_audit"
        ));
        assert!(w.showing_audit);
        // `l` returns to the events list and re-fetches it.
        assert!(matches!(
            w.handle_key(key('l'), &mut stats),
            Some(Action::UserQuery(id, _)) if id == "timeline_list"
        ));
        assert!(!w.showing_audit);
    }

    #[test]
    fn the_cleanup_form_emits_a_cleanup_query() {
        let mut w = TimelineWindow::new();
        w.requested = true;
        let mut stats = GlobalStats::default();

        assert_eq!(w.handle_key(key('c'), &mut stats), Some(Action::Noop));
        assert!(w.cleanup.is_some());
        // Toggle logs off, then confirm.
        assert_eq!(
            w.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()), &mut stats),
            Some(Action::Noop)
        ); // focus -> logs
        assert_eq!(w.handle_key(key(' '), &mut stats), Some(Action::Noop)); // logs off
        let action = w
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &mut stats)
            .unwrap();
        match action {
            Action::UserQuery(id, payload) => {
                assert_eq!(id, "timeline_cleanup");
                let v: serde_json::Value = serde_json::from_str(&payload).unwrap();
                assert_eq!(v["logs"], false);
                assert_eq!(v["errors"], true);
                assert!(v["cutoff_ms"].as_i64().unwrap() > 0);
            }
            other => panic!("expected cleanup UserQuery, got {:?}", other),
        }
        assert!(w.cleanup.is_none());
    }

    #[test]
    fn render_draws_counts_and_rows() {
        let mut w = TimelineWindow::new();
        let stats = GlobalStats {
            timeline_events: vec![event(0, "twitch", "suspicious")],
            timeline_counts: crate::db::TimelineCounts { total: 1, chat: 1, ..Default::default() },
            timeline_epoch: 1,
            ..Default::default()
        };
        let colors = default_colors();
        let hotkeys = default_hotkeys();
        let mut buf = Buffer::empty(Rect::new(0, 0, 90, 14));
        w.render(Rect::new(0, 0, 90, 14), &mut buf, true, &stats, &colors, &hotkeys, &[]);

        let mut all = String::new();
        for y in 0..14u16 {
            for x in 0..90u16 {
                all.push_str(buf[(x, y)].symbol());
            }
            all.push('\n');
        }
        assert!(all.contains("timeline (1)"), "title missing:\n{}", all);
        assert!(all.contains("chat:1"), "counts missing:\n{}", all);
        assert!(all.contains("suspicious"), "row missing:\n{}", all);
    }
}
