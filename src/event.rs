use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use tokio::sync::mpsc;

pub enum AppEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    Paste(String),
}

fn wheel_key(kind: MouseEventKind) -> Option<KeyCode> {
    match kind {
        MouseEventKind::ScrollUp => Some(KeyCode::Up),
        MouseEventKind::ScrollDown => Some(KeyCode::Down),
        _ => None,
    }
}

/// Spawn a dedicated thread that blocks on `crossterm::event::read()` and
/// forwards every input event onto the channel the UI's async loop selects on.
/// Keypresses/mouse/resizes arrive immediately — no polling, no timer latency.
pub fn spawn_event_reader(event_tx: mpsc::UnboundedSender<AppEvent>) {
    std::thread::spawn(move || loop {
        match event::read() {
            Ok(Event::Key(key)) => {
                if event_tx.send(AppEvent::Key(key)).is_err() {
                    break;
                }
            }
            Ok(Event::Mouse(mouse)) => {
                let sent = match wheel_key(mouse.kind) {
                    Some(code) => {
                        event_tx.send(AppEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
                    }
                    None => event_tx.send(AppEvent::Mouse(mouse)),
                };
                if sent.is_err() {
                    break;
                }
            }
            Ok(Event::Resize(w, h)) => {
                if event_tx.send(AppEvent::Resize(w, h)).is_err() {
                    break;
                }
            }
            Ok(Event::Paste(text)) => {
                if event_tx.send(AppEvent::Paste(text)).is_err() {
                    break;
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_up_maps_to_up_key() {
        assert_eq!(wheel_key(MouseEventKind::ScrollUp), Some(KeyCode::Up));
    }

    #[test]
    fn scroll_down_maps_to_down_key() {
        assert_eq!(wheel_key(MouseEventKind::ScrollDown), Some(KeyCode::Down));
    }

    #[test]
    fn other_mouse_kinds_map_to_none() {
        assert_eq!(
            wheel_key(MouseEventKind::Down(crossterm::event::MouseButton::Left)),
            None
        );
        assert_eq!(wheel_key(MouseEventKind::Moved), None);
        assert_eq!(wheel_key(MouseEventKind::ScrollLeft), None);
        assert_eq!(wheel_key(MouseEventKind::ScrollRight), None);
    }
}
