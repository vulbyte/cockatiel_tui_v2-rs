use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};

use crate::app::{Window};
use crate::colors::ColorConfig;
use crate::db::GlobalStats;
use crate::hotkeys::Action;

const LOGO: &str = r#"
                         X
        XXXXXXXXX      XXX
      XXXXXXXXXXXXXXXXXXX
     XX    XXXXXXXXXXXXX
  XXXX      XXXXXXXXXXXXXX
 XXXXXX    XXXXXXXXX XX
   XXXXXXXXXXXXXXXXX
     XXXXXXXXXXXXXXX
     XXX XXXXXXX XXX
     XX   XXXX    XX

cockatiel
   -by vulbyte"#;

/// The build identity shown under the connection details: this TUI's own
/// semver + git commit (always, stamped by `build.rs`), and the connected
/// engine's once it has answered `engine_info`. Pure so the wording/values can
/// be asserted without rendering a terminal.
fn version_lines(stats: &GlobalStats) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(vec![
        Span::styled("  TUI:    ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!(
                "v{} ({})",
                env!("CARGO_PKG_VERSION"),
                env!("COCKATIEL_TUI_GIT_HASH")
            ),
            Style::default().fg(Color::White),
        ),
    ])];

    if stats.engine_version.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("  Engine: ", Style::default().fg(Color::DarkGray)),
            Span::styled("unknown", Style::default().fg(Color::DarkGray)),
        ]));
    } else {
        let commit = if stats.engine_git_commit.is_empty() {
            "unknown"
        } else {
            stats.engine_git_commit.as_str()
        };
        lines.push(Line::from(vec![
            Span::styled("  Engine: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                format!("v{} ({})", stats.engine_version, commit),
                Style::default().fg(Color::White),
            ),
        ]));
    }

    lines
}

pub struct LogoWindow;

impl Window for LogoWindow {

    fn render(&mut self, area: Rect, buf: &mut Buffer, is_active: bool, stats: &GlobalStats, colors: &ColorConfig, _hotkeys: &crate::hotkeys::HotkeyConfig, _prompts: &[crate::app::PendingPrompt]) {
        let border_color = if is_active {
            colors.active_border_color("cockatiel")
        } else {
            colors.border_color("inactive")
        };

        let block = Block::default()
            .title(" cockatiel ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color));

        let mut lines: Vec<Line> = LOGO.lines()
            .map(|l| Line::from(Span::styled(l, Style::default().fg(Color::Gray))))
            .collect();

        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("  Total messages: ", Style::default().fg(Color::DarkGray)),
            Span::styled(format!("{}", stats.total_messages), Style::default().fg(Color::White)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("  Total users:    ", Style::default().fg(Color::DarkGray)),
            Span::styled(format!("{}", stats.total_users), Style::default().fg(Color::White)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("  Total commands:  ", Style::default().fg(Color::DarkGray)),
            Span::styled(format!("{}", stats.total_commands), Style::default().fg(Color::White)),
        ]));

        // Build identity: TUI always, engine once it has reported.
        lines.push(Line::from(""));
        lines.extend(version_lines(stats));

        // Connection info
        if !stats.connection.ip.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled("  IP:     ", Style::default().fg(Color::DarkGray)),
                Span::styled(&stats.connection.ip, Style::default().fg(Color::Cyan)),
            ]));
            lines.push(Line::from(vec![
                Span::styled("  Port:   ", Style::default().fg(Color::DarkGray)),
                Span::styled(format!("{}", stats.connection.port), Style::default().fg(Color::Cyan)),
            ]));
            lines.push(Line::from(vec![
                Span::styled("  PIN:    ", Style::default().fg(Color::DarkGray)),
                Span::styled(format!("{:06}", stats.connection.pin), Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            ]));
        }

        let paragraph = Paragraph::new(lines).block(block);
        paragraph.render(area, buf);

        // Hotkey bar: wrapped to this window's width so it is never clipped.
        let hotkey = crate::windows::hotkey_wrap::layout(
            &[(
                "w".to_string(),
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            )],
            area,
            area.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 }),
        );
        Paragraph::new(hotkey.lines).render(hotkey.area, buf);
    }

    fn handle_key(&mut self, key: crossterm::event::KeyEvent, _stats: &mut GlobalStats) -> Option<Action> {
        match key.code {
            crossterm::event::KeyCode::Char('W') => Some(Action::PopOut("logo".to_string())),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn version_lines_name_the_tui_and_the_engine_build() {
        let stats = GlobalStats::default();
        let rendered = text(&version_lines(&stats));
        assert!(
            rendered.contains(&format!("v{}", env!("CARGO_PKG_VERSION"))),
            "the TUI semver must always be shown: {rendered}"
        );
        assert!(
            rendered.contains(env!("COCKATIEL_TUI_GIT_HASH")),
            "the TUI git commit must always be shown: {rendered}"
        );
        assert!(
            rendered.contains("Engine: unknown"),
            "an engine that has not reported yet falls back to unknown: {rendered}"
        );

        let populated = GlobalStats {
            engine_version: "1.2.3".into(),
            engine_git_commit: "deadbee".into(),
            ..Default::default()
        };
        let rendered = text(&version_lines(&populated));
        assert!(rendered.contains("Engine: v1.2.3 (deadbee)"), "{rendered}");
        assert!(!rendered.contains("Engine: unknown"), "{rendered}");

        // A version with no commit still reads honestly rather than showing
        // an empty pair of parentheses.
        let commitless = GlobalStats {
            engine_version: "1.2.3".into(),
            ..Default::default()
        };
        let rendered = text(&version_lines(&commitless));
        assert!(rendered.contains("Engine: v1.2.3 (unknown)"), "{rendered}");
    }
}
