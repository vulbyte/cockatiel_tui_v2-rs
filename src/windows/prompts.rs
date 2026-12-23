use std::time::Instant;

use cockatiel_client::PromptKind;
use cockatiel_client::proto::PromptFieldKind;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{PendingPrompt, Window};
use crate::colors::ColorConfig;
use crate::db::GlobalStats;
use crate::hotkeys::{Action, HotkeyConfig};

pub struct PromptsWindow {
    pub selected: usize,
    /// Every wrapped row of the selected prompt's link. All of them are
    /// clickable, not just the first line.
    pub link_rects: Vec<Rect>,
    pub link_url: Option<String>,
}

impl PromptsWindow {
    pub fn new() -> Self {
        Self {
            selected: 0,
            link_rects: Vec::new(),
            link_url: None,
        }
    }

    fn draw_prompt_dialog(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        pending: &PendingPrompt,
        is_active: bool,
        colors: &ColorConfig,
    ) {
        let p = &pending.prompt;
        let kind = p.kind();
        let yes = if p.yes_dialog.is_empty() {
            "Allow".to_string()
        } else {
            p.yes_dialog.clone()
        };
        let no = if p.no_dialog.is_empty() {
            "Deny".to_string()
        } else {
            p.no_dialog.clone()
        };
        let secs = pending
            .deadline
            .saturating_duration_since(Instant::now())
            .as_secs();

        let pad = if area.width > 2 { 1 } else { 0 };
        let text_x = area.x.saturating_add(pad);
        let text_w = area.width.saturating_sub(pad.saturating_mul(2));
        let wrap_w = (text_w as usize).max(1);
        let dim = Style::default().fg(Color::DarkGray);
        let white = Style::default().fg(Color::White);

        let mut pre: Vec<Line<'static>> = Vec::new();

        let mut meta: Vec<Span<'static>> = Vec::new();
        if !p.origin.is_empty() {
            meta.push(Span::styled(format!("from: {}", p.origin), dim));
        }
        let countdown_style = if secs <= 3 {
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
        } else if secs <= 10 {
            Style::default().fg(Color::Yellow)
        } else {
            dim
        };
        if !meta.is_empty() {
            meta.push(Span::styled("  ", dim));
        }
        meta.push(Span::styled(
            format!("{}s remaining", secs),
            countdown_style,
        ));
        pre.push(Line::from(meta));

        let title = if !p.prompt.is_empty() {
            p.prompt.clone()
        } else if !p.input_label.is_empty() {
            p.input_label.clone()
        } else {
            "Question".to_string()
        };
        let title_style = Style::default()
            .fg(colors.primary)
            .add_modifier(Modifier::BOLD);
        for line in wrap_text(&title, wrap_w) {
            pre.push(Line::from(Span::styled(line, title_style)));
        }

        let mut details: Vec<Line<'static>> = Vec::new();
        if !p.details.is_empty() || !p.instructions.is_empty() {
            details.push(section_header("PROMPT", colors));
            if !p.details.is_empty() {
                for line in wrap_text(&p.details, wrap_w) {
                    details.push(Line::from(Span::styled(line, white)));
                }
            }
            if !p.instructions.is_empty() {
                for line in wrap_text(&p.instructions, wrap_w) {
                    details.push(Line::from(Span::styled(line, dim)));
                }
            }
        }

        let mut link: Vec<Line<'static>> = Vec::new();
        let link_url = sanitize_link_url(&p.link);
        if !link_url.is_empty() {
            let prefix_w = 7usize;
            let url_w = wrap_w.saturating_sub(prefix_w).max(1);
            for (i, chunk) in wrap_text(&link_url, url_w).into_iter().enumerate() {
                let prefix = if i == 0 { "[open] " } else { "       " };
                let mut spans = vec![Span::styled(
                    prefix,
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                )];
                // Ratatui lays escape bytes out as cells, so only emit OSC-8
                // when the whole wrapped sequence fits inside the pane. A
                // clipped escape would leave the terminal stuck inside a
                // hyperlink, which is worse than a plain URL.
                let rendered = {
                    let candidate = osc8_link(&link_url, &chunk);
                    if prefix_w + display_width(&candidate) <= wrap_w {
                        candidate
                    } else {
                        chunk
                    }
                };
                spans.push(Span::styled(
                    rendered,
                    Style::default()
                        .fg(Color::LightBlue)
                        .add_modifier(Modifier::UNDERLINED),
                ));
                link.push(Line::from(spans));
            }
        }

        let mut answer: Vec<Line<'static>> = Vec::new();
        if !p.fields.is_empty() {
            answer.push(section_header("FORM", colors));
            for (i, field) in p.fields.iter().enumerate() {
                let focused = i == pending.form_focus;
                let kind = PromptFieldKind::try_from(field.kind)
                    .unwrap_or(PromptFieldKind::PromptFieldText);
                let raw = pending.form_values.get(i).cloned().unwrap_or_default();
                let shown = match kind {
                    PromptFieldKind::PromptFieldSecret => {
                        if raw.is_empty() {
                            "(type secret)".to_string()
                        } else {
                            "•".repeat(raw.chars().count())
                        }
                    }
                    PromptFieldKind::PromptFieldBoolean => {
                        if raw == "true" {
                            "[x] yes".to_string()
                        } else {
                            "[ ] no".to_string()
                        }
                    }
                    PromptFieldKind::PromptFieldSelect => {
                        if raw.is_empty() {
                            "(choose)".to_string()
                        } else {
                            raw.clone()
                        }
                    }
                    PromptFieldKind::PromptFieldText => {
                        if raw.is_empty() {
                            "(type here)".to_string()
                        } else {
                            raw.clone()
                        }
                    }
                };
                let marker = if focused { "> " } else { "  " };
                let label = if field.label.is_empty() {
                    field.key.clone()
                } else {
                    field.label.clone()
                };
                let required = if field.required { " *" } else { "" };
                let value_style = if focused {
                    Style::default()
                        .fg(colors.primary)
                        .add_modifier(Modifier::BOLD)
                } else {
                    white
                };
                for line in wrap_text(
                    &format!("{}{}: {}{}", marker, label, shown, required),
                    wrap_w,
                ) {
                    answer.push(Line::from(Span::styled(line, value_style)));
                }
                if !field.help.is_empty() {
                    for line in wrap_text(&format!("    {}", field.help), wrap_w) {
                        answer.push(Line::from(Span::styled(line, dim)));
                    }
                }
            }
        } else if kind == PromptKind::Boolean {
            answer.push(section_header("ANSWER", colors));
            let yes_text = format!("[y] {}", yes);
            let no_text = format!("[n] {}", no);
            let yes_style = Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD);
            let no_style = Style::default()
                .fg(Color::Red)
                .add_modifier(Modifier::BOLD);
            let together = display_width(&yes_text)
                .saturating_add(2)
                .saturating_add(display_width(&no_text));
            if together <= wrap_w {
                answer.push(Line::from(vec![
                    Span::styled(yes_text, yes_style),
                    Span::styled("  ", dim),
                    Span::styled(no_text, no_style),
                ]));
            } else {
                answer.extend(choice_lines("[y] ", &yes, yes_style, wrap_w));
                answer.extend(choice_lines("[n] ", &no, no_style, wrap_w));
            }
        } else {
            let credential = kind == PromptKind::Credential;
            answer.push(section_header("INPUT", colors));
            let label = if p.input_label.is_empty() {
                "Input".to_string()
            } else {
                p.input_label.clone()
            };
            let label = if credential {
                format!("{}  (masked)", label)
            } else {
                label
            };
            for line in wrap_text(&label, wrap_w) {
                answer.push(Line::from(Span::styled(line, dim)));
            }

            let empty = pending.text_input.is_empty();
            let shown = if credential {
                "•".repeat(pending.text_input.chars().count())
            } else {
                pending.text_input.clone()
            };
            let (display, placeholder) = if empty {
                (
                    if credential {
                        "(paste secret)"
                    } else {
                        "(type here)"
                    },
                    true,
                )
            } else {
                (shown.as_str(), false)
            };
            let value_style = if placeholder { dim } else { white };
            let value_wrap = wrap_w.saturating_sub(2).max(1);
            let chunks = wrap_text(display, value_wrap);
            let last = chunks.len().saturating_sub(1);
            for (i, chunk) in chunks.into_iter().enumerate() {
                let prefix = if i == 0 { "> " } else { "  " };
                let mut spans = vec![
                    Span::styled(prefix, dim),
                    Span::styled(chunk, value_style),
                ];
                if is_active && i == last {
                    spans.push(Span::styled(
                        "█",
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    ));
                }
                answer.push(Line::from(spans));
            }
        }

