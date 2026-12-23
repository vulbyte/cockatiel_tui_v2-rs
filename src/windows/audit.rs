//! Audit view: the engine's held-for-review messages (`pipeline_status =
//! 'audit'`), rendered as an in-TUI pane. The operator navigates the list and
//! approves (resubmit as a normal message) or rejects (mark failed) a row.
//!
//! The data comes from the engine's TUI-only `audit_list` query, polled only
//! while an audit pane is visible (see `db::extended_queries` /
//! `main::poll_set_for`). Approve/reject are one-shot `audit_approve` /
//! `audit_reject` writes followed by an immediate `audit_list` refresh, so the
//! list updates promptly instead of waiting for the next poll tick.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};

use crate::app::Window;
use crate::colors::ColorConfig;
use crate::db::{AuditEntry, GlobalStats};
use crate::hotkeys::{Action, HotkeyConfig};

/// The audit pane. Holds only its own cursor/scroll; the rows live in
/// `GlobalStats` (polled by the engine client).
pub struct AuditWindow {
    /// Index into `stats.audit_entries`.
    selected: usize,
    scroll: usize,
}

impl AuditWindow {
    pub fn new() -> Self {
        Self { selected: 0, scroll: 0 }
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

    /// The uuid7 of the selected held message, if any.
    fn selected_uuid(&self, stats: &GlobalStats) -> Option<String> {
        stats.audit_entries.get(self.selected).map(|e| e.uuid7.clone())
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

    fn render_rows(&mut self, area: Rect, buf: &mut Buffer, stats: &GlobalStats) {
        let list = &stats.audit_entries;
        if list.is_empty() {
            let text = if stats.audit_epoch == 0 {
                "  (loading held messages…)"
            } else {
                "  (nothing held for review)"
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
            render_entry_row(entry, idx, idx == self.selected, Rect { x: area.x, y, width: area.width, height: 1 }, buf);
        }
    }
}

/// Draw one held-message row: `# platform user age reason message`.
fn render_entry_row(entry: &AuditEntry, idx: usize, is_selected: bool, area: Rect, buf: &mut Buffer) {
    let style = row_style(is_selected);
    let fg = |c: Color| if is_selected { Color::Black } else { c };
    let line = Line::from(vec![
        Span::styled(format!(" {:>3} ", idx + 1), style.fg(fg(Color::DarkGray))),
        Span::styled(
            format!("{:<9}", truncate(&entry.platform, 9)),
            style.fg(fg(AuditWindow::platform_color(&entry.platform))),
        ),
        Span::styled(format!("{:<14}", truncate(&entry.user_uuid7, 14)), style.fg(fg(Color::Yellow))),
        Span::styled(format!("{:<6}", relative_age(entry.persisted_at)), style.fg(fg(Color::DarkGray))),
        Span::styled(format!("{:<16}", truncate(&entry.reason, 16)), style.fg(fg(Color::Magenta))),
        Span::styled(truncate(&entry.raw_message, 60), style.fg(fg(Color::White))),
    ]);
    line.render(area, buf);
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

/// Split `s` into `(text, highlighted)` spans. Text between `[` and `]`
/// (brackets included) is highlighted. Unbalanced brackets degrade gracefully:
/// an unclosed `[` highlights the remainder, a stray `]` is literal text.
fn split_markers(s: &str) -> Vec<(String, bool)> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let mut in_mark = false;
    for ch in s.chars() {
        if ch == '[' && !in_mark {
            if !buf.is_empty() {
                spans.push((std::mem::take(&mut buf), false));
            }
            in_mark = true;
            buf.push(ch);
        } else if ch == ']' && in_mark {
            buf.push(ch);
            spans.push((std::mem::take(&mut buf), true));
            in_mark = false;
        } else {
            buf.push(ch);
        }
    }
    if !buf.is_empty() {
        spans.push((buf, in_mark));
    }
    spans
}

/// Wrap styled spans into lines at most `width` display cells wide. Merges
/// adjacent spans of the same highlight state. `width` is clamped to >= 1 so a
/// zero-width pane cannot loop or panic.
fn wrap_spans(spans: &[(String, bool)], width: usize) -> Vec<Vec<(String, bool)>> {
    let width = width.max(1);
    let mut lines: Vec<Vec<(String, bool)>> = vec![Vec::new()];
    let mut col = 0usize;
    for (text, hi) in spans {
        for ch in text.chars() {
            if col >= width {
                lines.push(Vec::new());
                col = 0;
            }
            let line = lines.last_mut().expect("just pushed");
            match line.last_mut() {
                Some((t, h)) if h == hi => t.push(ch),
                _ => line.push((ch.to_string(), *hi)),
            }
            col += 1;
        }
    }
    lines
}

/// Build the full-width detail lines for one held message: the complete reason
/// (brightened marker spans) followed by the complete raw message, each wrapped.
fn detail_lines(entry: &AuditEntry, width: usize) -> Vec<Line<'static>> {
    let label = Style::default().fg(Color::DarkGray).add_modifier(Modifier::BOLD);
    let mut out = vec![Line::from(Span::styled(" reason", label))];
    for line in wrap_spans(&split_markers(&entry.reason), width) {
        out.push(Line::from(
            line.into_iter()
                .map(|(t, hi)| {
                    let style = if hi {
                        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Magenta)
                    };
                    Span::styled(t, style)
                })
                .collect::<Vec<_>>(),
        ));
    }
    out.push(Line::from(Span::styled(" message", label)));
    for line in wrap_spans(&[(entry.raw_message.clone(), false)], width) {
        out.push(Line::from(
            line.into_iter()
                .map(|(t, _)| Span::styled(t, Style::default().fg(Color::White)))
                .collect::<Vec<_>>(),
        ));
    }
    out
}

/// Render the detail lines under a top divider, clipping to the available rows.
fn render_detail(area: Rect, buf: &mut Buffer, lines: &[Line<'static>]) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let divider = "─".repeat(area.width as usize);
    Line::from(Span::styled(divider, Style::default().fg(Color::DarkGray)))
        .render(Rect { x: area.x, y: area.y, width: area.width, height: 1 }, buf);
    let body = Rect {
        x: area.x,
        y: area.y + 1,
        width: area.width,
        height: area.height - 1,
    };
    for (i, line) in lines.iter().take(body.height as usize).enumerate() {
        line.clone().render(Rect { x: body.x, y: body.y + i as u16, width: body.width, height: 1 }, buf);
    }
}

/// A held message's age as a short string (`12s`, `5m`, `3h`). Empty when the
/// engine did not persist a timestamp.
fn relative_age(persisted_at: Option<i64>) -> String {
    let Some(ms) = persisted_at else { return String::new() };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let diff = ((now - ms) / 1000).max(0);
    if diff < 60 {
        format!("{}s", diff)
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else {
        format!("{}h", diff / 3600)
    }
}

impl Window for AuditWindow {
    fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        is_active: bool,
        stats: &GlobalStats,
        colors: &ColorConfig,
        hotkeys: &HotkeyConfig,
        _prompts: &[crate::app::PendingPrompt],
    ) {
        let count = stats.audit_entries.len();
        self.clamp_selection(count);

        let border_color = if is_active {
            colors.active_border_color("audit")
        } else {
            colors.border_color("inactive")
        };
        let block = Block::default()
            .title(format!(" audit ({}) ", count))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color));
        let inner = area.inner(Margin { horizontal: 1, vertical: 1 });

        // Column header, then the rows, then the hotkey bar pinned to the
        // bottom (which may claim extra rows on a narrow pane).
        let hotkey = hotkeys.format_window(
            "audit",
            &["nav", "approve", "reject", "audit-refresh"],
        );
        let bar = crate::windows::hotkey_wrap::layout(
            &[(
                format!("nav:[j|k]  {}", if hotkey.is_empty() { "approve:[a]  reject:[x]  refresh:[r]".to_string() } else { hotkey }),
                Style::default().fg(Color::DarkGray),
            )],
            area,
            inner,
        );

        let header = Line::from(Span::styled(
            format!(" {:>3} {:<9}{:<14}{:<6}{:<16}{}", "#", "platform", "user", "age", "reason", "message"),
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ));

        if inner.height > 0 {
            header.render(Rect { x: inner.x, y: inner.y, width: inner.width, height: 1 }, buf);
            let content = Rect {
                x: bar.content.x,
                y: inner.y + 1,
                width: bar.content.width,
                height: bar.content.height.saturating_sub(1),
            };

            // Reserve the lower part of the content for the selected entry's
            // full reason/message, leaving at least half (when possible) for
            // the compact list.
            let detail = stats
                .audit_entries
                .get(self.selected)
                .map(|e| detail_lines(e, content.width as usize))
                .unwrap_or_default();
            let max_detail = (content.height / 2).max(3).min(content.height.saturating_sub(1));
            let detail_height = ((detail.len() as u16).saturating_add(1)).min(max_detail);
            let list_height = content.height.saturating_sub(detail_height);

            self.render_rows(Rect { height: list_height, ..content }, buf, stats);
            if detail_height > 0 {
                render_detail(
                    Rect { y: content.y + list_height, height: detail_height, ..content },
                    buf,
                    &detail,
                );
            }
        }

        block.render(area, buf);
        Paragraph::new(bar.lines).render(bar.area, buf);
    }