        // Reserve the answer first, then the link, then the header, and only
        // then the prompt details/instructions. A short pane therefore clips
        // explanatory text instead of hiding the actionable link or input.
        let height = area.height as usize;
        let answer_take = answer.len().min(height);
        let link_take = link.len().min(height.saturating_sub(answer_take));
        let pre_take = pre
            .len()
            .min(height.saturating_sub(answer_take).saturating_sub(link_take));
        let details_take = details
            .len()
            .min(height
                .saturating_sub(answer_take)
                .saturating_sub(link_take)
                .saturating_sub(pre_take));

        let mut chosen: Vec<(Line<'static>, bool)> =
            pre.into_iter().take(pre_take).map(|l| (l, false)).collect();
        chosen.extend(link.into_iter().take(link_take).map(|l| (l, true)));
        chosen.extend(details.into_iter().take(details_take).map(|l| (l, false)));
        chosen.extend(answer.into_iter().take(answer_take).map(|l| (l, false)));

        if !link_url.is_empty() && link_take > 0 {
            self.link_url = Some(link_url);
        }
        for (offset, (line, is_link)) in chosen.into_iter().enumerate() {
            let Ok(offset) = u16::try_from(offset) else {
                break;
            };
            let Some(y) = area.y.checked_add(offset) else {
                break;
            };
            if y >= area.y.saturating_add(area.height) {
                break;
            }
            if is_link {
                self.link_rects.push(Rect {
                    x: text_x,
                    y,
                    width: text_w,
                    height: 1,
                });
            }
            line.render(
                Rect {
                    x: text_x,
                    y,
                    width: text_w,
                    height: 1,
                },
                buf,
            );
        }
    }
}

/// Strip control characters from a link before it is displayed, opened or
/// embedded in an OSC-8 sequence. A manifest is operator-controlled config,
/// not a trusted escape-sequence channel.
pub(crate) fn sanitize_link_url(url: &str) -> String {
    url.chars().filter(|c| !c.is_control()).collect()
}

/// Wrap `text` in an OSC-8 hyperlink for terminals that support it. The URL is
/// sanitized first; the plain text remains the fallback where OSC-8 is ignored.
pub(crate) fn osc8_link(url: &str, text: &str) -> String {
    format!(
        "\x1b]8;;{}\x1b\\{}\x1b]8;;\x1b\\",
        sanitize_link_url(url),
        text
    )
}

fn section_header(text: &str, colors: &ColorConfig) -> Line<'static> {
    Line::from(Span::styled(
        text.to_string(),
        Style::default()
            .fg(colors.secondary)
            .add_modifier(Modifier::BOLD),
    ))
}

fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn choice_lines(prefix: &str, label: &str, style: Style, width: usize) -> Vec<Line<'static>> {
    let label_w = width.saturating_sub(display_width(prefix)).max(1);
    wrap_text(label, label_w)
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let pad = if i == 0 {
                prefix.to_string()
            } else {
                " ".repeat(display_width(prefix))
            };
            Line::from(vec![
                Span::styled(pad, style),
                Span::styled(chunk, style),
            ])
        })
        .collect()
}