    fn handle_key(&mut self, key: KeyEvent, stats: &mut GlobalStats) -> Option<Action> {
        let len = stats.audit_entries.len();
        self.clamp_selection(len);

        match key.code {
            KeyCode::Esc => Some(Action::Quit),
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
            // Approve/reject/refresh are normally resolved through the key map
            // (which lets the operator rebind them); handled here too so the
            // window still works if a keymap omits them.
            KeyCode::Char('a') => Some(Action::AuditApprove(self.selected_uuid(stats).unwrap_or_default())),
            KeyCode::Char('x') => Some(Action::AuditReject(self.selected_uuid(stats).unwrap_or_default())),
            KeyCode::Char('r') => Some(Action::AuditRefresh),
            _ => None,
        }
    }

    fn selected_module_name(&self, _stats: &GlobalStats) -> Option<String> {
        None
    }

    fn selection_is_module(&self, _stats: &GlobalStats) -> bool {
        // The selected row is a held MESSAGE, never a module: a module-scoped
        // action pressed here must be refused rather than fall back to the
        // first known module.
        false
    }

    fn selected_audit_uuid(&self, stats: &GlobalStats) -> Option<String> {
        self.selected_uuid(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colors::default_colors;
    use crate::hotkeys::default_hotkeys;

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), crossterm::event::KeyModifiers::empty())
    }

    fn entry(uuid: &str, platform: &str, msg: &str) -> AuditEntry {
        AuditEntry {
            uuid7: uuid.to_string(),
            platform: platform.to_string(),
            raw_message: msg.to_string(),
            user_uuid7: "user-1".to_string(),
            reason: "flagged".to_string(),
            persisted_at: Some(0),
        }
    }

    fn stats_with(entries: Vec<AuditEntry>) -> GlobalStats {
        GlobalStats {
            audit_entries: entries,
            audit_epoch: 1,
            ..Default::default()
        }
    }

    #[test]
    fn navigation_moves_and_clamps() {
        let mut w = AuditWindow::new();
        let mut stats = stats_with(vec![entry("u1", "twitch", "a"), entry("u2", "youtube", "b"), entry("u3", "kick", "c")]);

        assert_eq!(w.handle_key(key('j'), &mut stats), Some(Action::Noop));
        assert_eq!(w.selected, 1);
        assert_eq!(w.handle_key(key('k'), &mut stats), Some(Action::Noop));
        assert_eq!(w.selected, 0);
        assert_eq!(w.handle_key(key('G'), &mut stats), Some(Action::Noop));
        assert_eq!(w.selected, 2);
        assert_eq!(w.handle_key(key('g'), &mut stats), Some(Action::Noop));
        assert_eq!(w.selected, 0);
        // Navigation can never run past the end.
        w.selected = 2;
        assert_eq!(w.handle_key(key('j'), &mut stats), Some(Action::Noop));
        assert_eq!(w.selected, 2);
        assert_eq!(w.handle_key(KeyEvent::new(KeyCode::Esc, crossterm::event::KeyModifiers::empty()), &mut stats), Some(Action::Quit));
    }

    #[test]
    fn approve_and_reject_carry_the_selected_uuid() {
        let mut w = AuditWindow::new();
        let mut stats = stats_with(vec![entry("uuid-a", "twitch", "a"), entry("uuid-b", "youtube", "b")]);
        w.selected = 1;
        assert_eq!(w.handle_key(key('a'), &mut stats), Some(Action::AuditApprove("uuid-b".to_string())));
        assert_eq!(w.handle_key(key('x'), &mut stats), Some(Action::AuditReject("uuid-b".to_string())));
        assert_eq!(w.handle_key(key('r'), &mut stats), Some(Action::AuditRefresh));
        // The trait accessor mirrors the selected uuid.
        assert_eq!(w.selected_audit_uuid(&stats).as_deref(), Some("uuid-b"));
    }

    #[test]
    fn an_empty_list_approve_is_inert() {
        let mut w = AuditWindow::new();
        let mut stats = stats_with(Vec::new());
        assert_eq!(w.handle_key(key('a'), &mut stats), Some(Action::AuditApprove(String::new())));
        assert!(w.selected_audit_uuid(&stats).is_none());
        assert!(!w.selection_is_module(&stats));
    }

    #[test]
    fn split_markers_marks_bracketed_spans() {
        let spans = split_markers("you are [an idiot] and a [loser]");
        assert_eq!(
            spans,
            vec![
                ("you are ".to_string(), false),
                ("[an idiot]".to_string(), true),
                (" and a ".to_string(), false),
                ("[loser]".to_string(), true),
            ]
        );
    }

    #[test]
    fn split_markers_handles_unbalanced_brackets() {
        assert_eq!(
            split_markers("a [b"),
            vec![("a ".to_string(), false), ("[b".to_string(), true)]
        );
        assert_eq!(
            split_markers("a ]b"),
            vec![("a ]b".to_string(), false)]
        );
        assert_eq!(split_markers("[x]]y"), vec![
            ("[x]".to_string(), true),
            ("]y".to_string(), false),
        ]);
    }

    #[test]
    fn wrap_spans_wraps_and_merges() {
        let spans = vec![
            ("ab".to_string(), false),
            ("[cd]".to_string(), true),
            ("ef".to_string(), false),
        ];
        let lines = wrap_spans(&spans, 3);
        assert_eq!(lines, vec![
            vec![("ab".to_string(), false), ("[".to_string(), true)],
            vec![("cd]".to_string(), true)],
            vec![("ef".to_string(), false)],
        ]);
    }

    #[test]
    fn wrap_spans_clamps_zero_width() {
        let lines = wrap_spans(&[("abc".to_string(), false)], 0);
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|l| l.iter().map(|(t, _)| t.chars().count()).sum::<usize>() == 1));
    }

    #[test]
    fn render_details_shows_the_full_reason_and_message() {
        let mut w = AuditWindow::new();
        let mut e = entry("uuid-1", "twitch", "well that was a long raw message indeed");
        e.reason = "content-flag: insult (0.85) — \"you are [an idiot] and a [loser]\"".to_string();
        let stats = stats_with(vec![e]);
        let colors = default_colors();
        let hotkeys = default_hotkeys();
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 20));
        w.render(Rect::new(0, 0, 100, 20), &mut buf, true, &stats, &colors, &hotkeys, &[]);

        let mut all = String::new();
        for y in 0..20u16 {
            for x in 0..100u16 {
                all.push_str(buf[(x, y)].symbol());
            }
            all.push('\n');
        }
        assert!(all.contains("[an idiot] and a [loser]"), "detail reason missing:\n{}", all);
        assert!(all.contains("well that was a long raw message"), "detail message missing:\n{}", all);
    }

    #[test]
    fn render_draws_the_held_rows_and_title() {
        let mut w = AuditWindow::new();
        let stats = stats_with(vec![entry("uuid-1", "twitch", "suspicious message")]);
        let colors = default_colors();
        let hotkeys = default_hotkeys();
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 12));
        w.render(Rect::new(0, 0, 80, 12), &mut buf, true, &stats, &colors, &hotkeys, &[]);

        let mut all = String::new();
        for y in 0..12u16 {
            for x in 0..80u16 {
                all.push_str(buf[(x, y)].symbol());
            }
            all.push('\n');
        }
        assert!(all.contains("audit (1)"), "title missing:\n{}", all);
        assert!(all.contains("suspicious message"), "row missing:\n{}", all);
        assert!(all.contains("twitch"), "platform missing:\n{}", all);
    }
}