/// Word-wrap to `max_w` display columns, hard-breaking tokens wider than a line.
fn wrap_text(text: &str, max_w: usize) -> Vec<String> {
    let max_w = max_w.max(1);
    let mut out = Vec::new();
    for raw in text.split('\n') {
        if raw.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut used = 0usize;
        for word in raw.split(' ') {
            let word_w = display_width(word);
            if used > 0 && used + 1 + word_w > max_w {
                out.push(std::mem::take(&mut current));
                used = 0;
            }
            if word_w > max_w {
                if used > 0 {
                    out.push(std::mem::take(&mut current));
                }
                let mut piece = String::new();
                let mut piece_w = 0usize;
                for ch in word.chars() {
                    let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
                    if piece_w + ch_w > max_w && !piece.is_empty() {
                        out.push(std::mem::take(&mut piece));
                        piece_w = 0;
                    }
                    piece.push(ch);
                    piece_w += ch_w;
                }
                current = piece;
                used = piece_w;
            } else {
                if used > 0 {
                    current.push(' ');
                    used += 1;
                }
                current.push_str(word);
                used += word_w;
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

impl Window for PromptsWindow {
    fn set_prompt_selected(&mut self, idx: usize) {
        self.selected = idx;
    }

    fn pending_link(&self) -> Option<(Rect, String)> {
        match (self.link_rects.first(), &self.link_url) {
            (Some(rect), Some(url)) => Some((*rect, url.clone())),
            _ => None,
        }
    }

    fn pending_links(&self) -> Vec<(Rect, String)> {
        match &self.link_url {
            Some(url) => self
                .link_rects
                .iter()
                .map(|rect| (*rect, url.clone()))
                .collect(),
            None => Vec::new(),
        }
    }

    fn render(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        is_active: bool,
        stats: &GlobalStats,
        colors: &ColorConfig,
        _hotkeys: &HotkeyConfig,
        prompts: &[PendingPrompt],
    ) {
        self.link_rects.clear();
        self.link_url = None;

        let pending_count = prompts.len();
        let no_backup = !stats.timeline_backup || !stats.userdb_backup;
        let mut border_style = match (pending_count, is_active) {
            (0, true) => Style::default().fg(Color::Green),
            (0, false) => Style::default().fg(Color::DarkGray),
            (_, true) => Style::default().fg(Color::Indexed(208)),
            (_, false) => Style::default()
                .fg(Color::Red)
                .add_modifier(Modifier::SLOW_BLINK),
        };
        if no_backup {
            border_style = Style::default()
                .fg(Color::Red)
                .add_modifier(Modifier::SLOW_BLINK);
        }
        if pending_count == 0 && !is_active && !no_backup {
            border_style = Style::default().fg(colors.border_color("inactive"));
        }

        let title = if pending_count > 0 {
            format!(
                " prompts [{}/{}] ",
                self.selected.min(pending_count.saturating_sub(1)) + 1,
                pending_count
            )
        } else {
            " prompts ".to_string()
        };

        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(border_style);
        let inner = area.inner(ratatui::layout::Margin {
            horizontal: 1,
            vertical: 1,
        });

        let idx = if pending_count > 0 {
            Some(self.selected.min(pending_count.saturating_sub(1)))
        } else {
            None
        };
        let selected_kind = idx.map(|i| prompts[i].prompt.kind());
        let is_form = idx
            .map(|i| !prompts[i].prompt.fields.is_empty())
            .unwrap_or(false);
        let has_link = idx
            .map(|i| !prompts[i].prompt.link.is_empty())
            .unwrap_or(false);
        let short = area.height < 8;
        let mut hint = if is_form {
            if short {
                "Tab/↑↓ field  enter  esc".to_string()
            } else {
                "Tab/↑↓ field  enter submit  esc cancel".to_string()
            }
        } else {
            match (selected_kind, short) {
            (None, _) => "nav:[<|>]  double-esc: quit".to_string(),
            (Some(PromptKind::Boolean), false) => {
                "y/n answer  esc deny  queue:[<|>]".to_string()
            }
            (Some(PromptKind::Boolean), true) => "y/n  queue:[<|>]".to_string(),
            (Some(PromptKind::String), false) => {
                "type/paste  enter submit  esc cancel  queue:[<|>]".to_string()
            }
            (Some(PromptKind::String), true) => "type  enter  esc".to_string(),
            (Some(PromptKind::Credential), false) => {
                "type/paste (masked)  enter submit  esc cancel  queue:[<|>]".to_string()
            }
            (Some(PromptKind::Credential), true) => "type(masked)  enter  esc".to_string(),
            }
        };
        if has_link {
            hint.push_str(if short {
                "  ctrl+o open"
            } else {
                "  ctrl+o open  ctrl+y copy"
            });
        }
        let hotkey = crate::windows::hotkey_wrap::layout(
            &[(hint, Style::default().fg(Color::DarkGray))],
            area,
            inner,
        );
        let content = hotkey.content;

        let mut y = content.y;
        if no_backup && y < content.y.saturating_add(content.height) {
            let mut missing = Vec::new();
            if !stats.timeline_backup {
                missing.push("TIMELINE");
            }
            if !stats.userdb_backup {
                missing.push("USER DB");
            }
            let msg = format!(
                "!! NO BACKUP DATABASE SET ({}) — A CORRUPTION COULD MEAN TOTAL DATA LOSS",
                missing.join(" + ")
            );
            let warn = Line::from(vec![Span::styled(
                msg,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )]);
            warn.render(
                Rect {
                    x: content.x,
                    y,
                    width: content.width,
                    height: 1,
                },
                buf,
            );
            y += 1;
        }

        let body = Rect {
            x: content.x,
            y,
            width: content.width,
            height: content
                .height
                .saturating_sub(y.saturating_sub(content.y)),
        };

        if let Some(idx) = idx {
            self.draw_prompt_dialog(body, buf, &prompts[idx], is_active, colors);
        } else {
            Paragraph::new(Line::from(Span::styled(
                "No pending prompts",
                Style::default().fg(Color::DarkGray),
            )))
            .render(
                Rect {
                    height: body.height.min(1),
                    ..body
                },
                buf,
            );
        }

        block.render(area, buf);
        Paragraph::new(hotkey.lines).render(hotkey.area, buf);
    }

    fn handle_key(
        &mut self,
        _key: crossterm::event::KeyEvent,
        _stats: &mut GlobalStats,
    ) -> Option<Action> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkeys::default_hotkeys;
    use cockatiel_client::proto::PromptType;
    use std::path::PathBuf;
    use std::time::Duration;

    fn stats() -> GlobalStats {
        GlobalStats {
            timeline_backup: true,
            userdb_backup: true,
            ..Default::default()
        }
    }

    fn pending(prompt: cockatiel_client::proto::Prompt) -> PendingPrompt {
        PendingPrompt {
            prompt,
            deadline: Instant::now() + Duration::from_secs(60),
            text_input: String::new(),
            form_values: Vec::new(),
            form_focus: 0,
        }
    }

    fn base(title: &str, kind: PromptType) -> cockatiel_client::proto::Prompt {
        cockatiel_client::proto::Prompt {
            prompt: title.to_string(),
            origin: "engine".to_string(),
            prompt_type: kind as i32,
            ..Default::default()
        }
    }

    fn render(win: &mut PromptsWindow, prompts: &[PendingPrompt], w: u16, h: u16) -> Buffer {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        let colors = crate::colors::load_colors(&PathBuf::from(""));
        win.render(
            area,
            &mut buf,
            true,
            &stats(),
            &colors,
            &default_hotkeys(),
            prompts,
        );
        buf
    }

    fn screen(buf: &Buffer) -> String {
        let area = buf.area;
        (area.y..area.y + area.height)
            .map(|y| {
                (area.x..area.x + area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn row_y(buf: &Buffer, needle: &str) -> usize {
        let area = buf.area;
        (area.y as usize..(area.y + area.height) as usize)
            .find(|&y| {
                (area.x..area.x + area.width)
                    .map(|x| buf[(x, y as u16)].symbol())
                    .collect::<String>()
                    .contains(needle)
            })
            .unwrap_or_else(|| panic!("row containing {needle:?} not found"))
    }

    #[test]
    fn string_prompt_has_ordered_title_prompt_and_input_sections() {
        let mut p = base("Allow login?", PromptType::String);
        p.details = "some details".to_string();
        p.input_label = "Token".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(p)], 80, 24);
        let text = screen(&buf);
        assert!(text.contains("Allow login?"), "{text}");
        assert!(text.contains("PROMPT"), "{text}");
        assert!(text.contains("some details"), "{text}");
        assert!(text.contains("INPUT"), "{text}");
        assert!(row_y(&buf, "Allow login?") < row_y(&buf, "PROMPT"));
        assert!(row_y(&buf, "PROMPT") < row_y(&buf, "INPUT"));
    }

    #[test]
    fn instructions_live_in_the_prompt_section_before_the_input() {
        let mut p = base("Name?", PromptType::String);
        p.instructions = "Use the token from settings".to_string();
        p.input_label = "Token".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(p)], 80, 24);
        let text = screen(&buf);
        assert!(text.contains("Use the token from settings"), "{text}");
        assert!(
            row_y(&buf, "PROMPT") < row_y(&buf, "Use the token")
                && row_y(&buf, "Use the token") < row_y(&buf, "INPUT"),
            "{text}"
        );
    }

    #[test]
    fn empty_string_input_shows_placeholder_and_cursor() {
        let mut p = base("Name?", PromptType::String);
        p.input_label = "Name".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(p)], 80, 24);
        let text = screen(&buf);
        assert!(text.contains("(type here)"), "{text}");
        assert!(text.contains('█'), "{text}");
    }

    #[test]
    fn boolean_prompt_shows_choices_without_an_input_field() {
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(base("Proceed?", PromptType::Boolean))], 80, 24);
        let text = screen(&buf);
        assert!(text.contains("[y] Allow"), "{text}");
        assert!(text.contains("[n] Deny"), "{text}");
        assert!(!text.contains("(type here)"), "{text}");
    }

    #[test]
    fn credential_prompt_masks_the_secret() {
        let mut p = base("API key", PromptType::Credential);
        p.input_label = "Key".to_string();
        let mut pending = pending(p);
        pending.text_input = "supersecret".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending], 80, 24);
        let text = screen(&buf);
        assert!(!text.contains("supersecret"), "{text}");
        assert!(text.contains('•'), "{text}");
        assert!(text.contains("masked"), "{text}");
    }

    #[test]
    fn footer_hint_survives_the_border_render() {
        let mut p = base("Name?", PromptType::String);
        p.input_label = "Name".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(p)], 80, 24);
        assert!(screen(&buf).contains("enter submit"), "{}", screen(&buf));
    }

    #[test]
    fn empty_queue_clears_stale_links_and_shows_the_empty_state() {
        let mut win = PromptsWindow::new();
        win.link_rects = vec![Rect::new(1, 1, 5, 1)];
        win.link_url = Some("https://example.com".to_string());
        let buf = render(&mut win, &[], 80, 24);
        assert!(win.pending_link().is_none());
        assert!(screen(&buf).contains("No pending prompts"));
    }

    #[test]
    fn link_prompt_exposes_the_link_and_draws_the_open_row() {
        let mut p = base("Visit?", PromptType::Boolean);
        p.link = "https://example.com/page".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(p)], 80, 24);
        assert!(screen(&buf).contains("[open]"), "{}", screen(&buf));
        let (_, url) = win.pending_link().expect("link should be exposed");
        assert_eq!(url, "https://example.com/page");
    }

    #[test]
    fn narrow_pane_with_long_unbroken_text_keeps_the_input_visible() {
        let mut p = base(
            "ThisIsAVeryLongUnbrokenTitleThatShouldNotPanicOrHideTheInput",
            PromptType::String,
        );
        p.details = "A".repeat(200);
        p.input_label = "Input".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(p)], 24, 10);
        let text = screen(&buf);
        assert!(text.contains("INPUT"), "{text}");
        assert!(text.contains("Input"), "{text}");
    }

    #[test]
    fn every_wrapped_link_row_is_clickable() {
        let mut p = base("Visit?", PromptType::Boolean);
        p.link = format!("https://example.com/{}", "segment/".repeat(12));
        let mut win = PromptsWindow::new();
        let _ = render(&mut win, &[pending(p)], 32, 24);
        assert!(
            win.link_rects.len() > 1,
            "a wrapped link must expose every row: {:?}",
            win.link_rects
        );
        let links = win.pending_links();
        assert_eq!(links.len(), win.link_rects.len());
        assert!(links.iter().all(|(_, url)| url.starts_with("https://example.com/")));
        let mut ys: Vec<u16> = win.link_rects.iter().map(|r| r.y).collect();
        ys.sort_unstable();
        ys.dedup();
        assert_eq!(ys.len(), win.link_rects.len(), "each row has its own rect");
    }

    #[test]
    fn the_link_is_reserved_before_long_details_are_clipped() {
        let mut p = base("Visit?", PromptType::Boolean);
        p.details = "Details ".repeat(200);
        p.link = "https://example.com/setup".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(p)], 40, 14);
        let text = screen(&buf);
        assert!(text.contains("[open]"), "the link must survive: {text}");
        assert!(!win.link_rects.is_empty());
    }

    #[test]
    fn link_urls_are_sanitized_and_wrapped_in_osc8() {
        let dirty = "https://example.com/\x1b]8;;evil\x07path";
        let clean = sanitize_link_url(dirty);
        assert_eq!(clean, "https://example.com/]8;;evilpath");
        let linked = osc8_link(dirty, "open setup");
        assert!(linked.starts_with("\x1b]8;;https://example.com/"));
        assert!(linked.contains("open setup"));
        assert!(!linked.contains('\x07'), "BEL must be stripped: {linked:?}");
    }

    #[test]
    fn a_link_that_cannot_fit_an_osc8_sequence_falls_back_to_plain_text() {
        let mut p = base("Visit?", PromptType::Boolean);
        p.link = "https://example.com/very/long/setup/path".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(p)], 32, 24);
        let text = screen(&buf);
        assert!(!text.contains("\x1b]8;;"), "an escape must never be clipped: {text:?}");
        assert!(text.contains("https://"), "{text}");
    }

    #[test]
    fn link_prompt_advertises_open_and_copy_hints() {
        let mut p = base("Visit?", PromptType::Boolean);
        p.link = "https://example.com/setup".to_string();
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pending(p)], 100, 24);
        let text = screen(&buf);
        assert!(text.contains("ctrl+o open"), "{}", text);
        assert!(text.contains("ctrl+y copy"), "{}", text);
    }

    #[test]
    fn form_prompt_renders_fields_masking_secrets_and_form_hint() {
        use cockatiel_client::proto::PromptField;
        let mut p = base("Configure module", PromptType::String);
        p.fields = vec![
            PromptField {
                key: "api".into(),
                label: "API key".into(),
                kind: PromptFieldKind::PromptFieldSecret as i32,
                required: true,
                ..Default::default()
            },
            PromptField {
                key: "enabled".into(),
                label: "Enabled".into(),
                kind: PromptFieldKind::PromptFieldBoolean as i32,
                ..Default::default()
            },
            PromptField {
                key: "mode".into(),
                label: "Mode".into(),
                kind: PromptFieldKind::PromptFieldSelect as i32,
                options: vec!["a".into(), "b".into()],
                ..Default::default()
            },
        ];
        let mut pend = pending(p);
        pend.form_values = vec!["supersecret".into(), "true".into(), "b".into()];
        let mut win = PromptsWindow::new();
        let buf = render(&mut win, &[pend], 80, 24);
        let text = screen(&buf);
        assert!(text.contains("FORM"), "{text}");
        assert!(text.contains("API key"), "{text}");
        assert!(!text.contains("supersecret"), "secret must be masked: {text}");
        assert!(text.contains('•'), "{text}");
        assert!(text.contains("[x] yes"), "{text}");
        assert!(text.contains("Mode: b"), "{text}");
        assert!(text.contains("enter submit"), "{text}");
        assert!(text.contains("esc cancel"), "{text}");
    }

    #[test]
    fn selected_prompt_index_decides_which_prompt_is_drawn() {
        let mut win = PromptsWindow::new();
        win.selected = 1;
        let prompts = vec![
            pending(base("First prompt", PromptType::Boolean)),
            pending(base("Second prompt", PromptType::Boolean)),
        ];
        let buf = render(&mut win, &prompts, 80, 24);
        let text = screen(&buf);
        assert!(text.contains("Second prompt"), "{text}");
        assert!(!text.contains("First prompt"), "{text}");
    }
}
